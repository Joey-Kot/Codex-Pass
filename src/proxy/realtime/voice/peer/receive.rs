use std::{collections::BTreeMap, future::pending, sync::Arc};

use axum::body::Bytes;
use opusic_c::{Channels, Decoder, SampleRate};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep_until},
};
use webrtc::{rtp::packet::Packet, track::track_remote::TrackRemote};

use super::{Event, MEDIA_CLOCK, RATE, REORDER_DELAY, SAMPLES};

const MAX_PENDING_PACKETS: usize = 16;
const MAX_PACKET_SAMPLES: usize = RATE * 120 / 1000;
const TICKS_PER_SAMPLE: u32 = MEDIA_CLOCK / RATE as u32;
const OPUS_MIN_FRAME_TICKS: u32 = MEDIA_CLOCK / 400;
const MAX_CONCEALMENT_TICKS: u32 = MEDIA_CLOCK;

pub(super) async fn audio(track: Arc<TrackRemote>, sender: mpsc::Sender<Event>) {
    let Ok(decoder) = Decoder::new(Channels::Mono, SampleRate::Hz24000) else {
        return;
    };
    let mut decoder = MediaDecoder {
        decoder,
        next: None,
    };
    let mut reorder = Reorder::default();
    let mut ended = false;
    // TrackRemote reads are not cancel safe. Keep the same read pending
    // when the reorder timer wins.
    let read = track.read_rtp();
    tokio::pin!(read);
    loop {
        let now = Instant::now();
        let due = reorder.due(now);
        if due.is_some_and(|due| ended || due <= now) {
            let packet = reorder.pop().expect("deadline requires a buffered packet");
            let pcm = decoder.decode(&packet);
            if !pcm.is_empty() && sender.send(Event::Audio(pcm)).await.is_err() {
                break;
            }
            continue;
        }
        if ended {
            break;
        }
        tokio::select! {
            result = &mut read => {
                match result {
                    Ok((packet, _)) => {
                        reorder.push(packet, Instant::now());
                        read.set(track.read_rtp());
                    }
                    Err(_) => ended = true,
                }
            }
            _ = async {
                match due {
                    Some(due) => sleep_until(due).await,
                    None => pending().await,
                }
            } => {}
        }
    }
}

#[derive(Default)]
struct Reorder {
    // Extended sequence numbers keep the buffer ordered across u16 wraparound.
    next: Option<i64>,
    packets: BTreeMap<i64, (Instant, Packet)>,
}

impl Reorder {
    fn push(&mut self, packet: Packet, received: Instant) {
        let sequence = packet.header.sequence_number;
        let anchor = self
            .next
            .or_else(|| self.packets.first_key_value().map(|(&seq, _)| seq));
        let sequence = anchor.map_or(i64::from(sequence), |anchor| {
            anchor + i64::from(sequence.wrapping_sub(anchor as u16) as i16)
        });
        if self.next.is_none_or(|next| sequence >= next) {
            self.packets.entry(sequence).or_insert((received, packet));
        }
    }

    fn due(&self, now: Instant) -> Option<Instant> {
        let (&first, _) = self.packets.first_key_value()?;
        if Some(first) == self.next || self.packets.len() >= MAX_PENDING_PACKETS {
            return Some(now);
        }
        // Wait once from the first evidence of a gap, even if a lower
        // sequence number arrives while the gap is still open.
        self.packets
            .values()
            .map(|(at, _)| *at)
            .min()
            .map(|at| at + REORDER_DELAY)
    }

    fn pop(&mut self) -> Option<Packet> {
        let (sequence, (_, packet)) = self.packets.pop_first()?;
        self.next = Some(sequence + 1);
        Some(packet)
    }
}

struct MediaDecoder {
    decoder: Decoder,
    next: Option<(u16, u32)>,
}

impl MediaDecoder {
    fn decode(&mut self, packet: &Packet) -> Bytes {
        if packet.payload.is_empty() {
            return Bytes::new();
        }
        let missing = self.missing_samples(packet);
        let mut samples = [0; MAX_PACKET_SAMPLES];
        let mut pcm = Vec::with_capacity((missing + SAMPLES) * 2);
        for offset in (0..missing).step_by(MAX_PACKET_SAMPLES) {
            let count = (missing - offset).min(MAX_PACKET_SAMPLES);
            let decoded = self
                .decoder
                .decode_to_slice(&[], &mut samples[..count], false)
                .unwrap_or_default();
            append_samples(&mut pcm, &samples[..decoded]);
            pcm.resize(pcm.len() + (count - decoded) * 2, 0);
        }
        let Ok(count) = self
            .decoder
            .decode_to_slice(&packet.payload, &mut samples, false)
        else {
            return Bytes::new();
        };
        self.next = Some((
            packet.header.sequence_number.wrapping_add(1),
            packet
                .header
                .timestamp
                .wrapping_add(count as u32 * TICKS_PER_SAMPLE),
        ));
        append_samples(&mut pcm, &samples[..count]);
        pcm.into()
    }

