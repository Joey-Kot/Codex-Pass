//! Realtime audio and control events transported through a Codex WebRTC call.

mod input;
mod output;
mod peer;

use axum::extract::ws::WebSocket;
use futures_util::StreamExt;

use super::{Audit, Fault, Server};
use peer::{Event, Peer, fault};

pub(super) async fn bridge(
    socket: &mut WebSocket,
    server: &Server,
    model: &str,
    affinity: &str,
    audit: &mut Audit,
) -> Result<(), Fault> {
    let mut peer = Peer::connect(server, model, affinity, audit).await?;
    let (sink, source) = socket.split();
    let queue = input::Queue::default();
    let result = tokio::select! {
        _ = input::read(source, &queue, &peer.event_sender) => Ok(()),
        result = input::send(&queue, &peer.channel, &peer.track) => result,
        result = output::forward(sink, &mut peer.events, audit) => result,
        _ = peer.closed.wait_for(|closed| *closed) => Err(fault("upstream WebRTC connection closed")),
    };
    // Preserve usage already received on the data channel if the socket
    // closed before the output loop could process it.
    peer.events.close();
    while let Ok(event) = peer.events.try_recv() {
        if let Event::Control(event) = event {
            output::record_usage(&event, audit);
        }
    }
    result
}
