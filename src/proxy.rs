//! Routing and forwarding for the compatibility and native Codex APIs.
mod audit;
mod images;
mod inspection;
mod realtime;
mod realtime_call;
mod response;
mod transcription;
mod transport;

use crate::{
    auth::{Pool, Snapshot},
    debug::{self, Logger},
    protocol,
    report::Store,
};
use audit::Audit;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Request, State, multipart::MultipartError},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::Response,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, io::Read, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use transport::Upstream;

pub const UPSTREAM: &str = "https://chatgpt.com/backend-api/codex";
const MAX_AGGREGATE: usize = 64 << 20;
const MAX_AUTH_ERROR: usize = 4 << 20;
pub struct Config {
    pub keys: Vec<String>,
    pub codex: bool,
    pub pool: Pool,
    pub client: reqwest::Client,
    pub max_body: usize,
    pub timeout: Duration,
    pub debug: Option<Logger>,
    pub store: Option<Store>,
    pub upstream: String,
}
struct Server {
    config: Config,
    keys: Vec<[u8; 32]>,
    realtime_client: reqwest::Client,
}
impl Server {
    fn chatgpt_backend(&self) -> &str {
        let base = self.config.upstream.trim_end_matches('/');
        base.strip_suffix("/codex").unwrap_or(base)
    }
}
pub fn router(mut config: Config) -> anyhow::Result<Router> {
    anyhow::ensure!(
        !config.keys.is_empty(),
        "proxy requires at least one API key"
    );
    let keys = std::mem::take(&mut config.keys)
        .into_iter()
        .map(|key| {
            anyhow::ensure!(!key.trim().is_empty(), "proxy API keys must be non-empty");
            Ok(Sha256::digest(key.trim().as_bytes()).into())
        })
        .collect::<anyhow::Result<_>>()?;
    if config.max_body == 0 {
        config.max_body = 128 << 20;
    }
    if config.upstream.is_empty() {
        config.upstream = UPSTREAM.to_string();
    }
    let realtime_client = reqwest::Client::builder()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(30))
        .build()?;
    Ok(Router::new()
        .fallback(dispatch)
        .layer(DefaultBodyLimit::max(config.max_body))
        .with_state(Arc::new(Server {
            config,
            keys,
            realtime_client,
        })))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Endpoint {
    Health,
    Models,
    Responses,
    Chat,
    Transcription,
    Realtime,
    RealtimeCall,
    Image(images::Operation),
    Tool(&'static str),
}
impl Endpoint {
    fn parse(path: &str) -> Option<(Self, bool)> {
        if path == "/healthz" {
            return Some((Self::Health, false));
        }
        let (path, native) = path
            .strip_prefix("/v1/")
            .map(|p| (p, false))
            .or_else(|| path.strip_prefix("/codex/").map(|p| (p, true)))?;
        let value = match path {
            "models" => Self::Models,
            "responses" => Self::Responses,
            "chat/completions" if !native => Self::Chat,
            "audio/transcriptions" if !native => Self::Transcription,
            "realtime" if !native => Self::Realtime,
            "realtime/calls" if !native => Self::RealtimeCall,
            "alpha/search" => Self::Tool("alpha/search"),
            _ => Self::Image(images::Operation::from_path(path)?),
        };
        Some((value, native))
    }
    fn method(self) -> Method {
        if matches!(self, Self::Models | Self::Health | Self::Realtime) {
            Method::GET
        } else {
            Method::POST
        }
    }
    fn target(self) -> &'static str {
        match self {
            Self::Models => "models",
            Self::Transcription => "audio/transcriptions",
            Self::Realtime => "realtime",
            Self::RealtimeCall => "realtime/calls",
            Self::Image(operation) => operation.path(),
            Self::Tool(path) => path,
            _ => "responses",
        }
    }
    fn label(self, native: bool) -> String {
        if self == Self::Chat {
            "chat_completions".into()
        } else if native {
            format!("codex/{}", self.target())
        } else {
            self.target().to_owned()
        }
    }
}

