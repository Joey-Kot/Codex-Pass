use super::sse::{Event, SseError, event_kind};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

struct Metadata {
    id: String,
    model: String,
    created: i64,
}

impl Metadata {
    fn from_response(response: &Value, fallback_model: &str) -> Self {
        Self {
            id: text(&response["id"]).into(),
            model: response["model"].as_str().unwrap_or(fallback_model).into(),
            created: response["created_at"]
                .as_i64()
                .or_else(|| {
                    response["created_at"]
                        .as_str()
                        .and_then(|s| s.parse::<i64>().ok())
                })
                .unwrap_or_else(|| {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs() as i64
                }),
        }
    }

    fn completion(&self, object: &str, choices: Value) -> Value {
        json!({"id":self.id,"object":object,"model":self.model,"created":self.created,"choices":choices})
    }
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

struct Parts {
    metadata: Metadata,
    message: Value,
    finish: &'static str,
    usage: Option<Value>,
}

fn usage(raw: &Value) -> Result<Option<Value>, String> {
    if raw.is_null() {
        return Ok(None);
    }
    let raw = raw
        .as_object()
        .ok_or("decode Responses usage: expected an object")?;
    let mut usage = json!({});
    for (source, dest) in [
        ("input_tokens", "prompt_tokens"),
        ("output_tokens", "completion_tokens"),
        ("total_tokens", "total_tokens"),
    ] {
        if let Some(value) = raw.get(source) {
            usage[dest] = value.clone();
        }
    }
    if !raw.contains_key("total_tokens")
        && let (Some(prompt), Some(completion)) =
            (raw.get("input_tokens"), raw.get("output_tokens"))
    {
        if let Some(total) = prompt
            .as_u64()
            .and_then(|p| completion.as_u64().and_then(|c| p.checked_add(c)))
        {
            usage["total_tokens"] = total.into();
        } else if let (Some(p), Some(c)) = (prompt.as_f64(), completion.as_f64()) {
            usage["total_tokens"] = (p + c).into();
        }
    }
    Ok(Some(usage))
}

fn parts(response: &Value, fallback_model: &str) -> Result<Parts, String> {
    if !response.is_object() {
        return Err("Responses response must be a JSON object".into());
    }
    let mut content = String::new();
    let mut refusal = String::new();
    let mut calls = Vec::new();
    if let Some(output) = response.get("output").filter(|o| !o.is_null()) {
        let output = output
            .as_array()
            .ok_or("decode Responses output: expected an array")?;
        for (i, item) in output.iter().enumerate() {
            if !item.is_object() {
                return Err(format!("decode Responses output[{i}]"));
            }
            match text(&item["type"]) {
                "message" => {
                    if item.get("content").is_some_and(Value::is_null) {
                        continue;
                    }
                    let blocks = item["content"].as_array().ok_or_else(|| {
                        format!("decode Responses output[{i}].content: expected an array")
                    })?;
                    for (j, block) in blocks.iter().enumerate() {
                        if !block.is_object() {
                            return Err(format!("decode Responses output[{i}].content[{j}]"));
                        }
                        match text(&block["type"]) {
                            "output_text" | "text" => content.push_str(text(&block["text"])),
                            "refusal" => refusal.push_str(text(&block["refusal"])),
                            _ => {}
                        }
                    }
                }
                "function_call" => {
                    let name = text(&item["name"]);
                    if name.is_empty() {
                        return Err(format!("Responses function_call output[{i}] has no name"));
                    }
                    let call_id = item["call_id"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .unwrap_or(text(&item["id"]));
                    calls.push(json!({"id":call_id,"type":"function","function":{"name":name,"arguments":text(&item["arguments"])}}));
                }
                _ => {}
            }
        }
    }
    let mut message = json!({"role":"assistant","content":content});
    let finish = if calls.is_empty() {
        "stop"
    } else {
        if content.is_empty() {
            message["content"] = Value::Null;
        }
        message["tool_calls"] = Value::Array(calls);
        "tool_calls"
    };
    if !refusal.is_empty() {
        message["refusal"] = refusal.into();
    }
    Ok(Parts {
        metadata: Metadata::from_response(response, fallback_model),
        message,
        finish,
        usage: usage(&response["usage"])?,
    })
}

pub fn to_chat(response: &Value, fallback_model: &str) -> Result<Value, String> {
    let parts = parts(response, fallback_model)?;
    let choices =
        json!([{"index":0,"logprobs":null,"message":parts.message,"finish_reason":parts.finish}]);
    let mut result = parts.metadata.completion("chat.completion", choices);
    if let Some(usage) = parts.usage {
        result["usage"] = usage;
    }
    Ok(result)
}

pub struct ChatUpdate {
    pub chunks: Vec<Value>,
    pub completed: Option<Value>,
}

struct ToolCall {
    index: usize,
    arguments_sent: bool,
}

pub struct ChatStream {
    metadata: Metadata,
    include_usage: bool,
    role_sent: bool,
    content_sent: bool,
    calls: HashMap<String, ToolCall>,
}

impl ChatStream {
    pub fn new(model: &str, include_usage: bool) -> Self {
        Self {
            metadata: Metadata::from_response(&Value::Null, model),
            include_usage,
            role_sent: false,
            content_sent: false,
            calls: HashMap::new(),
        }
    }

    fn chunk(&self, delta: Value, finish: Option<&str>) -> Value {
        self.metadata.completion(
            "chat.completion.chunk",
            json!([{"index":0,"delta":delta,"logprobs":null,"finish_reason":finish}]),
        )
    }

    fn add_role(&mut self, chunks: &mut Vec<Value>) {
        if !self.role_sent {
            chunks.push(self.chunk(json!({"role":"assistant"}), None));
            self.role_sent = true;
        }
    }

    pub fn consume(&mut self, event: &Event) -> Result<ChatUpdate, SseError> {
        let data = event.data.trim_ascii();
        let mut update = ChatUpdate {
            chunks: Vec::new(),
            completed: None,
        };
        if data.is_empty() {
            return Ok(update);
        }
        if data == b"[DONE]" {
            return Err(SseError::Incomplete);
        }
        let mut envelope: Value = serde_json::from_slice(data)
            .map_err(|e| SseError::Protocol(format!("decode SSE event {:?}: {e}", event.event)))?;
        if !envelope.is_object() && !envelope.is_null() {
            return Err(SseError::Protocol(
                "expected a Responses event object".into(),
            ));
        }
        for field in ["type", "item_id"] {
            if let Some(v) = envelope.get(field)
                && !v.is_string()
                && !v.is_null()
            {
                return Err(SseError::Protocol(format!(
                    "event {field} must be a string"
                )));
            }
        }
        let kind = event_kind(&envelope, &event.event);
        let delta = match kind {
            "response.created" | "response.in_progress" => {
                if let Some(response) = envelope.get("response").filter(|r| r.is_object()) {
                    self.metadata = Metadata::from_response(response, &self.metadata.model);
                }
                None
            }
            "response.output_item.added" => self.start_call(envelope.get("item"))?,
            "response.output_item.done" => self.finish_call(envelope.get("item"))?,
            "response.function_call_arguments.delta" => self.call_arguments(&envelope)?,
            "response.output_text.delta" | "response.refusal.delta" => {
                let delta = envelope["delta"]
                    .as_str()
                    .ok_or_else(|| SseError::Protocol(format!("{kind} delta must be a string")))?;
                if kind == "response.refusal.delta" {
                    Some(json!({"refusal":delta}))
                } else {
                    self.content_sent = true;
                    Some(json!({"content":delta}))
                }
            }
            "response.completed" => {
                let parts = parts(&envelope["response"], &self.metadata.model)
                    .map_err(SseError::Protocol)?;
                self.metadata = parts.metadata;
                self.add_role(&mut update.chunks);
                if !self.content_sent
                    && let Some(content) =
                        parts.message["content"].as_str().filter(|s| !s.is_empty())
                {
                    update
                        .chunks
                        .push(self.chunk(json!({"content":content}), None));
                }
                let finish = if self.calls.is_empty() {
                    parts.finish
                } else {
                    "tool_calls"
                };
                update.chunks.push(self.chunk(json!({}), Some(finish)));
                if self.include_usage
                    && let Some(usage) = parts.usage
                {
                    let mut chunk = self.metadata.completion("chat.completion.chunk", json!([]));
                    chunk["usage"] = usage;
                    update.chunks.push(chunk);
                }
                update.completed = Some(envelope["response"].take());
                None
            }
            "response.failed" | "response.incomplete" | "error" => {
                return Err(SseError::Terminal {
                    kind: kind.to_owned(),
                    data: envelope,
                });
            }
            _ => None,
        };
        if let Some(delta) = delta {
            self.add_role(&mut update.chunks);
            update.chunks.push(self.chunk(delta, None));
        }
        Ok(update)
    }

    fn start_call(&mut self, item: Option<&Value>) -> Result<Option<Value>, SseError> {
        let Some(item) = item else {
            return Ok(None);
        };
        if !item.is_object() {
            return Err(SseError::Protocol(
                "decode response.output_item.added item".into(),
            ));
        }
        if item["type"] != "function_call" {
            return Ok(None);
        }
        let id = item["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(text(&item["call_id"]));
        let name = text(&item["name"]);
        if id.is_empty() || name.is_empty() {
            return Err(SseError::Protocol(
                "function_call output item has no id or name".into(),
            ));
        }
        let call_id = item["call_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(id);
        let index = self.calls.len();
        self.calls.insert(
            id.into(),
            ToolCall {
                index,
                arguments_sent: false,
            },
        );
        Ok(Some(
            json!({"tool_calls":[{"index":index,"id":call_id,"type":"function","function":{"name":name,"arguments":""}}]}),
        ))
    }

    fn finish_call(&self, item: Option<&Value>) -> Result<Option<Value>, SseError> {
        let Some(item) = item else {
            return Ok(None);
        };
        if !item.is_object() {
            return Err(SseError::Protocol(
                "decode response.output_item.done item".into(),
            ));
        }
        if item["type"] != "function_call" {
            return Ok(None);
        }
        let Some(call) = self.calls.get(text(&item["id"])) else {
            return Ok(None);
        };
        let arguments = text(&item["arguments"]);
        if call.arguments_sent || arguments.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            json!({"tool_calls":[{"index":call.index,"function":{"arguments":arguments}}]}),
        ))
    }

    fn call_arguments(&mut self, envelope: &Value) -> Result<Option<Value>, SseError> {
        let id = envelope["item"]["id"]
            .as_str()
            .unwrap_or(text(&envelope["item_id"]));
        let Some(call) = self.calls.get_mut(id) else {
            return Ok(None);
        };
        let delta = envelope["delta"].as_str().ok_or_else(|| {
            SseError::Protocol("decode function call arguments delta: expected a string".into())
        })?;
        call.arguments_sent = true;
        Ok(Some(
            json!({"tool_calls":[{"index":call.index,"function":{"arguments":delta}}]}),
        ))
    }
}
