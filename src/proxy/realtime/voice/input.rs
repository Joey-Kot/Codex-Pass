use std::{collections::VecDeque, future::pending, sync::Mutex, time::Duration};

use axum::{
    body::Bytes,
    extract::ws::{Message, Utf8Bytes, WebSocket},
    http::StatusCode,
};
use futures_util::{StreamExt, stream::SplitStream};
use opusic_c::{Application, Channels, Encoder};
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, mpsc, oneshot},
    time::{Instant, sleep_until, timeout},
};
use uuid::Uuid;
use webrtc::{
    data_channel::RTCDataChannel,
    rtp::{header::Header, packet::Packet},
    track::track_local::track_local_static_rtp::TrackLocalStaticRTP,
};

use super::super::{Fault, MAX_CLIENT_MESSAGE, decode_audio, error_event, id};
use super::{
    codec::{Format, INPUT_FORMAT, OUTPUT_FORMAT},
    peer::{Event, FRAME, MEDIA_CLOCK, SAMPLES, fault, write_audio},
    replies::Replies,
};

const DEFAULT_SILENCE_MS: u64 = 500;
pub(super) const MAX_PENDING_COMMANDS: usize = 1024;

pub(super) async fn read(
    mut socket: SplitStream<&mut WebSocket>,
    queue: &Queue,
    output: &mpsc::Sender<Event>,
) {
    loop {
        let mut text = match socket.next().await {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Binary(_))) => {
                invalid(output, None, "Realtime events must be JSON text").await;
                continue;
            }
            Some(Ok(Message::Close(_)) | Err(_)) | None => return,
        };
        let Ok(mut event) = serde_json::from_str::<Value>(&text) else {
            invalid(output, None, "malformed Realtime event").await;
            continue;
        };
        let event_id = event["event_id"].as_str().map(str::to_owned);
        let effect = match event["type"].as_str() {
            Some("input_audio_buffer.append") => {
                let Some(audio) = event["audio"].as_str().and_then(decode_audio) else {
                    invalid(
                        output,
                        event_id.as_deref(),
                        "audio must be nonempty Base64-encoded audio samples",
                    )
                    .await;
                    continue;
                };
                let command = Command::Append {
                    audio,
                    offset: 0,
                    event_id: event_id.clone(),
                };
                enqueue(queue, command, output, event_id.as_deref()).await;
                continue;
            }
            Some("input_audio_buffer.commit") => Effect::Commit,
            Some("input_audio_buffer.clear") => Effect::Clear,
            Some(kind @ ("session.update" | "response.create")) => {
                let options = if kind == "session.update" {
                    &event["session"]
                } else {
                    &event["response"]
                };
                let (Ok(input), Ok(reply_format)) = (
                    requested_format(options, INPUT_FORMAT),
                    requested_format(options, OUTPUT_FORMAT),
                ) else {
                    invalid(
                        output,
                        event_id.as_deref(),
                        "audio format must be 24 kHz audio/pcm, audio/pcmu, or audio/pcma",
                    )
                    .await;
                    continue;
                };
                if kind == "session.update" {
                    let vad = options
                        .pointer("/audio/input/turn_detection")
                        .map(vad_frames);
                    let format = input.map(|format| {
                        let request_id = event_id.clone().unwrap_or_else(|| id("event"));
                        if event_id.is_none() {
                            event["event_id"] = json!(request_id);
                            text = event.to_string().into();
                        }
                        (format, request_id)
                    });
                    Effect::Configure { format, vad }
                } else {
                    Effect::Create(reply_format)
                }
            }
            Some(_) => Effect::Forward,
            None => {
                invalid(
                    output,
                    event_id.as_deref(),
                    "Realtime event requires a type",
                )
                .await;
                continue;
            }
        };
        enqueue(
            queue,
            Command::Control { text, effect },
            output,
            event_id.as_deref(),
        )
        .await;
    }
}

