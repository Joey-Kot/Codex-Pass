//! Adapts file uploads and streaming responses for the OpenAI Images routes.

use std::convert::Infallible;

use axum::{
    body::{Body, Bytes},
    extract::{FromRequest, Multipart, multipart::Field},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};

use super::{
    Audit, Fault, MAX_AGGREGATE, Request, Upstream, decode_body, header_text, multipart_error,
    read_body, response,
};
pub(super) use crate::protocol::ImageOperation as Operation;

pub(super) struct StreamRequest {
    pub operation: Operation,
    pub count: usize,
    settings: Map<String, Value>,
}

impl StreamRequest {
    pub fn new(operation: Operation, request: &mut Map<String, Value>) -> Self {
        let count = request.get("n").and_then(Value::as_u64).unwrap_or(1) as usize;
        let settings = [
            ("output_format", "png"),
            ("background", "auto"),
            ("quality", "auto"),
            ("size", "auto"),
        ]
        .into_iter()
        .map(|(key, default)| {
            (
                key.to_owned(),
                request.remove(key).unwrap_or_else(|| default.into()),
            )
        })
        .collect();
        Self {
            operation,
            count,
            settings,
        }
    }

    fn event_metadata(mut self, result: &Value) -> Result<Map<String, Value>, &'static str> {
        for (key, setting) in &mut self.settings {
            if let Some(value) = result.get(key).filter(|v| !v.is_null()) {
                *setting = value.clone();
            }
            let Some(value) = setting.as_str() else {
                return Err("invalid image output settings");
            };
            let valid = match key.as_str() {
                "output_format" => matches!(value, "png" | "jpeg" | "webp"),
                "background" => matches!(value, "auto" | "transparent" | "opaque"),
                "quality" => matches!(value, "auto" | "low" | "medium" | "high" | "xhigh" | "max"),
                "size" => {
                    value == "auto"
                        || value.split_once('x').is_some_and(|(w, h)| {
                            [w, h].iter().all(|n| n.parse::<u32>().is_ok_and(|n| n > 0))
                        })
                }
                _ => unreachable!(),
            };
            if !valid {
                return Err("invalid image output settings");
            }
        }
        let created = match result.get("created") {
            Some(v) => v.as_u64().ok_or("invalid image creation time")?,
            None => chrono::Utc::now().timestamp() as u64,
        };
        let usage = self
            .operation
            .completed_usage(&result["usage"])
            .ok_or("incomplete or invalid upstream token usage for an image completion event")?;
        self.settings
            .insert("type".into(), self.operation.completed_event().into());
        self.settings.insert("created_at".into(), created.into());
        self.settings.insert("usage".into(), usage);
        if let Some(value) = result
            .get("safety_identifier")
            .filter(|v| v.is_string() || v.is_null())
        {
            self.settings
                .insert("safety_identifier".into(), value.clone());
        }
        Ok(self.settings)
    }
}

pub(super) async fn edit_form(mut request: Request, limit: usize) -> Result<Bytes, Fault> {
    let encoding = header_text(request.headers(), "content-encoding").trim();
    if !encoding.is_empty() && !encoding.eq_ignore_ascii_case("identity") {
        let (parts, body) = request.into_parts();
        let bytes = read_body(body, limit).await?;
        let decoded = decode_body(
            &bytes,
            header_text(&parts.headers, "content-encoding"),
            limit,
        )?
        .into_owned();
        request = Request::from_parts(parts, Body::from(decoded));
    }

    let mut form = Multipart::from_request(request, &())
        .await
        .map_err(|_| Fault::bad_request("expected multipart/form-data with a boundary".into()))?;
    let mut fields = Map::new();
    let mut images = Vec::new();
    while let Some(field) = form.next_field().await.map_err(multipart_error)? {
        let name = field
            .name()
            .ok_or_else(|| Fault::bad_request("each multipart field must have a name".into()))?
            .to_owned();
        let value = match name.as_str() {
            "image" | "image[]" => {
                images.push(image_reference(field, &name).await?);
                continue;
            }
            "mask" | "markup" => image_reference(field, &name).await?,
            _ if field.file_name().is_some() => {
                return Err(Fault::bad_request(format!("{name} must be a text field")));
            }
            _ => form_value(&name, field.text().await.map_err(multipart_error)?)?,
        };
        insert_field(&mut fields, name, value)?;
    }
    if images.is_empty() {
        return Err(Fault::bad_request("missing multipart field: image".into()));
    }
    if fields
        .get("prompt")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Err(Fault::bad_request(
            "multipart field prompt must be a nonempty string".into(),
        ));
    }
    insert_field(&mut fields, "images".into(), Value::Array(images))?;
    let mut svg = Map::new();
    if let Some(model) = fields.remove("svg[model]") {
        svg.insert("model".into(), model);
    }
    if let Some(effort) = fields.remove("svg[reasoning][effort]") {
        svg.insert("reasoning".into(), json!({"effort":effort}));
    }
    if !svg.is_empty() {
        insert_field(&mut fields, "svg".into(), Value::Object(svg))?;
    }
    Ok(Bytes::from(
        serde_json::to_vec(&fields).expect("multipart fields are JSON values"),
    ))
}

