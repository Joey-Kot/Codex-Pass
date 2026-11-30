//! Client WebSockets for Realtime transcription and conversations.

mod dictation;
mod voice;

use axum::{
    extract::{
        FromRequestParts, Request,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use futures_util::{Sink, SinkExt};
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{future::pending, sync::Arc, time::Duration};
use tokio::time::timeout;
use uuid::Uuid;

use super::{Audit, Fault, Server, authorized_key, header_text};
use crate::supervisor::{ActiveRequest, ShutdownSignal};
use dictation::{Dictation, SAMPLE_RATE, Update};

// The public API allows up to 15 MiB of audio in one append, plus Base64 and JSON.
const MAX_CLIENT_MESSAGE: usize = 20 * 1024 * 1024 + 4096;
const CLIENT_WRITE_LIMIT: Duration = Duration::from_secs(15);
const DEFAULT_MODEL: &str = "gpt-live-transcribe";

pub(super) enum Mode {
    Transcription,
    Voice(String),
}

impl Mode {
    pub(super) fn parse(query: Option<&str>) -> Option<Self> {
        let query = query?;
        if query == "intent=transcription" {
            return Some(Self::Transcription);
        }
        let model = query.strip_prefix("model=")?;
        if model.contains('&') {
            return None;
        }
        let model = percent_decode_str(model).decode_utf8().ok()?;
        if model.is_empty() || model.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return None;
        }
        Some(Self::Voice(model.into_owned()))
    }
}

pub(super) fn authorized_protocol(keys: &[[u8; 32]], headers: &HeaderMap) -> bool {
    headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|value| value.trim().strip_prefix("openai-insecure-api-key."))
        .any(|key| authorized_key(keys, key))
}

pub(super) async fn upgrade(
    server: Arc<Server>,
    request: Request,
    mut audit: Audit,
    mode: Mode,
) -> Response {
    let (mut parts, _) = request.into_parts();
    let affinity = header_text(&parts.headers, "session-id").to_owned();
    let limit = server.config.max_body.min(MAX_CLIENT_MESSAGE);
    let ws = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(ws) => ws,
        Err(rejection) => {
            return Fault::new(
                rejection.status(),
                "websocket_upgrade",
                "a valid WebSocket upgrade is required",
            )
            .respond(&mut audit)
            .await;
        }
    };
    let active = parts.extensions.remove::<Arc<ActiveRequest>>();
    let shutdown = parts.extensions.remove::<ShutdownSignal>();
    audit.log("CLIENT_REQUEST", || match &mode {
        Mode::Transcription => json!({"method":"GET", "url":"/v1/realtime?intent=transcription"}),
        Mode::Voice(model) => json!({"method":"GET", "url":"/v1/realtime", "model":model}),
    });
    ws.protocols(["realtime"])
        .max_frame_size(limit)
        .max_message_size(limit)
        .on_upgrade(move |mut socket| async move {
            let _active = active;
            let result = tokio::select! {
                _ = wait_shutdown(shutdown) => Ok(()),
                result = async {
                    match mode {
                        Mode::Transcription => bridge(&mut socket, &server, &affinity, &mut audit).await,
                        Mode::Voice(model) => voice::bridge(&mut socket, &server, &model, &affinity, &mut audit).await,
                    }
                } => result,
            };
            if let Err(fault) = result
                && fault.kind != "client_canceled"
            {
                audit.failure(fault.kind);
                audit.log(
                    "ERROR",
                    || json!({"operation":fault.kind, "error":fault.message}),
                );
                let _ = send_error(
                    &mut socket,
                    None,
                    "server_error",
                    fault.kind,
                    &fault.message,
                )
                .await;
            }
            let _ = timeout(Duration::from_secs(1), socket.close()).await;
            audit.finish().await;
        })
}

async fn wait_shutdown(signal: Option<ShutdownSignal>) {
    if let Some(ShutdownSignal(mut signal)) = signal {
        let _ = signal.changed().await;
    } else {
        pending().await
    }
}

