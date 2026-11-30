use axum::{body::Bytes, extract::ws::Message};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::Sink;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    future::pending,
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep_until},
};

use super::super::{Audit, Fault, id, write_event};
use super::{
    codec::{Format, G711Output, OUTPUT_FORMAT},
    input::Queue,
    peer::{Event, REORDER_DELAY, fault},
};

// Media and data-channel packets can arrive out of order.
const DRAIN: Duration = Duration::from_millis(60).saturating_add(REORDER_DELAY);
const EARLY_PACKETS: usize = 6;
const EARLY_WINDOW: Duration = Duration::from_millis(160);

pub(super) async fn forward<S>(
    mut socket: S,
    events: &mut mpsc::Receiver<Event>,
    input: &Queue,
    audit: &mut Audit,
) -> Result<(), Fault>
where
    S: Sink<Message> + Unpin,
{
    let mut playback = Playback::default();
    loop {
        let drain = playback.audio.as_ref().and_then(|output| output.drain);
        tokio::select! {
            event = events.recv() => {
                let Some(event) = event else {
                    return Err(fault("upstream Realtime event stream closed"));
                };
                match event {
                    Event::Control(mut event) => {
                        input.observe(&mut event);
                        playback.control(&mut socket, event, audit).await?;
                    }
                    Event::ClientError(event) => write_event(&mut socket, event).await?,
                    Event::Audio(packet) if !packet.is_empty() => {
                        playback.packet(&mut socket, packet).await?;
                    }
                    Event::Audio(_) => {}
                }
            }
            _ = async {
                match drain {
                    Some(until) => sleep_until(until).await,
                    None => pending().await,
                }
            } => {
                playback.early.clear();
                finish(&mut socket, playback.audio.take(), audit).await?;
            }
        }
    }
}

#[derive(Default)]
struct Playback {
    audio: Option<AudioOutput>,
    session_format: Format,
    response_formats: HashMap<String, Format>,
    playing: Option<String>,
    early: VecDeque<(Instant, Bytes)>,
    discard_early_until: Option<Instant>,
}

impl Playback {
    async fn packet<S: Sink<Message> + Unpin>(
        &mut self,
        socket: &mut S,
        packet: Bytes,
    ) -> Result<(), Fault> {
        if let Some(output) = &mut self.audio {
            if output.playing {
                return write_event(socket, output.delta(&packet)).await;
            }
            if output.drain.is_some() {
                return Ok(());
            }
        } else if self
            .discard_early_until
            .is_some_and(|until| Instant::now() < until)
        {
            return Ok(());
        }
        // Hold a short rolling window even before the data channel identifies
        // the response or its audio content part.
        self.expire_early();
        if self.early.len() >= EARLY_PACKETS {
            self.early.pop_front();
        }
        self.early.push_back((Instant::now(), packet));
        Ok(())
    }

    fn expire_early(&mut self) {
        let now = Instant::now();
        while self
            .early
            .front()
            .is_some_and(|(received, _)| now - *received >= EARLY_WINDOW)
        {
            self.early.pop_front();
        }
    }

    async fn flush_early<S: Sink<Message> + Unpin>(&mut self, socket: &mut S) -> Result<(), Fault> {
        self.expire_early();
        if let Some(output) = &mut self.audio
            && output.playing
        {
            while let Some((_, packet)) = self.early.pop_front() {
                write_event(socket, output.delta(&packet)).await?;
            }
        }
        Ok(())
    }

