use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Multipart, Request},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use codex_pass::{
    auth::Pool,
    debug::Logger,
    proxy::{Config, router},
    report::Store,
};
use reqwest::multipart::{Form, Part};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

#[path = "proxy/images.rs"]
mod images;
#[path = "proxy/realtime.rs"]
mod realtime;
#[path = "proxy/realtime_call.rs"]
mod realtime_call;

const SSE: &str = ": heartbeat\r\n\r\nevent: response.completed\r\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"model\":\"served-model\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello\"}]}],\"usage\":{\"input_tokens\":13,\"input_tokens_details\":{\"cached_tokens\":0},\"output_tokens\":4}}}\r\n\r\n";
const PAYLOAD: &str = "{\n  \"model\":\"asked-model\",\"prompt_cache_key\":\"test-cache\",\"store\":false,\"stream\":true,\"input\":[]\n}";

struct Fixture {
    dir: TempDir,
    proxy: Router,
    store: Option<Store>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new(mock: Router, native: bool, logging: bool, max_body: usize) -> Self {
        Self::with_logs(mock, native, logging, logging, max_body).await
    }
    async fn with_logs(
        mock: Router,
        native: bool,
        sqlite: bool,
        debug: bool,
        max_body: usize,
    ) -> Self {
        Self::with_upstream_path(mock, native, sqlite, debug, max_body, "").await
    }
    async fn with_upstream_path(
        mock: Router,
        native: bool,
        sqlite: bool,
        debug: bool,
        max_body: usize,
        path: &str,
    ) -> Self {
        Self::with_accounts(mock, native, sqlite, debug, max_body, path, &[]).await
    }
    async fn with_accounts(
        mock: Router,
        native: bool,
        sqlite: bool,
        debug: bool,
        max_body: usize,
        path: &str,
        extra_accounts: &[&str],
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        fs::write(&file, include_bytes!("../testdata/mock_auth.json")).unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let mut files = vec![file];
        for (index, account_id) in extra_accounts.iter().enumerate() {
            let mut auth: Value =
                serde_json::from_str(include_str!("../testdata/mock_auth.json")).unwrap();
            auth["tokens"]["account_id"] = json!(account_id);
            let file = dir.path().join(format!("auth-{index}.json"));
            fs::write(&file, auth.to_string()).unwrap();
            files.push(file);
        }
        let pool =
            Pool::with_endpoint(&files, client.clone(), &format!("{upstream}/refresh")).unwrap();
        let store = sqlite.then(|| Store::open(dir.path()).unwrap());
        let proxy = router(Config {
            keys: vec!["fixture-local-key".into()],
            codex: native,
            pool,
            client,
            max_body,
            timeout: Duration::from_secs(3),
            upstream: format!("{upstream}{path}"),
            store: store.clone(),
            debug: debug.then(|| Logger::open(&dir.path().join("debug.jsonl")).unwrap()),
        })
        .unwrap();
        Self {
            dir,
            proxy,
            task,
            store,
        }
    }
    async fn request(&self, request: Request) -> Response {
        self.proxy.clone().oneshot(request).await.unwrap()
    }
    fn db(&self) -> Connection {
        Connection::open(self.dir.path().join("codex-pass.sqlite")).unwrap()
    }
}
fn post_to(path: &str, body: impl Into<Body>) -> Request {
    Request::post(path)
        .header(header::AUTHORIZATION, "Bearer fixture-local-key")
        .body(body.into())
        .unwrap()
}
async fn bytes(r: Response) -> Bytes {
    to_bytes(r.into_body(), usize::MAX).await.unwrap()
}

const AUDIO: &[u8] = b"RIFF\x00\x01\xffWAVE fixture audio";
const TRANSCRIPT: &str = "这是一段测试录音。";

fn audio_form() -> Form {
    Form::new()
        .part(
            "file",
            Part::bytes(AUDIO)
                .file_name("clip.wav")
                .mime_str("audio/wav")
                .unwrap(),
        )
        .text("model", "whisper-1")
}

fn transcription_request(form: Form) -> Request {
    Request::post("/v1/audio/transcriptions")
        .header(header::AUTHORIZATION, "Bearer fixture-local-key")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={}", form.boundary()),
        )
        .body(Body::from_stream(form.into_stream()))
        .unwrap()
}

