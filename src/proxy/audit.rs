use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use chrono::Utc;
use serde_json::{Value, json};

use super::Fault;
use crate::{
    debug::Logger,
    protocol::Event,
    report::{Completion, PricingUsage, Record, Store},
};

/// Follows the response body until EOF or downstream cancellation. A dropped
/// handler or stream still updates the row created before reading the upload.
pub(super) struct Audit {
    pub id: String,
    pub logger: Option<Logger>,
    pub endpoint: String,
    record: Option<Record>,
    completion: Completion,
    started: Instant,
    first_event_ms: Option<u64>,
    account: Option<(usize, String, String)>,
    usage: Option<(Value, Value)>,
    pricing_usage: Option<PricingUsage>,
    transcription_durations: BTreeMap<String, Duration>,
}
impl Audit {
    pub async fn begin(
        store: Option<Store>,
        logger: Option<Logger>,
        endpoint: &str,
    ) -> anyhow::Result<Self> {
        let id = format!("req_{}", uuid::Uuid::new_v4().simple());
        let started = Instant::now();
        let record = match store {
            Some(db) => Some(
                db.begin(&id, Utc::now().timestamp_millis(), endpoint)
                    .await?,
            ),
            None => None,
        };
        Ok(Self {
            id,
            endpoint: endpoint.to_owned(),
            logger,
            record,
            completion: Completion::default(),
            started,
            first_event_ms: None,
            account: None,
            usage: None,
            pricing_usage: None,
            transcription_durations: BTreeMap::new(),
        })
    }
    pub fn log(&self, stage: &str, fields: impl FnOnce() -> Value) {
        if let Some(logger) = &self.logger {
            logger.log(&self.id, stage, fields());
        }
    }
    pub async fn metadata(&mut self, object: &Value) -> Result<(), Fault> {
        if self.record.is_none() {
            return Ok(());
        }
        self.completion.model = object["model"].as_str().unwrap_or_default().to_owned();
        self.completion.reasoning_effort = object["reasoning"]["effort"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(object["reasoning_effort"].as_str())
            .unwrap_or_default()
            .to_owned();
        if let Some(record) = &self.record
            && !(self.completion.model.is_empty() && self.completion.reasoning_effort.is_empty())
        {
            record
                .metadata(&self.completion.model, &self.completion.reasoning_effort)
                .await
                .map_err(|_| {
                    Fault::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "request_log_metadata",
                        "request log is unavailable",
                    )
                })?;
        }
        Ok(())
    }
    pub fn selected(&mut self, index: usize, cache: &str, session: &str, format: &str) {
        self.log("AUTH_SELECTION", || json!({
            "auth_file_index":index, "auth_file_format":format, "prompt_cache_key":cache, "session_id":session
        }));
        if self.logger.is_some() {
            self.account = Some((index, cache.to_owned(), session.to_owned()));
        }
    }
    pub fn event(&mut self, event: &Event, received_at: Instant) {
        if let Some(record) = &self.record
            && self.completion.first_token_ms.is_none()
            && self.completion.outcome.is_empty()
            && event.has_output_delta()
            && let Ok(ms) = i64::try_from(received_at.duration_since(self.started).as_millis())
        {
            self.completion.first_token_ms = Some(ms);
            record.first_token(ms);
        }
        if self.logger.is_some() {
            self.first_event_ms
                .get_or_insert_with(|| received_at.duration_since(self.started).as_millis() as u64);
            self.log("UPSTREAM_SSE", || {
                json!({
                    "event":event.event, "id":event.id, "data":String::from_utf8_lossy(&event.data)
                })
            });
        }
    }
    pub fn complete(&mut self, response: &Value, kind: &str) {
        self.complete_raw(response, kind, None);
    }
    pub fn complete_raw(&mut self, response: &Value, kind: &str, raw: Option<&[u8]>) {
        self.capture(response, raw);
        self.terminal_outcome(response, kind);
    }
    // A converted Chat event can produce several outgoing chunks. Retain the
    // upstream usage even if the client cancels during the content chunks.
    pub fn capture(&mut self, response: &Value, raw: Option<&[u8]>) {
        if !response.is_object() {
            return;
        }
        self.observe_usage(response);
        if self.logger.is_some() {
            self.log("UPSTREAM_COMPLETED", || {
                let text = raw
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_else(|| response.to_string());
                json!({"response":text})
            });
            self.usage = Some((
                match response.get("usage") {
                    None => json!({"state":"absent"}),
                    Some(Value::Null) => json!({"state":"null"}),
                    Some(v) => v.clone(),
                },
                cache_usage(response),
            ));
        }
    }
    pub fn response_model(&mut self, model: Option<&str>) {
        if let Some(model) = model.filter(|m| !m.is_empty()) {
            self.completion.model = model.to_owned();
        }
    }
    pub fn observe_usage(&mut self, response: &Value) {
        self.capture_usage(response, |_, reported| reported);
        if self.record.is_some() {
            self.pricing_usage = PricingUsage::from_response(response, &self.endpoint);
        }
    }
    pub fn accumulate_usage(&mut self, response: &Value) {
        self.capture_usage(response, |total, reported| {
            reported
                .map(|n| total.unwrap_or_default().saturating_add(n))
                .or(total)
        });
        if self.record.is_some() {
            self.pricing_usage
                .get_or_insert_with(PricingUsage::default)
                .add_realtime_turn(response);
        }
    }
    pub fn transcribed(&mut self, model: &str, duration: Duration) {
        if self.record.is_some() {
            self.response_model(Some(model));
            *self
                .transcription_durations
                .entry(model.to_owned())
                .or_default() += duration;
        }
    }
    fn capture_usage(
        &mut self,
        response: &Value,
        merge: impl Fn(Option<i64>, Option<i64>) -> Option<i64>,
    ) {
        self.response_model(response["model"].as_str());
        let row = &mut self.completion;
        let usage = &response["usage"];
        let input = usage
            .get("input_tokens_details")
            .filter(|details| !details.is_null())
            .unwrap_or(&usage["input_token_details"]);
        let output = usage
            .get("output_tokens_details")
            .filter(|details| !details.is_null())
            .unwrap_or(&usage["output_token_details"]);
        let update = |total: &mut Option<i64>, value: &Value| {
            *total = merge(*total, value.as_i64().filter(|n| *n >= 0));
        };
        update(&mut row.input_tokens, &usage["input_tokens"]);
        update(&mut row.output_tokens, &usage["output_tokens"]);
        update(&mut row.cache_read_tokens, &input["cached_tokens"]);
        update(&mut row.cache_write_tokens, &input["cache_write_tokens"]);
        update(&mut row.reasoning_tokens, &output["reasoning_tokens"]);
    }
    pub fn terminal_outcome(&mut self, response: &Value, kind: &str) {
        if !response.is_object() {
            self.failure("invalid_completed_response");
            return;
        }
        let (outcome, error) = match response["status"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "canceled" | "cancelled" => ("canceled", "upstream_canceled"),
            _ if !matches!(
                kind,
                "" | "response.completed" | "image_generation.completed" | "image_edit.completed"
            ) =>
            {
                ("failure", "upstream_terminal")
            }
            "" | "completed" => ("success", ""),
            _ => ("failure", "upstream_non_completed"),
        };
        self.completion.outcome = outcome.into();
        self.completion.error_kind = error.into();
    }
    pub fn canceled(&mut self) {
        self.completion.outcome = "canceled".into();
        self.completion.error_kind = "client_canceled".into();
    }
    pub fn success(&mut self) {
        self.completion.outcome = "success".into();
        self.completion.error_kind.clear();
    }
    pub fn failure(&mut self, kind: &str) {
        if self.completion.outcome != "canceled" {
            self.completion.outcome = "failure".into();
            self.completion.error_kind = kind.into();
        }
    }
    fn take_completion(&mut self) -> Completion {
        if self.completion.outcome.is_empty() {
            self.canceled();
        }
        if !self.transcription_durations.is_empty() {
            self.pricing_usage = Some(PricingUsage::transcription(
                &self.completion.model,
                std::mem::take(&mut self.transcription_durations),
            ));
        }
        self.completion.pricing_usage = self
            .pricing_usage
            .take()
            .map(|usage| serde_json::to_string(&usage).expect("pricing usage is serializable"));
        std::mem::take(&mut self.completion)
    }
    pub async fn finish(&mut self) {
        if let Some(record) = self.record.take() {
            let completion = self.take_completion();
            if let Err(err) = record
                .finish(Utc::now().timestamp_millis(), completion)
                .await
            {
                self.log(
                    "ERROR",
                    || json!({"operation":"finish request log","error":err.to_string()}),
                );
                eprintln!("request usage log error for {}: {err}", self.id);
            }
        }
    }
}
impl Drop for Audit {
    fn drop(&mut self) {
        // Canceling a handler or stopping at an SSE marker skips the normal
        // async finish. The record can enqueue its terminal write without waiting.
        if let Some(record) = self.record.take() {
            let completion = self.take_completion();
            record.finish_detached(Utc::now().timestamp_millis(), completion);
        }
        if let Some((index, cache, session)) = &self.account {
            self.log("REQUEST_SUMMARY", || {
                let mut summary = json!({
                    "auth_file_index":index, "prompt_cache_key":cache, "session_id":session,
                    "duration_ms":self.started.elapsed().as_millis() as u64
                });
                if let Some(ms) = self.first_event_ms {
                    summary["first_sse_event_ms"] = json!(ms);
                }
                if let Some((usage, cache_usage)) = &self.usage {
                    summary["usage"] = usage.clone();
                    summary["cache_usage"] = cache_usage.clone();
                }
                summary
            });
        }
    }
}