#[derive(Deserialize)]
struct ClientEvent {
    event_id: Option<String>,
    #[serde(flatten)]
    command: Command,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Command {
    #[serde(rename = "session.update")]
    Configure { session: Box<Settings> },
    #[serde(rename = "input_audio_buffer.append")]
    Append { audio: String },
    #[serde(rename = "input_audio_buffer.commit")]
    Commit,
    #[serde(rename = "input_audio_buffer.clear")]
    Clear,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    #[serde(rename = "type")]
    kind: Option<String>,
    audio: Option<AudioSettings>,
    include: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AudioSettings {
    input: Option<InputSettings>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputSettings {
    format: Option<AudioFormat>,
    transcription: Option<TranscriptionSettings>,
    turn_detection: Option<Value>,
    noise_reduction: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AudioFormat {
    #[serde(rename = "type")]
    kind: String,
    rate: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TranscriptionSettings {
    model: Option<String>,
}

struct Session {
    id: String,
    model: String,
}

impl Session {
    fn new() -> Self {
        Self {
            id: id("sess"),
            model: DEFAULT_MODEL.to_owned(),
        }
    }

    fn configure(&mut self, settings: Settings) -> Result<(), &'static str> {
        if settings
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "transcription")
        {
            return Err("session.type must be transcription");
        }
        if settings.include.is_some_and(|include| !include.is_empty()) {
            return Err("additional transcription output fields are unavailable");
        }
        let Some(input) = settings.audio.and_then(|audio| audio.input) else {
            return Ok(());
        };
        if input.format.is_some_and(|format| {
            format.kind != "audio/pcm" || format.rate.is_some_and(|rate| rate != SAMPLE_RATE)
        }) {
            return Err("audio format must be 24 kHz mono PCM16 (audio/pcm)");
        }
        if input.turn_detection.is_some() || input.noise_reduction.is_some() {
            return Err("use manual commits with turn_detection and noise_reduction set to null");
        }
        if let Some(model) = input
            .transcription
            .and_then(|transcription| transcription.model)
        {
            if model.trim().is_empty() {
                return Err("transcription model must not be empty");
            }
            self.model = model;
        }
        Ok(())
    }

    fn event(&self, kind: &str) -> Value {
        json!({
            "type":kind, "session":{
                "id":self.id, "object":"realtime.transcription_session", "type":"transcription",
                "audio":{"input":{
                    "format":{"type":"audio/pcm", "rate":SAMPLE_RATE},
                    "transcription":{"model":self.model},
                    "turn_detection":null,
                    "noise_reduction":null
                }}
            }
        })
    }
}

struct Turn {
    source: Dictation,
    item_id: String,
    audio_bytes: u64,
    committed: bool,
}

async fn bridge(
    socket: &mut WebSocket,
    server: &Server,
    affinity: &str,
    audit: &mut Audit,
) -> Result<(), Fault> {
    let account = server.config.pool.select("", affinity);
    let mut session = Session::new();
    let mut turn: Option<Turn> = None;
    let mut previous_item = None;
    let mut queued = None;
    emit(socket, session.event("session.created")).await?;
    loop {
        let finishing = turn.as_ref().is_some_and(|turn| turn.committed);
        let can_read = !finishing || queued.is_none();
        let input = async {
            if let Some(message) = queued.take() {
                Some(Ok(Message::Text(message)))
            } else {
                socket.recv().await
            }
        };
        tokio::select! {
            message = input, if can_read => {
                let message = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Binary(_))) => {
                        invalid(socket, None, "invalid_event", "Realtime events must be JSON text").await?;
                        continue;
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return Ok(()),
                };
                // Preserve the next turn's first event while the current turn
                // finishes, and let TCP backpressure the rest.
                if finishing {
                    queued = Some(message);
                    continue;
                }
                let Ok(ClientEvent { event_id, command }) = serde_json::from_str(&message) else {
                    invalid(socket, None, "invalid_event", "malformed or unsupported Realtime event fields").await?;
                    continue;
                };
                let event_id = event_id.as_deref();
                match command {
                    Command::Configure { .. } if turn.is_some() => {
                        invalid(socket, event_id, "invalid_session_update", "finish or clear the current turn before updating the session").await?;
                    }
                    Command::Configure { session: settings } => {
                        match session.configure(*settings) {
                            Ok(()) => emit(socket, session.event("session.updated")).await?,
                            Err(message) => invalid(socket, event_id, "invalid_session_update", message).await?,
                        }
                    }
                    Command::Append { audio } => {
                        let Some(audio) = decode_audio(&audio).filter(|audio| audio.len().is_multiple_of(2)) else {
                            invalid(socket, event_id, "invalid_audio", "audio must be nonempty Base64-encoded PCM16").await?;
                            continue;
                        };
                        if turn.is_none() {
                            turn = Some(Turn {
                                source: Dictation::start(server, account, affinity, audit).await?,
                                item_id: id("item"),
                                audio_bytes: 0,
                                committed: false,
                            });
                        }
                        let current = turn.as_mut().expect("turn is active");
                        current.source.append(&audio).await?;
                        current.audio_bytes += audio.len() as u64;
                    }
                    Command::Commit => {
                        let Some(current) = turn.as_mut() else {
                            invalid(socket, event_id, "input_audio_buffer_commit_empty", "append audio before committing the buffer").await?;
                            continue;
                        };
                        current.source.commit().await?;
                        current.committed = true;
                        emit(socket, json!({
                            "type":"input_audio_buffer.committed",
                            "item_id":current.item_id,
                            "previous_item_id":previous_item
                        })).await?;
                        previous_item = Some(current.item_id.clone());
                    }
                    Command::Clear => {
                        turn = None;
                        emit(socket, json!({"type":"input_audio_buffer.cleared"})).await?;
                    }
                    Command::Unknown => {
                        invalid(socket, event_id, "unsupported_event", "this endpoint accepts Realtime transcription events").await?;
                    }
                }
            }
            update = dictation_update(&mut turn) => {
                let current = turn.as_ref().expect("a dictation update requires a turn");
                match update {
                    Ok(Update::Delta(delta)) => emit(socket, json!({
                        "type":"conversation.item.input_audio_transcription.delta",
                        "item_id":current.item_id, "content_index":0, "delta":delta
                    })).await?,
                    Ok(Update::Completed(transcript)) if current.committed => {
                        let seconds = current.audio_bytes as f64 / (2.0 * f64::from(SAMPLE_RATE));
                        audit.transcribed(&session.model, Duration::from_secs_f64(seconds));
                        emit(socket, json!({
                            "type":"conversation.item.input_audio_transcription.completed",
                            "item_id":current.item_id, "content_index":0, "transcript":transcript,
                            "usage":{"type":"duration", "seconds":seconds}
                        })).await?;
                        audit.success();
                        turn = None;
                    }
                    Ok(Update::Completed(_)) => return Err(Fault::new(
                        StatusCode::BAD_GATEWAY,
                        "upstream_dictation",
                        "ChatGPT closed the dictation session before commit",
                    )),
                    Err(fault) => {
                        if current.committed {
                            emit(socket, json!({
                                "type":"conversation.item.input_audio_transcription.failed",
                                "item_id":current.item_id, "content_index":0,
                                "error":{"type":"server_error", "code":fault.kind, "message":fault.message}
                            })).await?;
                        }
                        return Err(fault);
                    }
                }
            }
        }
    }
}

async fn dictation_update(turn: &mut Option<Turn>) -> Result<Update, Fault> {
    match turn {
        Some(turn) => turn.source.update().await,
        None => pending().await,
    }
}

fn decode_audio(encoded: &str) -> Option<Vec<u8>> {
    let audio = STANDARD
        .decode(encoded)
        .or_else(|_| STANDARD_NO_PAD.decode(encoded))
        .ok()?;
    (!audio.is_empty()).then_some(audio)
}

fn id(prefix: &str) -> String {
    format!("{prefix}_{}", Uuid::new_v4().simple())
}

async fn invalid(
    socket: &mut WebSocket,
    event_id: Option<&str>,
    code: &str,
    message: &str,
) -> Result<(), Fault> {
    send_error(socket, event_id, "invalid_request_error", code, message).await
}

async fn send_error(
    socket: &mut WebSocket,
    event_id: Option<&str>,
    kind: &str,
    code: &str,
    message: &str,
) -> Result<(), Fault> {
    write_event(socket, error_event(event_id, kind, code, message)).await
}

fn error_event(event_id: Option<&str>, kind: &str, code: &str, message: &str) -> Value {
    json!({
        "type":"error",
        "event_id":id("event"),
        "error":{"type":kind, "code":code, "message":message, "event_id":event_id}
    })
}

async fn emit(socket: &mut WebSocket, mut event: Value) -> Result<(), Fault> {
    event["event_id"] = json!(id("event"));
    write_event(socket, event).await
}

async fn write_event<S: Sink<Message> + Unpin>(socket: &mut S, event: Value) -> Result<(), Fault> {
    timeout(
        CLIENT_WRITE_LIMIT,
        socket.send(Message::Text(event.to_string().into())),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(|| {
        Fault::new(
            StatusCode::BAD_REQUEST,
            "client_canceled",
            "client disconnected",
        )
    })
}