    fn missing_samples(&self, packet: &Packet) -> usize {
        let Some((sequence, timestamp)) = self.next else {
            return 0;
        };
        let skipped = u32::from(packet.header.sequence_number.wrapping_sub(sequence));
        let ticks = packet.header.timestamp.wrapping_sub(timestamp);
        // Match the timestamp gap to the missing packets' possible duration.
        // A timestamp jump alone can also indicate silence or a restarted stream.
        let max_ticks =
            (skipped * MAX_PACKET_SAMPLES as u32 * TICKS_PER_SAMPLE).min(MAX_CONCEALMENT_TICKS);
        if ticks <= max_ticks && ticks.is_multiple_of(OPUS_MIN_FRAME_TICKS) {
            (ticks / TICKS_PER_SAMPLE) as usize
        } else {
            0
        }
    }
}

fn append_samples(pcm: &mut Vec<u8>, samples: &[u16]) {
    for sample in samples {
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use opusic_c::{Application, Encoder};
    use webrtc::rtp::header::Header;

    use super::*;

    fn packet(sequence_number: u16, timestamp: u32, payload: Bytes) -> Packet {
        Packet {
            header: Header {
                version: 2,
                sequence_number,
                timestamp,
                ..Default::default()
            },
            payload,
        }
    }

    #[test]
    fn reorders_initial_and_midstream_packets_across_sequence_wrap() {
        let now = Instant::now();
        let mut reorder = Reorder::default();
        let empty = |sequence| packet(sequence, 0, Bytes::new());
        reorder.push(empty(0), now);
        reorder.push(empty(u16::MAX), now);
        assert_eq!(reorder.due(now), Some(now + REORDER_DELAY));

        let now = now + REORDER_DELAY;
        assert_eq!(reorder.pop().unwrap().header.sequence_number, u16::MAX);
        assert_eq!(reorder.due(now), Some(now));
        assert_eq!(reorder.pop().unwrap().header.sequence_number, 0);
        reorder.push(empty(2), now);
        assert_eq!(reorder.due(now), Some(now + REORDER_DELAY));
        reorder.push(empty(1), now);
        reorder.push(empty(0), now);
        assert_eq!(reorder.due(now), Some(now));
        assert_eq!(reorder.pop().unwrap().header.sequence_number, 1);
        assert_eq!(reorder.pop().unwrap().header.sequence_number, 2);
        assert!(reorder.due(now).is_none());
    }

    #[test]
    fn packet_loss_uses_rtp_duration_without_filling_talkspurt_gaps() {
        let mut encoder =
            Encoder::new(Channels::Mono, SampleRate::Hz24000, Application::Voip).unwrap();
        let mut compressed = [0; 1276];
        let size = encoder
            .encode_to_slice(&[0; SAMPLES], &mut compressed)
            .unwrap();
        let opus = Bytes::copy_from_slice(&compressed[..size]);
        let mut decoder = MediaDecoder {
            decoder: Decoder::new(Channels::Mono, SampleRate::Hz24000).unwrap(),
            next: None,
        };
        let ticks_per_frame = MEDIA_CLOCK / 50;
        let start = u32::MAX - ticks_per_frame;
        assert_eq!(
            decoder.decode(&packet(7, start, opus.clone())).len(),
            SAMPLES * 2
        );
        // A single missing RTP packet can contain two 20 ms Opus frames.
        let later = start.wrapping_add(ticks_per_frame * 3);
        let mut after_loss = packet(9, later, opus.clone());
        // Some WebRTC senders set the marker on every Opus packet.
        after_loss.header.marker = true;
        assert_eq!(decoder.decode(&after_loss).len(), SAMPLES * 2 * 3);
        let after_pause = later + ticks_per_frame * 5;
        let next_talkspurt = packet(10, after_pause, opus.clone());
        assert_eq!(decoder.decode(&next_talkspurt).len(), SAMPLES * 2);
        let after_long_gap = packet(12, after_pause + ticks_per_frame * 10, opus);
        assert_eq!(decoder.decode(&after_long_gap).len(), SAMPLES * 2);
    }
}
