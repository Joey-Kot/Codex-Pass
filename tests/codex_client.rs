//! Opt-in checks against an installed Codex client and an isolated mock upstream.
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use codex_pass::{auth::Pool, proxy, report::Store};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
    task::JoinHandle,
    time::timeout,
};

const MODEL: &str = "gpt-6.1-terra";
const LOCAL_KEY: &str = "sk-local-secret";
const IMAGE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
const DEAD_PROXY: &str = "http://127.0.0.1:1";
const WAIT: Duration = Duration::from_secs(30);

struct Codex {
    bin: PathBuf,
    home: TempDir,
}

impl Codex {
    fn new() -> Result<Self> {
        let bin = std::env::var_os("CODEX_PASS_TEST_CODEX_BIN")
            .context("set CODEX_PASS_TEST_CODEX_BIN to the installed Codex executable")?;
        Ok(Self {
            bin: std::fs::canonicalize(bin)?,
            home: tempfile::tempdir()?,
        })
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.bin);
        command
            .args(args)
            .current_dir(self.home.path())
            .env("CODEX_HOME", self.home.path())
            .env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .env_remove("CODEX_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("OPENAI_BASE_URL")
            .env("CODEX_PASS_TEST_API_KEY", LOCAL_KEY)
            .env("NO_PROXY", "localhost,127.0.0.1")
            .env("no_proxy", "localhost,127.0.0.1")
            .kill_on_drop(true);
        for name in [
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
        ] {
            command.env(name, DEAD_PROXY);
        }
        command
    }

