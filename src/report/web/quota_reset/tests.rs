use super::super::{OverviewSettings, quota::QuotaSource, router_with_overview};
use crate::auth::Pool;
use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use chrono::{Duration, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tower::ServiceExt;

#[derive(Default)]
struct Upstream {
    expired: AtomicBool,
    consumes: AtomicUsize,
}

async fn usage(State(api): State<Arc<Upstream>>) -> Json<Value> {
    let used = if api.consumes.load(Ordering::SeqCst) == 0 {
        32.75
    } else {
        0.0
    };
    Json(json!({"rate_limit": {"secondary_window": {
        "used_percent": used,
        "limit_window_seconds": 604800,
        "reset_at": (Utc::now() + Duration::hours(84)).timestamp()
    }}}))
}

async fn credits(State(api): State<Arc<Upstream>>, headers: HeaderMap) -> impl IntoResponse {
    if headers["chatgpt-account-id"] == "first" {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if api.consumes.load(Ordering::SeqCst) > 0 {
        return Json(json!({"available_count":0,"credits":[]})).into_response();
    }
    let hours = if api.expired.load(Ordering::SeqCst) {
        -1
    } else {
        1
    };
    Json(json!({"available_count":2,"credits":[{
        "id":"upstream-credit-id","status":"available","title":"Test <credit>",
        "expires_at": Utc::now() + Duration::hours(hours), "is_supported_by_plan": true
    }]}))
    .into_response()
}

async fn consume(
    State(api): State<Arc<Upstream>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert_eq!(headers["chatgpt-account-id"], "second");
    assert_eq!(body["credit_id"], "upstream-credit-id");
    api.consumes.fetch_add(1, Ordering::SeqCst);
    Json(json!({"code":"reset","windows_reset":2}))
}

struct Fixture {
    web: Router,
    upstream: Arc<Upstream>,
    _dir: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new() -> Self {
        let upstream = Arc::new(Upstream::default());
        let mock = Router::new()
            .route("/wham/usage", get(usage))
            .route("/wham/rate-limit-reset-credits", get(credits))
            .route("/wham/rate-limit-reset-credits/consume", post(consume))
            .with_state(upstream.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let paths = ["first", "second"].map(|id| {
            let path = dir.path().join(id);
            std::fs::write(&path,json!({"type":"codex","accessToken":"test-access","refreshToken":"test-refresh","accountId":id}).to_string()).unwrap();
            path
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let pool = Pool::with_endpoint(&paths, http.clone(), &format!("{base}oauth")).unwrap();
        let quota = QuotaSource::with_base(pool, http, base.parse().unwrap());
        let web = router_with_overview(
            None,
            Some("localhost:8888"),
            OverviewSettings {
                quota: Some(Arc::new(quota)),
                ..Default::default()
            },
        );
        Self {
            web,
            upstream,
            _dir: dir,
            server,
        }
    }

    async fn request(
        &self,
        request: axum::http::request::Builder,
        body: Body,
    ) -> (StatusCode, String) {
        let request = request
            .header(header::HOST, "localhost:8888")
            .body(body)
            .unwrap();
        let response = self.web.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        (parts.status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    async fn page(&self) -> String {
        let (status, html) = self
            .request(Request::builder().uri("/quota-reset"), Body::empty())
            .await;
        assert_eq!(status, StatusCode::OK);
        html
    }

    async fn redeem(&self, ticket: &str, origin: &str, action: bool) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri("/quota-reset/redeem")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, origin);
        if action {
            request = request.header("X-Quota-Action", "1");
        }
        let (status, raw) = self
            .request(request, Body::from(json!({"token":ticket}).to_string()))
            .await;
        (status, serde_json::from_str(&raw).unwrap())
    }
}

fn ticket(page: &str) -> &str {
    page.split_once("data-ticket=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
}

const ORIGIN: &str = "http://localhost:8888";

#[test]
fn redemption_checks_browser_origin_behind_reverse_proxies() {
    let uri = "/quota-reset/redeem".parse().unwrap();
    for (origin, site, expected) in [
        (Some("https://dashboard.example"), Some("same-origin"), true),
        (Some(ORIGIN), Some("same-site"), false),
        (Some(ORIGIN), Some("cross-site"), false),
        (Some("null"), Some("same-origin"), false),
        (Some(""), Some("same-origin"), false),
        (None, Some("same-origin"), false),
        (Some("https://dashboard.example"), None, false),
        (Some(ORIGIN), None, true),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "localhost:8888".parse().unwrap());
        headers.insert("x-quota-action", "1".parse().unwrap());
        if let Some(origin) = origin {
            headers.insert(header::ORIGIN, origin.parse().unwrap());
        }
        if let Some(site) = site {
            headers.insert("sec-fetch-site", site.parse().unwrap());
        }
        assert_eq!(
            super::same_origin_action(&headers, &uri),
            expected,
            "{origin:?} {site:?}"
        );
    }
}

#[tokio::test]
async fn quota_page_reads_upstream_and_only_confirmed_same_origin_posts_consume_once() {
    let app = Fixture::new().await;
    let first_tab = app.page().await;
    let second_tab = app.page().await;
    for label in [
        "32.75%",
        "67.25%",
        "Week elapsed",
        "50.00%",
        "Test &lt;credit&gt;",
        "Reset credits unavailable.",
        "Some credit details are unavailable.",
    ] {
        assert!(first_tab.contains(label), "missing {label}");
    }
    for secret in ["upstream-credit-id", "test-access", "test-refresh"] {
        assert!(!first_tab.contains(secret));
    }
    let (method, _) = app
        .request(Request::builder().uri("/quota-reset/redeem"), Body::empty())
        .await;
    assert_eq!(method, StatusCode::METHOD_NOT_ALLOWED);
    let selected = ticket(&first_tab);
    assert_eq!(
        app.redeem(selected, "https://unrelated.example", true)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.redeem(selected, ORIGIN, false).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(app.upstream.consumes.load(Ordering::SeqCst), 0);

    let (first, second) = tokio::join!(
        app.redeem(selected, ORIGIN, true),
        app.redeem(ticket(&second_tab), ORIGIN, true)
    );
    let successes: Vec<_> = [first, second]
        .into_iter()
        .filter(|(_, result)| result["code"] == "reset")
        .collect();
    assert_eq!(successes.len(), 1);
    assert_eq!(successes[0].0, StatusCode::OK);
    assert_eq!(successes[0].1["windows_reset"], 2);
    assert_ne!(app.redeem(selected, ORIGIN, true).await.1["code"], "reset");
    assert_eq!(app.upstream.consumes.load(Ordering::SeqCst), 1);
    let updated = app.page().await;
    assert!(updated.contains("100.00%") && !updated.contains("data-ticket=\""));
    assert!(!updated.contains("67.25%"));
}

#[tokio::test]
async fn expired_credit_is_rechecked_after_the_dialog_has_opened() {
    let app = Fixture::new().await;
    let page = app.page().await;
    app.upstream.expired.store(true, Ordering::SeqCst);
    let (_, result) = app.redeem(ticket(&page), ORIGIN, true).await;
    assert_eq!(result["code"], "unavailable");
    assert_eq!(app.upstream.consumes.load(Ordering::SeqCst), 0);
}
