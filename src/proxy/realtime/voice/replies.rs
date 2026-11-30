//! Match manual response requests to server-assigned IDs, including when VAD
//! starts another reply while a request is in flight.
use std::collections::{HashMap, VecDeque};

use axum::extract::ws::Utf8Bytes;
use serde_json::{Map, Value, json};

use super::super::{MAX_CLIENT_MESSAGE, id};
use super::codec::{Format, Law, OUTPUT_FORMAT};

const TAG: &str = "codex_pass_request";

struct Request {
    ticket: String,
    client_id: Option<String>,
    format: Option<Format>,
    metadata: Option<String>,
}

impl Request {
    fn bytes(&self) -> usize {
        self.ticket.len()
            + self.client_id.as_ref().map_or(0, String::len)
            + self.metadata.as_ref().map_or(0, String::len)
    }

    fn restore(&self, response: &mut Value) {
        let Some(object) = response.as_object_mut() else {
            return;
        };
        if let Some(original) = &self.metadata {
            object.insert(
                "metadata".into(),
                serde_json::from_str(original).expect("saved JSON metadata"),
            );
        } else {
            object.remove("metadata");
        }
        if let Some(format) = self.format
            && response.pointer(OUTPUT_FORMAT).is_none_or(Value::is_null)
            && (response["audio"].is_null() || response["audio"].is_object())
            && (response["audio"]["output"].is_null() || response["audio"]["output"].is_object())
        {
            response["audio"]["output"]["format"] = match format {
                Format::Pcm16 => json!({"type":"audio/pcm","rate":24000}),
                Format::G711(Law::A) => json!({"type":"audio/pcma"}),
                Format::G711(Law::Mu) => json!({"type":"audio/pcmu"}),
            };
        }
    }
}

#[derive(Default)]
pub(super) struct Replies {
    pending: VecDeque<Request>,
    active: HashMap<String, Request>,
    bytes: usize,
    manual_only: bool,
    expecting_vad_reply: bool,
}

