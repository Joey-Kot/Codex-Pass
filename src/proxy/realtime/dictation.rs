//! A ChatGPT dictation connection carries one manually committed Realtime turn.

use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{future::Future, time::Duration};
use tokio::time::{Instant, timeout_at};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Role, WebSocketConfig},
    },
};
use uuid::Uuid;

use super::super::{Audit, Fault, Server, Snapshot};

const SESSION_TTL: Duration = Duration::from_secs(300);
const CHUNK_BYTES: usize = 16 * 1024;
const MAX_MESSAGE: usize = 128 * 1024;
pub(super) const SAMPLE_RATE: u32 = 24_000;

type Socket = WebSocketStream<reqwest::Upgraded>;

pub(super) enum Update {
    Delta(String),
    Completed(String),
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Event {
    #[serde(rename = "session.started")]
    Started,
    #[serde(rename = "transcript.segment")]
    Segment(Segment),
    #[serde(rename = "transcript.final")]
    Final(Segment),
    #[serde(rename = "session.updated")]
    SessionUpdated { session: Option<SessionState> },
    #[serde(rename = "session.error")]
    SessionError {
        #[serde(default)]
        fatal: bool,
    },
    #[serde(rename = "transcript.failed")]
    TranscriptFailed,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct SessionState {
    status: Option<String>,
}

#[derive(Deserialize)]
struct Segment {
    utterance_id: String,
    revision: u64,
    text: String,
    #[serde(skip)]
    finalized: bool,
}

pub(super) struct Dictation {
    socket: Socket,
    configured_timeout: Duration,
    expires_at: Option<Instant>,
    segments: Vec<Segment>,
    emitted: String,
}

impl Dictation {
    pub(super) async fn start(
        server: &Server,
        account: usize,
        affinity: &str,
        audit: &mut Audit,
    ) -> Result<Self, Fault> {
        let pool = &server.config.pool;
        let snapshot = pool.ensure_fresh(account).await.map_err(|_| auth_error())?;
        audit.selected(account, "", affinity, snapshot.format);
        let configured_timeout = server.config.timeout;
        let socket = match connect(server, &snapshot).await {
            Err(err) if err.status == StatusCode::UNAUTHORIZED => {
                let fresh = pool
                    .refresh(account, &snapshot.token)
                    .await
                    .map_err(|_| auth_error())?;
                connect(server, &fresh).await?
            }
            result => result?,
        };
        let mut dictation = Self {
            socket,
            configured_timeout,
            expires_at: deadline_after(configured_timeout),
            segments: Vec::new(),
            emitted: String::new(),
        };
        dictation
            .send(json!({
                "type": "session.start",
                "dictation_session_id": Uuid::new_v4().to_string(),
                "attempt_id": Uuid::new_v4().to_string(),
                "config": {
                    "input_audio_format": "pcm16",
                    "sample_rate_hz": SAMPLE_RATE,
                    "num_channels": 1,
                    "max_buffer_size_bytes": 4 * 1024 * 1024,
                    "max_utterance_duration_ms": 30_000,
                    "session_ttl_ms": SESSION_TTL.as_millis(),
                    "provider_mode": "streaming_sse",
                    "transcript_delivery_mode": "segment",
                    "vad": {
                        "type": "server_vad",
                        "threshold": 0.5,
                        "prefix_padding_ms": 300,
                        "silence_duration_ms": 500
                    }
                }
            }))
            .await?;
        loop {
            match dictation.read().await? {
                Event::Started => break,
                Event::SessionError { .. } | Event::TranscriptFailed => {
                    return Err(upstream_error("ChatGPT rejected the dictation session"));
                }
                _ => {}
            }
        }
        dictation.expires_at = deadline_after(SESSION_TTL);
        Ok(dictation)
    }

    pub(super) async fn append(&mut self, audio: &[u8]) -> Result<(), Fault> {
        for chunk in audio.chunks(CHUNK_BYTES) {
            self.send(json!({"type":"audio.append", "audio":STANDARD.encode(chunk)}))
                .await?;
        }
        Ok(())
    }

    pub(super) async fn commit(&mut self) -> Result<(), Fault> {
        self.send(json!({"type":"session.close"})).await?;
        self.expires_at = deadline_after(self.configured_timeout);
        Ok(())
    }

    pub(super) async fn update(&mut self) -> Result<Update, Fault> {
        loop {
            match self.read().await? {
                Event::Segment(segment) => self.record(segment, false),
                Event::Final(segment) => self.record(segment, true),
                Event::SessionUpdated {
                    session: Some(session),
                } if session.status.as_deref() == Some("closed") => {
                    return Ok(Update::Completed(self.transcript()));
                }
                Event::SessionError { fatal: true } | Event::TranscriptFailed => {
                    return Err(upstream_error("ChatGPT could not finish the transcription"));
                }
                _ => continue,
            }
            let transcript = self.transcript();
            // Realtime deltas can only append. The completion carries any
            // revisions that replace text already sent to the client.
            if let Some(delta) = transcript.strip_prefix(&self.emitted)
                && !delta.is_empty()
            {
                let delta = delta.to_owned();
                self.emitted = transcript;
                return Ok(Update::Delta(delta));
            }
        }
    }

    fn record(&mut self, mut update: Segment, finalized: bool) {
        update.finalized = finalized;
        if let Some(current) = self
            .segments
            .iter_mut()
            .find(|s| s.utterance_id == update.utterance_id)
        {
            if !current.finalized && (finalized || current.revision < update.revision) {
                *current = update;
            }
        } else {
            self.segments.push(update);
        }
    }

    fn transcript(&self) -> String {
        self.segments
            .iter()
            .map(|segment| segment.text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    async fn send(&mut self, message: Value) -> Result<(), Fault> {
        within(self.operation_deadline(), async {
            self.socket
                .send(Message::Text(message.to_string().into()))
                .await
                .map_err(|_| upstream_error("could not send audio to ChatGPT dictation"))
        })
        .await
    }

    async fn read(&mut self) -> Result<Event, Fault> {
        within(self.operation_deadline(), async {
            while let Some(message) = self.socket.next().await {
                match message {
                    Ok(Message::Text(text)) => {
                        return serde_json::from_str(&text).map_err(|_| {
                            upstream_error("ChatGPT dictation returned an invalid event")
                        });
                    }
                    Ok(Message::Ping(_)) => {
                        self.socket.flush().await.map_err(|_| {
                            upstream_error("could not acknowledge ChatGPT dictation")
                        })?;
                    }
                    Ok(Message::Close(_)) | Err(_) => break,
                    _ => {}
                }
            }
            Err(upstream_error("ChatGPT closed the dictation connection"))
        })
        .await
    }

    fn operation_deadline(&self) -> Option<Instant> {
        [self.expires_at, deadline_after(self.configured_timeout)]
            .into_iter()
            .flatten()
            .min()
    }
}

async fn connect(server: &Server, auth: &Snapshot) -> Result<Socket, Fault> {
    within(
        deadline_after(server.config.timeout),
        upgrade_upstream(server, auth),
    )
    .await
}

async fn upgrade_upstream(server: &Server, auth: &Snapshot) -> Result<Socket, Fault> {
    let key = generate_key();
    let accept = derive_accept_key(key.as_bytes());
    let response = server
        .realtime_client
        .get(format!(
            "{}/dictation/stream?dictation_surface=composer&client_type=desktop",
            server.chatgpt_backend()
        ))
        .bearer_auth(&auth.token)
        .header("chatgpt-account-id", &auth.account_id)
        .header(header::USER_AGENT, "codex-cli")
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, key)
        .header(
            header::SEC_WEBSOCKET_PROTOCOL,
            "chatgpt-dictation, codex-desktop",
        )
        .send()
        .await
        .map_err(|err| {
            if err.is_timeout() {
                timed_out()
            } else {
                upstream_error("could not connect to ChatGPT dictation")
            }
        })?;
    let status = response.status();
    if status != StatusCode::SWITCHING_PROTOCOLS {
        return Err(Fault::new(
            status,
            "upstream_handshake",
            format!("ChatGPT dictation handshake returned HTTP {status}"),
        ));
    }
    let headers = response.headers();
    if !has_token(headers, header::CONNECTION, "upgrade")
        || !has_token(headers, header::UPGRADE, "websocket")
        || headers
            .get(header::SEC_WEBSOCKET_ACCEPT)
            .is_none_or(|v| v != accept.as_str())
        || headers.contains_key(header::SEC_WEBSOCKET_EXTENSIONS)
        || headers
            .get(header::SEC_WEBSOCKET_PROTOCOL)
            .is_some_and(|v| v != "chatgpt-dictation" && v != "codex-desktop")
    {
        return Err(upstream_error(
            "invalid ChatGPT dictation WebSocket handshake",
        ));
    }
    let upgraded = response
        .upgrade()
        .await
        .map_err(|_| upstream_error("could not upgrade the ChatGPT dictation connection"))?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    Ok(WebSocketStream::from_raw_socket(upgraded, Role::Client, Some(config)).await)
}

fn has_token(headers: &HeaderMap, name: HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| value.trim().eq_ignore_ascii_case(token))
}

fn deadline_after(duration: Duration) -> Option<Instant> {
    if duration.is_zero() {
        None
    } else {
        Instant::now().checked_add(duration)
    }
}

async fn within<T>(
    deadline: Option<Instant>,
    operation: impl Future<Output = Result<T, Fault>>,
) -> Result<T, Fault> {
    match deadline {
        Some(deadline) => timeout_at(deadline, operation)
            .await
            .map_err(|_| timed_out())?,
        None => operation.await,
    }
}

fn auth_error() -> Fault {
    Fault::new(
        StatusCode::BAD_GATEWAY,
        "oauth_token_refresh",
        "ChatGPT authentication refresh failed",
    )
}

fn upstream_error(message: &str) -> Fault {
    Fault::new(StatusCode::BAD_GATEWAY, "upstream_dictation", message)
}

fn timed_out() -> Fault {
    Fault::new(
        StatusCode::GATEWAY_TIMEOUT,
        "upstream_timeout",
        "ChatGPT dictation timed out",
    )
}