pub(super) async fn send(
    queue: &Queue,
    control: &RTCDataChannel,
    track: &TrackLocalStaticRTP,
    output: &mpsc::Sender<Event>,
    limit: Duration,
) -> Result<(), Fault> {
    let mut media = InputAudio::new()?;
    loop {
        match queue.next(&mut media).await {
            Action::Audio => media.send(track).await?,
            Action::InvalidAudio(event_id) => {
                invalid(
                    output,
                    event_id.as_deref(),
                    "PCM16 audio must contain complete samples",
                )
                .await;
            }
            Action::Control { text, effect } => {
                let text = if let Effect::Create(format) = effect {
                    let prepared = queue.replies.lock().unwrap().prepare(text, format);
                    match prepared {
                        Ok(text) => text,
                        Err((event_id, message)) => {
                            invalid(output, event_id.as_deref(), message).await;
                            continue;
                        }
                    }
                } else {
                    text
                };
                // Decode queued appends with the accepted format, including when
                // the client sends them before receiving session.updated.
                let confirmation = match &effect {
                    Effect::Configure {
                        format: Some((format, event_id)),
                        ..
                    } if *format != media.format => {
                        Some((*format, queue.expect_format(*format, event_id)))
                    }
                    _ => None,
                };
                control
                    .send_text(text.as_str())
                    .await
                    .map_err(|_| fault("could not send a Realtime control event"))?;
                if let Effect::Configure { vad, .. } = effect {
                    if let Some((format, confirmation)) = confirmation {
                        if !wait_for_format(confirmation, limit).await? {
                            continue;
                        }
                        media.set_format(format)?;
                    }
                    if let Some(frames) = vad {
                        media.vad_frames = frames;
                        media.silence_frames = media.silence_frames.min(frames);
                    }
                }
            }
        }
    }
}

fn requested_format(options: &Value, path: &str) -> Result<Option<Format>, ()> {
    options
        .pointer(path)
        .map(|format| Format::parse(format).ok_or(()))
        .transpose()
}

async fn wait_for_format(
    confirmation: oneshot::Receiver<bool>,
    limit: Duration,
) -> Result<bool, Fault> {
    let result = if limit.is_zero() {
        confirmation.await
    } else {
        timeout(limit, confirmation).await.map_err(|_| {
            Fault::new(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream_timeout",
                "Realtime input audio format update timed out",
            )
        })?
    };
    result.map_err(|_| fault("could not confirm the Realtime input audio format"))
}

async fn invalid(output: &mpsc::Sender<Event>, event_id: Option<&str>, message: &str) {
    let event = error_event(event_id, "invalid_request_error", "invalid_event", message);
    let _ = output.send(Event::ClientError(event)).await;
}

async fn enqueue(
    queue: &Queue,
    command: Command,
    output: &mpsc::Sender<Event>,
    event_id: Option<&str>,
) {
    if !queue.push(command) {
        let event = error_event(
            event_id,
            "invalid_request_error",
            "input_queue_full",
            "too many pending Realtime commands or audio bytes",
        );
        let _ = output.send(Event::ClientError(event)).await;
    }
}

enum Command {
    Append {
        audio: Vec<u8>,
        offset: usize,
        event_id: Option<String>,
    },
    Control {
        text: Utf8Bytes,
        effect: Effect,
    },
}

enum Effect {
    Forward,
    Create(Option<Format>),
    Commit,
    Clear,
    Configure {
        format: Option<(Format, String)>,
        vad: Option<u64>,
    },
}

impl Effect {
    fn flushes_audio(&self, format: Format) -> bool {
        match self {
            Self::Commit => true,
            Self::Configure {
                format: Some((next, _)),
                ..
            } => *next != format,
            _ => false,
        }
    }
}

impl Command {
    fn size(&self) -> usize {
        match self {
            Self::Append {
                audio, event_id, ..
            } => audio.len() + event_id.as_ref().map_or(0, String::len),
            Self::Control {
                text,
                effect:
                    Effect::Configure {
                        format: Some((_, id)),
                        ..
                    },
            } => text.len() + id.len(),
            Self::Control { text, .. } => text.len(),
        }
    }

