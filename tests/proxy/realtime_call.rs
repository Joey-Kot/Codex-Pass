use axum::{
    Json, Router,
    body::Body,
    extract::Request,
    http::{HeaderMap, StatusCode, Uri, header},
    response::IntoResponse,
    routing::post,
};
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use std::{fs, time::Duration};

use super::{Fixture, bytes, post_to};

const PATH: &str = "/v1/realtime/calls";
const UPSTREAM: &str = "/backend-api/codex/realtime/calls";
const SDP: &str = "application/sdp";
const OFFER: &str = "v=0\r\ns=Fixture private SDP offer\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";
const ANSWER: &str = "v=0\r\ns=Fixture private SDP answer\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";
const SESSION_ID: &str = "00000000-1234-4567-8765-000000000000";

fn raw_offer(sdp: &str) -> Request {
    let mut request = post_to(PATH, sdp.to_owned());
    request
        .headers_mut()
        .insert(header::CONTENT_TYPE, SDP.parse().unwrap());
    request
}

fn multipart_offer(form: Form) -> Request {
    Request::post(PATH)
        .header(header::AUTHORIZATION, "Bearer fixture-local-key")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={}", form.boundary()),
        )
        .body(Body::from_stream(form.into_stream()))
        .unwrap()
}

#[tokio::test]
async fn webrtc_call_retries_oauth_and_returns_the_standard_sdp_response() {
    let session = json!({
        "type":"realtime",
        "model":"gpt-realtime-2.1",
        "instructions":"fixture private voice instructions",
        "audio":{"output":{"voice":"marin"}}
    });
    let expected = session.clone();
    let mock = Router::new()
        .route(UPSTREAM, post(move |uri: Uri, headers: HeaderMap, Json(body): Json<Value>| {
            let expected = expected.clone();
            async move {
                assert!(uri.query().is_none());
                assert_eq!(headers[header::CONTENT_TYPE], "application/json");
                assert_eq!(headers["chatgpt-account-id"], "test-account");
                assert!(!headers.contains_key(header::COOKIE));
                for header in ["session-id", "x-session-id", "thread-id"] {
                    assert_eq!(headers[header], SESSION_ID);
                }
                assert_eq!(body, json!({"sdp":OFFER, "session":expected}));
                match headers[header::AUTHORIZATION].to_str().unwrap() {
                    "Bearer test-access" => StatusCode::UNAUTHORIZED.into_response(),
                    "Bearer refreshed-call" => (
                        StatusCode::CREATED,
                        [
                            (header::LOCATION, "https://chatgpt.com/backend-api/codex/realtime/calls/rtc_fixture?source=codex"),
                            (header::SET_COOKIE, "upstream-cookie=ignored"),
                        ],
                        ANSWER,
                    ).into_response(),
                    _ => panic!("unexpected upstream bearer"),
                }
            }
        }))
        .route("/refresh", post(|| async { Json(json!({"access_token":"refreshed-call"})) }));
    let f = Fixture::with_upstream_path(mock, false, true, true, 4096, "/backend-api/codex").await;
    let form = Form::new()
        .part(
            "session",
            Part::text(session.to_string())
                .mime_str("application/json")
                .unwrap(),
        )
        .part("sdp", Part::text(OFFER).mime_str(SDP).unwrap());
    let mut request = multipart_offer(form);
    request
        .headers_mut()
        .insert("session-id", SESSION_ID.parse().unwrap());
    request
        .headers_mut()
        .insert("chatgpt-account-id", "client-account".parse().unwrap());
    request
        .headers_mut()
        .insert(header::COOKIE, "caller-cookie=ignored".parse().unwrap());
    let result = f.request(request).await;
    assert_eq!(result.status(), StatusCode::CREATED);
    assert_eq!(result.headers()[header::CONTENT_TYPE], SDP);
    assert_eq!(
        result.headers()[header::LOCATION],
        "/v1/realtime/calls/rtc_fixture"
    );
    assert!(!result.headers().contains_key(header::SET_COOKIE));
    assert_eq!(bytes(result).await, ANSWER);

    let recorded: (String, String) = f
        .db()
        .query_row(
            "SELECT model, outcome FROM request_logs WHERE endpoint = 'realtime/calls'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(recorded, ("gpt-realtime-2.1".into(), "success".into()));
    let log = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let log = fs::read_to_string(f.dir.path().join("debug.jsonl")).unwrap();
            if log.contains("REQUEST_SUMMARY") {
                break log;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for secret in [
        "Fixture private SDP",
        "private voice instructions",
        "refreshed-call",
        "upstream-cookie",
    ] {
        assert!(!log.contains(secret));
    }
}

#[tokio::test]
async fn webrtc_call_keeps_account_affinity_for_raw_sdp_offers() {
    let mock = Router::new().route(
        UPSTREAM,
        post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            let id = &headers["session-id"];
            assert!(uuid::Uuid::parse_str(id.to_str().unwrap()).is_ok());
            assert_eq!(id, &headers["x-session-id"]);
            assert_eq!(id, &headers["thread-id"]);
            assert_eq!(
                body,
                json!({
                    "sdp":OFFER,
                    "session":{"type":"realtime", "model":"gpt-realtime-1.5"}
                })
            );
            let account = headers["chatgpt-account-id"].to_str().unwrap();
            (
                [(
                    header::LOCATION,
                    format!("/v1/realtime/calls/rtc_{account}"),
                )],
                ANSWER,
            )
        }),
    );
    let f = Fixture::with_accounts(
        mock,
        false,
        false,
        false,
        4096,
        "/backend-api/codex/",
        &["second-account"],
    )
    .await;
    // This non-UUID session hashes to the second account, while absent affinity uses the first.
    for (session, account) in [
        (None, "test-account"),
        (Some("fixture-session"), "second-account"),
        (Some("fixture-session"), "second-account"),
    ] {
        let mut request = raw_offer(OFFER);
        if let Some(session) = session {
            request
                .headers_mut()
                .insert("session-id", session.parse().unwrap());
        }
        let response = f.request(request).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(
            response.headers()[header::LOCATION],
            format!("/v1/realtime/calls/rtc_{account}")
        );
        assert_eq!(bytes(response).await, ANSWER);
    }
}