async fn dispatch(State(server): State<Arc<Server>>, request: Request) -> Response {
    let path = request.uri().path();
    let Some((route, native)) = Endpoint::parse(path) else {
        return error(StatusCode::NOT_FOUND, "not found");
    };
    if native && !server.config.codex {
        return error(StatusCode::NOT_FOUND, "not found");
    }
    if native
        && route == Endpoint::Responses
        && request.method() == Method::GET
        && header_text(request.headers(), "upgrade").eq_ignore_ascii_case("websocket")
    {
        return error(StatusCode::UPGRADE_REQUIRED, "use HTTP POST with SSE");
    }
    let method = route.method();
    if request.method() != method {
        let mut r = error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        r.headers_mut()
            .insert(header::ALLOW, method.as_str().parse().unwrap());
        return r;
    }
    if route == Endpoint::Health {
        return response::json(StatusCode::OK, Bytes::from_static(b"{\"status\":\"ok\"}\n"));
    }
    let headers = request.headers();
    let authorized = native
        || authorized(&server.keys, header_text(headers, "authorization"))
        || (route == Endpoint::Realtime
            && !headers.contains_key(header::AUTHORIZATION)
            && realtime::authorized_protocol(&server.keys, headers));
    if !authorized {
        let mut r = error(StatusCode::UNAUTHORIZED, "invalid API key");
        r.headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return r;
    }
    let realtime_mode = if route == Endpoint::Realtime {
        let Some(mode) = realtime::Mode::parse(request.uri().query()) else {
            return error(
                StatusCode::BAD_REQUEST,
                "expected intent=transcription or model=<realtime model>",
            );
        };
        Some(mode)
    } else {
        None
    };
    if server
        .config
        .debug
        .as_ref()
        .is_some_and(|l| !l.is_healthy())
    {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "debug logger is unavailable",
        );
    }
    let store = server
        .config
        .store
        .clone()
        .filter(|_| route != Endpoint::Models);
    if store.as_ref().is_some_and(|db| db.check().is_err()) {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "request log is unavailable",
        );
    }
    let label = route.label(native);
    let mut audit = match Audit::begin(store, server.config.debug.clone(), &label).await {
        Ok(audit) => audit,
        Err(e) => {
            eprintln!("start request log: {e}");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "request log is unavailable",
            );
        }
    };
    if let Some(mode) = realtime_mode {
        return realtime::upgrade(server, request, audit, mode).await;
    }
    let req = match prepare(&server, request, route, native, &mut audit).await {
        Ok(req) => req,
        Err(f) => return f.respond(&mut audit).await,
    };
    let upstream = match upstream(&server, &req, &mut audit).await {
        Ok(r) => r,
        Err(f) => return f.respond(&mut audit).await,
    };
    response::forward(upstream, req.mode, audit, server.config.store.is_some()).await
}

fn authorized(keys: &[[u8; 32]], header: &str) -> bool {
    let Some((scheme, token)) = header.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("Bearer") || token.is_empty() {
        return false;
    }
    authorized_key(keys, token)
}

fn authorized_key(keys: &[[u8; 32]], token: &str) -> bool {
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    keys.iter()
        .fold(0u8, |matches, key| matches | key.ct_eq(&digest).unwrap_u8())
        != 0
}
fn header_text<'a>(headers: &'a HeaderMap, key: &str) -> &'a str {
    headers
        .get(key)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}
