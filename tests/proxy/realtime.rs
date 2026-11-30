use axum::{
    Json, Router,
    extract::ws::{Message as AxumMessage, WebSocketUpgrade},
    http::{HeaderMap, StatusCode, Uri, header},
    response::IntoResponse,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use opusic_c::{Application, Channels, Decoder, Encoder, SampleRate};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest},
};
use webrtc::{
    api::{
        APIBuilder,
        media_engine::{MIME_TYPE_OPUS, MediaEngine},
    },
    data_channel::RTCDataChannel,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        sdp::session_description::RTCSessionDescription,
    },
    rtp::{header::Header, packet::Packet},
    rtp_transceiver::rtp_codec::RTCRtpCodecCapability,
    track::track_local::{TrackLocalWriter, track_local_static_rtp::TrackLocalStaticRTP},
};

use super::Fixture;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
const CAP: Duration = Duration::from_secs(3);
const FINAL: &str = "我在测试实时转写。";
static AUDIO: [u8; 19_200] = [3; 19_200];

async fn listen(fixture: &Fixture) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("ws://{}", listener.local_addr().unwrap());
    let app = fixture.proxy.clone();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, task)
}

async fn emit(socket: &mut Socket, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn event(socket: &mut Socket, kind: &str) -> Value {
    let frame = timeout(CAP, socket.next()).await.unwrap().unwrap().unwrap();
    let message: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(message["type"], kind, "{message}");
    assert!(message["event_id"].as_str().unwrap().starts_with("event_"));
    message
}

async fn upstream_turn(mut socket: axum::extract::ws::WebSocket) {
    let start = socket.recv().await.unwrap().unwrap().into_text().unwrap();
    let start: Value = serde_json::from_str(&start).unwrap();
    assert_eq!(start["type"], "session.start");
    assert!(start["dictation_session_id"].is_string());
    assert!(start["attempt_id"].is_string());
    assert_eq!(start["config"]["input_audio_format"], "pcm16");
    assert_eq!(start["config"]["sample_rate_hz"], 24_000);
    assert_eq!(start["config"]["provider_mode"], "streaming_sse");
    socket
        .send(AxumMessage::Text(
            json!({"type":"session.started"}).to_string().into(),
        ))
        .await
        .unwrap();
    for chunk in AUDIO.chunks(16 * 1024) {
        let input = socket.recv().await.unwrap().unwrap().into_text().unwrap();
        let input: Value = serde_json::from_str(&input).unwrap();
        assert_eq!(input["type"], "audio.append");
        assert_eq!(
            STANDARD.decode(input["audio"].as_str().unwrap()).unwrap(),
            chunk
        );
    }
    for update in [
        json!({"type":"transcript.segment","utterance_id":"u1","revision":2,"text":"我正在"}),
        json!({"type":"transcript.segment","utterance_id":"u1","revision":1,"text":"过期事件"}),
        json!({"type":"transcript.segment","utterance_id":"u1","revision":3,"text":"我正在说话"}),
    ] {
        socket
            .send(AxumMessage::Text(update.to_string().into()))
            .await
            .unwrap();
    }
    let commit = socket.recv().await.unwrap().unwrap().into_text().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&commit).unwrap(),
        json!({"type":"session.close"})
    );
    for update in [
        json!({"type":"transcript.final","utterance_id":"u1","revision":4,"text":FINAL}),
        json!({"type":"session.updated","session":{"status":"closed"}}),
    ] {
        socket
            .send(AxumMessage::Text(update.to_string().into()))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn realtime_refreshes_chatgpt_and_streams_multiple_manual_turns() {
    let handshakes = Arc::new(AtomicUsize::new(0));
    let upgrades = handshakes.clone();
    let mock = Router::new()
        .route(
            "/backend-api/dictation/stream",
            get(move |uri: Uri, headers: HeaderMap, ws: WebSocketUpgrade| {
                let count = upgrades.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert_eq!(
                        uri.query(),
                        Some("dictation_surface=composer&client_type=desktop")
                    );
                    assert_eq!(
                        headers[header::SEC_WEBSOCKET_PROTOCOL],
                        "chatgpt-dictation, codex-desktop"
                    );
                    assert_eq!(headers["chatgpt-account-id"], "test-account");
                    if count == 0 {
                        assert_eq!(headers[header::AUTHORIZATION], "Bearer test-access");
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer renewed-dictation");
                    ws.protocols(["chatgpt-dictation"])
                        .on_upgrade(upstream_turn)
                }
            }),
        )
        .route(
            "/refresh",
            post(|| async { Json(json!({"access_token":"renewed-dictation"})) }),
        );
    let fixture =
        Fixture::with_upstream_path(mock, false, true, true, 64 * 1024, "/backend-api/codex").await;
    let (base, serving) = listen(&fixture).await;
    let mut request = format!("{base}/v1/realtime?intent=transcription")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        header::AUTHORIZATION,
        "Bearer fixture-local-key".parse().unwrap(),
    );
    request.headers_mut().insert(
        "chatgpt-account-id",
        "ignored-client-account".parse().unwrap(),
    );
    let (mut socket, _) = connect_async(request).await.unwrap();
    let session = event(&mut socket, "session.created").await;
    assert_eq!(session["session"]["type"], "transcription");
    assert_eq!(
        session["session"]["audio"]["input"]["transcription"]["model"],
        "gpt-live-transcribe"
    );
    emit(
        &mut socket,
        json!({
            "type":"session.update", "session":{
                "type":"transcription",
                "audio":{"input":{
                    "format":{"type":"audio/pcm","rate":24000},
                    "turn_detection":null
                }}
            }
        }),
    )
    .await;
    let updated = event(&mut socket, "session.updated").await;
    assert_eq!(updated["session"]["id"], session["session"]["id"]);
    let mut previous_item = Value::Null;
    let encoded = STANDARD.encode(AUDIO.as_slice());
    for model in [None, Some("whisper-1"), Some("gpt-live-transcribe")] {
        if let Some(model) = model {
            emit(&mut socket, json!({
                "type":"session.update", "session":{"audio":{"input":{"transcription":{"model":model}}}}
            })).await;
            let updated = event(&mut socket, "session.updated").await;
            assert_eq!(
                updated["session"]["audio"]["input"]["transcription"]["model"],
                model
            );
        }
        emit(
            &mut socket,
            json!({"type":"input_audio_buffer.append","audio":encoded}),
        )
        .await;
        let delta = event(
            &mut socket,
            "conversation.item.input_audio_transcription.delta",
        )
        .await;
        assert_eq!(delta["delta"], "我正在");
        assert_ne!(delta["item_id"], previous_item);
        let extension = event(
            &mut socket,
            "conversation.item.input_audio_transcription.delta",
        )
        .await;
        assert_eq!(extension["delta"], "说话");
        assert_eq!(extension["item_id"], delta["item_id"]);
        emit(&mut socket, json!({"type":"input_audio_buffer.commit"})).await;
        let commit = event(&mut socket, "input_audio_buffer.committed").await;
        assert_eq!(commit["item_id"], delta["item_id"]);
        assert_eq!(commit["previous_item_id"], previous_item);
        let complete = event(
            &mut socket,
            "conversation.item.input_audio_transcription.completed",
        )
        .await;
        assert_eq!(complete["transcript"], FINAL);
        assert_eq!(complete["item_id"], commit["item_id"]);
        assert_eq!(complete["usage"], json!({"type":"duration","seconds":0.4}));
        previous_item = complete["item_id"].clone();
    }
    assert_eq!(handshakes.load(Ordering::SeqCst), 4);
    socket.close(None).await.unwrap();
    let log = timeout(CAP, async {
        loop {
            let log = fs::read_to_string(fixture.dir.path().join("debug.jsonl")).unwrap();
            if log.contains("REQUEST_SUMMARY") {
                break log;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for private in [
        encoded.as_str(),
        "我正在",
        FINAL,
        "fixture-local-key",
        "renewed-dictation",
    ] {
        assert!(!log.contains(private));
    }
    let (status, model, pricing): (String, String, String) = fixture
        .db()
        .query_row(
            "SELECT outcome, model, pricing_usage FROM request_logs WHERE endpoint='realtime'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(status, "success");
    assert_eq!(model, "gpt-live-transcribe");
    let pricing: Value = serde_json::from_str(&pricing).unwrap();
    assert_eq!(pricing["audio_ms"], 800);
    assert_eq!(pricing["other_audio_ms"], json!({"whisper-1":400}));
    let report = tokio::process::Command::new(env!("CARGO_BIN_EXE_codex-pass"))
        .args(["req", "--codexpass-sqlite"])
        .arg(fixture.dir.path())
        .env_remove("CODEXPASS_PRICE")
        .output()
        .await
        .unwrap();
    assert!(report.status.success());
    let output = String::from_utf8(report.stdout).unwrap();
    assert!(
        output.contains("USD 0.00027") && !output.contains("(partial)"),
        "{output}"
    );
    serving.abort();
}

#[tokio::test]
async fn realtime_authenticates_the_upgrade_and_returns_protocol_errors() {
    let fixture = Fixture::new(Router::new(), true, false, 64 * 1024).await;
    let (base, serving) = listen(&fixture).await;
    let url = format!("{base}/v1/realtime?intent=transcription");
    assert!(matches!(
        connect_async(&url).await,
        Err(Error::Http(response)) if response.status() == StatusCode::UNAUTHORIZED
    ));
    let mut wrong_intent = format!("{base}/v1/realtime?intent=transcription&model=gpt-live")
        .into_client_request()
        .unwrap();
    let browser_protocol = "realtime, openai-insecure-api-key.fixture-local-key"
        .parse()
        .unwrap();
    wrong_intent.headers_mut().insert(
        header::SEC_WEBSOCKET_PROTOCOL,
        axum::http::HeaderValue::clone(&browser_protocol),
    );
    assert!(matches!(
        connect_async(wrong_intent).await,
        Err(Error::Http(response)) if response.status() == StatusCode::BAD_REQUEST
    ));
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert(header::SEC_WEBSOCKET_PROTOCOL, browser_protocol);
    let (mut socket, response) = connect_async(request).await.unwrap();
    assert_eq!(
        response.headers()[header::SEC_WEBSOCKET_PROTOCOL],
        "realtime"
    );
    event(&mut socket, "session.created").await;
    emit(
        &mut socket,
        json!({"type":"input_audio_buffer.append","audio":"?","event_id":"bad_audio"}),
    )
    .await;
    let invalid = event(&mut socket, "error").await;
    assert_eq!(invalid["error"]["event_id"], "bad_audio");
    assert_eq!(invalid["error"]["code"], "invalid_audio");
    emit(&mut socket, json!({"type":"input_audio_buffer.commit"})).await;
    assert_eq!(
        event(&mut socket, "error").await["error"]["code"],
        "input_audio_buffer_commit_empty"
    );
    emit(&mut socket, json!({"type":"input_audio_buffer.clear"})).await;
    event(&mut socket, "input_audio_buffer.cleared").await;
    socket.close(None).await.unwrap();
    serving.abort();
}

#[tokio::test]
async fn voice_model_uses_authenticated_codex_call_setup() {
    let mock = Router::new().route(
        "/backend-api/codex/realtime/calls",
        post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(headers[header::AUTHORIZATION], "Bearer test-access");
            assert_eq!(headers["chatgpt-account-id"], "test-account");
            assert_eq!(
                body["session"],
                json!({"type":"realtime", "model":"gpt-realtime-1.5"})
            );
            let offer = body["sdp"].as_str().unwrap();
            assert!(offer.contains("a=rtpmap:111 opus/48000/2"));
            assert!(offer.contains(" UDP/DTLS/SCTP webrtc-datachannel"));
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({"error":{"message":"capacity exceeded"}})),
            )
        }),
    );
    let fixture =
        Fixture::with_upstream_path(mock, false, false, false, 64 * 1024, "/backend-api/codex")
            .await;
    let (base, serving) = listen(&fixture).await;
    let url = format!("{base}/v1/realtime?model=gpt%2Drealtime-1.5");
    assert!(matches!(
        connect_async(&url).await,
        Err(Error::Http(response)) if response.status() == StatusCode::UNAUTHORIZED
    ));
    let mut request = url.into_client_request().unwrap();
    request.headers_mut().insert(
        header::AUTHORIZATION,
        "Bearer fixture-local-key".parse().unwrap(),
    );
    let (mut socket, response) = connect_async(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    let denied = event(&mut socket, "error").await;
    assert_eq!(denied["error"]["code"], "upstream_webrtc_call");
    assert_eq!(
        denied["error"]["message"],
        "Codex Realtime call returned HTTP 429: capacity exceeded"
    );
    assert!(matches!(
        timeout(CAP, socket.next()).await.unwrap(),
        Some(Ok(Message::Close(_)))
    ));
    serving.abort();
}

struct VoiceFixture {
    _fixture: Fixture,
    socket: Socket,
    serving: JoinHandle<()>,
    peer: Arc<RTCPeerConnection>,
    upstream: Arc<RTCDataChannel>,
    voice: Arc<TrackLocalStaticRTP>,
    command: mpsc::Receiver<Value>,
    received: mpsc::UnboundedReceiver<Packet>,
}

async fn voice_fixture() -> VoiceFixture {
    let mut media = MediaEngine::default();
    media.register_default_codecs().unwrap();
    let peer = Arc::new(
        APIBuilder::new()
            .with_media_engine(media)
            .build()
            .new_peer_connection(RTCConfiguration::default())
            .await
            .unwrap(),
    );
    let voice = Arc::new(TrackLocalStaticRTP::new(
        RTCRtpCodecCapability {
            mime_type: MIME_TYPE_OPUS.into(),
            clock_rate: 48_000,
            channels: 2,
            sdp_fmtp_line: "minptime=10;useinbandfec=1".into(),
            ..Default::default()
        },
        "voice".into(),
        "fixture".into(),
    ));
    peer.add_track(voice.clone()).await.unwrap();
    let (open, mut opened) = mpsc::channel(1);
    let (commands, command) = mpsc::channel(8);
    peer.on_data_channel(Box::new(move |channel| {
        let open = open.clone();
        let commands = commands.clone();
        Box::pin(async move {
            channel.on_message(Box::new(move |message| {
                let commands = commands.clone();
                Box::pin(async move {
                    let event = serde_json::from_slice::<Value>(&message.data).unwrap();
                    let _ = commands.send(event).await;
                })
            }));
            let opened = channel.clone();
            channel.on_open(Box::new(move || {
                Box::pin(async move {
                    let _ = open.send(opened).await;
                })
            }));
        })
    }));
    let (rtp, received) = mpsc::unbounded_channel();
    peer.on_track(Box::new(move |track, _, _| {
        let rtp = rtp.clone();
        Box::pin(async move {
            while let Ok((packet, _)) = track.read_rtp().await {
                if rtp.send(packet).is_err() {
                    break;
                }
            }
        })
    }));

    let answerer = peer.clone();
    let mock = Router::new().route(
        "/backend-api/codex/realtime/calls",
        post(move |Json(body): Json<Value>| {
            let peer = answerer.clone();
            async move {
                let offer =
                    RTCSessionDescription::offer(body["sdp"].as_str().unwrap().to_owned()).unwrap();
                peer.set_remote_description(offer).await.unwrap();
                let mut gathered = peer.gathering_complete_promise().await;
                let answer = peer.create_answer(None).await.unwrap();
                peer.set_local_description(answer).await.unwrap();
                let _ = gathered.recv().await;
                (
                    [(header::LOCATION, "/realtime/calls/rtc_fixture")],
                    peer.local_description().await.unwrap().sdp,
                )
            }
        }),
    );
    let fixture = Fixture::with_upstream_path(
        mock,
        false,
        false,
        false,
        4 * 1024 * 1024,
        "/backend-api/codex",
    )
    .await;
    let (base, serving) = listen(&fixture).await;
    let mut request = format!("{base}/v1/realtime?model=gpt-realtime-1.5")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        header::AUTHORIZATION,
        "Bearer fixture-local-key".parse().unwrap(),
    );
    let (mut socket, _) = connect_async(request).await.unwrap();
    let upstream = timeout(CAP, opened.recv()).await.unwrap().unwrap();
    upstream
        .send_text(r#"{"type":"session.created","event_id":"event_fixture"}"#)
        .await
        .unwrap();
    event(&mut socket, "session.created").await;
    VoiceFixture {
        _fixture: fixture,
        socket,
        serving,
        peer,
        upstream,
        voice,
        command,
        received,
    }
}

#[tokio::test]
async fn voice_keeps_the_websocket_responsive_during_a_long_audio_append() {
    let VoiceFixture {
        _fixture,
        mut socket,
        serving,
        peer,
        mut command,
        mut received,
        ..
    } = voice_fixture().await;
    emit(
        &mut socket,
        json!({"type":"session.update", "session":{"audio":{"input":{"turn_detection":null}}}}),
    )
    .await;
    assert_eq!(
        timeout(CAP, command.recv()).await.unwrap().unwrap()["type"],
        "session.update"
    );
    let audio = STANDARD.encode(vec![0; 24_000 * 2 * 60]);
    emit(
        &mut socket,
        json!({"type":"input_audio_buffer.append", "audio":audio}),
    )
    .await;
    emit(&mut socket, json!({"type":"input_audio_buffer.commit"})).await;
    timeout(CAP, received.recv()).await.unwrap().unwrap();

    let ping = Message::Ping(b"during voice upload".to_vec().into());
    socket.send(ping.clone()).await.unwrap();
    emit(&mut socket, json!({"type":"input_audio_buffer.clear"})).await;
    assert_eq!(
        timeout(CAP, socket.next()).await.unwrap().unwrap().unwrap(),
        Message::Pong(ping.into_data())
    );
    assert_eq!(
        timeout(CAP, command.recv()).await.unwrap().unwrap()["type"],
        "input_audio_buffer.clear"
    );
    while received.try_recv().is_ok() {}
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        received.len() <= 1,
        "discarded audio is still reaching the upstream track"
    );

    emit(
        &mut socket,
        json!({"type":"input_audio_buffer.append", "audio":STANDARD.encode(&AUDIO[..960])}),
    )
    .await;
    emit(&mut socket, json!({"type":"input_audio_buffer.commit"})).await;
    emit(&mut socket, json!({"type":"response.create"})).await;
    for kind in ["input_audio_buffer.commit", "response.create"] {
        assert_eq!(
            timeout(CAP, command.recv()).await.unwrap().unwrap()["type"],
            kind
        );
    }
    socket.close(None).await.unwrap();
    assert!(matches!(
        timeout(CAP, socket.next()).await.unwrap(),
        Some(Ok(Message::Close(_)))
    ));
    peer.close().await.unwrap();
    serving.abort();
}

#[tokio::test]
async fn voice_transcodes_both_g711_formats_over_the_existing_opus_call() {
    let mut fixture = voice_fixture().await;
    let rejected = json!({"type":"session.update", "event_id":"reject_format", "session":{
        "type":"realtime", "audio":{"input":{"format":{"type":"audio/pcmu"}}}
    }});
    emit(&mut fixture.socket, rejected.clone()).await;
    emit(
        &mut fixture.socket,
        json!({"type":"input_audio_buffer.append","event_id":"incomplete_pcm","audio":"AA=="}),
    )
    .await;
    assert_eq!(
        timeout(CAP, fixture.command.recv()).await.unwrap().unwrap(),
        rejected
    );
    upstream_event(
        &fixture.upstream,
        json!({"type":"error","error":{"event_id":"reject_format","message":"rejected by fixture"}}),
    )
    .await;
    assert_eq!(
        event(&mut fixture.socket, "error").await["error"]["event_id"],
        "reject_format"
    );
    assert_eq!(
        event(&mut fixture.socket, "error").await["error"]["event_id"],
        "incomplete_pcm"
    );

    let mut encoder = Encoder::new(Channels::Mono, SampleRate::Hz24000, Application::Voip).unwrap();
    let mut opus = [0; 1276];
    let size = encoder.encode_to_slice(&[0; 480], &mut opus).unwrap();
    for (turn, input, positive, negative, reply_format, silence) in [
        (1, "audio/pcmu", 0xce, 0x4e, None, 0xd5),
        (2, "audio/pcma", 0xfa, 0x7a, Some("audio/pcmu"), 0xff),
    ] {
        let settings = json!({"type":"realtime", "audio":{
            "input":{"format":{"type":input},"turn_detection":null},
            "output":{"format":{"type":"audio/pcma"}}
        }});
        emit(
            &mut fixture.socket,
            json!({"type":"session.update","session":settings}),
        )
        .await;
        // An odd G.711 length is valid. Queue it before the settings are confirmed.
        let audio: Vec<u8> = (0..159)
            .map(|i| if i % 8 < 4 { positive } else { negative })
            .collect();
        emit(
            &mut fixture.socket,
            json!({"type":"input_audio_buffer.append", "audio":STANDARD.encode(audio)}),
        )
        .await;
        emit(
            &mut fixture.socket,
            json!({"type":"input_audio_buffer.commit"}),
        )
        .await;
        let update = timeout(CAP, fixture.command.recv()).await.unwrap().unwrap();
        assert_eq!(update["type"], "session.update");
        assert_eq!(update["session"], settings);
        upstream_event(
            &fixture.upstream,
            json!({"type":"session.updated", "session":settings}),
        )
        .await;
        event(&mut fixture.socket, "session.updated").await;

        let packet = timeout(CAP, fixture.received.recv())
            .await
            .unwrap()
            .unwrap();
        let mut decoder = Decoder::new(Channels::Mono, SampleRate::Hz8000).unwrap();
        let mut pcm = [0; 960];
        assert_eq!(
            decoder
                .decode_to_slice(&packet.payload, &mut pcm, false)
                .unwrap(),
            160
        );
        let peak = pcm[..160]
            .iter()
            .map(|&sample| (sample as i16).unsigned_abs())
            .max()
            .unwrap();
        assert!((100..3500).contains(&peak), "unexpected Opus level {peak}");
        assert_eq!(
            timeout(CAP, fixture.command.recv()).await.unwrap().unwrap()["type"],
            "input_audio_buffer.commit"
        );

        let mut create = json!({"type":"response.create"});
        if let Some(format) = reply_format {
            create["response"] = json!({"audio":{"output":{"format":{"type":format}}}});
        }
        emit(&mut fixture.socket, create.clone()).await;
        let sent = timeout(CAP, fixture.command.recv()).await.unwrap().unwrap();
        assert_eq!(sent["type"], "response.create");
        assert_eq!(sent["response"]["audio"], create["response"]["audio"]);
        let response = format!("resp_{turn}");
        // The upstream confirms the response but omits the optional audio format.
        upstream_event(
            &fixture.upstream,
            json!({"type":"response.created","response":{
                "id":response, "metadata":sent["response"]["metadata"]
            }}),
        )
        .await;
        let created = event(&mut fixture.socket, "response.created").await;
        assert!(created["response"]["metadata"].is_null());
        assert_eq!(
            created["response"]["audio"]["output"]["format"]["type"].as_str(),
            reply_format
        );
        upstream_event(
            &fixture.upstream,
            json!({"type":"output_audio_buffer.started","response_id":response}),
        )
        .await;
        upstream_event(
            &fixture.upstream,
            json!({"type":"response.content_part.added",
                "response_id":response,"item_id":format!("item_{turn}"),"part":{"type":"audio"}
            }),
        )
        .await;
        event(&mut fixture.socket, "response.content_part.added").await;
        fixture
            .voice
            .write_rtp(&Packet {
                header: Header {
                    version: 2,
                    sequence_number: turn,
                    timestamp: u32::from(turn) * 960,
                    ..Default::default()
                },
                payload: opus[..size].to_vec().into(),
            })
            .await
            .unwrap();
        let delta = event(&mut fixture.socket, "response.output_audio.delta").await;
        assert_eq!(delta["response_id"], response);
        let decoded = STANDARD.decode(delta["delta"].as_str().unwrap()).unwrap();
        assert_eq!(decoded.len(), 160);
        assert!(decoded.iter().all(|sample| sample & 0x7f == silence & 0x7f));
        upstream_event(
            &fixture.upstream,
            json!({"type":"response.done", "response":{"id":response,"status":"completed"}}),
        )
        .await;
        upstream_event(
            &fixture.upstream,
            json!({"type":"output_audio_buffer.stopped","response_id":response}),
        )
        .await;
        event(&mut fixture.socket, "response.done").await;
    }
    fixture.socket.close(None).await.unwrap();
    fixture.peer.close().await.unwrap();
    fixture.serving.abort();
}

async fn upstream_event(upstream: &RTCDataChannel, mut event: Value) {
    event["event_id"] = json!("event_fixture");
    upstream.send_text(event.to_string()).await.unwrap();
}