    async fn control<S: Sink<Message> + Unpin>(
        &mut self,
        socket: &mut S,
        event: Value,
        audit: &mut Audit,
    ) -> Result<(), Fault> {
        let kind = event["type"].as_str().unwrap_or_default();
        let response_id = response_id(&event);
        // The usage has arrived even if the client closes before the audio drains.
        record_usage(&event, audit);
        match kind {
            "session.created" | "session.updated" => {
                if let Some(format) = output_format(&event["session"]) {
                    self.session_format = format;
                }
            }
            "response.created" => {
                if let Some(id) = response_id {
                    self.response_formats.insert(
                        id.to_owned(),
                        output_format(&event["response"]).unwrap_or(self.session_format),
                    );
                }
            }
            "response.done" => {
                if let Some(id) = response_id {
                    self.response_formats.remove(id);
                }
            }
            "output_audio_buffer.started" => {
                self.playing = response_id.map(str::to_owned);
                self.discard_early_until = None;
                if let Some(output) = &mut self.audio
                    && response_id.is_none_or(|id| id == output.response_id)
                {
                    output.playing = true;
                }
                return self.flush_early(socket).await;
            }
            "output_audio_buffer.stopped" | "output_audio_buffer.cleared" => {
                let cleared = kind == "output_audio_buffer.cleared";
                if response_id
                    .is_none_or(|id| self.playing.as_deref().is_none_or(|playing| id == playing))
                {
                    self.playing = None;
                    self.early.clear();
                    if cleared {
                        self.discard_early_until = Some(Instant::now() + DRAIN);
                    }
                }
                if let Some(output) = &mut self.audio
                    && response_id.is_none_or(|id| id == output.response_id)
                {
                    if cleared {
                        output.playing = false;
                        output.drain = Some(Instant::now());
                    } else {
                        output.drain = Some(Instant::now() + DRAIN);
                    }
                }
                return Ok(());
            }
            _ => {}
        }
        if (kind == "response.content_part.added"
            && matches!(
                event["part"]["type"].as_str(),
                Some("audio" | "output_audio")
            ))
            || (kind == "response.output_audio_transcript.delta" && self.audio.is_none())
        {
            let format = response_id
                .and_then(|id| self.response_formats.get(id).copied())
                .unwrap_or(self.session_format);
            if let Some(item) = AudioOutput::new(&event, self.playing.as_deref(), format) {
                let previous = self.audio.replace(item);
                if previous.is_some() {
                    self.early.clear();
                }
                finish(socket, previous, audit).await?;
                deliver(socket, event, audit).await?;
                return self.flush_early(socket).await;
            }
        } else if matches!(
            kind,
            "response.output_audio.done"
                | "response.output_audio_transcript.done"
                | "response.content_part.done"
                | "response.output_item.done"
                | "response.done"
        ) && let Some(output) = &mut self.audio
            && response_id == Some(output.response_id.as_str())
        {
            // For WebRTC, generation can finish before playback is drained. WS
            // clients must receive the media deltas before the final response.
            if kind == "response.done"
                && (!output.playing || event["response"]["status"] != "completed")
            {
                output.drain = Some(Instant::now() + DRAIN);
            }
            output.terminal.push(event);
            return Ok(());
        }
        deliver(socket, event, audit).await
    }
}

pub(super) fn record_usage(event: &Value, audit: &mut Audit) {
    if event["type"] == "response.done" {
        audit.accumulate_usage(&event["response"]);
    }
}

async fn finish<S: Sink<Message> + Unpin>(
    socket: &mut S,
    output: Option<AudioOutput>,
    audit: &mut Audit,
) -> Result<(), Fault> {
    if let Some(output) = output {
        for event in output.terminal {
            deliver(socket, event, audit).await?;
        }
    }
    Ok(())
}

async fn deliver<S: Sink<Message> + Unpin>(
    socket: &mut S,
    event: Value,
    audit: &mut Audit,
) -> Result<(), Fault> {
    if event["type"] == "response.done" {
        audit.terminal_outcome(&event["response"], "");
    }
    write_event(socket, event).await
}

fn response_id(event: &Value) -> Option<&str> {
    event["response_id"]
        .as_str()
        .or_else(|| event["response"]["id"].as_str())
}

fn output_format(settings: &Value) -> Option<Format> {
    settings.pointer(OUTPUT_FORMAT).and_then(Format::parse)
}

struct AudioOutput {
    response_id: String,
    item_id: String,
    output_index: u64,
    content_index: u64,
    g711: Option<G711Output>,
    playing: bool,
    drain: Option<Instant>,
    terminal: Vec<Value>,
}

impl AudioOutput {
    fn new(event: &Value, playing: Option<&str>, format: Format) -> Option<Self> {
        let response_id = response_id(event)?;
        Some(Self {
            response_id: response_id.to_owned(),
            item_id: event["item_id"].as_str()?.to_owned(),
            output_index: event["output_index"].as_u64().unwrap_or_default(),
            content_index: event["content_index"].as_u64().unwrap_or_default(),
            g711: match format {
                Format::Pcm16 => None,
                Format::G711(law) => Some(G711Output::new(law)),
            },
            playing: playing == Some(response_id),
            drain: None,
            terminal: Vec::new(),
        })
    }

