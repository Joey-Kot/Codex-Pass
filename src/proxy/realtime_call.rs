//! Adapts Realtime WebRTC call setup to the ChatGPT-authenticated Codex backend.

use axum::{
    body::{Body, Bytes},
    extract::{FromRequest, Multipart, Request},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::Response,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{
    Audit, Endpoint, Fault, Forward, MAX_AGGREGATE, Mode, Server, Upstream, forward_headers,
    header_text, multipart_error, read_body, response,
};

const DEFAULT_MODEL: &str = "gpt-realtime-1.5";
const SDP: &str = "application/sdp";
const PATH: &str = "/v1/realtime/calls";

pub(super) async fn prepare(
    server: &Server,
    request: Request,
    audit: &mut Audit,
) -> Result<Forward, Fault> {
    let session_id = header_text(request.headers(), "session-id").to_owned();
    let content_type = header_text(request.headers(), "content-type")
        .parse::<mime::Mime>()
        .ok();
    let (sdp, settings) = match content_type.as_ref().map(mime::Mime::essence_str) {
        Some("multipart/form-data") => read_multipart(request).await?,
        Some(SDP) => (
            read_body(request.into_body(), server.config.max_body).await?,
            Map::new(),
        ),
        _ => {
            return Err(Fault::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_content_type",
                "send application/sdp or multipart/form-data with an sdp field",
            ));
        }
    };
    let offer = sdp_text(&sdp).ok_or_else(|| Fault::bad_request("invalid SDP offer".into()))?;
    audit.log(
        "CLIENT_REQUEST",
        || json!({"method":"POST", "url": PATH, "offer_bytes":sdp.len()}),
    );
    prepare_offer(server, offer, settings, &session_id, audit).await
}

pub(super) async fn prepare_offer(
    server: &Server,
    offer: &str,
    settings: Map<String, Value>,
    affinity: &str,
    audit: &mut Audit,
) -> Result<Forward, Fault> {
    let signaling_id = Uuid::parse_str(affinity)
        .unwrap_or_else(|_| Uuid::new_v4())
        .to_string();
    let session = Value::Object(normalize_session(settings)?);
    audit.metadata(&session).await?;
    let mut headers = forward_headers(&HeaderMap::new());
    headers.insert(header::ACCEPT, HeaderValue::from_static(SDP));
    let id = HeaderValue::from_str(&signaling_id).expect("UUID is a valid header value");
    headers.insert("session-id", id.clone());
    headers.insert("x-session-id", id.clone());
    headers.insert("thread-id", id);
    let body = Bytes::from(json!({"sdp":offer, "session":session}).to_string());
    Ok(Forward {
        method: Method::POST,
        url: format!(
            "{}/{}",
            server.config.upstream.trim_end_matches('/'),
            Endpoint::RealtimeCall.target()
        ),
        headers,
        body,
        mode: Mode::RealtimeCall,
        cache: String::new(),
        session: affinity.to_owned(),
        debug_body: None,
    })
}

async fn read_multipart(request: Request) -> Result<(Bytes, Map<String, Value>), Fault> {
    let mut form = Multipart::from_request(request, &())
        .await
        .map_err(|_| Fault::bad_request("expected multipart/form-data with a boundary".into()))?;
    let mut sdp = None;
    let mut session = None;
    while let Some(field) = form.next_field().await.map_err(multipart_error)? {
        match field.name() {
            Some("sdp") if sdp.is_none() => {
                sdp = Some(field.bytes().await.map_err(multipart_error)?)
            }
            Some("session") if session.is_none() => {
                let bytes = field.bytes().await.map_err(multipart_error)?;
                session = Some(
                    serde_json::from_slice::<Map<String, Value>>(&bytes)
                        .map_err(|_| Fault::bad_request("session must be a JSON object".into()))?,
                );
            }
            Some("sdp" | "session") => {
                return Err(Fault::bad_request("duplicate WebRTC form field".into()));
            }
            _ => {
                return Err(Fault::bad_request(
                    "WebRTC form fields must be sdp or session".into(),
                ));
            }
        }
    }
    let sdp = sdp.ok_or_else(|| Fault::bad_request("missing multipart field: sdp".into()))?;
    Ok((sdp, session.unwrap_or_default()))
}

fn normalize_session(mut settings: Map<String, Value>) -> Result<Map<String, Value>, Fault> {
    if settings.get("type").is_some_and(|kind| kind != "realtime") {
        return Err(Fault::bad_request("session.type must be realtime".into()));
    }
    if ["id", "session_id", "voice_session_id"]
        .iter()
        .any(|key| settings.contains_key(*key))
    {
        return Err(Fault::bad_request(
            "session IDs are assigned by the upstream".into(),
        ));
    }
    settings.insert("type".into(), json!("realtime"));
    let model = settings
        .entry("model")
        .or_insert_with(|| json!(DEFAULT_MODEL));
    if model.as_str().is_none_or(|model| model.trim().is_empty()) {
        return Err(Fault::bad_request(
            "session.model must be a nonempty string".into(),
        ));
    }
    Ok(settings)
}

fn sdp_text(body: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(body).ok()?;
    (text.lines().next() == Some("v=0")).then_some(text)
}

pub(super) async fn answer(mut upstream: Upstream, mut audit: Audit) -> Response {
    let (location, body) = match read_answer(&mut upstream).await {
        Ok(answer) => answer,
        Err(fault) => return fault.respond(&mut audit).await,
    };
    let mut headers = upstream.headers;
    headers.insert(header::LOCATION, location);
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(SDP));
    headers.remove(header::CONTENT_ENCODING);
    headers.remove(header::CONTENT_DISPOSITION);
    audit.success();
    audit.log(
        "CLIENT_RESPONSE",
        || json!({"status":201, "mode":audit.endpoint, "answer_bytes":body.len()}),
    );
    audit.finish().await;
    response::with_headers(StatusCode::CREATED, &headers, Body::from(body))
}

pub(super) async fn read_answer(upstream: &mut Upstream) -> Result<(HeaderValue, Bytes), Fault> {
    let location = local_location(&upstream.headers).ok_or_else(|| {
        Fault::new(
            StatusCode::BAD_GATEWAY,
            "invalid_webrtc_response",
            "upstream call response did not include a valid call ID",
        )
    })?;
    match response::bounded(upstream, MAX_AGGREGATE).await {
        Ok(body) if sdp_text(&body).is_some() => Ok((location, body)),
        _ => Err(Fault::new(
            StatusCode::BAD_GATEWAY,
            "invalid_webrtc_response",
            "upstream call response did not include an SDP answer",
        )),
    }
}

fn local_location(headers: &HeaderMap) -> Option<HeaderValue> {
    let raw = headers.get(header::LOCATION)?.to_str().ok()?;
    let absolute = if raw.contains("://") {
        Some(reqwest::Url::parse(raw).ok()?)
    } else {
        None
    };
    let path = match &absolute {
        Some(url) if matches!(url.scheme(), "http" | "https") => url.path(),
        Some(_) => return None,
        None => raw.split(['?', '#']).next()?,
    };
    let id = path.trim_end_matches('/').rsplit('/').next()?;
    if id.is_empty()
        || id == "."
        || id == ".."
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    {
        return None;
    }
    HeaderValue::from_str(&format!("{PATH}/{id}")).ok()
}
