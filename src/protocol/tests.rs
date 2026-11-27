use super::*;
use serde_json::{Value, json};

fn event(data: Value) -> Event {
    Event {
        data: serde_json::to_vec(&data).unwrap(),
        ..Event::default()
    }
}

#[test]
fn first_token_requires_a_nonempty_generated_delta() {
    for kind in [
        "response.output_text.delta",
        "response.reasoning_text.delta",
        "response.reasoning_summary_text.delta",
        "response.refusal.delta",
        "response.function_call_arguments.delta",
        "response.custom_tool_call_input.delta",
    ] {
        assert!(event(json!({"type":kind,"delta":"\n"})).has_output_delta());
        for empty in [json!(""), Value::Null, json!({})] {
            assert!(!event(json!({"type":kind,"delta":empty})).has_output_delta());
        }
    }
    for kind in [
        "response.created",
        "response.output_item.added",
        "response.output_text.done",
        "response.completed",
        "unknown.delta",
    ] {
        assert!(!event(json!({"type":kind,"delta":"value"})).has_output_delta());
    }
    let mut named = event(json!({"delta":"hello"}));
    named.event = "response.output_text.delta".into();
    assert!(named.has_output_delta());
    named.data = br#"{"type":"response.created","delta":"ignored"}"#.to_vec();
    assert!(!named.has_output_delta());
    named.data = b"not json".to_vec();
    assert!(!named.has_output_delta());
}