    async fn output(&self, args: &[&str]) -> Result<Vec<u8>> {
        let output = timeout(WAIT, self.command(args).output()).await??;
        ensure!(
            output.status.success(),
            "codex {args:?}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    }

    fn write(&self, name: &str, data: impl AsRef<[u8]>) -> Result<()> {
        Ok(std::fs::write(self.home.path().join(name), data)?)
    }
}

struct Server {
    url: String,
    task: JoinHandle<()>,
}

impl Server {
    async fn start(router: Router) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let url = format!("http://{}", listener.local_addr()?);
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Ok(Self { url, task })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Mock {
    catalog: Value,
    calls: Mutex<Vec<String>>,
    with_tools: bool,
    image_path: PathBuf,
}

fn event(kind: &str, mut value: Value) -> String {
    value["type"] = json!(kind);
    format!("event: {kind}\ndata: {value}\n\n")
}

impl Mock {
    fn handle(
        &self,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> Result<Response> {
        ensure!(
            headers.get("authorization").and_then(|v| v.to_str().ok())
                == Some("Bearer test-access")
        );
        ensure!(
            headers
                .get("chatgpt-account-id")
                .and_then(|v| v.to_str().ok())
                == Some("test-account")
        );
        let path = uri.path();
        let occurrence = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(path.to_owned());
            calls.iter().filter(|call| *call == path).count()
        };
        if path == "/models" {
            ensure!(method == Method::GET);
            ensure!(uri.query().unwrap_or_default().split('&').any(|p| {
                p.strip_prefix("client_version=")
                    .is_some_and(|v| !v.is_empty())
            }));
            return Ok(Json(self.catalog.clone()).into_response());
        }
        ensure!(method == Method::POST);
        if path == "/responses" {
            ensure!(
                headers
                    .get("content-encoding")
                    .and_then(|v| v.to_str().ok())
                    == Some("zstd")
            );
            let decoded = zstd::decode_all(body.as_ref())?;
            let request: Value = serde_json::from_slice(&decoded)?;
            ensure!(request["model"] == MODEL && request["stream"] == true);
            let id = format!("resp_{occurrence}");
            let mut sse = event("response.created", json!({"response":{"id":id}}));
            if self.with_tools && occurrence == 1 {
                for (id, namespace, name, args) in [
                    (
                        "search",
                        "web",
                        "run",
                        json!({"search_query":[{"q":"fixture"}]}),
                    ),
                    (
                        "generate",
                        "image_gen",
                        "imagegen",
                        json!({"prompt":"fixture image","transparent_background":false}),
                    ),
                    (
                        "edit",
                        "image_gen",
                        "imagegen",
                        json!({"prompt":"fixture edit","referenced_image_paths":[self.image_path]}),
                    ),
                ] {
                    sse += &event(
                        "response.output_item.done",
                        json!({"item":{"type":"function_call","call_id":id,"namespace":namespace,"name":name,"arguments":args.to_string()}}),
                    );
                }
            } else if self.with_tools {
                let text = String::from_utf8(decoded)?;
                ensure!(text.contains("search result") && text.contains("data:image/png;base64,"));
            }
            sse += &event(
                "response.completed",
                json!({"response":{"id":id,"model":MODEL,"status":"completed","output":[],"usage":{"input_tokens":13,"input_tokens_details":{"cached_tokens":5},"output_tokens":7,"total_tokens":20}}}),
            );
            return Ok(Response::builder()
                .header("content-type", "text/event-stream")
                .body(Body::from(sse))?);
        }

        ensure!(self.with_tools);
        ensure!(headers.get("accept").and_then(|v| v.to_str().ok()) == Some("application/json"));
        let request: Value = serde_json::from_slice(&body)?;
        match path {
            "/alpha/search" => {
                ensure!(request["commands"]["search_query"].is_array());
                Ok(Json(json!({"encrypted_output":"opaque","output":"search result","results":[{"type":"text_result","ref_id":"turn0search0","url":"https://example.invalid"}]})).into_response())
            }
            "/images/generations" | "/images/edits" => {
                ensure!(request["model"] == "gpt-image-2");
                if path == "/images/edits" {
                    ensure!(
                        request["images"]
                            .to_string()
                            .contains("data:image/png;base64,")
                    );
                }
                let reply = json!({"created":1,"background":"opaque","data":[{"b64_json":IMAGE,"generation_id":"gen-test"}],"usage":{"input_tokens":17,"output_tokens":20,"total_tokens":37}});
                Ok((
                    [("x-codex-imagegen-request-id", "client-fixture")],
                    Json(reply),
                )
                    .into_response())
            }
            _ => bail!("unexpected path {path}"),
        }
    }
}

async fn mock_request(
    State(mock): State<Arc<Mock>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    mock.handle(method, uri, headers, body)
        .unwrap_or_else(|error| {
            eprintln!("mock upstream: {error}");
            (StatusCode::BAD_REQUEST, error.to_string()).into_response()
        })
}

struct Fixture {
    client: Codex,
    _upstream: Server,
    proxy: Server,
    mock: Arc<Mock>,
    db_dir: PathBuf,
}

impl Fixture {
    async fn new(with_tools: bool) -> Result<Self> {
        let client = Codex::new()?;
        let bundled: Value =
            serde_json::from_slice(&client.output(&["debug", "models", "--bundled"]).await?)?;
        let mut model = bundled["models"][0].clone();
        ensure!(model.is_object(), "Codex produced no bundled models");
        model["slug"] = json!(MODEL);
        model["display_name"] = json!("GPT-6.1 Terra");
        model["visibility"] = json!("list");
        if with_tools {
            model["web_search_tool_type"] = json!("text_and_image");
        }
        let image_path = client.home.path().join("reference.png");
        std::fs::write(&image_path, STANDARD.decode(IMAGE)?)?;
        let mock = Arc::new(Mock {
            catalog: json!({"models":[model]}),
            calls: Mutex::default(),
            image_path,
            with_tools,
        });
        let upstream = Server::start(
            Router::new()
                .fallback(mock_request)
                .with_state(mock.clone()),
        )
        .await?;
        client.write(
            "proxy-auth.json",
            include_bytes!("../testdata/mock_auth.json"),
        )?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let auth_file = client.home.path().join("proxy-auth.json");
        let pool = Pool::with_endpoint(
            &[auth_file],
            http.clone(),
            &format!("{}/refresh", upstream.url),
        )
        .map_err(|err| anyhow!(err))?;
        let db_dir = client.home.path().join("usage");
        let proxy = Server::start(proxy::router(proxy::Config {
            keys: vec![LOCAL_KEY.to_owned()],
            codex: true,
            pool,
            client: http,
            max_body: 128 << 20,
            timeout: WAIT,
            debug: None,
            store: Some(Store::open(&db_dir)?),
            upstream: upstream.url.clone(),
        })?)
        .await?;
        Ok(Self {
            client,
            _upstream: upstream,
            proxy,
            mock,
            db_dir,
        })
    }

    async fn native(&self) -> Result<()> {
        let claims = json!({"exp":4102444800u64,"email":"fixture@example.invalid","https://api.openai.com/auth":{"chatgpt_account_id":"client-fixture","chatgpt_plan_type":"plus"}});
        let jwt = format!(
            "eyJhbGciOiJub25lIn0.{}.fake",
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        self.client.write("auth.json", json!({"auth_mode":"chatgpt","tokens":{"id_token":jwt,"access_token":jwt,"refresh_token":"fixture-refresh","account_id":"client-fixture"},"last_refresh":"2099-01-01T00:00:00Z"}).to_string())?;
        let tools = self.mock.with_tools;
        let mode = if tools { "live" } else { "disabled" };
        let base = &self.proxy.url;
        self.client.write(
            "config.toml",
            format!(
                r#"model_provider = "openai"
model = "{MODEL}"
openai_base_url = "{base}/codex"
cli_auth_credentials_store = "file"
web_search = "{mode}"
[features]
apps = false
plugins = false
code_mode = false
use_agent_identity = false
enable_request_compression = true
api_key_model_discovery = false
standalone_web_search = {tools}
image_generation = true
"#
            ),
        )?;
        let output = self
            .client
            .output(&[
                "exec",
                "--skip-git-repo-check",
                "--ephemeral",
                "--json",
                "Reply with OK.",
            ])
            .await?;
        let events = std::str::from_utf8(&output)?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        ensure!(
            events.iter().any(|e| e["type"] == "turn.completed"),
            "turn incomplete: {events:?}"
        );
        let expected_rows = if tools { 5 } else { 1 };
        {
            let calls = self.mock.calls.lock().unwrap();
            let count = |path: &str| calls.iter().filter(|p| *p == path).count();
            ensure!(count("/models") > 0);
            ensure!(count("/responses") == if tools { 2 } else { 1 });
            for path in ["/alpha/search", "/images/generations", "/images/edits"] {
                ensure!(
                    count(path) == usize::from(tools),
                    "unexpected calls: {calls:?}"
                );
            }
        }
        check_accounting(&self.db_dir, expected_rows).await
    }
}

async fn check_accounting(dir: &Path, expected: i64) -> Result<()> {
    let db = rusqlite::Connection::open(dir.join("codex-pass.sqlite"))?;
    timeout(Duration::from_secs(3), async {
        loop {
            let (rows, successes): (i64, i64) = db.query_row("SELECT COUNT(*), COUNT(CASE WHEN outcome = 'success' THEN 1 END) FROM request_logs", [], |row| Ok((row.get(0)?,row.get(1)?)))?;
            if (rows, successes) == (expected, expected) { return Ok::<_, rusqlite::Error>(()); }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.context("usage log did not record all completed requests")??;
    Ok(())
}

#[tokio::test]
#[ignore = "requires an installed Codex client"]
async fn builtin_responses() -> Result<()> {
    Fixture::new(false).await?.native().await
}

#[tokio::test]
#[ignore = "requires an installed Codex client with standalone tools"]
async fn builtin_standalone_tools() -> Result<()> {
    Fixture::new(true).await?.native().await
}

#[tokio::test]
#[ignore = "requires an installed Codex client"]
async fn custom_provider_model_discovery() -> Result<()> {
    let fixture = Fixture::new(false).await?;
    let base = &fixture.proxy.url;
    fixture.client.write(
        "config.toml",
        format!(
            r#"model_provider = "codex_pass"
[features]
api_key_model_discovery = true
[model_providers.codex_pass]
name = "Codex Pass"
base_url = "{base}/v1"
wire_api = "responses"
env_key = "CODEX_PASS_TEST_API_KEY"
model_catalog_url = "{base}/v1/models"
"#
        ),
    )?;
    let actual: Value =
        serde_json::from_slice(&fixture.client.output(&["debug", "models"]).await?)?;
    ensure!(
        actual["models"]
            .as_array()
            .is_some_and(|models| models.len() == 1 && models[0]["slug"] == MODEL)
    );
    ensure!(
        fixture
            .mock
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == "/models")
    );
    check_desktop_picker(&fixture.client).await?;
    check_accounting(&fixture.db_dir, 0).await
}

async fn check_desktop_picker(client: &Codex) -> Result<()> {
    let mut child = client
        .command(&["app-server", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    timeout(WAIT, async {
        for request in [
            json!({"id":0,"method":"initialize","params":{"clientInfo":{"name":"codex-pass-test","version":"1.0.0"},"capabilities":{"experimentalApi":true}}}),
            json!({"method":"initialized"}),
            json!({"id":1,"method":"experimentalFeature/enablement/set","params":{"enablement":{"api_key_model_discovery":false}}}),
            json!({"id":2,"method":"model/list","params":{"includeHidden":false}}),
        ] {
            stdin.write_all(format!("{request}\n").as_bytes()).await?;
            let Some(id) = request["id"].as_i64() else { continue };
            loop {
                let line = lines.next_line().await?.context("app-server closed before responding")?;
                let reply: Value = serde_json::from_str(&line)?;
                if reply["id"].as_i64() != Some(id) { continue; }
                ensure!(reply["error"].is_null(), "app-server RPC: {reply}");
                if id == 2 {
                    let data = reply["result"]["data"].as_array().context("model/list missing data")?;
                    ensure!(data.len() == 1 && data[0]["model"] == MODEL && data[0]["hidden"] != true);
                }
                break;
            }
        }
        Ok::<_,anyhow::Error>(())
    }).await??;
    child.kill().await?;
    Ok(())
}
