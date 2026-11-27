use super::*;
use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::task::JoinHandle;

struct Fixture {
    api: AccountApi,
    _dir: tempfile::TempDir,
    server: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new(app: Router, names: &[&str]) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = names.iter().map(|name| {
            let path = dir.path().join(format!("{name}.json"));
            fs::write(&path,json!({"type":"codex","accessToken":format!("{name}-access"),"refreshToken":"test-refresh", "accountId":name}).to_string()).unwrap();
            path
        }).collect();
        let http = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .build()
            .unwrap();
        let pool =
            Pool::with_endpoint(&paths, http.clone(), &format!("{base}oauth/token")).unwrap();
        let mut api = AccountApi::new(pool, http);
        api.base = base.parse().unwrap();
        Self {
            api,
            _dir: dir,
            server,
        }
    }

    async fn call(&self, cmd: &str, num: usize, input: &str) -> (Result<i32>, String, String) {
        let (mut stdout, mut stderr) = (vec![], vec![]);
        let result = execute(
            &self.api,
            cmd,
            num,
            "0.17 custom",
            &mut input.as_bytes(),
            &mut stdout,
            &mut stderr,
        )
        .await;
        (
            result,
            String::from_utf8(stdout).unwrap(),
            String::from_utf8(stderr).unwrap(),
        )
    }
}

#[tokio::test]
async fn account_request_deadlines_do_not_wrap_oauth_refresh() {
    let timeout = Duration::from_millis(250);
    let app = Router::new()
        .route(
            "/wham/usage",
            get(|headers: HeaderMap| async move {
                if headers["authorization"] == "Bearer a-access" {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                assert_eq!(headers["authorization"], "Bearer rotated");
                Json(json!({"plan_type":"plus"})).into_response()
            }),
        )
        .route(
            "/oauth/token",
            post(move || async move {
                tokio::time::sleep(timeout * 2).await;
                Json(json!({"access_token":"rotated","refresh_token":"rotated-refresh"}))
            }),
        )
        .route(
            "/wham/rate-limit-reset-credits",
            get(std::future::pending::<Json<Value>>),
        );
    let fixture = Fixture::new(app, &["a"]).await;
    let mut api = AccountApi::new(fixture.api.pool.clone(), fixture.api.http.clone())
        .with_request_timeout(timeout);
    api.base = fixture.api.base.clone();

    let usage = api.usage(0).await.unwrap();
    assert_eq!(usage.plan_type.as_deref(), Some("plus"));
    let auth: Value = serde_json::from_slice(&fs::read(fixture.api.pool.path(0)).unwrap()).unwrap();
    assert_eq!(auth["refreshToken"], "rotated-refresh");
    let error = tokio::time::timeout(Duration::from_secs(5), api.credits(0))
        .await
        .unwrap()
        .err()
        .unwrap();
    assert!(error.downcast_ref::<reqwest::Error>().unwrap().is_timeout());
}

#[tokio::test]
async fn redemption_requires_confirmation_and_reuses_the_id_on_401() {
    const RESET: &str = "/wham/rate-limit-reset-credits";
    let posts = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route(
            RESET,
            get(|| async {
                Json(json!({"available_count":2,"credits":[
                    {"id":"second","status":"available","granted_at":"2030-02-01T00:00:00Z"},
                    {"id":"first","status":"available","granted_at":"2030-01-01T00:00:00Z"},
                    {"id":"old","status":"redeemed"}
                ]}))
            }),
        )
        .route(
            &format!("{RESET}/consume"),
            post(
                |State(posts): State<Arc<Mutex<Vec<Value>>>>,
                 h: HeaderMap,
                 Json(body): Json<Value>| async move {
                    assert_eq!(h["chatgpt-account-id"], "b");
                    assert_eq!(body["credit_id"], "second");
                    assert!(
                        uuid::Uuid::parse_str(body["redeem_request_id"].as_str().unwrap()).is_ok()
                    );
                    posts.lock().unwrap().push(body);
                    if h["authorization"] == "Bearer b-access" {
                        StatusCode::UNAUTHORIZED.into_response()
                    } else {
                        assert_eq!(h["authorization"], "Bearer rotated");
                        Json(json!({"code":"reset","windows_reset":2})).into_response()
                    }
                },
            ),
        )
        .route(
            "/oauth/token",
            post(|| async { Json(json!({"access_token":"rotated"})) }),
        )
        .route(
            "/wham/usage",
            get(|| async {
                Json(json!({"plan_type":"plus","rate_limit":{
                    "primary_window":{"limit_window_seconds":3600,"used_percent":82},
                    "secondary_window":{"limit_window_seconds":604800,"used_percent":12.5}
                }}))
            }),
        )
        .with_state(posts.clone());
    let fixture = Fixture::new(app, &["a", "b"]).await;
    let (result, out, _) = fixture.call("reset", 0, "").await;
    assert_eq!(result.unwrap(), 0);
    assert!(out.contains("4 available"));
    for answer in ["", "yes\ny\n", "y", "\n"] {
        let (result, out, _) = fixture.call("reset", 4, answer).await;
        assert_eq!(result.unwrap(), 0);
        assert!(out.contains("Reset canceled."));
    }
    assert!(posts.lock().unwrap().is_empty());
    let (result, out, err) = fixture.call("reset", 4, " Y \r\n").await;
    assert_eq!(result.unwrap(), 0);
    assert!(err.is_empty());
    for fragment in [
        "AUTH_FILE b.json",
        "reset 4 redeemed (2 windows reset)",
        "Weekly quota (plus)",
        "12.5%",
        "87.5%",
    ] {
        assert!(out.contains(fragment), "{out}");
    }
    assert!(!out.contains("82%"));
    let requests = posts.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0], requests[1]);
}