fn error(status: StatusCode, message: &str) -> Response {
    response::json(
        status,
        Bytes::from(json!({"error":{"message":message}}).to_string()),
    )
}
struct Fault {
    status: StatusCode,
    kind: &'static str,
    message: String,
}
impl Fault {
    fn new(status: StatusCode, kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            kind,
            message: message.into(),
        }
    }
    fn bad_request(message: String) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }
    async fn respond(self, audit: &mut Audit) -> Response {
        if self.kind == "client_canceled" {
            audit.canceled();
        } else {
            audit.failure(self.kind);
        }
        let message = debug::redact_text(&self.message);
        audit.log("ERROR", || json!({"operation":self.kind,"error":message}));
        audit.log(
            "CLIENT_RESPONSE",
            || json!({"status":self.status.as_u16(),"error":message}),
        );
        audit.finish().await;
        error(self.status, &message)
    }
}

enum Mode {
    Models,
    Json,
    ImageStream(images::StreamRequest),
    Native,
    Stream,
    Aggregate,
    ChatStream { model: String, usage: bool },
    ChatAggregate { model: String },
    Transcription(transcription::Format),
    RealtimeCall,
}
struct Forward {
    method: Method,
    url: String,
    headers: HeaderMap,
    body: Bytes,
    mode: Mode,
    cache: String,
    /// Account affinity. Routes can provide a different session ID in the upstream headers.
    session: String,
    /// Only allocated in debug mode. For native requests this is the decoded inspection copy.
    debug_body: Option<String>,
}
impl Forward {
    fn upstream_session(&self) -> &str {
        let id = header_text(&self.headers, "session-id");
        if id.is_empty() { &self.session } else { id }
    }
}
async fn prepare(
    server: &Server,
    request: Request,
    route: Endpoint,
    native: bool,
    audit: &mut Audit,
) -> Result<Forward, Fault> {
    match route {
        Endpoint::Transcription => return transcription::prepare(server, request, audit).await,
        Endpoint::RealtimeCall => return realtime_call::prepare(server, request, audit).await,
        _ => {}
    }
    let (parts, body) = request.into_parts();
    let tool = matches!(route, Endpoint::Tool(_) | Endpoint::Image(_));
    let raw_query = parts.uri.query().unwrap_or_default();
    let mut url = format!(
        "{}/{}",
        server.config.upstream.trim_end_matches('/'),
        route.target()
    );
    let query = if route == Endpoint::Models {
        models_query(raw_query)
    } else if native || tool {
        raw_query.to_owned()
    } else {
        String::new()
    };
    if !query.is_empty() {
        url.push('?');
        url.push_str(&query);
    }
    let session = header_text(&parts.headers, "session-id").to_owned();
    let mut headers = forward_headers(&parts.headers);
    if route == Endpoint::Models {
        audit.log("CLIENT_REQUEST", || json!({
            "method":"GET", "url":parts.uri.to_string(), "headers":debug::headers(&parts.headers)
        }));
        headers.remove(header::CONTENT_TYPE);
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        return Ok(Forward {
            method: Method::GET,
            url,
            headers,
            body: Bytes::new(),
            mode: Mode::Models,
            cache: String::new(),
            session,
            debug_body: None,
        });
    }
    let content_type = header_text(&parts.headers, "content-type");
    let media_type = content_type.parse::<mime::Mime>().ok();
    let image_edit = !native && route == Endpoint::Image(images::Operation::Edit);
    let multipart_edit = image_edit
        && media_type
            .as_ref()
            .is_some_and(|mime| mime.essence_str() == "multipart/form-data");
    if tool
        && !content_type.is_empty()
        && !multipart_edit
        && !media_type.is_some_and(|mime| mime.essence_str() == "application/json")
    {
        return Err(Fault::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_content_type",
            if image_edit {
                "image edits require application/json or multipart/form-data"
            } else {
                "Codex tools require application/json request bodies"
            },
        ));
    }
    let limit = server.config.max_body;
    let body = if multipart_edit {
        headers.remove(header::CONTENT_ENCODING);
        images::edit_form(Request::from_parts(parts.clone(), body), limit).await?
    } else {
        read_body(body, limit).await?
    };
    let inspect = if (native || tool) && !multipart_edit {
        decode_body(
            &body,
            header_text(&parts.headers, "content-encoding"),
            limit,
        )?
    } else {
        Cow::Borrowed(body.as_ref())
    };
    // Decoding here supplies request metadata even if subsequent protocol validation fails.
    let obj = if native || tool {
        Value::Object(
            inspection::inspect(&inspect, !native && matches!(route, Endpoint::Image(_)))
                .map_err(Fault::bad_request)?,
        )
    } else {
        serde_json::from_slice::<Value>(&inspect)
            .map_err(|e| Fault::bad_request(format!("invalid request JSON: {e}")))?
    };
    if !obj.is_object() {
        return Err(Fault::bad_request(
            "request body must be a JSON object".into(),
        ));
    }
    audit.metadata(&obj).await?;
    let original = audit
        .logger
        .as_ref()
        .filter(|_| !native && !tool)
        .map(|_| obj.clone());
    let Value::Object(mut obj) = obj else {
        unreachable!()
    };
    let (upstream, mode, cache, stream) = if tool {
        let mode = match route {
            Endpoint::Image(operation)
                if !native && obj.get("stream").and_then(Value::as_bool) == Some(true) =>
            {
                Mode::ImageStream(images::StreamRequest::new(operation, &mut obj))
            }
            _ => Mode::Json,
        };
        let stream = matches!(mode, Mode::ImageStream(_));
        (
            body.clone(),
            mode,
            obj.get("prompt_cache_key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            stream,
        )
    } else if native {
        let (stream, key) = protocol::inspect_responses(&obj).map_err(Fault::bad_request)?;
        (body.clone(), Mode::Native, key, stream)
    } else {
        let p = if route == Endpoint::Chat {
            protocol::prepare_chat(obj)
        } else {
            protocol::prepare_responses(body.clone(), obj)
        }
        .map_err(Fault::bad_request)?;
        let mode = match (route == Endpoint::Chat, p.stream) {
            (true, true) => Mode::ChatStream {
                model: p.model,
                usage: p.include_usage,
            },
            (true, false) => Mode::ChatAggregate { model: p.model },
            (false, true) => Mode::Stream,
            (false, false) => Mode::Aggregate,
        };
        (p.upstream, mode, p.prompt_cache_key, p.stream)
    };
    let session = if session.is_empty() {
        cache.clone()
    } else {
        session
    };
    let identity = !matches!(mode, Mode::Stream)
        || server.config.debug.is_some()
        || server.config.store.is_some();
    if identity {
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
    }
    let accept = match mode {
        Mode::Json => "application/json",
        Mode::ImageStream(_) => "text/event-stream, application/json;q=0.9",
        _ => "text/event-stream",
    };
    headers.insert(header::ACCEPT, HeaderValue::from_static(accept));
    audit.log("CLIENT_REQUEST", || {
        json!({
            "method":"POST", "url":parts.uri.to_string(), "headers":debug::headers(&parts.headers),
            "body":String::from_utf8_lossy(&inspect), "stream":stream, "mode":route.label(native),
            "body_encoding":header_text(&parts.headers,"content-encoding"), "body_bytes":body.len()
        })
    });
    let debug_body = if audit.logger.is_some() {
        let target = if native || tool {
            inspect.as_ref()
        } else {
            upstream.as_ref()
        };
        let raw = String::from_utf8_lossy(target).into_owned();
        let diff = match original {
            Some(before) => audit::diff(
                &before,
                &serde_json::from_slice(target)
                    .map_err(|err| Fault::bad_request(err.to_string()))?,
            ),
            None => audit::empty_diff(),
        };
        audit.log("REQUEST_DIFF", || json!({
            "method":"POST", "url":url, "body":raw, "json_diff":diff, "prompt_cache_key":cache, "session_id":session
        }));
        Some(raw)
    } else {
        None
    };
    Ok(Forward {
        method: Method::POST,
        url,
        headers,
        body: upstream,
        mode,
        cache,
        session,
        debug_body,
    })
}

