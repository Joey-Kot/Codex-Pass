//! The native requests are opaque payloads. Validate the JSON and borrow only
//! fields used by the proxy, without building a tree for tool schemas or images.
use serde::{
    Deserializer as _,
    de::{IgnoredAny, MapAccess, Visitor},
};
use serde_json::{Map, Value, value::RawValue};
use std::fmt;

struct Select<const N: usize>([&'static str; N]);

impl<'de, const N: usize> Visitor<'de> for Select<N> {
    type Value = [Option<&'de RawValue>; N];

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut fields = [None; N];
        while let Some(key) = map.next_key::<String>()? {
            if let Some(i) = self.0.iter().position(|&field| field == key) {
                // Match normal object decoding: a later duplicate key wins.
                fields[i] = Some(map.next_value()?);
            } else {
                // serde_json validates the complete skipped value using an
                // iterative scanner even when it contains deeply nested JSON.
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(fields)
    }
}

fn fields<'a, const N: usize>(
    text: &'a str,
    names: [&'static str; N],
) -> Result<[Option<&'a RawValue>; N], serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(text);
    let fields = de.deserialize_map(Select(names))?;
    de.end()?;
    Ok(fields)
}

fn string(raw: Option<&RawValue>) -> Option<String> {
    let raw = raw?.get();
    if raw.starts_with('"') {
        serde_json::from_str(raw).ok()
    } else {
        None
    }
}

pub(super) fn inspect(body: &[u8], image: bool) -> Result<Map<String, Value>, String> {
    let body = std::str::from_utf8(body).map_err(|e| format!("invalid request JSON: {e}"))?;
    let [
        model,
        cache,
        stream,
        reasoning,
        flat_effort,
        n,
        size,
        quality,
        background,
        output_format,
    ] = fields(
        body,
        [
            "model",
            "prompt_cache_key",
            "stream",
            "reasoning",
            "reasoning_effort",
            "n",
            "size",
            "quality",
            "background",
            "output_format",
        ],
    )
    .map_err(|e| format!("invalid request JSON: {e}"))?;

    let effort = reasoning
        .filter(|raw| raw.get().starts_with('{'))
        .and_then(|raw| fields(raw.get(), ["effort"]).ok())
        .and_then(|[effort]| string(effort))
        .filter(|s| !s.is_empty())
        .or_else(|| string(flat_effort));
    let mut metadata = Map::new();
    for (key, value) in [
        ("model", string(model)),
        ("prompt_cache_key", string(cache)),
        ("reasoning_effort", effort),
    ] {
        if let Some(value) = value {
            metadata.insert(key.to_owned(), Value::String(value));
        }
    }
    if let Some(raw) = stream {
        let value = match raw.get() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "null" => Value::Null,
            // Only its type matters for Responses validation. Standalone tools
            // forward arbitrary stream values along with other unknown fields.
            _ => Value::String(String::new()),
        };
        metadata.insert("stream".to_owned(), value);
    }
    if image && stream.is_some_and(|v| v.get() == "true") {
        if let Some(n) = n.filter(|v| v.get() != "null") {
            let count = n
                .get()
                .parse::<u64>()
                .ok()
                .filter(|n| (1..=10).contains(n))
                .ok_or_else(|| "image count n must be an integer between 1 and 10".to_owned())?;
            metadata.insert("n".into(), count.into());
        }
        for (key, raw) in [
            ("size", size),
            ("quality", quality),
            ("background", background),
            ("output_format", output_format),
        ] {
            if let Some(value) = string(raw) {
                metadata.insert(key.into(), value.into());
            }
        }
    }
    Ok(metadata)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deep_unknown_fields_and_duplicate_keys_preserve_metadata() {
        let nested = format!("{}1{}", "[".repeat(4000), "]".repeat(4000));
        let request = format!(
            r#"{{"model":"first","tool":{nested},"reasoning":{{"irrelevant":{nested},"effort":"high"}},"reasoning_effort":"low","model":"last","stream":true,"prompt\u005fcache_key":"c"}}"#
        );
        let result = inspect(request.as_bytes(), false).unwrap();
        assert_eq!(
            Value::Object(result),
            json!({
                "model":"last", "reasoning_effort":"high", "stream":true, "prompt_cache_key":"c"
            })
        );
    }

    #[test]
    fn invalid_unknown_fields_still_reject_the_request() {
        for malformed in [
            &b"{} trailing"[..],
            br#"{"hidden":[0,]}"#,
            b"[1]",
            b"null",
            br#"{"hidden":"\uQQQQ"}"#,
            b"{\"hidden\":\"\xff\"}",
        ] {
            assert!(inspect(malformed, false).is_err(), "{malformed:?}");
        }
    }

    #[test]
    fn ignores_unsupported_metadata_without_changing_stream_type_validation() {
        let raw = br#"{"model":{},"prompt_cache_key":false,"reasoning":{"effort":1},"reasoning_effort":"low","stream":[1]}"#;
        let obj = inspect(raw, false).unwrap();
        assert_eq!(obj.get("reasoning_effort"), Some(&json!("low")));
        assert!(!obj.contains_key("model"));
        assert!(crate::protocol::inspect_responses(&obj).is_err());
    }
    #[tokio::test]
    async fn raw_request_preparation_preserves_wire_bytes_and_debug_bodies() {
        use crate::debug::Logger;
        use crate::proxy::{
            Audit, Body, Config, Endpoint, Pool, Request, Server, UPSTREAM, images, prepare,
        };
        let dir = tempfile::tempdir().unwrap();
        let auth = dir.path().join("auth.json");
        std::fs::write(&auth, include_bytes!("../../testdata/mock_auth.json")).unwrap();
        let client = reqwest::Client::new();
        let server = Server {
            realtime_client: client.clone(),
            config: Config {
                pool: Pool::load(&[auth], client.clone()).unwrap(),
                client,
                keys: vec![],
                codex: true,
                max_body: 8192,
                timeout: std::time::Duration::ZERO,
                debug: Some(Logger::open(&dir.path().join("debug.jsonl")).unwrap()),
                store: None,
                upstream: UPSTREAM.into(),
            },
            keys: vec![],
        };
        let schema = format!("{}0{}", "[".repeat(200), "]".repeat(200));
        for (path, route, native, stream) in [
            ("/codex/responses", Endpoint::Responses, true, "true"),
            (
                "/codex/images/edits",
                Endpoint::Image(images::Operation::Edit),
                true,
                "[1]",
            ),
            (
                "/v1/alpha/search",
                Endpoint::Tool("alpha/search"),
                false,
                "[1]",
            ),
        ] {
            let raw = format!(r#"{{"stream":{stream},"tools":{schema},"prompt_cache_key":"key"}}"#);
            let wire = zstd::encode_all(raw.as_bytes(), 1).unwrap();
            let req = Request::post(path)
                .header("content-encoding", "zstd")
                .body(Body::from(wire.clone()))
                .unwrap();
            let mut audit = Audit::begin(None, server.config.debug.clone(), path)
                .await
                .unwrap();
            let prepared = prepare(&server, req, route, native, &mut audit)
                .await
                .map_err(|f| f.message)
                .unwrap();
            assert_eq!(prepared.body, wire);
            assert_eq!(prepared.debug_body.as_deref(), Some(raw.as_str()));
            assert_eq!(prepared.cache, "key");
        }
    }
}
