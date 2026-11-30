use std::{collections::VecDeque, future::pending, sync::Mutex};

use axum::{
    body::Bytes,
    extract::ws::{Message, Utf8Bytes, WebSocket},
};
use futures_util::{StreamExt, stream::SplitStream};
use opusic_c::{Application, Channels, Encoder, SampleRate};
use serde_json::Value;
use tokio::{
    sync::{Notify, mpsc},
    time::{Instant, sleep_until},
};
use uuid::Uuid;
use webrtc::{
    data_channel::RTCDataChannel,
    rtp::{header::Header, packet::Packet},
    track::track_local::track_local_static_rtp::TrackLocalStaticRTP,
};

use super::super::{Fault, MAX_CLIENT_MESSAGE, decode_audio, error_event};
use super::peer::{Event, FRAME, MEDIA_CLOCK, RATE, SAMPLES, fault, write_audio};

const DEFAULT_SILENCE_MS: u64 = 500;
const MAX_PENDING_COMMANDS: usize = 1024;

pub(super) async fn read(
    mut socket: SplitStream<&mut WebSocket>,
    queue: &Queue,
    output: &mpsc::Sender<Event>,
) {
    loop {
        let text = match socket.next().await {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Binary(_))) => {
                invalid(output, None, "Realtime events must be JSON text").await;
                continue;
            }
            Some(Ok(Message::Close(_)) | Err(_)) | None => return,
        };
        let Ok(event) = serde_json::from_str::<Value>(&text) else {
            invalid(output, None, "malformed Realtime event").await;
            continue;
        };
        let event_id = event["event_id"].as_str();
        let effect = match event["type"].as_str() {
            Some("input_audio_buffer.append") => {
                let Some(pcm) = event["audio"].as_str().and_then(decode_audio) else {
                    invalid(
                        output,
                        event_id,
                        "audio must be nonempty Base64-encoded PCM16",
                    )
                    .await;
                    continue;
                };
                enqueue(queue, Command::Append { pcm, offset: 0 }, output, event_id).await;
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
                if !valid_formats(options) {
                    invalid(
                        output,
                        event_id,
                        "audio format must be 24 kHz mono PCM16 (audio/pcm)",
                    )
                    .await;
                    continue;
                }
                if kind == "session.update"
                    && let Some(vad) = options.pointer("/audio/input/turn_detection")
                {
                    Effect::Vad(vad_frames(vad))
                } else {
                    Effect::Forward
                }
            }
            Some(_) => Effect::Forward,
            None => {
                invalid(output, event_id, "Realtime event requires a type").await;
                continue;
            }
        };
        enqueue(queue, Command::Control { text, effect }, output, event_id).await;
    }
}

pub(super) async fn send(
    queue: &Queue,
    control: &RTCDataChannel,
    track: &TrackLocalStaticRTP,
) -> Result<(), Fault> {
    let mut media = InputAudio::new()?;
    loop {
        match queue.next(&mut media).await {
            Action::Audio => media.send(track).await?,
            Action::Control(text) => {
                control
                    .send_text(text.as_str())
                    .await
                    .map_err(|_| fault("could not send a Realtime control event"))?;
            }
        }
    }
}

fn valid_formats(session: &Value) -> bool {
    ["/audio/input/format", "/audio/output/format"]
        .iter()
        .all(|path| {
            session.pointer(path).is_none_or(|format| {
                format["type"] == "audio/pcm"
                    && format
                        .get("rate")
                        .is_none_or(|rate| rate.as_u64() == Some(RATE as u64))
            })
        })
}

async fn invalid(output: &mpsc::Sender<Event>, event_id: Option<&str>, message: &str) {
    let event = error_event(event_id, "invalid_request_error", "invalid_event", message);
    let _ = output.send(Event::Control(event)).await;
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
        let _ = output.send(Event::Control(event)).await;
    }
}

enum Command {
    Append { pcm: Vec<u8>, offset: usize },
    Control { text: Utf8Bytes, effect: Effect },
}

enum Effect {
    Forward,
    Commit,
    Clear,
    Vad(u64),
}

impl Command {
    fn size(&self) -> usize {
        match self {
            Self::Append { pcm, .. } => pcm.len(),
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
    Control(Utf8Bytes),
}

#[derive(Default)]
pub(super) struct Queue {
    pending: Mutex<PendingInput>,
    changed: Notify,
}

impl Queue {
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
            Some(Command::Control {
                effect: Effect::Commit,
                ..
            }) => {
                if media.filled > 0 {
                    Some(media.due())
                } else {
                    // Let RTP arrive at the upstream buffer before the commit
                    // travels over the separate control channel.
                    Some(
                        media
                            .last_frame
                            .map_or_else(Instant::now, |at| at + FRAME * 4),
                    )
                }
            }
            Some(Command::Control { .. }) => Some(Instant::now()),
            None if media.silence_frames > 0 => Some(media.due()),
            None => None,
        }
    }

    fn take_action(&mut self, media: &mut InputAudio) -> Option<Action> {
        match self.commands.front_mut() {
            Some(Command::Append { pcm, offset }) => {
                *offset += media.fill(&pcm[*offset..]);
                if *offset == pcm.len() {
                    self.pop();
                }
                (media.filled == SAMPLES).then_some(Action::Audio)
            }
            Some(Command::Control {
                effect: Effect::Commit,
                ..
            }) if media.filled > 0 => {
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
                    Effect::Vad(frames) => {
                        media.vad_frames = frames;
                        media.silence_frames = media.silence_frames.min(frames);
                    }
                    Effect::Forward => {}
                }
                Some(Action::Control(text))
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
        Ok(Self {
            encoder: Encoder::new(Channels::Mono, SampleRate::Hz24000, Application::Voip)
                .map_err(|_| fault("could not initialize the Opus encoder"))?,
            samples: [0; SAMPLES],
            filled: 0,
            last_frame: None,
            sequence: seed as u16,
            timestamp: (seed >> 64) as u32,
            silence_frames: 0,
            vad_frames: silence_frames(DEFAULT_SILENCE_MS),
        })
    }

    fn fill(&mut self, pcm: &[u8]) -> usize {
        let pcm = pcm.as_chunks::<2>().0;
        let count = pcm.len().min(SAMPLES - self.filled);
        for (dst, &src) in self.samples[self.filled..][..count].iter_mut().zip(pcm) {
            *dst = u16::from_le_bytes(src);
        }
        self.filled += count;
        self.silence_frames = self.vad_frames;
        count * 2
    }

    fn due(&self) -> Instant {
        self.last_frame.map_or_else(Instant::now, |at| at + FRAME)
    }

    fn pad(&mut self) {
        self.samples[self.filled..].fill(0);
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
        let size = self
            .encoder
            .encode_to_slice(&self.samples, &mut compressed)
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

    #[tokio::test(start_paused = true)]
    async fn commit_follows_the_last_padded_frame_and_precedes_response_create() {
        let queue = Queue::default();
        assert!(queue.push(Command::Append {
            pcm: vec![1, 0, 2, 0],
            offset: 0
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
            matches!(queue.next(&mut media).await, Action::Control(text) if text.as_str() == "commit")
        );
        assert!(Instant::now() - sent >= FRAME * 4);
        assert!(
            matches!(queue.next(&mut media).await, Action::Control(text) if text.as_str() == "create")
        );
    }
}