fn container_state(v: Option<&Value>) -> Value {
    json!({"state": match v {None=>"absent",Some(Value::Null)=>"null",_=>"invalid"}})
}
fn token_state(v: Option<&Value>) -> Value {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return container_state(v);
    };
    let state = match v.as_f64() {
        Some(n) if n > 0.0 => "positive",
        Some(n) if n < 0.0 => "negative",
        Some(_) => "zero",
        None => "non_number",
    };
    json!({"state":state,"value":if state=="non_number"{Value::String(v.to_string())}else{v.clone()}})
}
fn cache_usage(response: &Value) -> Value {
    let usage = response.get("usage");
    let Some(map) = usage.and_then(Value::as_object) else {
        return json!({"usage":container_state(usage)});
    };
    let mut result = json!({"input_tokens":token_state(map.get("input_tokens"))});
    let details = map.get("input_tokens_details");
    if let Some(details) = details.and_then(Value::as_object) {
        for key in ["cached_tokens", "cache_write_tokens"] {
            result[key] = token_state(details.get(key));
        }
    } else {
        result["input_tokens_details"] = container_state(details);
    }
    result
}

pub(super) fn empty_diff() -> Value {
    json!({"changed_fields":[], "removed_fields":[], "added_fields":[]})
}
pub(super) fn diff(before: &Value, after: &Value) -> Value {
    let mut result = empty_diff();
    diff_at(&mut result, "$", Some(before), Some(after));
    result
}
fn diff_at(result: &mut Value, path: &str, a: Option<&Value>, b: Option<&Value>) {
    if a == b {
        return;
    }
    match (a, b) {
        (Some(Value::Object(l)), Some(Value::Object(r))) => {
            for key in l.keys().chain(r.keys()).collect::<BTreeSet<_>>() {
                diff_at(result, &format!("{path}.{key}"), l.get(key), r.get(key));
            }
        }
        (Some(Value::Array(l)), Some(Value::Array(r))) => {
            for idx in 0..l.len().max(r.len()) {
                diff_at(result, &format!("{path}[{idx}]"), l.get(idx), r.get(idx));
            }
        }
        _ => {
            let key = if a.is_none() {
                "added_fields"
            } else if b.is_none() {
                "removed_fields"
            } else {
                "changed_fields"
            };
            result[key]
                .as_array_mut()
                .unwrap()
                .push(json!({"path":path,"before":a,"after":b}));
        }
    }
}
