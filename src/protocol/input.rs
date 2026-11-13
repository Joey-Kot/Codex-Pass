use bytes::Bytes;
use serde_json::{Map, Value, json};

#[derive(Debug)]
pub struct Prepared {
    pub stream: bool,
    pub include_usage: bool,
    pub model: String,
    pub prompt_cache_key: String,
    pub upstream: Bytes,
}

type Object = Map<String, Value>;

fn optional_bool(value: Option<&Value>, name: &str) -> Result<bool, String> {
    match value {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| format!("{name} must be a JSON boolean")),
    }
}

fn string(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

pub fn inspect_responses(obj: &Object) -> Result<(bool, String), String> {
    Ok((
        optional_bool(obj.get("stream"), "top-level stream")?,
        string(obj.get("prompt_cache_key")).to_owned(),
    ))
}

pub fn prepare_responses(body: Bytes, mut obj: Object) -> Result<Prepared, String> {
    let stream = optional_bool(obj.get("stream"), "top-level stream")?;
    let model = string(obj.get("model")).to_owned();
    let prompt_cache_key = string(obj.get("prompt_cache_key")).to_owned();
    let changed = normalize(&mut obj);
    let upstream = if changed {
        serde_json::to_vec(&obj).map_err(|e| e.to_string())?.into()
    } else {
        body
    };
    Ok(Prepared {
        stream,
        include_usage: false,
        model,
        prompt_cache_key,
        upstream,
    })
}

fn normalize(obj: &mut Object) -> bool {
    let mut changed = false;
    if obj.get("stream") != Some(&Value::Bool(true)) {
        obj.insert("stream".into(), true.into());
        changed = true;
    }
    if obj.get("store") != Some(&Value::Bool(false)) {
        obj.insert("store".into(), false.into());
        changed = true;
    }
    if let Some(Value::String(text)) = obj.get_mut("input") {
        let text = std::mem::take(text);
        obj.insert(
            "input".into(),
            json!([{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}]),
        );
        changed = true;
    }
    if string(obj.get("service_tier")) == "fast" {
        obj.insert("service_tier".into(), "priority".into());
        changed = true;
    }
    for key in [
        "temperature",
        "prompt_cache_options",
        "prompt_cache_breakpoint",
    ] {
        changed |= obj.shift_remove(key).is_some();
    }
    for value in obj.values_mut() {
        changed |= remove_breakpoints(value);
    }
    changed
}

fn remove_breakpoints(value: &mut Value) -> bool {
    let mut changed = false;
    match value {
        Value::Object(obj) => {
            changed = obj.shift_remove("prompt_cache_breakpoint").is_some();
            for value in obj.values_mut() {
                changed |= remove_breakpoints(value);
            }
        }
        Value::Array(items) => {
            for value in items {
                changed |= remove_breakpoints(value);
            }
        }
        _ => {}
    }
    changed
}

pub fn prepare_chat(mut chat: Object) -> Result<Prepared, String> {
    let model = string(chat.get("model")).to_owned();
    let prompt_cache_key = string(chat.get("prompt_cache_key")).to_owned();
    let stream = optional_bool(chat.get("stream"), "top-level stream")?;
    let include_usage = match chat.get("stream_options") {
        None => false,
        Some(Value::Object(options)) => {
            optional_bool(options.get("include_usage"), "stream_options.include_usage")?
        }
        Some(_) => return Err("stream_options must be a JSON object".into()),
    };
    if chat.get("n").is_some_and(|n| n.as_i64() != Some(1)) {
        return Err("only n: 1 is supported by the Codex Responses upstream".into());
    }
    let messages = chat
        .get("messages")
        .ok_or("chat completion request requires messages")?
        .as_array()
        .ok_or("messages must be a JSON array")?;
    let mut input = Vec::with_capacity(messages.len());
    for (i, message) in messages.iter().enumerate() {
        convert_message(message, i, &mut input)?;
    }

    let mut obj = Object::new();
    obj.insert("input".into(), Value::Array(input));
    for key in [
        "model",
        "tools",
        "tool_choice",
        "parallel_tool_calls",
        "service_tier",
        "metadata",
        "prompt_cache_key",
        "store",
        "reasoning",
        "include",
        "background",
        "safety_identifier",
        "top_p",
    ] {
        if let Some(v) = chat.remove(key) {
            obj.insert(key.into(), v);
        }
    }
    if let Some(v) = chat
        .remove("max_completion_tokens")
        .or_else(|| chat.remove("max_tokens"))
    {
        obj.insert("max_output_tokens".into(), v);
    }
    normalize(&mut obj);
    Ok(Prepared {
        stream,
        include_usage,
        model,
        prompt_cache_key,
        upstream: serde_json::to_vec(&obj).map_err(|e| e.to_string())?.into(),
    })
}

fn convert_message(message: &Value, i: usize, input: &mut Vec<Value>) -> Result<(), String> {
    let obj = message
        .as_object()
        .ok_or_else(|| format!("messages[{i}] must be a JSON object"))?;
    let role = obj
        .get("role")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("messages[{i}].role must be a string"))?;
    match role {
        "tool" => {
            let call_id = obj
                .get("tool_call_id")
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
                .ok_or_else(|| format!("messages[{i}].tool_call_id must be a non-empty string"))?;
            let content = obj
                .get("content")
                .ok_or_else(|| format!("messages[{i}].content is required"))?;
            let output = if content.is_null() {
                String::new()
            } else if let Some(text) = content.as_str() {
                text.to_owned()
            } else {
                content_parts(content, false)
                    .map_err(|e| format!("messages[{i}].content: {e}"))?
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect()
            };
            input.push(json!({"type":"function_call_output","call_id":call_id,"output":output}));
        }
        "system" | "developer" | "assistant" | "user" => {
            let assistant = role == "assistant";
            let mut calls = Vec::new();
            if assistant && let Some(raw_calls) = obj.get("tool_calls") {
                for (j, call) in raw_calls
                    .as_array()
                    .ok_or_else(|| format!("messages[{i}].tool_calls must be a JSON array"))?
                    .iter()
                    .enumerate()
                {
                    let id = string(call.get("id"));
                    let name = string(call["function"].get("name"));
                    let args = call["function"].get("arguments");
                    if id.is_empty()
                        || name.is_empty()
                        || call["type"] != "function"
                        || args.is_some_and(|a| !a.is_null() && !a.is_string())
                    {
                        return Err(format!(
                            "messages[{i}].tool_calls[{j}] must be a function call with id and name"
                        ));
                    }
                    calls.push(json!({"type":"function_call","call_id":id,"name":name,"arguments":string(args)}));
                }
            }
            if let Some(content) = obj.get("content").filter(|v| !v.is_null()) {
                let parts = content_parts(content, assistant)
                    .map_err(|e| format!("messages[{i}].content: {e}"))?;
                let role = if role == "system" { "developer" } else { role };
                input.push(json!({"type":"message","role":role,"content":parts}));
            } else if calls.is_empty() {
                return Err(format!("messages[{i}].content is required"));
            }
            input.extend(calls);
        }
        _ => return Err(format!("messages[{i}].role {role:?} is not supported")),
    }
    Ok(())
}