async fn read_body(body: Body, limit: usize) -> Result<Bytes, Fault> {
    axum::body::to_bytes(body, limit).await.map_err(|err| {
        use std::error::Error;
        if err
            .source()
            .is_some_and(|cause| cause.is::<http_body_util::LengthLimitError>())
        {
            Fault::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request_body_read",
                format!("request body exceeds {limit}-byte limit"),
            )
        } else {
            Fault::new(
                StatusCode::BAD_REQUEST,
                "client_canceled",
                format!("read request body: {err}"),
            )
        }
    })
}

fn multipart_error(error: MultipartError) -> Fault {
    match error.status() {
        StatusCode::PAYLOAD_TOO_LARGE => Fault::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_body_read",
            "multipart request exceeds the request body limit",
        ),
        StatusCode::BAD_REQUEST => Fault::bad_request("invalid multipart form".into()),
        _ => Fault::new(
            StatusCode::BAD_REQUEST,
            "client_canceled",
            "could not read multipart request",
        ),
    }
}

fn decode_body<'a>(bytes: &'a [u8], encoding: &str, limit: usize) -> Result<Cow<'a, [u8]>, Fault> {
    let invalid = |e: String| Fault::new(StatusCode::BAD_REQUEST, "invalid_request_encoding", e);
    let reader: Box<dyn Read + '_> = match encoding.trim().to_ascii_lowercase().as_str() {
        "" | "identity" => return Ok(Cow::Borrowed(bytes)),
        "gzip" => Box::new(flate2::read::MultiGzDecoder::new(bytes)),
        "zstd" => {
            let mut decoder = zstd::stream::read::Decoder::new(bytes)
                .map_err(|e| invalid(format!("decode zstd request: {e}")))?;
            let window_log = limit.max(128 << 20).ilog2().clamp(10, 30);
            decoder
                .window_log_max(window_log)
                .map_err(|e| invalid(format!("decode zstd request: {e}")))?;
            Box::new(decoder)
        }
        _ => {
            return Err(Fault::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "invalid_request_encoding",
                "unsupported Content-Encoding",
            ));
        }
    };
    let mut decoded = Vec::new();
    reader
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut decoded)
        .map_err(|e| invalid(format!("decode compressed request: {e}")))?;
    if decoded.len() > limit {
        return Err(invalid(format!(
            "decoded request body exceeds {limit}-byte limit"
        )));
    }
    Ok(Cow::Owned(decoded))
}