    fn delta(&mut self, packet: &[u8]) -> Value {
        let delta = match &mut self.g711 {
            Some(g711) => STANDARD.encode(g711.encode(packet)),
            None => STANDARD.encode(packet),
        };
        json!({
            "type":"response.output_audio.delta",
            "event_id":id("event"),
            "response_id":self.response_id,
            "item_id":self.item_id,
            "output_index":self.output_index,
            "content_index":self.content_index,
            "delta":delta
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{convert::Infallible, future::ready};

    use futures_util::sink;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn delivers_early_and_trailing_rtp_before_the_response_finishes() {
        let (send, mut receive) = mpsc::channel(16);
        let part = json!({
            "type": "response.content_part.added",
            "event_id": "event_upstream",
            "response_id": "resp_1",
            "item_id": "item_1",
            "output_index": 0,
            "content_index": 0,
            "part": {"type": "audio"}
        });
        let control = |kind| Event::Control(json!({"type": kind, "response_id": "resp_1"}));
        for event in [
            Event::Audio(Bytes::from_static(&[1, 0])),
            control("output_audio_buffer.started"),
            Event::Control(part.clone()),
            control("response.output_audio.done"),
            Event::Control(json!({
                "type": "response.done",
                "response": {"id": "resp_1", "status": "completed"}
            })),
            control("output_audio_buffer.stopped"),
            Event::Audio(Bytes::from_static(&[2, 0])),
        ] {
            send.send(event).await.unwrap();
        }

        let mut written = Vec::new();
        let socket = sink::unfold(&mut written, |written, message: Message| {
            written.push(
                serde_json::from_str::<Value>(message.into_text().unwrap().as_str()).unwrap(),
            );
            ready(Ok::<_, Infallible>(written))
        });
        let mut audit = Audit::begin(None, None, "realtime").await.unwrap();
        let input = Queue::default();
        tokio::select! {
            _ = forward(socket, &mut receive, &input, &mut audit) => panic!("relay ended unexpectedly"),
            _ = tokio::time::sleep(DRAIN + Duration::from_millis(1)) => {}
        }

        assert_eq!(written[0], part);
        assert_eq!(written.len(), 5);
        for (event, sample) in written[1..3].iter().zip([1, 2]) {
            assert_eq!(event["type"], "response.output_audio.delta");
            assert_eq!(event["response_id"], "resp_1");
            assert_eq!(event["item_id"], "item_1");
            assert_eq!(event["output_index"], 0);
            assert_eq!(event["content_index"], 0);
            assert_eq!(
                STANDARD.decode(event["delta"].as_str().unwrap()).unwrap(),
                [sample, 0]
            );
        }
        assert_eq!(written[3]["type"], "response.output_audio.done");
        assert_eq!(written[4]["type"], "response.done");
    }

    #[tokio::test]
    async fn sqlite_totals_include_usage_from_replies_waiting_for_audio() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::report::Store::open(dir.path()).unwrap();
        let mut audit = Audit::begin(Some(store), None, "realtime").await.unwrap();
        assert!(
            audit
                .metadata(&json!({"model":"requested-model"}))
                .await
                .is_ok()
        );
        let mut playback = Playback::default();
        let mut socket = sink::drain();
        for event in [
            json!({"type":"response.done", "response": {
                "id":"resp_1", "status":"completed",
                "usage":{"input_tokens":7, "output_tokens":4,
                    "input_tokens_details":{"text_tokens":7,"cached_tokens":2},
                    "output_tokens_details":{"audio_tokens":4}}
            }}),
            json!({"type":"response.content_part.added", "response_id":"resp_2", "item_id":"item_2", "part":{"type":"audio"}}),
            json!({"type":"response.done", "response": {
                "id":"resp_2", "status":"completed", "model":"served-model",
                "usage":{"input_tokens":11, "output_tokens":9, "output_tokens_details":{"reasoning_tokens":0}}
            }}),
        ] {
            assert!(
                playback
                    .control(&mut socket, event, &mut audit)
                    .await
                    .is_ok()
            );
        }
        assert_eq!(playback.audio.as_ref().unwrap().terminal.len(), 1);
        audit.finish().await;

        let db = rusqlite::Connection::open(dir.path().join("codex-pass.sqlite")).unwrap();
        let recorded = db.query_row(
            "SELECT model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens
             FROM request_logs WHERE endpoint = 'realtime'",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get::<_, Option<i64>>(4)?, row.get(5)?)),
        ).unwrap();
        assert_eq!(
            recorded,
            ("served-model".into(), 18_i64, 13_i64, 2_i64, None, 0_i64)
        );
        let saved: String = db
            .query_row(
                "SELECT pricing_usage FROM request_logs WHERE endpoint = 'realtime'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let usage: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(usage["partial"], true);
        assert_eq!(usage["tokens"]["input"]["text"], 7);
        assert_eq!(usage["tokens"]["cached"]["text"], 2);
        assert_eq!(usage["tokens"]["output"]["audio"], 4);
    }
}