#[tokio::test]
async fn incomplete_credit_list_disables_numbers_for_all_accounts() {
    let app = Router::new().route(
        "/wham/rate-limit-reset-credits",
        get(|h: HeaderMap| async move {
            if h["chatgpt-account-id"] == "a" {
                Json(json!({"available_count":1,"credits":null}))
            } else {
                Json(json!({"available_count":1,"credits":[{"id":"b1","status":"available"}]}))
            }
        }),
    );
    let fixture = Fixture::new(app, &["a", "b"]).await;
    let (result, out, _) = fixture.call("reset", 0, "").await;
    assert_eq!(result.unwrap(), 0);
    assert!(out.contains("2 available"));
    assert!(out.contains("| - |"));
    assert!(out.contains("complete credit details for a.json"));
    let (result, out, _) = fixture.call("reset", 1, "y\n").await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("incomplete for a.json")
    );
    assert!(out.is_empty());
}

#[tokio::test]
async fn models_uses_encoded_version_and_distinguishes_the_two_catalogs() {
    let app = Router::new().route("/codex/models",get(|Query(query): Query<HashMap<String,String>>| async move {
        assert_eq!(query["client_version"],"0.17 custom");
        Json(json!({"models":[{"slug":"code","display_name":"Codex","visibility":"list"}]}))
    })).route("/models",get(|| async {
        Json(json!({"models":[{"slug":"chat-a","title":"Chat A"},{"slug":"chat-b","enabled_tools":[]},{"slug":"chat-c","enabled_tools":["image_gen_tool_enabled"]}]}))
    }));
    let fixture = Fixture::new(app, &["a"]).await;
    let (result, out, err) = fixture.call("models", 0, "").await;
    assert_eq!(result.unwrap(), 0);
    assert!(err.is_empty());
    for fragment in [
        "Codex models (client version 0.17 custom)",
        "ChatGPT models (ChatGPT catalog)",
        "code",
        "chat-a",
        "yes",
        "no",
        "account access unverified",
    ] {
        assert!(out.contains(fragment));
    }
}