fn models_query(raw: &str) -> String {
    const VERSION: &str = crate::account::MODELS_CLIENT_VERSION;
    let mut fields = Vec::new();
    let mut found = false;
    if !raw.is_empty() {
        for field in raw.split('&') {
            let (key, value) = field.split_once('=').unwrap_or((field, ""));
            if percent_encoding::percent_decode_str(key).eq("client_version".bytes()) {
                found = true;
                if value.is_empty() {
                    fields.push(format!("{key}={VERSION}"));
                    continue;
                }
            }
            fields.push(field.to_owned());
        }
    }
    if !found {
        fields.push(format!("client_version={VERSION}"));
    }
    fields.join("&")
}
fn clean_headers(source: &HeaderMap) -> HeaderMap {
    let mut headers = source.clone();
    for names in source
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
    {
        for name in names.split(',') {
            headers.remove(name.trim());
        }
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "content-length",
    ] {
        headers.remove(name);
    }
    headers
}
fn forward_headers(source: &HeaderMap) -> HeaderMap {
    let mut headers = clean_headers(source);
    for name in ["host", "authorization", "chatgpt-account-id"] {
        headers.remove(name);
    }
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if header_text(&headers, "accept-encoding").is_empty() {
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
    }
    if header_text(&headers, "originator").is_empty() {
        headers.insert("originator", HeaderValue::from_static("codex-pass"));
    }
    if header_text(&headers, "user-agent").is_empty() {
        headers.insert(
            header::USER_AGENT,
            HeaderValue::from_static("codex-pass/0.1"),
        );
    }
    headers
}