#[tokio::test]
async fn transcription_reuses_chatgpt_auth_and_returns_json_or_text() {
    let mock = Router::new()
        .route(
            "/backend-api/transcribe",
            post(
                |headers: axum::http::HeaderMap, mut form: Multipart| async move {
                    assert_eq!(headers["chatgpt-account-id"], "test-account");
                    assert_eq!(headers["session-id"], "speech-session");
                    assert_eq!(headers[header::ACCEPT], "application/json");
                    assert!(!headers.contains_key(header::COOKIE));
                    let file = form.next_field().await.unwrap().unwrap();
                    assert_eq!(file.name(), Some("file"));
                    assert_eq!(file.file_name(), Some("clip.wav"));
                    assert_eq!(file.content_type(), Some("audio/wav"));
                    assert_eq!(file.bytes().await.unwrap(), AUDIO);
                    for (name, value) in [
                        ("language", "zh"),
                        ("prompt", "fixture transcription prompt"),
                        ("temperature", "0"),
                    ] {
                        let field = form.next_field().await.unwrap().unwrap();
                        assert_eq!(field.name(), Some(name));
                        assert_eq!(field.text().await.unwrap(), value);
                    }
                    assert!(form.next_field().await.unwrap().is_none());
                    let cookie = [(header::SET_COOKIE, "upstream-cookie=hidden")];
                    match headers[header::AUTHORIZATION].to_str().unwrap() {
                        "Bearer test-access" => (StatusCode::UNAUTHORIZED, cookie).into_response(),
                        "Bearer refreshed-access" => (
                            cookie,
                            axum::Json(json!({
                                "text":TRANSCRIPT, "upstream_metadata":"ignored",
                                "usage":{"type":"duration","seconds":90},
                            })),
                        )
                            .into_response(),
                        _ => panic!("unexpected upstream bearer"),
                    }
                },
            ),
        )
        .route(
            "/refresh",
            post(|| async { axum::Json(json!({"access_token":"refreshed-access"})) }),
        );
    let f = Fixture::with_upstream_path(mock, false, true, true, 4096, "/backend-api/codex/").await;
    for response_format in [None, Some("text")] {
        let mut form = audio_form()
            .text("language", "zh")
            .text("prompt", "fixture transcription prompt")
            .text("temperature", "0");
        if let Some(response_format) = response_format {
            form = form
                .text("response_format", response_format)
                .text("stream", "false");
        }
        let mut request = transcription_request(form);
        request
            .headers_mut()
            .insert("session-id", "speech-session".parse().unwrap());
        request
            .headers_mut()
            .insert("chatgpt-account-id", "caller-account".parse().unwrap());
        request
            .headers_mut()
            .insert(header::COOKIE, "caller-cookie=ignored".parse().unwrap());
        let response = f.request(request).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        if response_format.is_some() {
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "text/plain; charset=utf-8"
            );
            assert_eq!(bytes(response).await, TRANSCRIPT.as_bytes());
        } else {
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes(response).await).unwrap(),
                json!({"text":TRANSCRIPT})
            );
        }
    }
    let recorded: i64 = f
        .db()
        .query_row(
            "SELECT count(*) FROM request_logs
             WHERE endpoint = 'audio/transcriptions' AND model = 'whisper-1' AND outcome = 'success'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(recorded, 2);
    let report = tokio::process::Command::new(env!("CARGO_BIN_EXE_codex-pass"))
        .args(["req", "--codexpass-sqlite"])
        .arg(f.dir.path())
        .env_remove("CODEXPASS_PRICE")
        .output()
        .await
        .unwrap();
    assert!(report.status.success());
    let output = String::from_utf8(report.stdout).unwrap();
    assert!(output.contains("USD 0.009") && output.contains("USD 0.018"));
    let log = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let log = fs::read_to_string(f.dir.path().join("debug.jsonl")).unwrap();
            if log.matches("REQUEST_SUMMARY").count() == 2 {
                break log;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for private in [
        "fixture audio",
        "fixture transcription prompt",
        TRANSCRIPT,
        "upstream-cookie",
        "refreshed-access",
    ] {
        assert!(!log.contains(private));
    }
}

#[tokio::test]
async fn transcription_validates_multipart_before_forwarding() {
    let f = Fixture::new(Router::new(), false, false, 2048).await;
    let mut unauthorized = transcription_request(audio_form());
    unauthorized.headers_mut().remove(header::AUTHORIZATION);
    assert_eq!(
        f.request(unauthorized).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let malformed = post_to("/v1/audio/transcriptions", "{}");
    assert_eq!(f.request(malformed).await.status(), StatusCode::BAD_REQUEST);
    for form in [
        Form::new().text("model", "whisper-1"),
        audio_form().text("model", "duplicate"),
        audio_form().text("stream", "true"),
        audio_form().text("response_format", "verbose_json"),
    ] {
        assert_eq!(
            f.request(transcription_request(form)).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
    let oversized = audio_form().text("prompt", "a".repeat(2048));
    assert_eq!(
        f.request(transcription_request(oversized)).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn responses_preserve_stream_bytes_and_record_terminal_usage() {
    let mock = Router::new().route(
        "/responses",
        post(|r: Request| async move {
            assert_eq!(r.headers()[header::AUTHORIZATION], "Bearer test-access");
            assert_eq!(r.headers()["chatgpt-account-id"], "test-account");
            assert_eq!(r.headers()["session-id"], "test-cache");
            assert_eq!(r.headers()[header::ACCEPT_ENCODING], "identity");
            assert_eq!(
                to_bytes(r.into_body(), 1000).await.unwrap().as_ref(),
                PAYLOAD.as_bytes()
            );
            (
                [
                    (header::CONTENT_TYPE, "text/event-stream"),
                    (header::CACHE_CONTROL, "no-cache"),
                ],
                SSE,
            )
        }),
    );
    let f = Fixture::new(mock, true, true, 1024).await;
    let mut req = post_to("/v1/responses", PAYLOAD);
    req.headers_mut()
        .insert("accept-encoding", "gzip".parse().unwrap());
    let r = f.request(req).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["cache-control"], "no-cache");
    assert_eq!(bytes(r).await, SSE);
    // The completed snapshot contains text, but the upstream sent no token timestamp.
    assert_eq!(
        f.db()
            .query_row("SELECT first_token_ms FROM request_logs", [], |r| r
                .get::<_, Option<i64>>(0))
            .unwrap(),
        None
    );
    let row=f.db().query_row("SELECT endpoint,model,outcome,input_tokens,cache_read_tokens,cache_write_tokens FROM request_logs",[],|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,Option<i64>>(5)?))).unwrap();
    assert_eq!(
        row,
        (
            "responses".into(),
            "served-model".into(),
            "success".into(),
            13,
            0,
            None
        )
    );
    let path = f.dir.path().join("debug.jsonl");
    let dump = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let dump = fs::read_to_string(&path).unwrap();
            if dump.contains("REQUEST_SUMMARY") {
                break dump;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!dump.contains("fixture-local-key") && !dump.contains("test-access"));
    assert!(dump.contains("UPSTREAM_COMPLETED"));
}

#[tokio::test]
async fn chat_aggregates_and_streams_openai_compatible_responses() {
    let mock = Router::new().route(
        "/responses",
        post(|r: Request| async move {
            let sent: Value =
                serde_json::from_slice(&to_bytes(r.into_body(), 4096).await.unwrap()).unwrap();
            assert_eq!(sent["stream"], true);
            assert_eq!(sent["store"], false);
            assert!(sent["input"].is_array());
            let delta = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello\"}\n\n";
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                format!("{delta}{SSE}"),
            )
        }),
    );
    let f = Fixture::with_logs(mock, false, true, false, 4096).await;
    for stream in [false, true] {
        let body = json!({"model":"x","messages":[{"role":"user","content":"Hi"}],"reasoning_effort":"high","stream":stream,"stream_options":{"include_usage":true}});
        let r = f
            .request(post_to("/v1/chat/completions", body.to_string()))
            .await;
        assert_eq!(r.status(), 200);
        let body = bytes(r).await;
        if stream {
            let output = String::from_utf8(body.to_vec()).unwrap();
            assert!(output.contains("chat.completion.chunk"));
            assert!(output.ends_with("data: [DONE]\n\n"));
            assert!(output.contains("\"prompt_tokens\":13"));
        } else {
            let output: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(output["choices"][0]["message"]["content"], "Hello");
        }
        let (effort, ttft): (String, i64) = f.db().query_row(
            "SELECT reasoning_effort,first_token_ms FROM request_logs ORDER BY rowid DESC LIMIT 1",
            [], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(effort, "high");
        assert!(ttft >= 0);
    }
}

#[tokio::test]
async fn first_token_latency_tracks_the_first_complete_content_delta_even_after_cancel() {
    use futures_util::StreamExt;
    use tokio::sync::Notify;

    // The first network chunk includes a control event, an empty delta, and part of a token event.
    const PREFIX: &[u8] = concat!(
        "data: {\"type\":\"response.created\"}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"\"}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hel",
    )
    .as_bytes();
    const TOKEN_TAIL: &[u8] = b"lo\"}\n\n";
    let advance = Arc::new(Notify::new());
    let mock = Router::new().route(
        "/responses",
        post({
            let advance = advance.clone();
            move || {
                let advance = advance.clone();
                async move {
                    Body::from_stream(async_stream::stream! {
                        yield Ok::<_, std::io::Error>(Bytes::from_static(PREFIX));
                        advance.notified().await;
                        yield Ok(Bytes::from_static(TOKEN_TAIL));
                        advance.notified().await;
                        yield Ok(Bytes::from_static(SSE.as_bytes()));
                    })
                }
            }
        }),
    );
    let f = Fixture::with_logs(mock, true, true, false, 1024).await;
    let live_ttft = || -> Option<i64> {
        f.db()
            .query_row(
                "SELECT first_token_ms FROM request_logs WHERE outcome='in_progress'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    let store = f.store.as_ref().unwrap();
    for cancel in [false, true] {
        let mut body = f
            .request(post_to("/codex/responses", PAYLOAD))
            .await
            .into_body()
            .into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), PREFIX);
        store.flush().await.unwrap();
        assert_eq!(live_ttft(), None);
        tokio::time::sleep(Duration::from_millis(30)).await;
        advance.notify_one();
        assert_eq!(body.next().await.unwrap().unwrap(), TOKEN_TAIL);
        store.flush().await.unwrap();
        let observed = live_ttft().expect("first token should be visible before the request ends");
        tokio::time::sleep(Duration::from_millis(30)).await;
        if !cancel {
            advance.notify_one();
            while let Some(chunk) = body.next().await {
                chunk.unwrap();
            }
        }
        drop(body);
        store.flush().await.unwrap();
        let (ttft, duration, outcome): (i64, i64, String) = f.db().query_row(
            "SELECT first_token_ms, finished_at_ms - started_at_ms, outcome FROM request_logs ORDER BY rowid DESC LIMIT 1",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(ttft, observed);
        assert!(
            ttft >= 25,
            "first token recorded during the preamble: {ttft}ms"
        );
        assert!(
            duration - ttft >= 25,
            "first token recorded at finish: {ttft}/{duration}ms"
        );
        assert_eq!(outcome, if cancel { "canceled" } else { "success" });
    }
}

#[tokio::test]
async fn retries_compressed_native_tool_with_same_bytes_and_query() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let calls = observed.clone();
    let mock = Router::new()
        .route(
            "/images/edits",
            post(move |r: Request| {
                let calls = calls.clone();
                async move {
                    let auth = r.headers()["authorization"].to_str().unwrap().to_owned();
                    assert_eq!(r.uri().query(), Some("scope=a%2Fb&scope=c"));
                    assert_eq!(r.headers()[header::CONTENT_ENCODING], "zstd");
                    assert!(!r.headers().contains_key("x-private"));
                    let body = to_bytes(r.into_body(), 1024).await.unwrap();
                    calls.lock().unwrap().push((auth.clone(), body));
                    if auth == "Bearer test-access" {
                        (StatusCode::UNAUTHORIZED, "expired").into_response()
                    } else {
                        (
                            StatusCode::CREATED,
                            [("x-tool", "kept"), ("content-type", "application/json")],
                            "{ \"ok\" : true }",
                        )
                            .into_response()
                    }
                }
            }),
        )
        .route(
            "/refresh",
            post(|| async {
                axum::Json(json!({"access_token":"new-access","refresh_token":"new-refresh"}))
            }),
        );
    let f = Fixture::new(mock, true, true, 1024).await;
    let wire = Bytes::from(zstd::encode_all(PAYLOAD.as_bytes(), 2).unwrap());
    let req = Request::post("/codex/images/edits?scope=a%2Fb&scope=c")
        .header("connection", "x-private, other")
        .header("x-private", "drop")
        .header("content-encoding", "zstd")
        .header("authorization", "Bearer untrusted-client")
        .body(Body::from(wire.clone()))
        .unwrap();
    let r = f.request(req).await;
    assert_eq!(r.status(), 201);
    assert_eq!(r.headers()["x-tool"], "kept");
    assert_eq!(bytes(r).await, "{ \"ok\" : true }");
    assert_eq!(
        *observed.lock().unwrap(),
        vec![
            ("Bearer test-access".into(), wire.clone()),
            ("Bearer new-access".into(), wire)
        ]
    );
}

#[tokio::test]
async fn only_inference_routes_create_rows_and_models_keep_raw_query() {
    let mock = Router::new().fallback(|r: Request| async move {
        assert_eq!(r.method(), Method::GET);
        assert_eq!(
            r.uri().path_and_query().unwrap().as_str(),
            "/models?x=a%2Fb&clien%74_version=0.166.0&x=h+j&client_version=custom"
        );
        (StatusCode::NOT_MODIFIED, [(header::ETAG, "fixture-etag")])
    });
    let f = Fixture::new(mock, true, true, 512).await;
    for (method, path, upgrade, status) in [
        ("GET", "/healthz", false, 200),
        ("POST", "/v1/responses", false, 401),
        ("GET", "/v1/responses", false, 405),
        ("GET", "/codex/responses", true, 426),
        ("POST", "/codex/unknown", false, 404),
        (
            "GET",
            "/codex/models?x=a%2Fb&clien%74_version&x=h+j&client_version=custom",
            false,
            304,
        ),
    ] {
        let mut req = Request::builder().method(method).uri(path);
        if upgrade {
            req = req.header("Upgrade", "websocket");
        }
        let r = f.request(req.body(Body::empty()).unwrap()).await;
        assert_eq!(r.status(), status);
        if status == 304 {
            assert_eq!(r.headers()[header::ETAG], "fixture-etag");
        }
        bytes(r).await;
    }
    assert_eq!(
        f.db()
            .query_row("SELECT count(*) FROM request_logs", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn invalid_or_oversized_requests_never_reach_upstream() {
    let mock = Router::new().fallback(|| async { StatusCode::IM_A_TEAPOT });
    let f = Fixture::new(mock, true, true, 128).await;
    for (path, encoding, body, status) in [
        ("/codex/responses", "br", vec![1], 415),
        (
            "/codex/images/edits",
            "zstd",
            zstd::encode_all(vec![b' '; 1000].as_slice(), 3).unwrap(),
            400,
        ),
        ("/v1/chat/completions", "", vec![b' '; 200], 413),
        ("/codex/responses", "gzip", vec![1, 2], 400),
        (
            "/codex/responses",
            "",
            b"{\"stream\":\"true\"}".to_vec(),
            400,
        ),
    ] {
        let mut req = post_to(path, body);
        if !encoding.is_empty() {
            req.headers_mut()
                .insert(header::CONTENT_ENCODING, encoding.parse().unwrap());
        }
        assert_eq!(f.request(req).await.status(), status);
    }
    let count: i64 = f
        .db()
        .query_row(
            "SELECT count(*) FROM request_logs WHERE outcome='failure'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 5);
    let off = Fixture::new(Router::new(), false, false, 128).await;
    assert_eq!(
        off.request(post_to("/codex/responses", "{}"))
            .await
            .status(),
        404
    );
}

#[tokio::test]
async fn canceled_stream_closes_upstream_and_finishes_sqlite_record() {
    use futures_util::StreamExt;
    let closed = Arc::new(tokio::sync::Notify::new());
    struct OnDrop(Arc<tokio::sync::Notify>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            self.0.notify_one()
        }
    }
    let observed = closed.clone();
    let mock = Router::new().route(
        "/responses",
        post(move || {
            let guard = OnDrop(observed.clone());
            async move {
                let stream = async_stream::stream! {
                    let _guard=guard;
                    yield Ok::<_,std::io::Error>(Bytes::from_static(b": keepalive\n\n"));
                    std::future::pending::<()>().await;
                };
                Response::new(Body::from_stream(stream))
            }
        }),
    );
    let f = Fixture::new(mock, true, true, 1024).await;
    let mut body = f
        .request(post_to("/codex/responses", PAYLOAD))
        .await
        .into_body()
        .into_data_stream();
    assert_eq!(body.next().await.unwrap().unwrap(), ": keepalive\n\n");
    drop(body);
    tokio::time::timeout(Duration::from_secs(2), closed.notified())
        .await
        .expect("local cancel must drop upstream stream");
    f.store.as_ref().unwrap().flush().await.unwrap();
    let outcome: String = f
        .db()
        .query_row("SELECT outcome FROM request_logs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(outcome, "canceled");
}

#[tokio::test]
async fn response_failures_preserve_upstream_401_and_terminal_error_payload() {
    let mock=Router::new().route("/responses",post(|r:Request|async move{
        if r.headers().contains_key("x-test-expired"){
            (StatusCode::UNAUTHORIZED,[("x-upstream","yes")]," original 401 ").into_response()
        } else {
            ([("content-type","text/event-stream")],"data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"usage\":{\"input_tokens\":23}},\"reason\":\"mock\"}\n\n").into_response()
        }
    })).route("/refresh",post(||async{StatusCode::BAD_REQUEST}));
    let f = Fixture::new(mock, true, true, 1024).await;
    let mut expired = post_to("/v1/responses", "{}");
    expired
        .headers_mut()
        .insert("x-test-expired", "yes".parse().unwrap());
    let denied = f.request(expired).await;
    assert_eq!(denied.status(), 401);
    assert_eq!(denied.headers()["x-upstream"], "yes");
    assert_eq!(bytes(denied).await, " original 401 ");
    let failed = f.request(post_to("/v1/responses", "{}")).await;
    assert_eq!(failed.status(), 502);
    let data: Value = serde_json::from_slice(&bytes(failed).await).unwrap();
    assert_eq!(data["error"]["upstream"]["reason"], "mock");
    let total: i64 = f
        .db()
        .query_row(
            "SELECT sum(input_tokens) FROM request_logs WHERE outcome='failure'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(total, 23);
}

/// Keep the HTTP connection open after sending the upstream terminal event.
/// The public API allows clients to finish at a protocol marker before EOF.
fn mock_terminal_stream() -> Router {
    Router::new().route(
        "/responses",
        post(|req: Request| async move {
            let event = match req.headers().get("x-fixture").and_then(|h| h.to_str().ok()) {
                Some("failed") => SSE
                    .replace("response.completed", "response.failed")
                    .replace("\"status\":\"completed\"", "\"status\":\"failed\""),
                Some("canceled") => {
                    SSE.replace("\"status\":\"completed\"", "\"status\":\"canceled\"")
                }
                _ => SSE.to_owned(),
            };
            let stream = async_stream::stream! {
                yield Ok::<_, std::io::Error>(Bytes::from(event));
                std::future::pending::<()>().await;
            };
            Response::new(Body::from_stream(stream))
        }),
    )
}
async fn stop_at_marker(response: Response, marker: &str) {
    use futures_util::StreamExt;
    let mut body = response.into_body().into_data_stream();
    let mut data = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(chunk) = body.next().await {
            data.extend_from_slice(&chunk.unwrap());
            if data.windows(marker.len()).any(|w| w == marker.as_bytes()) {
                return;
            }
        }
        panic!("stream ended before marker {marker}");
    })
    .await
    .unwrap();
    drop(body);
}
async fn assert_terminal_usage(f: &Fixture, outcome: &str, error: Option<&str>) {
    f.store.as_ref().unwrap().flush().await.unwrap();
    let recorded = f.db().query_row("SELECT model, input_tokens, cache_read_tokens, output_tokens, outcome, error_kind FROM request_logs ORDER BY rowid DESC LIMIT 1", [], |r| {
        Ok((r.get::<_,String>(0)?, r.get::<_,Option<i64>>(1)?, r.get::<_,Option<i64>>(2)?, r.get::<_,Option<i64>>(3)?, r.get::<_,String>(4)?, r.get::<_,Option<String>>(5)?))
    }).unwrap();
    assert_eq!(
        recorded,
        (
            "served-model".to_string(),
            Some(13),
            Some(0),
            Some(4),
            outcome.to_owned(),
            error.map(str::to_string)
        )
    );
}
#[tokio::test]
async fn transparent_terminal_event_survives_drop_before_http_eof() {
    let f = Fixture::new(mock_terminal_stream(), true, true, 4096).await;
    for (path, value, marker, outcome, error) in [
        (
            "/codex/responses",
            "ok",
            "response.completed",
            "success",
            None,
        ),
        ("/v1/responses", "ok", "response.completed", "success", None),
        (
            "/v1/responses",
            "failed",
            "response.failed",
            "failure",
            Some("upstream_terminal"),
        ),
        (
            "/codex/responses",
            "canceled",
            "response.completed",
            "canceled",
            Some("upstream_canceled"),
        ),
    ] {
        let mut req = post_to(path, PAYLOAD);
        req.headers_mut()
            .insert("x-fixture", value.parse().unwrap());
        stop_at_marker(f.request(req).await, marker).await;
        assert_terminal_usage(&f, outcome, error).await;
    }
}
#[tokio::test]
async fn chat_terminal_usage_survives_drop_at_finish_reason_or_before_it() {
    let f = Fixture::new(mock_terminal_stream(), false, true, 4096).await;
    for (marker, outcome, error) in [
        ("\"content\":\"Hello\"", "canceled", Some("client_canceled")),
        ("\"finish_reason\":\"stop\"", "success", None),
    ] {
        let req=post_to("/v1/chat/completions",json!({
            "model":"asked-model", "messages":[{"role":"user","content":"hello"}], "stream":true,
            "stream_options":{"include_usage":true}
        }).to_string());
        stop_at_marker(f.request(req).await, marker).await;
        assert_terminal_usage(&f, outcome, error).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn sqlite_write_lock_does_not_pause_health_or_an_open_sse_stream() {
    use futures_util::StreamExt;
    use std::task::Poll;

    let resume = Arc::new(tokio::sync::Notify::new());
    let upstream = Router::new().route(
        "/responses",
        post({
            let resume = resume.clone();
            move || {
                let resume = resume.clone();
                async move {
                    Body::from_stream(async_stream::stream! {
                        yield Ok::<_, std::io::Error>(Bytes::from_static(b": first\n\n"));
                        resume.notified().await;
                        yield Ok(Bytes::from_static(b": second\n\n"));
                    })
                }
            }
        }),
    );
    let fixture = Fixture::new(upstream, true, true, 1024).await;
    let mut open = fixture
        .request(post_to("/v1/responses", PAYLOAD))
        .await
        .into_body()
        .into_data_stream();
    assert_eq!(open.next().await.unwrap().unwrap(), ": first\n\n");

    let other_writer = fixture.db();
    other_writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut waiting = Box::pin(fixture.request(post_to("/v1/responses", PAYLOAD)));
    // Poll the new inference request until it queues its starting row.
    // A synchronous INSERT here would exhaust SQLite's busy timeout and fail.
    assert!(matches!(
        futures_util::poll!(waiting.as_mut()),
        Poll::Pending
    ));
    let health = Request::get("/healthz").body(Body::empty()).unwrap();
    assert_eq!(fixture.request(health).await.status(), StatusCode::OK);
    resume.notify_one();
    let frame = tokio::time::timeout(Duration::from_secs(1), open.next())
        .await
        .unwrap();
    assert_eq!(frame.unwrap().unwrap(), ": second\n\n");

    other_writer.execute_batch("ROLLBACK").unwrap();
    assert_eq!(waiting.await.status(), StatusCode::OK);
}