fn insert_field(fields: &mut Map<String, Value>, name: String, value: Value) -> Result<(), Fault> {
    if fields.contains_key(&name) {
        return Err(Fault::bad_request(format!(
            "duplicate multipart field: {name}"
        )));
    }
    fields.insert(name, value);
    Ok(())
}

fn form_value(name: &str, value: String) -> Result<Value, Fault> {
    match name {
        "n" | "output_compression" | "partial_images" | "frame_count" | "frame_duration_ms" => {
            value.trim().parse::<i64>().map(Value::from).map_err(|_| {
                Fault::bad_request(format!("multipart field {name} must be an integer"))
            })
        }
        "stream" => value
            .trim()
            .to_ascii_lowercase()
            .parse::<bool>()
            .map(Value::from)
            .map_err(|_| Fault::bad_request("multipart field stream must be true or false".into())),
        "svg" => serde_json::from_str::<Map<String, Value>>(&value)
            .map(Value::Object)
            .map_err(|_| Fault::bad_request("multipart field svg must be a JSON object".into())),
        _ => Ok(Value::String(value)),
    }
}

async fn image_reference(field: Field<'_>, name: &str) -> Result<Value, Fault> {
    let declared = field
        .content_type()
        .and_then(|value| value.parse::<mime::Mime>().ok());
    let bytes = field.bytes().await.map_err(multipart_error)?;
    if bytes.is_empty() {
        return Err(Fault::bad_request(format!(
            "multipart field {name} must contain image data"
        )));
    }
    let media_type = match bytes.as_ref() {
        bytes if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => "image/png",
        bytes if bytes.starts_with(b"\xff\xd8\xff") => "image/jpeg",
        bytes if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") => "image/webp",
        _ => match declared.as_ref().map(mime::Mime::essence_str) {
            Some(media @ ("image/png" | "image/jpeg" | "image/webp")) => media,
            _ => {
                return Err(Fault::bad_request(format!(
                    "multipart field {name} must be a PNG, JPEG, or WebP image"
                )));
            }
        },
    };
    if matches!(name, "mask" | "markup") && media_type != "image/png" {
        return Err(Fault::bad_request(format!(
            "multipart field {name} must be a PNG image"
        )));
    }
    let mut url = format!("data:{media_type};base64,");
    STANDARD.encode_string(bytes, &mut url);
    Ok(Value::Object(Map::from_iter([(
        "image_url".into(),
        Value::String(url),
    )])))
}

pub(super) async fn json_to_stream(
    mut upstream: Upstream,
    request: StreamRequest,
    mut audit: Audit,
) -> Response {
    let body = match response::bounded(&mut upstream, MAX_AGGREGATE).await {
        Ok(body) => body,
        Err(_) => {
            return Fault::new(
                StatusCode::BAD_GATEWAY,
                "upstream_response_read",
                "could not read upstream image response within the response limit",
            )
            .respond(&mut audit)
            .await;
        }
    };
    let mut result: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let images = result.get_mut("data").map(Value::take);
    audit.capture(&result, Some(&body));
    let Some(Value::Array(images)) = images.filter(|value| {
        value.as_array().is_some_and(|images| {
            images.len() == request.count
                && images.iter().all(|image| {
                    image["b64_json"]
                        .as_str()
                        .is_some_and(|data| !data.is_empty())
                })
        })
    }) else {
        return Fault::new(
            StatusCode::BAD_GATEWAY,
            "invalid_image_response",
            "upstream did not return the requested number of images with Base64 data",
        )
        .respond(&mut audit)
        .await;
    };
    let kind = request.operation.completed_event();
    let metadata = match request.event_metadata(&result) {
        Ok(metadata) => metadata,
        Err(message) => {
            return Fault::new(StatusCode::BAD_GATEWAY, "invalid_image_response", message)
                .respond(&mut audit)
                .await;
        }
    };
    audit.log(
        "CLIENT_RESPONSE",
        || json!({"status":upstream.status.as_u16(),"mode":"image_stream"}),
    );
    let last = images.len() - 1;
    let events = async_stream::stream! {
        for (index, mut image) in images.into_iter().enumerate() {
            let mut event = metadata.clone();
            event.insert("b64_json".into(), image["b64_json"].take());
            if index == last {
                audit.terminal_outcome(&result, kind);
                audit.finish().await;
            }
            yield Ok::<_, Infallible>(Bytes::from(format!(
                "event: {kind}\ndata: {}\n\n",
                Value::Object(event)
            )));
        }
    };
    upstream.headers.remove(header::CONTENT_ENCODING);
    upstream.headers.remove(header::CONTENT_DISPOSITION);
    upstream.headers.remove(header::ETAG);
    upstream.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    response::with_headers(
        upstream.status,
        &upstream.headers,
        Body::from_stream(events),
    )
}
