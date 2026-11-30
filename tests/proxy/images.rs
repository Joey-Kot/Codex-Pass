use super::{Fixture, assert_terminal_usage, bytes, post_to};
use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::post,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use codex_pass::protocol::SseParser;
use futures_util::StreamExt;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Notify, time::timeout};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture";
const JPEG: &[u8] = b"\xff\xd8\xfffixture";

fn edit_request(form: Form) -> Request {
    let content_type = format!("multipart/form-data; boundary={}", form.boundary());
    let mut request = post_to(
        "/v1/images/edits?scope=a%2Fb",
        Body::from_stream(form.into_stream()),
    );
    request
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type.parse().unwrap());
    request
}

fn image_form() -> Form {
    Form::new()
        .part("image", Part::bytes(PNG).file_name("reference.png"))
        .text("prompt", "Add a scarf")
}

#[tokio::test]
async fn image_edit_converts_multipart_and_preserves_json_requests() {
    let expected = json!({
        "model":"gpt-image-2",
        "prompt":"加一条围巾",
        "images":[
            {"image_url":format!("data:image/png;base64,{}", STANDARD.encode(PNG))},
            {"image_url":format!("data:image/jpeg;base64,{}", STANDARD.encode(JPEG))},
        ],
        "mask":{"image_url":format!("data:image/png;base64,{}", STANDARD.encode(PNG))},
        "n":2, "size":"1536x1024", "quality":"high", "output_format":"webp",
        "output_compression":80, "stream":false,
    });
    let existing_json = br#"{ "images": [{"file_id":"file-fixture"}], "prompt":"Add a scarf" }"#;
    let result = json!({"created":1,"data":[{"b64_json":"Zml4dHVyZQ=="}]});
    let mock = Router::new().route(
        "/images/edits",
        post({
            let result = result.clone();
            move |req: Request| {
                let expected = expected.clone();
                let result = result.clone();
                async move {
                    assert_eq!(req.headers()[header::CONTENT_TYPE], "application/json");
                    assert_eq!(req.headers()[header::ACCEPT], "application/json");
                    assert_eq!(req.headers()[header::AUTHORIZATION], "Bearer test-access");
                    assert!(!req.headers().contains_key(header::CONTENT_ENCODING));
                    let query = req.uri().query().map(str::to_owned);
                    let wire = to_bytes(req.into_body(), 4096).await.unwrap();
                    if query.is_some() {
                        assert_eq!(query.as_deref(), Some("scope=a%2Fb"));
                        assert_eq!(serde_json::from_slice::<Value>(&wire).unwrap(), expected);
                    } else {
                        assert_eq!(wire, existing_json.as_slice());
                    }
                    Json(result)
                }
            }
        }),
    );
    let f = Fixture::new(mock, false, false, 4096).await;
    let form = Form::new()
        .part("image[]", Part::bytes(PNG).file_name("reference.png"))
        .part("image[]", Part::bytes(JPEG).file_name("reference.jpg"))
        .part("mask", Part::bytes(PNG).file_name("mask.png"))
        .text("model", "gpt-image-2")
        .text("prompt", "加一条围巾")
        .text("n", "2")
        .text("size", "1536x1024")
        .text("quality", "high")
        .text("output_format", "webp")
        .text("output_compression", "80")
        .text("stream", "false");
    let (mut parts, body) = edit_request(form).into_parts();
    let wire = to_bytes(body, 4096).await.unwrap();
    let compressed = zstd::encode_all(wire.as_ref(), 1).unwrap();
    parts
        .headers
        .insert(header::CONTENT_ENCODING, "zstd".parse().unwrap());
    for req in [
        Request::from_parts(parts, Body::from(compressed)),
        post_to("/v1/images/edits", existing_json.as_slice()),
    ] {
        let response = f.request(req).await;
        assert_eq!(response.status(), 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes(response).await).unwrap(),
            result
        );
    }
}