    fn is_append_or_commit(&self) -> bool {
        matches!(
            self,
            Self::Append { .. }
                | Self::Control {
                    effect: Effect::Commit,
                    ..
                }
        )
    }
}

enum Action {
    Audio,
    InvalidAudio(Option<String>),
    Control { text: Utf8Bytes, effect: Effect },
}

#[derive(Default)]
pub(super) struct Queue {
    pending: Mutex<PendingInput>,
    changed: Notify,
    format_change: Mutex<Option<FormatChange>>,
    replies: Mutex<Replies>,
}

struct FormatChange {
    format: Format,
    event_id: String,
    confirmation: oneshot::Sender<bool>,
}

impl Queue {
    fn expect_format(&self, format: Format, event_id: &str) -> oneshot::Receiver<bool> {
        let (confirmation, received) = oneshot::channel();
        *self.format_change.lock().unwrap() = Some(FormatChange {
            format,
            event_id: event_id.to_owned(),
            confirmation,
        });
        received
    }

    pub(super) fn observe(&self, event: &mut Value) {
        self.confirm_format(event);
        self.replies.lock().unwrap().observe(event);
    }

    fn confirm_format(&self, event: &Value) {
        let mut pending = self.format_change.lock().unwrap();
        let Some(change) = &*pending else {
            return;
        };
        let accepted = match event["type"].as_str() {
            Some("session.updated")
                if event["session"]
                    .pointer(INPUT_FORMAT)
                    .and_then(Format::parse)
                    == Some(change.format) =>
            {
                true
            }
            Some("error") if event["error"]["event_id"].as_str() == Some(&change.event_id) => false,
            _ => return,
        };
        let _ = pending.take().unwrap().confirmation.send(accepted);
    }

    fn push(&self, command: Command) -> bool {
        let accepted = self.pending.lock().unwrap().push(command);
        if accepted {
            self.changed.notify_one();
        }
        accepted
    }

    async fn next(&self, media: &mut InputAudio) -> Action {
        loop {
            let due = {
                let mut pending = self.pending.lock().unwrap();
                match pending.due(media) {
                    Some(due) if due <= Instant::now() => {
                        if let Some(action) = pending.take_action(media) {
                            return action;
                        }
                        continue;
                    }
                    due => due,
                }
            };
            tokio::select! {
                _ = self.changed.notified() => {}
                _ = async {
                    match due {
                        Some(due) => sleep_until(due).await,
                        None => pending().await,
                    }
                } => {}
            }
        }
    }
}

#[derive(Default)]
struct PendingInput {
    commands: VecDeque<Command>,
    bytes: usize,
}

impl PendingInput {
    fn push(&mut self, command: Command) -> bool {
        let clear = matches!(
            &command,
            Command::Control {
                effect: Effect::Clear,
                ..
            }
        );
        // A clear discards unsent audio and commits for that audio, even while
        // the sender is waiting for the next frame. Other controls stay ordered.
        let (count, bytes) = if clear {
            self.commands
                .iter()
                .filter(|pending| !pending.is_append_or_commit())
                .fold((0, 0), |(count, bytes), pending| {
                    (count + 1, bytes + pending.size())
                })
        } else {
            (self.commands.len(), self.bytes)
        };
        let bytes = bytes + command.size();
        if count >= MAX_PENDING_COMMANDS || bytes > MAX_CLIENT_MESSAGE {
            return false;
        }
        if clear {
            self.commands
                .retain(|pending| !pending.is_append_or_commit());
        }
        self.bytes = bytes;
        self.commands.push_back(command);
        true
    }

    fn pop(&mut self) -> Option<Command> {
        let command = self.commands.pop_front()?;
        self.bytes -= command.size();
        Some(command)
    }