impl Replies {
    pub(super) fn prepare(
        &mut self,
        text: Utf8Bytes,
        format: Option<Format>,
    ) -> Result<Utf8Bytes, (Option<String>, &'static str)> {
        let mut event: Value =
            serde_json::from_str(text.as_str()).expect("validated Realtime event");
        let client_id = event["event_id"].as_str().map(str::to_owned);
        let ticket = id("event");
        if event["response"].is_null() {
            event["response"] = json!({});
        }
        let Some(response) = event["response"].as_object_mut() else {
            return Err((client_id, "response must be an object"));
        };
        let original = response.remove("metadata");
        let metadata = original.as_ref().map(Value::to_string);
        let mut tagged = match original {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(map)) if map.len() <= 16 => map,
            _ => {
                return Err((
                    client_id,
                    "response.metadata must be an object of at most 16 fields",
                ));
            }
        };
        // A full map or a colliding key can itself identify the response.
        // Only displace a client field if a pending request has the same map.
        let has_slot = tagged.len() < 16 && !tagged.contains_key(TAG);
        if has_slot || self.pending.iter().any(|r| r.metadata == metadata) {
            if tagged.len() == 16 && !tagged.contains_key(TAG) {
                let key = tagged.keys().next().unwrap().clone();
                tagged.remove(&key);
            }
            tagged.insert(TAG.into(), ticket.clone().into());
        }
        response.insert("metadata".into(), tagged.into());
        event["event_id"] = ticket.clone().into();
        let request = Request {
            ticket,
            client_id,
            format,
            metadata,
        };
        if self.pending.len() + self.active.len() >= super::input::MAX_PENDING_COMMANDS
            || self.bytes + request.bytes() > MAX_CLIENT_MESSAGE
        {
            return Err((request.client_id, "too many pending Realtime responses"));
        }
        self.bytes += request.bytes();
        self.pending.push_back(request);
        Ok(event.to_string().into())
    }

    pub(super) fn observe(&mut self, event: &mut Value) {
        match event["type"].as_str() {
            Some("session.created" | "session.updated") => {
                if let Some(vad) = event.pointer("/session/audio/input/turn_detection") {
                    self.manual_only = vad.is_null() || vad["create_response"] == false;
                    if self.manual_only {
                        self.expecting_vad_reply = false;
                    }
                }
            }
            Some("input_audio_buffer.speech_stopped" | "input_audio_buffer.timeout_triggered") => {
                self.expecting_vad_reply = !self.manual_only;
            }
            Some("error") => {
                if let Some(index) = self
                    .pending
                    .iter()
                    .position(|r| event["error"]["event_id"] == r.ticket)
                {
                    let request = self.pending.remove(index).unwrap();
                    self.bytes -= request.bytes();
                    if let Some(client_id) = request.client_id {
                        event["error"]["event_id"] = client_id.into();
                    } else if let Some(error) = event["error"].as_object_mut() {
                        error.remove("event_id");
                    }
                }
            }
            Some("response.created" | "response.done") => {
                let Some(id) = event["response"]["id"].as_str() else {
                    return;
                };
                let done = event["type"] == "response.done";
                if done && let Some(request) = self.active.remove(id) {
                    self.bytes -= request.bytes();
                    request.restore(&mut event["response"]);
                    return;
                }
                if let Some(request) = self.active.get(id) {
                    request.restore(&mut event["response"]);
                    return;
                }
                let metadata = &event["response"]["metadata"];
                let index = self.match_request(metadata, done);
                if let Some(index) = index {
                    let id = id.to_owned();
                    let request = self.pending.remove(index).unwrap();
                    request.restore(&mut event["response"]);
                    if done {
                        self.bytes -= request.bytes();
                    } else {
                        self.active.insert(id, request);
                    }
                }
            }
            _ => {}
        }
    }

    fn match_request(&mut self, metadata: &Value, done: bool) -> Option<usize> {
        if let Some(tag) = metadata[TAG].as_str()
            && let Some(index) = self.pending.iter().position(|r| r.ticket == tag)
        {
            return Some(index);
        }
        if metadata.as_object().is_some_and(|map| !map.is_empty()) {
            let echoed = metadata.to_string();
            let index = self
                .pending
                .iter()
                .position(|r| r.metadata.as_ref() == Some(&echoed));
            if index.is_none() && !done {
                self.expecting_vad_reply = false;
            }
            return index;
        }
        // Without metadata, accept manual creates in wire order. VAD
        // announces its automatic reply before the creation event.
        (!done && !std::mem::take(&mut self.expecting_vad_reply) && !self.pending.is_empty())
            .then_some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_follow_the_response_id_across_vad_concurrent_replies_and_rejections() {
        let mut replies = Replies::default();
        let mut metadata: Map<String, Value> = (0..15)
            .map(|n| (format!("key{n}"), json!("value")))
            .collect();
        metadata.insert(TAG.into(), json!("client value"));
        let create = json!({"type":"response.create","event_id":"client-id","response":{"metadata":metadata}});
        let mut prepare = |format| {
            let text = replies
                .prepare(create.to_string().into(), Some(format))
                .unwrap();
            serde_json::from_str::<Value>(text.as_str()).unwrap()
        };
        let mu = prepare(Format::G711(Law::Mu));
        let a = prepare(Format::G711(Law::A));
        let failed = prepare(Format::Pcm16);
        assert_eq!(mu["response"]["metadata"], Value::Object(metadata.clone()));
        assert_eq!(a["response"]["metadata"].as_object().unwrap().len(), 16);

        replies
            .observe(&mut json!({"type":"input_audio_buffer.speech_stopped","item_id":"speech"}));
        let mut vad = json!({"type":"response.created","response":{"id":"auto"}});
        replies.observe(&mut vad);
        assert!(vad["response"]["audio"].is_null());
        let mut error = json!({"type":"error","error":{"event_id":failed["event_id"]}});
        replies.observe(&mut error);
        assert_eq!(error["error"]["event_id"], "client-id");

        for (id, request, expected) in [("r-a", a, "audio/pcma"), ("r-mu", mu, "audio/pcmu")] {
            let mut created = json!({"type":"response.created","response":{
                "id":id,"metadata":request["response"]["metadata"]
            }});
            replies.observe(&mut created);
            assert_eq!(
                created["response"]["metadata"],
                Value::Object(metadata.clone())
            );
            assert_eq!(
                created["response"]["audio"]["output"]["format"]["type"],
                expected
            );
        }
        for (id, expected) in [("r-mu", "audio/pcmu"), ("r-a", "audio/pcma")] {
            let mut done = json!({"type":"response.done","response":{"id":id}});
            replies.observe(&mut done);
            assert_eq!(
                done["response"]["metadata"],
                Value::Object(metadata.clone())
            );
            assert_eq!(
                done["response"]["audio"]["output"]["format"]["type"],
                expected
            );
        }
        assert_eq!(replies.bytes, 0);
    }

    #[test]
    fn manual_replies_without_echoed_metadata_use_accepted_request_order() {
        for automatic in [true, false] {
            let mut replies = Replies::default();
            replies.observe(
                &mut json!({"type":"session.updated","session":{"audio":{"input":{
                    "turn_detection":{"create_response":automatic}
                }}}}),
            );
            for format in [None, Some(Format::G711(Law::A))] {
                replies
                    .prepare(r#"{"type":"response.create"}"#.into(), format)
                    .unwrap();
            }
            for (id, expected) in [("default", Value::Null), ("override", json!("audio/pcma"))] {
                let mut created = json!({"type":"response.created","response":{"id":id}});
                replies.observe(&mut created);
                assert_eq!(
                    created["response"]["audio"]["output"]["format"]["type"],
                    expected
                );
                replies.observe(&mut json!({"type":"response.done","response":{"id":id}}));
            }
            assert_eq!(replies.bytes, 0);
        }
    }
}