fn content_parts(content: &Value, assistant: bool) -> Result<Vec<Value>, String> {
    let text_type = if assistant {
        "output_text"
    } else {
        "input_text"
    };
    if let Some(text) = content.as_str() {
        return Ok(vec![json!({"type":text_type, "text":text})]);
    }
    let parts = content
        .as_array()
        .ok_or("must be a string or a JSON array")?;
    parts
        .iter()
        .enumerate()
        .map(|(i, part)| {
            let obj = part
                .as_object()
                .ok_or_else(|| format!("parts[{i}] must be a JSON object"))?;
            let kind = obj
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("parts[{i}].type must be a string"))?;
            match kind {
                "text" => {
                    let text = part["text"]
                        .as_str()
                        .ok_or_else(|| format!("parts[{i}].text must be a string"))?;
                    Ok(json!({"type":text_type, "text":text}))
                }
                "image_url" if !assistant => {
                    let image = obj
                        .get("image_url")
                        .ok_or_else(|| format!("parts[{i}].image_url is required"))?;
                    let url = if let Some(url) = image.as_str() {
                        url
                    } else {
                        image
                            .get("url")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                format!("parts[{i}].image_url: url must be a non-empty string")
                            })?
                    };
                    let mut result = json!({"type":"input_image","image_url":url});
                    if let Some(raw) = image.get("detail") {
                        let detail = raw.as_str().ok_or_else(|| {
                            format!("parts[{i}].image_url: detail must be a string")
                        })?;
                        if !detail.is_empty() {
                            result["detail"] = detail.into();
                        }
                    }
                    Ok(result)
                }
                "input_audio" if !assistant => {
                    let audio = obj
                        .get("input_audio")
                        .ok_or_else(|| format!("parts[{i}].input_audio is required"))?;
                    Ok(json!({"type":"input_audio","input_audio":audio}))
                }
                "refusal" if assistant => {
                    let refusal = part["refusal"]
                        .as_str()
                        .ok_or_else(|| format!("parts[{i}].refusal must be a string"))?;
                    Ok(json!({"type":"refusal","refusal":refusal}))
                }
                "input_audio" | "image_url" => Err(format!(
                    "parts[{i}] {kind} is not valid for an assistant message"
                )),
                "refusal" => Err(format!(
                    "parts[{i}] refusal is only valid for an assistant message"
                )),
                _ => Err(format!("parts[{i}].type {kind:?} is not supported")),
            }
        })
        .collect()
}
