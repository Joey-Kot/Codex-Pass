//! Adapts OpenAI-style audio uploads to ChatGPT dictation.

use axum::{
    body::Body,
    extract::{FromRequest, Multipart},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
};
use http_body_util::BodyExt;
use reqwest::multipart::{Form, Part};
use serde_json::json;
use std::collections::HashSet;

use super::{
    Audit, Fault, Forward, Mode, Request, Server, forward_headers, header_text, multipart_error,
};

pub(super) enum Format {
    Json,
    Text,
}

pub(super) async fn prepare(
    server: &Server,
    request: Request,
    audit: &mut Audit,
) -> Result<Forward, Fault> {
    let mut metadata = HeaderMap::new();
    for name in ["session-id", "thread-id", "originator", "user-agent"] {
        if let Some(value) = request.headers().get(name) {
            metadata.insert(name, value.clone());
        }
    }
    let session = header_text(&metadata, "session-id").to_owned();
    let mut headers = forward_headers(&metadata);
    let mut multipart = Multipart::from_request(request, &())
        .await
        .map_err(|_| Fault::bad_request("expected multipart/form-data with a boundary".into()))?;
    let mut form = Form::new();
    let mut fields = HashSet::new();
    let mut format = Format::Json;
    let mut model = None;
    while let Some(field) = multipart.next_field().await.map_err(multipart_error)? {
        let name = field
            .name()
            .ok_or_else(|| Fault::bad_request("each multipart field must have a name".into()))?
            .to_owned();
        if !fields.insert(name.clone()) {
            return Err(Fault::bad_request(format!(
                "duplicate multipart field: {name}"
            )));
        }
        if name == "file" {
            let filename = field
                .file_name()
                .filter(|name| !name.is_empty())
                .ok_or_else(|| Fault::bad_request("file must be an audio upload".into()))?
                .to_owned();
            let mime = field
                .content_type()
                .unwrap_or("application/octet-stream")
                .to_owned();
            let audio = field.bytes().await.map_err(multipart_error)?;
            if audio.is_empty() {
                return Err(Fault::bad_request("file must contain audio data".into()));
            }
            let file = Part::stream(audio)
                .file_name(filename)
                .mime_str(&mime)
                .map_err(|_| Fault::bad_request("invalid audio content type".into()))?;
            form = form.part("file", file);
            continue;
        }
        if field.file_name().is_some() {
            return Err(Fault::bad_request(format!("{name} must be a text field")));
        }
        let value = field.text().await.map_err(multipart_error)?;
        match name.as_str() {
            "language" | "prompt" | "temperature" => form = form.text(name, value),
            "model" if !value.trim().is_empty() => {
                // Retain the requested model for logging. ChatGPT selects the upstream model.
                model = Some(value);
            }
            "model" => return Err(Fault::bad_request("model must not be empty".into())),
            "response_format" => {
                format = match value.as_str() {
                    "json" => Format::Json,
                    "text" => Format::Text,
                    _ => {
                        return Err(Fault::bad_request(
                            "response_format must be json or text".into(),
                        ));
                    }
                };
            }
            "stream" if value.eq_ignore_ascii_case("false") => {}
            "stream" => return Err(Fault::bad_request("only stream=false is supported".into())),
            _ => {
                return Err(Fault::bad_request(format!(
                    "unsupported multipart field: {name}"
                )));
            }
        }
    }
    if !fields.contains("file") {
        return Err(Fault::bad_request("missing multipart field: file".into()));
    }
    let model = model.ok_or_else(|| Fault::bad_request("missing multipart field: model".into()))?;
    audit.metadata(&json!({"model":model})).await?;
    let content_type = format!("multipart/form-data; boundary={}", form.boundary());
    headers.insert(
        header::CONTENT_TYPE,
        content_type.parse().expect("generated boundary is valid"),
    );
    headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
    let body = Body::from_stream(form.into_stream())
        .collect()
        .await
        .map_err(|_| {
            Fault::new(
                StatusCode::BAD_GATEWAY,
                "upstream_request",
                "could not encode multipart audio for the upstream",
            )
        })?
        .to_bytes();
    let backend = server.chatgpt_backend();
    audit.log("CLIENT_REQUEST", || {
        json!({"method":"POST", "url":"/v1/audio/transcriptions", "mode":audit.endpoint, "upstream_body_bytes":body.len()})
    });
    Ok(Forward {
        method: Method::POST,
        url: format!("{backend}/transcribe"),
        headers,
        body,
        mode: Mode::Transcription(format),
        cache: String::new(),
        session,
        debug_body: None,
    })
}
