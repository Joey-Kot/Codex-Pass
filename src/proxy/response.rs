use super::*;
use crate::protocol::{ChatStream, Collector, Event, SseError, SseParser};
use std::{io, time::Instant};

pub(super) fn json(status: StatusCode, data: Bytes) -> Response {
    let mut r = Response::new(Body::from(data));
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    r
}
pub(super) fn with_headers(status: StatusCode, headers: &HeaderMap, body: Body) -> Response {
    let mut r = Response::new(body);
    *r.status_mut() = status;
    *r.headers_mut() = clean_headers(headers);
    r
}

pub(super) async fn bounded(up: &mut Upstream, limit: usize) -> io::Result<Bytes> {
    let mut buf = Vec::new();
    while let Some(chunk) = up.body.next().await {
        let chunk = chunk?;
        if chunk.len() > limit - buf.len() {
            return Err(io::Error::other("upstream response exceeds byte limit"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(buf))
}

pub(super) async fn forward(
    mut up: Upstream,
    mode: Mode,
    mut audit: Audit,
    store: bool,
) -> Response {
    let status = up.status;
    let headers = up.headers.clone();
    if !status.is_success() || matches!(mode, Mode::Models) {
        let name = if matches!(mode, Mode::Models) {
            "models"
        } else {
            "upstream_error"
        };
        audit.log(
            "CLIENT_RESPONSE",
            || json!({"status":status.as_u16(), "mode":name}),
        );
        if !status.is_success() {
            audit.failure("upstream_http_status");
        }
        let body = async_stream::stream! {
            while let Some(chunk) = up.body.next().await {
                match chunk {
                    Ok(chunk) => yield Ok(chunk),
                    Err(err) => {
                        audit.failure("upstream_response_read");
                        audit.finish().await;
                        yield Err(err);
                        return;
                    }
                }
            }
            audit.finish().await;
        };
        return with_headers(status, &headers, Body::from_stream(body));
    }
    let native_json = matches!(mode, Mode::Native)
        && header_text(&headers, "content-type")
            .to_ascii_lowercase()
            .starts_with("application/json");
    if native_json || matches!(mode, Mode::Json) {
        let body = match bounded(&mut up, MAX_AGGREGATE).await {
            Ok(bytes) => bytes,
            Err(_) => {
                return Fault::new(
                    StatusCode::BAD_GATEWAY,
                    "upstream_response_read",
                    "could not read upstream JSON response within the response limit",
                )
                .respond(&mut audit)
                .await;
            }
        };
        let parsed = serde_json::from_slice(&body).unwrap_or(Value::Null);
        audit.complete_raw(&parsed, "", Some(&body));
        audit.log("CLIENT_RESPONSE", || json!({
            "status":status.as_u16(), "mode":audit.endpoint, "body":String::from_utf8_lossy(&body)
        }));
        audit.finish().await;
        return with_headers(status, &headers, Body::from(body));
    }
    match mode {
        Mode::ImageStream(request) => {
            if header_text(&headers, "content-type")
                .parse::<mime::Mime>()
                .is_ok_and(|mime| mime.essence_str() == "text/event-stream")
            {
                transparent(up, audit, store, Some((request.operation, request.count)))
            } else {
                images::json_to_stream(up, request, audit).await
            }
        }
        Mode::Native | Mode::Stream => transparent(up, audit, store, None),
        Mode::ChatStream { model, usage } => chat_stream(up, audit, &model, usage),
        Mode::ChatAggregate { model } => aggregate(up, audit, Some(&model)).await,
        Mode::Aggregate => aggregate(up, audit, None).await,
        Mode::Transcription(format) => transcribe(up, format, audit).await,
        Mode::RealtimeCall => realtime_call::answer(up, audit).await,
        Mode::Models | Mode::Json => unreachable!(),
    }
}

async fn transcribe(mut up: Upstream, format: transcription::Format, mut audit: Audit) -> Response {
    #[derive(serde::Deserialize, serde::Serialize)]
    struct Transcript {
        text: String,
        #[serde(default, skip_serializing)]
        model: Value,
        #[serde(default, skip_serializing)]
        usage: Value,
        #[serde(default, skip_serializing)]
        duration: Value,
    }
    let body = match bounded(&mut up, MAX_AGGREGATE).await {
        Ok(body) => body,
        Err(_) => {
            return Fault::new(
                StatusCode::BAD_GATEWAY,
                "upstream_response_read",
                "could not read upstream transcription",
            )
            .respond(&mut audit)
            .await;
        }
    };
    let Ok(transcript) = serde_json::from_slice::<Transcript>(&body) else {
        return Fault::new(
            StatusCode::BAD_GATEWAY,
            "invalid_transcription_response",
            "upstream transcription did not return a text field",
        )
        .respond(&mut audit)
        .await;
    };
    audit.observe_usage(&json!({
        "model":transcript.model,
        "usage":transcript.usage,
        "duration":transcript.duration,
    }));
    let (content_type, body) = match format {
        transcription::Format::Json => (
            "application/json",
            Body::from(serde_json::to_vec(&transcript).expect("transcript contains only a string")),
        ),
        transcription::Format::Text => ("text/plain; charset=utf-8", Body::from(transcript.text)),
    };
    up.headers.remove(header::CONTENT_ENCODING);
    up.headers.remove(header::CONTENT_DISPOSITION);
    up.headers
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    audit.success();
    audit.log(
        "CLIENT_RESPONSE",
        || json!({"status":up.status.as_u16(), "mode":audit.endpoint}),
    );
    audit.finish().await;
    with_headers(up.status, &up.headers, body)
}

fn transparent(
    mut up: Upstream,
    mut audit: Audit,
    store: bool,
    image: Option<(images::Operation, usize)>,
) -> Response {
    let status = up.status;
    let headers = up.headers.clone();
    let observe = store || audit.logger.is_some();
    if !observe {
        return with_headers(status, &headers, Body::from_stream(up.body));
    }
    let stream = async_stream::stream! {
        let mut parser = SseParser::new(MAX_AGGREGATE);
        let mut saw_terminal = false;
        let mut remaining = image.map_or(0, |(_, count)| count);
        loop {
            let chunk = match up.body.next().await {
                Some(Ok(chunk)) => Some(chunk),
                Some(Err(err)) => {
                    audit.failure("stream_forward");
                    audit.log("ERROR", || json!({"operation":"stream forward", "error":err.to_string()}));
                    audit.finish().await;
                    yield Err(err);
                    return;
                }
                None => None,
            };
            let received_at = Instant::now();
            let events = match &chunk {
                Some(bytes) => parser.push(bytes),
                None => parser.finish(),
            };
            // Parsing is observational. Invalid events must never interrupt
            // the original bytes or hide later terminal events from the log.
            for event in events.into_iter().flatten() {
                audit.event(&event, received_at);
                let terminal = match image {
                    Some((operation, _)) => event.image_terminal(operation.completed_event()),
                    None => event.terminal(),
                };
                if let Some((kind, response)) = terminal {
                    if image.is_some() && kind != "error" {
                        if saw_terminal {
                            continue;
                        }
                        remaining -= 1;
                        if remaining > 0 {
                            audit.capture(&response, None);
                            continue;
                        }
                    }
                    // A client may finish as soon as it reads this event.
                    // Do not require a further body poll or upstream EOF.
                    if kind == "error" && response["usage"].is_null()
                        && image.is_some_and(|(_, count)| remaining < count)
                    {
                        // A later image can fail after the server reported usage.
                        audit.terminal_outcome(&response, &kind);
                    } else {
                        audit.complete(&response, &kind);
                    }
                    saw_terminal = true;
                }
            }
            match chunk {
                Some(bytes) => yield Ok(bytes),
                None => break,
            }
        }
        if !saw_terminal {
            audit.failure("stream_ended_without_completed");
        }
        audit.log("CLIENT_RESPONSE", || json!({"status":status.as_u16(),"mode":"stream"}));
        audit.finish().await;
    };
    with_headers(status, &headers, Body::from_stream(stream))
}

fn event_data(v: &Value) -> Bytes {
    Bytes::from(format!("data: {v}\n\n"))
}
fn chat_stream(mut up: Upstream, mut audit: Audit, model: &str, usage: bool) -> Response {
    let mut headers = up.headers.clone();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    let mut converter = ChatStream::new(model, usage);
    let stream = async_stream::stream! {
        let mut parser = SseParser::new(MAX_AGGREGATE);
        let fail = |message: String| Ok::<_, io::Error>(event_data(&json!({
            "error": {"message": message, "type": "upstream_sse_error"}
        })));
        loop {
            let chunk = up.body.next().await;
            let received_at = Instant::now();
            let (events, eof) = match chunk {
                Some(Ok(chunk)) => (parser.push(&chunk), false),
                Some(Err(err)) => {
                    audit.failure("chat_stream_conversion");
                    audit.finish().await;
                    yield fail(format!("upstream SSE conversion failed: {err}"));
                    return;
                }
                None => (parser.finish(), true),
            };
            for event in events {
                let update = event.and_then(|event| {
                    audit.event(&event, received_at);
                    converter.consume(&event)
                });
                match update {
                    Ok(update) => {
                        if let Some(response) = &update.completed {
                            audit.capture(response, None);
                        }
                        for chunk in update.chunks {
                            // Standard Chat clients can stop on finish_reason
                            // before asking for the optional usage or [DONE].
                            if let Some(response) = &update.completed
                                && chunk["choices"][0]["finish_reason"].is_string()
                            {
                                audit.terminal_outcome(response, "response.completed");
                                audit.finish().await;
                            }
                            yield Ok(event_data(&chunk));
                        }
                        if update.completed.is_some() {
                            audit.log("CLIENT_RESPONSE", || json!({"status":200, "mode":"chat_stream"}));
                            yield Ok(Bytes::from_static(b"data: [DONE]\n\n"));
                            return;
                        }
                    }
                    Err(err) => {
                        terminal_metrics(&err, &mut audit);
                        audit.failure("chat_stream_conversion");
                        let message = match err {
                            SseError::Terminal { .. } => "upstream Responses request did not complete".to_owned(),
                            _ => format!("upstream SSE conversion failed: {err}"),
                        };
                        audit.finish().await;
                        yield fail(message);
                        return;
                    }
                }
            }
            if eof {
                audit.failure("stream_ended_without_completed");
                audit.finish().await;
                yield fail("upstream SSE stream ended before response.completed".into());
                return;
            }
        }
    };
    with_headers(StatusCode::OK, &headers, Body::from_stream(stream))
}
fn terminal_metrics(err: &SseError, audit: &mut Audit) {
    if let SseError::Terminal { kind, data } = err
        && let Some(response) = data.get("response")
    {
        audit.complete(response, kind);
    }
}

async fn collect(mut up: Upstream, audit: &mut Audit) -> Result<Vec<u8>, SseError> {
    let mut parser = SseParser::new(MAX_AGGREGATE);
    let mut collector = Collector::default();
    let mut remaining = MAX_AGGREGATE;
    loop {
        let chunk = up.body.next().await;
        let received_at = Instant::now();
        let (events, overflow, eof) = match chunk {
            Some(Ok(chunk)) => {
                let len = remaining.min(chunk.len());
                remaining -= len;
                (parser.push(&chunk[..len]), len < chunk.len(), false)
            }
            Some(Err(e)) => return Err(SseError::Protocol(e.to_string())),
            None => (parser.finish(), false, true),
        };
        for event in events {
            let event: Event = event?;
            audit.event(&event, received_at);
            if let Some(response) = collector.consume(&event)? {
                return Ok(response);
            }
        }
        if overflow || remaining == 0 {
            return Err(SseError::TooLarge);
        }
        if eof {
            return Err(SseError::Incomplete);
        }
    }
}
async fn aggregate(up: Upstream, mut audit: Audit, model: Option<&str>) -> Response {
    let bytes = match collect(up, &mut audit).await {
        Ok(bytes) => bytes,
        Err(e) => {
            terminal_metrics(&e, &mut audit);
            audit.failure("stream_aggregation");
            let status = if matches!(e, SseError::TooLarge) {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_GATEWAY
            };
            audit.log(
                "CLIENT_RESPONSE",
                || json!({"status":status.as_u16(),"error":e.to_string()}),
            );
            audit.finish().await;
            if let SseError::Terminal { data, .. } = e {
                let error = json!({"error": {
                    "message":"upstream response did not complete", "type":"upstream_sse_error", "upstream":data
                }});
                return json(status, Bytes::from(error.to_string()));
            }
            return error(
                status,
                &format!(
                    "upstream SSE aggregation failed: {}",
                    debug::redact_text(&e.to_string())
                ),
            );
        }
    };
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    audit.complete_raw(&parsed, "response.completed", Some(&bytes));
    let (body, mode) = if let Some(model) = model {
        match protocol::to_chat(&parsed, model) {
            Ok(v) => (Bytes::from(v.to_string()), "chat_aggregated"),
            Err(e) => {
                return Fault::new(
                    StatusCode::BAD_GATEWAY,
                    "chat_completion_conversion",
                    format!("upstream response conversion failed: {e}"),
                )
                .respond(&mut audit)
                .await;
            }
        }
    } else {
        (Bytes::from(bytes), "aggregated")
    };
    audit.log(
        "CLIENT_RESPONSE",
        || json!({"status":200,"mode":mode,"body":String::from_utf8_lossy(&body)}),
    );
    audit.finish().await;
    json(StatusCode::OK, body)
}
