//! The media connection used by a Realtime conversation WebSocket.

mod receive;

use axum::body::Bytes;
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot, watch};
use webrtc::{
    api::{
        APIBuilder,
        interceptor_registry::register_default_interceptors,
        media_engine::{MIME_TYPE_OPUS, MediaEngine},
    },
    data_channel::RTCDataChannel,
    interceptor::registry::Registry,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState,
        sdp::session_description::RTCSessionDescription,
    },
    rtp::packet::Packet,
    rtp_transceiver::rtp_codec::{RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType},
    track::track_local::{TrackLocalWriter, track_local_static_rtp::TrackLocalStaticRTP},
};

use super::super::super::{Audit, Fault, Server, debug, realtime_call, response, upstream};

pub(super) const RATE: usize = 24_000;
pub(super) const MEDIA_CLOCK: u32 = 48_000;
pub(super) const FRAME: Duration = Duration::from_millis(20);
pub(super) const SAMPLES: usize = RATE / 50;
pub(super) const REORDER_DELAY: Duration = FRAME.saturating_mul(2);

pub(super) enum Event {
    Control(Value),
    ClientError(Value),
    Audio(Bytes),
}

// A canceled WebSocket setup or bridge must close the ICE and media tasks.
struct Connection(Arc<RTCPeerConnection>);
impl Drop for Connection {
    fn drop(&mut self) {
        let peer = self.0.clone();
        tokio::spawn(async move {
            let _ = peer.close().await;
        });
    }
}

pub(super) struct Peer {
    _connection: Connection,
    pub(super) channel: Arc<RTCDataChannel>,
    pub(super) track: Arc<TrackLocalStaticRTP>,
    pub(super) events: mpsc::Receiver<Event>,
    pub(super) event_sender: mpsc::Sender<Event>,
    pub(super) closed: watch::Receiver<bool>,
}