#[tokio::test]
async fn image_edit_rejects_invalid_forms_and_applies_the_upload_limit() {
    let mock = Router::new().fallback(|| async { StatusCode::IM_A_TEAPOT });
    let f = Fixture::new(mock, true, false, 1024).await;
    let mut native_upload = edit_request(image_form());
    *native_upload.uri_mut() = "/codex/images/edits".parse().unwrap();
    for (req, status) in [
        (native_upload, StatusCode::UNSUPPORTED_MEDIA_TYPE),
        (
            edit_request(Form::new().text("prompt", "Add a scarf")),
            StatusCode::BAD_REQUEST,
        ),
        (
            edit_request(image_form().text("stream", "maybe")),
            StatusCode::BAD_REQUEST,
        ),
        (
            edit_request(image_form().text("prompt", "Duplicate")),
            StatusCode::BAD_REQUEST,
        ),
        (
            edit_request(
                Form::new()
                    .part("image", Part::bytes(vec![0; 2048]).file_name("large.png"))
                    .text("prompt", "Add a scarf"),
            ),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        assert_eq!(f.request(req).await.status(), status);
    }
}

fn image_event(kind: &str, payload: Value) -> Bytes {
    Bytes::from(format!("event: {kind}\r\ndata: {payload}\r\n\r\n"))
}

#[tokio::test]
async fn image_streams_forward_previews_before_completion_and_record_usage() {
    let resume = Arc::new(Notify::new());
    let mut mock = Router::new();
    for (path, kind) in [
        ("/images/generations", "image_generation"),
        ("/images/edits", "image_edit"),
    ] {
        let resume = resume.clone();
        mock = mock.route(
            path,
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let resume = resume.clone();
                async move {
                    assert_eq!(
                        headers[header::ACCEPT],
                        "text/event-stream, application/json;q=0.9"
                    );
                    assert_eq!(body["stream"], true);
                    assert_eq!(body["partial_images"], 1);
                    if kind == "image_edit" {
                        assert_eq!(
                            body["images"][0]["image_url"],
                            format!("data:image/png;base64,{}", STANDARD.encode(PNG))
                        );
                    }
                    let partial = format!("{kind}.partial_image");
                    let completed = format!("{kind}.completed");
                    let stream = async_stream::stream! {
                        yield Ok::<_, std::io::Error>(image_event(
                            &partial, json!({"type":partial,"b64_json":"cHJldmlldw==","partial_image_index":0}),
                        ));
                        resume.notified().await;
                        yield Ok(image_event(&completed, json!({
                            "type":completed,"b64_json":"Zml4dHVyZQ==","model":"served-model",
                            "usage":{"input_tokens":13,"input_tokens_details":{"cached_tokens":0},"output_tokens":4},
                        })));
                        std::future::pending::<()>().await;
                    };
                    ([(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")], Body::from_stream(stream))
                }
            }),
        );
    }
    let f = Fixture::with_logs(mock, false, true, false, 4096).await;
    for (request, kind) in [
        (
            post_to(
                "/v1/images/generations",
                r#"{"prompt":"Draw a fox","stream":true,"partial_images":1}"#,
            ),
            "image_generation",
        ),
        (
            edit_request(
                image_form()
                    .text("stream", "true")
                    .text("partial_images", "1"),
            ),
            "image_edit",
        ),
    ] {
        let response = timeout(Duration::from_secs(1), f.request(request))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/event-stream; charset=utf-8"
        );
        let mut body = response.into_body().into_data_stream();
        let preview = timeout(Duration::from_secs(1), body.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let partial = format!("{kind}.partial_image");
        assert_eq!(
            preview,
            image_event(
                &partial,
                json!({"type":partial,"b64_json":"cHJldmlldw==","partial_image_index":0})
            )
        );
        f.store.as_ref().unwrap().flush().await.unwrap();
        let first_token: Option<i64> = f
            .db()
            .query_row(
                "SELECT first_token_ms FROM request_logs WHERE outcome='in_progress'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(first_token.is_some());
        resume.notify_one();
        let completed = timeout(Duration::from_secs(1), body.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(completed.starts_with(format!("event: {kind}.completed\r\n").as_bytes()));
        drop(body);
        assert_terminal_usage(&f, "success", None).await;
    }
}

#[tokio::test]
async fn streaming_image_edit_wraps_json_images_and_preserves_http_errors() {
    let mock = Router::new().route(
        "/images/edits",
        post(|Json(body): Json<Value>| async move {
            match body["prompt"].as_str() {
                Some("fail") => (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error":{"message":"upstream rejected the edit"}})),
                )
                    .into_response(),
                Some("invalid result") => Json(json!({"created":1})).into_response(),
                Some("missing split") => Json(json!({
                    "data":[{"b64_json":"YQ=="},{"b64_json":"Yg=="}],
                    "usage":{"input_tokens":13,"output_tokens":4}
                })).into_response(),
                _ => Json(json!({
                    "created":1,"background":"opaque","output_format":"png","quality":"high",
                    "size":"1024x1024","model":"served-model",
                    "data":[{"b64_json":"Zmlyc3Q="},{"b64_json":"c2Vjb25k"}],
                    "usage":{"input_tokens":13,"input_tokens_details":{"cached_tokens":0,"text_tokens":3,"image_tokens":10},"output_tokens":4},
                }))
                .into_response(),
            }
        }),
    );
    let f = Fixture::with_logs(mock, false, true, false, 4096).await;
    let request = |prompt| {
        let body =
            json!({"prompt":prompt,"stream":true,"n":2,"images":[{"file_id":"file-fixture"}]});
        let mut req = post_to("/v1/images/edits", body.to_string());
        req.headers_mut()
            .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        req
    };
    let response = f.request(request("Add a scarf")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let output = bytes(response).await;
    let events = SseParser::new(4096).push(&output);
    assert_eq!(events.len(), 2);
    for (index, event) in events.into_iter().enumerate() {
        let event = event.unwrap();
        assert_eq!(event.event, "image_edit.completed");
        let data: Value = serde_json::from_slice(&event.data).unwrap();
        assert_eq!(data["type"], "image_edit.completed");
        assert_eq!(data["created_at"], 1);
        assert_eq!(data["background"], "opaque");
        assert_eq!(data["quality"], "high");
        assert_eq!(data["output_format"], "png");
        assert_eq!(data["size"], "1024x1024");
        assert_eq!(data["b64_json"], ["Zmlyc3Q=", "c2Vjb25k"][index]);
        assert_eq!(
            data["usage"],
            json!({
                "input_tokens":13,"input_tokens_details":{"cached_tokens":0,"text_tokens":3,"image_tokens":10},
                "output_tokens":4,"total_tokens":17
            })
        );
    }
    assert_terminal_usage(&f, "success", None).await;

    let response = f.request(request("fail")).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes(response).await).unwrap()["error"]["message"],
        "upstream rejected the edit"
    );
    for prompt in ["invalid result", "missing split"] {
        assert_eq!(
            f.request(request(prompt)).await.status(),
            StatusCode::BAD_GATEWAY
        );
    }
    let mut body = f
        .request(request("read one"))
        .await
        .into_body()
        .into_data_stream();
    assert!(
        body.next()
            .await
            .unwrap()
            .unwrap()
            .starts_with(b"event: image_edit.completed")
    );
    drop(body);
    assert_terminal_usage(&f, "canceled", Some("client_canceled")).await;
}

#[tokio::test]
async fn image_generation_json_fills_completion_fields_and_rejects_incomplete_batches() {
    let mock = Router::new().route(
        "/images/generations",
        post(|Json(body): Json<Value>| async move {
            let mut result = json!({"model":"gpt-image-2","data":[{"b64_json":"YQ=="}]});
            if body["prompt"] != "missing usage" {
                result["usage"] = json!({"input_tokens":17,"output_tokens":20});
            }
            if body["prompt"] == "invalid settings" {
                result["quality"] = "invalid".into();
            }
            Json(result)
        }),
    );
    let f = Fixture::with_logs(mock, true, true, false, 4096).await;
    for path in ["/v1/images/generations", "/codex/images/generations"] {
        let response = f.request(post_to(path, r#"{"prompt":"draw"}"#)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let data: Value = serde_json::from_slice(&bytes(response).await).unwrap();
        assert_eq!(data["usage"], json!({"input_tokens":17,"output_tokens":20}));
    }
    for (mut body, settings) in [
        (json!({"prompt":"draw"}), ["png", "auto", "auto", "auto"]),
        (
            json!({"prompt":"draw","output_format":"webp","size":"1024x1024","quality":"high","background":"opaque"}),
            ["webp", "1024x1024", "high", "opaque"],
        ),
    ] {
        body["stream"] = true.into();
        let response = f
            .request(post_to("/v1/images/generations", body.to_string()))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = bytes(response).await;
        let event = SseParser::new(4096).push(&bytes).pop().unwrap().unwrap();
        assert_eq!(event.event, "image_generation.completed");
        let data: Value = serde_json::from_slice(&event.data).unwrap();
        assert!(data["created_at"].as_u64().unwrap() > 0);
        for (key, expected) in ["output_format", "size", "quality", "background"]
            .into_iter()
            .zip(settings)
        {
            assert_eq!(data[key], expected);
        }
        assert_eq!(
            data["usage"],
            json!({"input_tokens":17,"output_tokens":20,"total_tokens":37,
            "input_tokens_details":{"text_tokens":17,"image_tokens":0}})
        );
    }
    for body in [
        json!({"prompt":"missing usage","stream":true}),
        json!({"prompt":"draw","stream":true,"n":2}),
        json!({"prompt":"invalid settings","stream":true}),
    ] {
        let response = f
            .request(post_to("/v1/images/generations", body.to_string()))
            .await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    }
    let db = f.db();
    let billed: Vec<(String, String, usize)> = db
        .prepare(
            "SELECT endpoint, outcome, COUNT(*) FROM request_logs
         WHERE model='gpt-image-2' AND input_tokens=17 AND output_tokens=20
           AND json_extract(pricing_usage,'$.tokens.input.text')=17
           AND json_extract(pricing_usage,'$.tokens.output.image')=20
         GROUP BY endpoint, outcome ORDER BY endpoint, outcome",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        billed,
        [
            ("codex/images/generations".into(), "success".into(), 1),
            ("images/generations".into(), "failure".into(), 2),
            ("images/generations".into(), "success".into(), 3),
        ]
    );
}

#[tokio::test]
async fn image_stream_outcome_depends_on_delivery_of_the_entire_batch() {
    let resume = Arc::new(Notify::new());
    let mock = Router::new().route("/images/generations", post({
        let resume = resume.clone();
        move |Json(request): Json<Value>| {
            let resume = resume.clone();
            async move {
                let completed = || image_event("image_generation.completed", json!({
                    "type":"image_generation.completed","b64_json":"YQ==","model":"served-model",
                    "usage":{"input_tokens":13,"input_tokens_details":{"cached_tokens":0},"output_tokens":4}
                }));
                let body = async_stream::stream! {
                    yield Ok::<_, std::io::Error>(completed());
                    if request["prompt"] == "cancel" {
                        std::future::pending::<()>().await;
                    }
                    resume.notified().await;
                    match request["prompt"].as_str().unwrap() {
                        "success" => yield Ok(completed()),
                        "error" => {
                            yield Ok(image_event("error", json!({"type":"error","error":{"message":"render failed"}})));
                            yield Ok(completed());
                        }
                        _ => {}
                    }
                };
                ([(header::CONTENT_TYPE,"text/event-stream")], Body::from_stream(body))
            }
        }
    }));
    let f = Fixture::with_logs(mock, false, true, false, 4096).await;
    for (prompt, outcome, error) in [
        ("cancel", "canceled", Some("client_canceled")),
        ("eof", "failure", Some("stream_ended_without_completed")),
        ("error", "failure", Some("upstream_terminal")),
        ("success", "success", None),
    ] {
        let req = post_to(
            "/v1/images/generations",
            json!({"prompt":prompt,"stream":true,"n":2}).to_string(),
        );
        let mut body = f.request(req).await.into_body().into_data_stream();
        let first = timeout(Duration::from_secs(2), body.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(first.starts_with(b"event: image_generation.completed"));
        if prompt != "cancel" {
            resume.notify_one();
            while let Some(chunk) = body.next().await {
                chunk.unwrap();
            }
        }
        drop(body);
        assert_terminal_usage(&f, outcome, error).await;
    }
}