#[tokio::test]
async fn webrtc_call_rejects_invalid_signaling_and_preserves_upstream_denials() {
    let mock = Router::new().route(
        UPSTREAM,
        post(|Json(body): Json<Value>| async move {
            match body["session"]["model"].as_str() {
                Some("denied") => (
                    StatusCode::FORBIDDEN,
                    Json(json!({"error":{"message":"voice unavailable"}})),
                )
                    .into_response(),
                Some("invalid-sdp") => {
                    ([(header::LOCATION, "/realtime/calls/rtc_wrong")], "not SDP").into_response()
                }
                _ => ANSWER.into_response(),
            }
        }),
    );
    let f =
        Fixture::with_upstream_path(mock, false, false, false, 1024, "/backend-api/codex").await;
    let mut unauthorized = raw_offer(OFFER);
    unauthorized.headers_mut().remove(header::AUTHORIZATION);
    assert_eq!(
        f.request(unauthorized).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.request(raw_offer("invalid offer")).await.status(),
        StatusCode::BAD_REQUEST
    );
    let oversized = format!("v=0\r\n{}", "x".repeat(1024));
    assert_eq!(
        f.request(raw_offer(&oversized)).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let wrong_type = multipart_offer(
        Form::new()
            .text("sdp", OFFER)
            .text("session", r#"{"type":"transcription"}"#),
    );
    assert_eq!(
        f.request(wrong_type).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        f.request(raw_offer(OFFER)).await.status(),
        StatusCode::BAD_GATEWAY
    );
    for (model, status) in [
        ("denied", StatusCode::FORBIDDEN),
        ("invalid-sdp", StatusCode::BAD_GATEWAY),
    ] {
        let form = Form::new()
            .text("sdp", OFFER)
            .text("session", json!({"model":model}).to_string());
        let response = f.request(multipart_offer(form)).await;
        assert_eq!(response.status(), status);
        if status == StatusCode::FORBIDDEN {
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes(response).await).unwrap()["error"]["message"],
                "voice unavailable"
            );
        }
    }
}