impl Peer {
    pub(super) async fn connect(
        server: &Server,
        model: &str,
        affinity: &str,
        audit: &mut Audit,
    ) -> Result<Self, Fault> {
        let opus = RTCRtpCodecCapability {
            mime_type: MIME_TYPE_OPUS.into(),
            clock_rate: MEDIA_CLOCK,
            channels: 2,
            sdp_fmtp_line: "minptime=10;useinbandfec=1".into(),
            ..Default::default()
        };
        let mut engine = MediaEngine::default();
        engine
            .register_codec(
                RTCRtpCodecParameters {
                    capability: opus.clone(),
                    payload_type: 111,
                    ..Default::default()
                },
                RTPCodecType::Audio,
            )
            .map_err(|_| fault("could not register the WebRTC audio codec"))?;
        let registry = register_default_interceptors(Registry::new(), &mut engine)
            .map_err(|_| fault("could not initialize WebRTC audio"))?;
        let api = APIBuilder::new()
            .with_media_engine(engine)
            .with_interceptor_registry(registry)
            .build();
        let connection = Connection(Arc::new(
            api.new_peer_connection(RTCConfiguration::default())
                .await
                .map_err(|_| fault("could not create a WebRTC peer"))?,
        ));
        let rtc = &connection.0;
        let (event_sender, events) = mpsc::channel(128);
        let receiver = event_sender.clone();
        rtc.on_track(Box::new(move |track, _, _| {
            Box::pin(receive::audio(track, receiver.clone()))
        }));
        let (closed_tx, closed) = watch::channel(false);
        let disconnected = closed_tx.clone();
        rtc.on_peer_connection_state_change(Box::new(move |state| {
            if matches!(
                state,
                RTCPeerConnectionState::Closed | RTCPeerConnectionState::Failed
            ) {
                disconnected.send_replace(true);
            }
            Box::pin(async {})
        }));
        let channel = rtc
            .create_data_channel("oai-events", None)
            .await
            .map_err(|_| fault("could not create the Realtime data channel"))?;
        let (opened_tx, opened) = oneshot::channel();
        channel.on_open(Box::new(move || {
            let _ = opened_tx.send(());
            Box::pin(async {})
        }));
        channel.on_close(Box::new(move || {
            closed_tx.send_replace(true);
            Box::pin(async {})
        }));
        let sender = event_sender.clone();
        channel.on_message(Box::new(move |message| {
            let sender = sender.clone();
            Box::pin(async move {
                if let Ok(event @ Value::Object(_)) = serde_json::from_slice(&message.data) {
                    let _ = sender.send(Event::Control(event)).await;
                }
            })
        }));

        let track = Arc::new(TrackLocalStaticRTP::new(
            opus,
            "audio".into(),
            "codex-pass".into(),
        ));
        let rtp = rtc
            .add_track(track.clone())
            .await
            .map_err(|_| fault("could not add a WebRTC audio track"))?;
        tokio::spawn(async move {
            let mut buffer = [0; 1500];
            while rtp.read(&mut buffer).await.is_ok() {}
        });

        let sdp = within(server.config.timeout, async {
            let mut gathered = rtc.gathering_complete_promise().await;
            let offer = rtc
                .create_offer(None)
                .await
                .map_err(|_| fault("could not create an SDP offer"))?;
            rtc.set_local_description(offer)
                .await
                .map_err(|_| fault("could not apply the local SDP offer"))?;
            let _ = gathered.recv().await;
            rtc.local_description()
                .await
                .map(|offer| offer.sdp)
                .ok_or_else(|| fault("could not gather WebRTC candidates"))
        })
        .await?;
        let settings = json!({"type":"realtime", "model":model});
        let request = realtime_call::prepare_offer(
            server,
            &sdp,
            settings.as_object().expect("session is an object").clone(),
            affinity,
            audit,
        )
        .await?;
        let mut upstream = upstream(server, &request, audit).await?;
        if !upstream.status.is_success() {
            let status = upstream.status;
            let mut message = format!("Codex Realtime call returned HTTP {}", status.as_u16());
            if let Ok(body) = response::bounded(&mut upstream, 64 * 1024).await
                && let Ok(error) = serde_json::from_slice::<Value>(&body)
                && let Some(detail) = error["error"]["message"]
                    .as_str()
                    .or(error["detail"].as_str())
            {
                message.push_str(": ");
                message.push_str(&debug::redact_text(detail));
            }
            return Err(Fault::new(status, "upstream_webrtc_call", message));
        }
        let (_, answer) = realtime_call::read_answer(&mut upstream).await?;
        let answer = RTCSessionDescription::answer(
            std::str::from_utf8(&answer)
                .expect("SDP answer was validated")
                .to_owned(),
        )
        .map_err(|_| fault("invalid WebRTC SDP answer"))?;
        within(server.config.timeout, async {
            rtc.set_remote_description(answer).await
                .map_err(|_| fault("could not apply the WebRTC SDP answer"))?;
            let mut closed = closed.clone();
            tokio::select! {
                result = opened => result.map_err(|_| fault("Realtime data channel could not open")),
                _ = closed.wait_for(|closed| *closed) => Err(fault("WebRTC connection closed during setup")),
            }
        }).await?;
        Ok(Self {
            _connection: connection,
            channel,
            track,
            events,
            event_sender,
            closed,
        })
    }
}

pub(super) async fn write_audio(track: &TrackLocalStaticRTP, packet: Packet) -> Result<(), Fault> {
    track
        .write_rtp(&packet)
        .await
        .map(|_| ())
        .map_err(|_| fault("could not send WebRTC audio"))
}

async fn within<T>(
    limit: Duration,
    operation: impl Future<Output = Result<T, Fault>>,
) -> Result<T, Fault> {
    if limit.is_zero() {
        return operation.await;
    }
    tokio::time::timeout(limit, operation).await.map_err(|_| {
        Fault::new(
            StatusCode::GATEWAY_TIMEOUT,
            "upstream_timeout",
            "WebRTC call setup timed out",
        )
    })?
}

pub(super) fn fault(message: &str) -> Fault {
    Fault::new(StatusCode::BAD_GATEWAY, "upstream_webrtc", message)
}