    fn due(&self, media: &InputAudio) -> Option<Instant> {
        match self.commands.front() {
            Some(Command::Append { .. }) => Some(media.due()),
            Some(Command::Control { effect, .. })
                if media.filled > 0 && effect.flushes_audio(media.format) =>
            {
                Some(media.due())
            }
            Some(Command::Control {
                effect: Effect::Commit,
                ..
            }) => {
                // Let RTP arrive at the upstream buffer before the commit
                // travels over the separate control channel.
                Some(
                    media
                        .last_frame
                        .map_or_else(Instant::now, |at| at + FRAME * 4),
                )
            }
            Some(Command::Control { .. }) => Some(Instant::now()),
            None if media.silence_frames > 0 => Some(media.due()),
            None => None,
        }
    }

    fn take_action(&mut self, media: &mut InputAudio) -> Option<Action> {
        match self.commands.front_mut() {
            Some(Command::Append { audio, offset, .. }) => {
                if media.format == Format::Pcm16 && !audio.len().is_multiple_of(2) {
                    let Some(Command::Append { event_id, .. }) = self.pop() else {
                        unreachable!()
                    };
                    return Some(Action::InvalidAudio(event_id));
                }
                *offset += media.fill(&audio[*offset..]);
                if *offset == audio.len() {
                    self.pop();
                }
                (media.filled == media.frame_samples()).then_some(Action::Audio)
            }
            Some(Command::Control { effect, .. })
                if media.filled > 0 && effect.flushes_audio(media.format) =>
            {
                media.pad();
                Some(Action::Audio)
            }
            Some(Command::Control { .. }) => {
                let Some(Command::Control { text, effect }) = self.pop() else {
                    unreachable!()
                };
                match effect {
                    Effect::Commit => media.silence_frames = 0,
                    Effect::Clear => {
                        media.filled = 0;
                        media.silence_frames = 0;
                    }
                    Effect::Configure { .. } | Effect::Forward | Effect::Create(_) => {}
                }
                Some(Action::Control { text, effect })
            }
            None => {
                media.pad();
                media.silence_frames -= 1;
                Some(Action::Audio)
            }
        }
    }
}

struct InputAudio {
    encoder: Encoder,
    format: Format,
    samples: [u16; SAMPLES],
    filled: usize,
    last_frame: Option<Instant>,
    sequence: u16,
    timestamp: u32,
    silence_frames: u64,
    vad_frames: u64,
}

impl InputAudio {
    fn new() -> Result<Self, Fault> {
        let seed = Uuid::new_v4().as_u128();
        let format = Format::default();
        Ok(Self {
            encoder: opus_encoder(format)?,
            format,
            samples: [0; SAMPLES],
            filled: 0,
            last_frame: None,
            sequence: seed as u16,
            timestamp: (seed >> 64) as u32,
            silence_frames: 0,
            vad_frames: silence_frames(DEFAULT_SILENCE_MS),
        })
    }

    fn set_format(&mut self, format: Format) -> Result<(), Fault> {
        if self.format.sample_rate() != format.sample_rate() {
            self.encoder = opus_encoder(format)?;
        }
        self.format = format;
        Ok(())
    }

    fn frame_samples(&self) -> usize {
        self.format.sample_rate() as usize / 50
    }

    fn fill(&mut self, audio: &[u8]) -> usize {
        let size = self.frame_samples();
        let available = &mut self.samples[self.filled..size];
        let (count, bytes) = match self.format {
            Format::Pcm16 => {
                let pcm = audio.as_chunks::<2>().0;
                let count = pcm.len().min(available.len());
                for (dst, &src) in available.iter_mut().zip(pcm) {
                    *dst = u16::from_le_bytes(src);
                }
                (count, count * 2)
            }
            Format::G711(law) => {
                let count = audio.len().min(available.len());
                for (dst, &src) in available.iter_mut().zip(audio) {
                    *dst = law.decode(src) as u16;
                }
                (count, count)
            }
        };
        self.filled += count;
        self.silence_frames = self.vad_frames;
        bytes
    }

    fn due(&self) -> Instant {
        self.last_frame.map_or_else(Instant::now, |at| at + FRAME)
    }

    fn pad(&mut self) {
        let size = self.frame_samples();
        self.samples[self.filled..size].fill(0);
    }