#[test]
fn transparent_and_normalized_responses() {
    let body = br#"{ "stream": true, "model":"mock","store":false, "input":[], "x":1.0030e+5 }"#;
    assert_eq!(
        prepare_responses(
            bytes::Bytes::from_static(body),
            serde_json::from_slice(body).unwrap()
        )
        .unwrap()
        .upstream
        .as_ref(),
        body
    );
    let body = br#"{"model":"mock","stream":false,"store":true,"service_tier":"fast","temperature":0.1,"prompt_cache_options":{},"input":"hi","prompt_cache_key":"key","extra":[{"prompt_cache_breakpoint":1,"arr":[{"prompt_cache_breakpoint":2}],"number":123456789012345678901234567890}]}"#;
    let req = prepare_responses(
        bytes::Bytes::from_static(body),
        serde_json::from_slice(body).unwrap(),
    )
    .unwrap();
    assert!(!req.stream);
    assert_eq!(req.prompt_cache_key, "key");
    let up: Value = serde_json::from_slice(&req.upstream).unwrap();
    assert_eq!(up["store"], false);
    assert_eq!(up["stream"], true);
    assert_eq!(
        up["input"][0]["content"][0],
        json!({"type":"input_text","text":"hi"})
    );
    assert_eq!(up["service_tier"], "priority");
    assert!(up.get("temperature").is_none() && up.get("prompt_cache_options").is_none());
    assert_eq!(up["extra"][0]["arr"], json!([{}]));
    assert!(up["extra"][0].get("prompt_cache_breakpoint").is_none());
    assert_eq!(
        up["extra"][0]["number"].to_string(),
        "123456789012345678901234567890"
    );
    assert!(inspect_responses(&serde_json::from_slice(br#"{"stream":"true"}"#).unwrap()).is_err());
}

#[test]
fn chat_messages_convert_text_media_and_function_history() {
    let req = prepare_chat(serde_json::from_value(json!({
        "stream":true,"max_tokens":2,"max_completion_tokens":3,"stream_options":{"include_usage":true},
        "messages":[
            {"role":"system","content":"instructions"},
            {"role":"user","content":[{"type":"text","text":"hi"},{"type":"image_url","image_url":{"url":"img","detail":"low"}},{"type":"input_audio","input_audio":{"format":"wav","data":"AA=="}}]},
            {"role":"assistant","content":null,"tool_calls":[{"id":"c","type":"function","function":{"name":"test","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"c","content":[{"type":"text","text":"result "},{"type":"text","text":"1"}]}
        ]
    })).unwrap()).unwrap();
    assert!(req.stream && req.include_usage);
    let up: Value = serde_json::from_slice(&req.upstream).unwrap();
    assert_eq!(up["input"][0]["role"], "developer");
    assert_eq!(
        up["input"][1]["content"][1],
        json!({"type":"input_image","image_url":"img","detail":"low"})
    );
    assert_eq!(up["input"][1]["content"][2]["input_audio"]["format"], "wav");
    assert_eq!(
        up["input"][2],
        json!({"type":"function_call","call_id":"c","name":"test","arguments":"{}"})
    );
    assert_eq!(
        up["input"][3],
        json!({"type":"function_call_output","call_id":"c","output":"result 1"})
    );
    assert_eq!(up["max_output_tokens"], 3);
    assert_eq!(up["store"], false);
    assert!(prepare_chat(serde_json::from_slice(br#"{"n":2,"messages":[]}"#).unwrap()).is_err());
    assert!(
        prepare_chat(
            serde_json::from_slice(br#"{"messages":[{"role":"user","content":null}]}"#).unwrap()
        )
        .is_err()
    );
}

#[test]
fn multiline_and_final_unterminated_event_across_chunk_boundaries() {
    let stream = b": keepalive\r\nevent: response.completed\r\nid: 37\r\ndata: {\r\ndata:  \"type\": \"response.completed\"\r\ndata: }";
    for size in [1, 2, 3, 7, 1000] {
        let mut parser = SseParser::new(1024);
        let mut events: Vec<_> = stream.chunks(size).flat_map(|c| parser.push(c)).collect();
        events.extend(parser.finish());
        assert_eq!(events.len(), 1);
        let event = events.pop().unwrap().unwrap();
        assert_eq!(event.event, "response.completed");
        assert_eq!(event.id, "37");
        assert_eq!(event.data, b"{\n \"type\": \"response.completed\"\n}");
    }
}

#[test]
fn oversized_line_and_multiline_event_discard_until_next_boundary() {
    for oversized in [
        "x".repeat(2048),
        (0..10)
            .map(|_| "data: 1234567890")
            .collect::<Vec<_>>()
            .join("\n"),
    ] {
        let stream = format!("event: big\ndata: {oversized}\nid: ignored\n\r\ndata: next\n\n");
        for size in [1, 13, 64, 4096] {
            let mut p = SseParser::new(64);
            let events: Vec<_> = stream
                .as_bytes()
                .chunks(size)
                .flat_map(|c| p.push(c))
                .collect();
            assert_eq!(events.len(), 2);
            assert!(matches!(events[0], Err(SseError::TooLarge)));
            let event = events[1].as_ref().unwrap();
            assert_eq!(event.data, b"next");
            assert_eq!(event.id, "");
        }
    }
}

#[test]
fn collector_preserves_completed_bytes_and_reconstructs_only_missing_output() {
    let mut collector = Collector::default();
    assert!(
        collector
            .consume(&Event {
                event: "custom".into(),
                data: b"not JSON".to_vec(),
                ..Event::default()
            })
            .unwrap()
            .is_none()
    );
    collector
        .consume(&event(
            json!({"type":"response.output_item.done","item":{"id":"item"}}),
        ))
        .unwrap();
    let raw = r#"{ "id" : "resp", "output": ["provided"], "meta":1.0002e+1 }"#;
    let completion = Event {
        data: format!(r#"{{"type":"response.completed","response":{raw}}}"#).into_bytes(),
        ..Event::default()
    };
    assert_eq!(
        collector.consume(&completion).unwrap().unwrap(),
        raw.as_bytes()
    );
    for response in [json!({}), json!({"output":[]}), json!({"output":null})] {
        let completed = collector
            .consume(&event(
                json!({"type":"response.completed","response":response}),
            ))
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&completed).unwrap()["output"],
            json!([{"id":"item"}])
        );
    }
    let failed = event(json!({"type":"response.failed","response":{"status":"failed"}}));
    assert!(matches!(
        collector.consume(&failed),
        Err(SseError::Terminal { .. })
    ));
    assert_eq!(
        failed.terminal(),
        Some(("response.failed".into(), json!({"status":"failed"})))
    );
    assert!(matches!(
        collector.consume(&Event {
            data: b"[DONE]".to_vec(),
            ..Event::default()
        }),
        Err(SseError::Incomplete)
    ));
}

#[test]
fn completion_combines_text_refusals_tools_and_usage() {
    let response = json!({"id":"r","created_at":42,"output":[
        {"type":"message","content":[{"type":"output_text","text":"hello"},{"type":"text","text":"!"},{"type":"refusal","refusal":"declined"}]},
        {"type":"function_call","id":"item_id","call_id":"c","name":"tool","arguments":"{}"}
    ],"usage":{"input_tokens":4,"output_tokens":3}});
    let done = to_chat(&response, "fallback").unwrap();
    let choice = &done["choices"][0];
    assert_eq!(choice["message"]["content"], "hello!");
    assert_eq!(choice["message"]["refusal"], "declined");
    assert_eq!(choice["message"]["tool_calls"][0]["id"], "c");
    assert_eq!(choice["finish_reason"], "tool_calls");
    assert_eq!(done["model"], "fallback");
    assert_eq!(done["created"], 42);
    assert_eq!(done["usage"]["total_tokens"], 7);
}

#[test]
fn chat_stream_emits_role_once_routes_deltas_and_emits_usage_after_finish() {
    let mut chat = ChatStream::new("gpt", true);
    let mut chunks = Vec::new();
    for data in [
        json!({"type":"response.created","response":{"id":"r","created_at":1,"model":"m"}}),
        json!({"type":"response.output_text.delta","delta":"hello"}),
        json!({"type":"response.output_item.added","item":{"type":"function_call","id":"one","call_id":"call","name":"test"}}),
        json!({"type":"response.output_item.added","item":{"type":"function_call","id":"two","name":"other"}}),
        json!({"type":"response.function_call_arguments.delta","item_id":"two","delta":"{}"}),
        json!({"type":"response.output_item.done","item":{"type":"function_call","id":"one","arguments":"fallback"}}),
        json!({"type":"response.output_item.done","item":{"type":"function_call","id":"two","arguments":"{}"}}),
    ] {
        let update = chat.consume(&event(data)).unwrap();
        assert!(update.completed.is_none());
        chunks.extend(update.chunks);
    }
    assert_eq!(chunks.len(), 6);
    assert_eq!(chunks[0]["choices"][0]["delta"]["role"], "assistant");
    assert_eq!(chunks[0]["id"], "r");
    assert_eq!(
        chunks[4]["choices"][0]["delta"]["tool_calls"][0]["index"],
        1
    );
    assert_eq!(
        chunks[5]["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
        "fallback"
    );
    let end = chat.consume(&event(json!({"type":"response.completed","response":{"id":"r","output":[],"usage":{"input_tokens":1,"output_tokens":2}}}))).unwrap();
    assert!(end.completed.is_some());
    assert_eq!(end.chunks.len(), 2);
    assert_eq!(end.chunks[0]["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(end.chunks[1]["usage"]["total_tokens"], 3);
    assert_eq!(end.chunks[1]["choices"], json!([]));
}

#[test]
fn large_event_crosses_io_buffers_and_respects_size_threshold() {
    let data = "a".repeat(256 * 1024);
    let line = format!("data: {data}\n");
    let mut parser = SseParser::new(line.len());
    let mut events = Vec::new();
    for chunk in line.as_bytes().chunks(753) {
        events.extend(parser.push(chunk));
    }
    events.extend(parser.finish());
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].as_ref().unwrap().data, data.as_bytes());

    let mut parser = SseParser::new(line.len() - 1);
    assert!(matches!(
        parser.push(line.as_bytes()).as_slice(),
        [Err(SseError::TooLarge)]
    ));
}

#[test]
fn chat_reports_malformed_events_and_failed_completions() {
    let mut stream = ChatStream::new("mock", false);
    assert!(matches!(
        stream.consume(&event(json!([]))),
        Err(SseError::Protocol(_))
    ));
    assert!(matches!(
        stream.consume(&event(json!({"type":42}))),
        Err(SseError::Protocol(_))
    ));
    let failure = event(json!({"type":"response.failed","response":{"status":"failed"}}));
    assert!(
        matches!(stream.consume(&failure),Err(SseError::Terminal{kind,..}) if kind == "response.failed")
    );
    let without_final = Event {
        data: b"[DONE]".to_vec(),
        ..Event::default()
    };
    assert!(matches!(
        stream.consume(&without_final),
        Err(SseError::Incomplete)
    ));
}

#[test]
fn collector_preserves_explicit_null_item_and_escaped_keys() {
    let mut collector = Collector::default();
    assert!(
        collector
            .consume(&event(
                json!({"type":"response.output_item.done","item":null})
            ))
            .unwrap()
            .is_none()
    );
    let done = Event {
        data: br#"{"type":"response.completed","response":{"odd\u0020key":1,"output":[]}}"#
            .to_vec(),
        ..Event::default()
    };
    let result: Value =
        serde_json::from_slice(&collector.consume(&done).unwrap().unwrap()).unwrap();
    assert_eq!(result, json!({"odd key":1,"output":[null]}));
}

#[test]
fn rewrites_preserve_json_schema_property_declaration_order() {
    let schema = r#"{"type":"object","properties":{"z_last":{"type":"string"},"prompt_cache_breakpoint":true,"a_first":{"type":"integer"},"m_middle":{"type":"boolean"}}}"#;
    let responses = format!(r#"{{"text":{{"format":{{"schema":{schema}}}}},"input":[]}}"#);
    let response = prepare_responses(
        bytes::Bytes::copy_from_slice(responses.as_bytes()),
        serde_json::from_str(&responses).unwrap(),
    )
    .unwrap();
    let chat = format!(
        r#"{{"messages":[],"tools":[{{"type":"function","function":{{"name":"f","parameters":{schema}}}}}]}}"#
    );
    let request = prepare_chat(serde_json::from_str(&chat).unwrap()).unwrap();
    for (up, path) in [
        (response.upstream, "/text/format/schema/properties"),
        (request.upstream, "/tools/0/function/parameters/properties"),
    ] {
        let sent: Value = serde_json::from_slice(&up).unwrap();
        let keys: Vec<_> = sent
            .pointer(path)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["z_last", "a_first", "m_middle"]);
    }
}