async fn upstream(server: &Server, req: &Forward, audit: &mut Audit) -> Result<Upstream, Fault> {
    let index = server.config.pool.select(&req.cache, &req.session);
    let snapshot = server.config.pool.ensure_fresh(index).await.map_err(|e| {
        Fault::new(
            StatusCode::BAD_GATEWAY,
            "oauth_token_refresh",
            format!("OAuth token refresh failed: {e}"),
        )
    })?;
    audit.selected(index, &req.cache, req.upstream_session(), snapshot.format);
    let mut first = send_once(server, req, &snapshot, audit).await?;
    if first.status == StatusCode::UNAUTHORIZED {
        audit.log(
            "UPSTREAM_RESPONSE_HEADERS",
            || json!({"status":401,"headers":debug::headers(&first.headers),"attempt":1}),
        );
        // Release the first connection before refreshing, but retain a bounded
        // error response so a failed refresh can return the original 401.
        let original = response::bounded(&mut first, MAX_AUTH_ERROR).await;
        drop(first.body);
        match server.config.pool.refresh(index, &snapshot.token).await {
            Ok(fresh) => {
                first = send_once(server, req, &fresh, audit).await.map_err(|err| {
                    Fault::new(
                        StatusCode::BAD_GATEWAY,
                        "upstream_authentication_refresh",
                        err.message,
                    )
                })?;
            }
            Err(err) => {
                audit.log(
                    "ERROR",
                    || json!({"operation":"token refresh after upstream 401","error":err}),
                );
                let bytes = original.map_err(|_| {
                    Fault::new(
                        StatusCode::BAD_GATEWAY,
                        "upstream_authentication_refresh",
                        "upstream authentication refresh failed",
                    )
                })?;
                first.body = Box::pin(futures_util::stream::once(async move { Ok(bytes) }));
            }
        }
    }
    audit.log(
        "UPSTREAM_RESPONSE_HEADERS",
        || json!({"status":first.status.as_u16(),"headers":debug::headers(&first.headers)}),
    );
    Ok(first)
}
async fn send_once(
    server: &Server,
    req: &Forward,
    snapshot: &Snapshot,
    audit: &Audit,
) -> Result<Upstream, Fault> {
    let mut headers = req.headers.clone();
    let value = |s: &str| {
        HeaderValue::from_str(s).map_err(|_| {
            Fault::new(
                StatusCode::BAD_GATEWAY,
                "upstream_request",
                "invalid upstream header value",
            )
        })
    };
    headers.insert(
        header::AUTHORIZATION,
        value(&format!("Bearer {}", snapshot.token))?,
    );
    headers.insert("chatgpt-account-id", value(&snapshot.account_id)?);
    if !req.upstream_session().is_empty() {
        headers.insert("session-id", value(req.upstream_session())?);
    }
    audit.log("UPSTREAM_REQUEST", || json!({
        "method":req.method.as_str(), "url":req.url, "headers":debug::headers(&headers),
        "body":req.debug_body.as_deref().unwrap_or(""), "body_encoding":header_text(&headers,"content-encoding"),
        "body_bytes":req.body.len()
    }));
    let mut response = transport::send(
        &server.config.client,
        req.method.clone(),
        &req.url,
        headers,
        req.body.clone(),
        server.config.timeout,
    )
    .await
    .map_err(|e| {
        Fault::new(
            StatusCode::BAD_GATEWAY,
            "upstream_request",
            format!("upstream request failed: {e}"),
        )
    })?;
    if matches!(req.mode, Mode::Transcription(_) | Mode::RealtimeCall) {
        response.headers.remove(header::SET_COOKIE);
    }
    Ok(response)
}
