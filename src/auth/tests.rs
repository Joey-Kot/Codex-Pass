use super::*;
use axum::{Json, Router, routing::post};
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::tempdir;

#[tokio::test]
async fn racing_refreshes_share_the_lock_and_preserve_custom_fields() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("auth.json");
    fs::write(&path, serde_json::to_vec(&json!({
        "auth_mode":"chatgpt",
        "tokens":{"access_token":"old","refresh_token":"test-refresh","account_id":"acct","nested":[17]},
        "last_refresh":"2000-01-01T00:00:00Z", "metadata":{"preserve":true}
    })).unwrap()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = Router::new().route("/oauth/token", post(move |Json(v): Json<Value>| {
        let count = count.clone();
        async move {
            assert_eq!(v, json!({"grant_type":"refresh_token","client_id":CLIENT_ID,"refresh_token":"test-refresh"}));
            count.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            Json(json!({"access_token":"rotated","refresh_token":"rotated-refresh","id_token":"test-id"}))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/oauth/token", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let load = || Pool::with_endpoint(std::slice::from_ref(&path), Client::new(), &url).unwrap();
    let (a, b) = (load(), load());
    let (proactive, rejected) = tokio::join!(a.ensure_fresh(0), b.refresh(0, "old"));
    assert_eq!(proactive.unwrap().token, "rotated");
    assert_eq!(rejected.unwrap().token, "rotated");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let updated = Tokens::read(&path).unwrap();
    assert_eq!(updated.root["metadata"]["preserve"], true);
    assert_eq!(updated.root["tokens"]["nested"], json!([17]));
    assert_eq!(updated.root["tokens"]["id_token"], "test-id");
    assert_eq!(updated.refresh, "rotated-refresh");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    server.abort();
}

#[tokio::test]
async fn dropping_the_caller_does_not_interrupt_a_token_rotation() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("auth.json");
    fs::write(
        &path,
        json!({"type":"codex","accessToken":"old","refreshToken":"test-refresh","accountId":"acct"})
            .to_string(),
    )
    .unwrap();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/oauth/token",
        post({
            let (started, release, calls) = (started.clone(), release.clone(), calls.clone());
            move || {
                let (started, release, calls) = (started.clone(), release.clone(), calls.clone());
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    release.notified().await;
                    Json(json!({"access_token":"rotated","refresh_token":"rotated-refresh"}))
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/oauth/token", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = Client::builder().no_proxy().build().unwrap();
    let pool = Pool::with_endpoint(std::slice::from_ref(&path), http, &url).unwrap();
    let waiting = tokio::spawn({
        let pool = pool.clone();
        async move { pool.refresh(0, "old").await }
    });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    waiting.abort();
    assert!(matches!(waiting.await, Err(error) if error.is_cancelled()));
    release.notify_one();

    let next = tokio::time::timeout(Duration::from_secs(5), pool.refresh(0, "old"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.token, "rotated");
    assert_eq!(Tokens::read(&path).unwrap().refresh, "rotated-refresh");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[test]
fn flattened_files_retain_all_present_aliases_and_reject_conflicts() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("flat.json");
    let mut root = json!({
        "type":"codex","accessToken":"one","access_token":"one","refreshToken":"two","refresh_token":"two",
        "chatgpt_account_id":"acct","keep":123
    });
    fs::write(&path, root.to_string()).unwrap();
    Tokens::read(&path)
        .unwrap()
        .persist(
            &path,
            serde_json::from_value(json!({"access_token":"a","refresh_token":"r"})).unwrap(),
        )
        .unwrap();
    let updated = Tokens::read(&path).unwrap();
    assert_eq!(updated.access, "a");
    assert_eq!(updated.refresh, "r");
    assert_eq!(updated.root["accessToken"], updated.root["access_token"]);
    assert_eq!(updated.root["refreshToken"], updated.root["refresh_token"]);
    assert_eq!(updated.root["keep"], 123);

    root["accessToken"] = json!("not-the-same");
    fs::write(&path, root.to_string()).unwrap();
    assert!(
        Tokens::read(&path)
            .err()
            .unwrap()
            .contains("conflicting values")
    );
    fs::write(&path, r#"{"data": "unknown"}"#).unwrap();
    assert!(
        Tokens::read(&path)
            .err()
            .unwrap()
            .contains("unknown format")
    );
}

#[test]
fn file_identity_and_cache_session_priority_survive_migration() {
    let dir = tempdir().unwrap();
    let paths: Vec<_> = ["a", "alias", "b", "c"]
        .iter()
        .map(|p| dir.path().join(p))
        .collect();
    let data = include_bytes!("../../testdata/mock_auth.json");
    fs::write(&paths[0], data).unwrap();
    fs::hard_link(&paths[0], &paths[1]).unwrap();
    fs::write(&paths[2], data).unwrap();
    fs::write(&paths[3], data).unwrap();
    let pool = Pool::load(&paths, Client::new()).unwrap();
    assert_eq!(pool.len(), 3);
    assert_eq!(pool.path(0), paths[0]);
    assert_eq!(pool.path(1), paths[2]);
    assert_eq!(pool.select("", ""), 0);
    assert_eq!(
        pool.select("cache-key", "x"),
        pool.select("cache-key", "changed")
    );
    assert_eq!(pool.select("abc", "x"), 1);
    assert_eq!(pool.select("", "y"), 2);
}

#[test]
fn jwt_expiry_takes_precedence_over_last_refresh() {
    let now = Utc::now();
    let payload = URL_SAFE_NO_PAD.encode(json!({"exp":now.timestamp()+301}).to_string());
    let tokens = Tokens {
        format: "official",
        root: json!({"last_refresh":"2000-01-01T00:00:00Z"}),
        access: format!("header.{payload}.signature"),
        refresh: "r".into(),
        account_id: "a".into(),
    };
    assert!(!tokens.needs_refresh(now));
    assert!(tokens.needs_refresh(now + chrono::Duration::seconds(1)));
}