    async fn send(&mut self, track: &TrackLocalStaticRTP) -> Result<(), Fault> {
        let now = Instant::now();
        let marker = self
            .last_frame
            .is_none_or(|previous| now - previous >= FRAME * 2);
        if let Some(previous) = self.last_frame {
            let intervals = ((now - previous).as_millis() / FRAME.as_millis()).max(1) as u32;
            self.timestamp = self
                .timestamp
                .wrapping_add((MEDIA_CLOCK / 50).wrapping_mul(intervals));
        }
        let mut compressed = [0; 1276];
        let samples = &self.samples[..self.frame_samples()];
        let size = self
            .encoder
            .encode_to_slice(samples, &mut compressed)
            .map_err(|_| fault("could not encode an Opus frame"))?;
        write_audio(
            track,
            Packet {
                header: Header {
                    version: 2,
                    marker,
                    sequence_number: self.sequence,
                    timestamp: self.timestamp,
                    ..Default::default()
                },
                payload: Bytes::copy_from_slice(&compressed[..size]),
            },
        )
        .await?;
        self.sequence = self.sequence.wrapping_add(1);
        self.last_frame = Some(now);
        self.filled = 0;
        Ok(())
    }
}

fn opus_encoder(format: Format) -> Result<Encoder, Fault> {
    Encoder::new(Channels::Mono, format.sample_rate(), Application::Voip)
        .map_err(|_| fault("could not initialize the Opus encoder"))
}

fn vad_frames(vad: &Value) -> u64 {
    if vad.is_null() {
        return 0;
    }
    silence_frames(
        vad["silence_duration_ms"]
            .as_u64()
            .filter(|ms| *ms <= 10_000)
            .unwrap_or(DEFAULT_SILENCE_MS),
    )
}

fn silence_frames(silence_ms: u64) -> u64 {
    silence_ms.div_ceil(FRAME.as_millis() as u64) + 5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_appends_count_and_release_the_retained_event_id() {
        let append = || Command::Append {
            audio: vec![0],
            offset: 0,
            event_id: Some("client-event".into()),
        };
        let size = 1 + "client-event".len();
        let mut nearly_full = PendingInput {
            bytes: MAX_CLIENT_MESSAGE - size + 1,
            ..Default::default()
        };
        assert!(!nearly_full.push(append()));

        let mut pending = PendingInput::default();
        assert!(pending.push(append()));
        assert_eq!(pending.bytes, size);
        let mut media = InputAudio::new().map_err(|err| err.message).unwrap();
        assert!(
            matches!(pending.take_action(&mut media), Some(Action::InvalidAudio(Some(id))) if id == "client-event")
        );
        assert_eq!(pending.bytes, 0);
        assert!(pending.push(append()));
        assert!(pending.push(Command::Control {
            text: "clear".into(),
            effect: Effect::Clear
        }));
        assert_eq!(pending.bytes, "clear".len());
    }

    #[tokio::test(start_paused = true)]
    async fn commit_follows_the_last_padded_frame_and_precedes_response_create() {
        let queue = Queue::default();
        assert!(queue.push(Command::Append {
            audio: vec![1, 0, 2, 0],
            offset: 0,
            event_id: None,
        }));
        for (text, effect) in [("commit", Effect::Commit), ("create", Effect::Forward)] {
            assert!(queue.push(Command::Control {
                text: text.into(),
                effect
            }));
        }

        let mut media = InputAudio::new().map_err(|err| err.message).unwrap();
        assert!(matches!(queue.next(&mut media).await, Action::Audio));
        assert_eq!(&media.samples[..3], &[1, 2, 0]);
        media.filled = 0;
        let sent = Instant::now();
        media.last_frame = Some(sent);
        assert!(
            matches!(queue.next(&mut media).await, Action::Control { text, .. } if text.as_str() == "commit")
        );
        assert!(Instant::now() - sent >= FRAME * 4);
        assert!(
            matches!(queue.next(&mut media).await, Action::Control { text, .. } if text.as_str() == "create")
        );
    }
}
