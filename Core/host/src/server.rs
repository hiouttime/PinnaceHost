//! A host's port: each connection into a session of its own, counted against the limits (section 6, Limits), and the
//! update requests that arrive beside them.

use std::net::{Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use pinnace_core::cloudflare::Responder;
use pinnace_core::identity::Identity;
use pinnace_core::tls::{self, AcceptedKeys};
use pinnace_core::transport::{self, Listener, UpdateRequest};
use pinnace_core::wire::UpdateStage;
use tokio::sync::mpsc;

use crate::{Host, session};

/// Listens on `port`, or on one the system picks if it is 0, on every address. Every client key gets through the
/// handshake; the host decides on it after.
pub async fn listen(identity: &Identity, port: u16) -> Result<Listener, transport::Error> {
    let config = tls::server_config(identity, AcceptedKeys::Any)?;
    Listener::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)), Arc::new(config)).await
}

/// Takes clients from `listener` until it closes.
pub async fn serve<H: Host>(host: Arc<H>, mut listener: Listener) {
    let servers = Arc::clone(&host.common().servers);
    let responder = Responder::new(listener.answerer(), move || servers.entries());
    let updates = listener.take_updates().map(|mut updates| {
        let host = Arc::clone(&host);
        tokio::spawn(async move {
            while let Some(request) = updates.recv().await {
                tokio::spawn(update(Arc::clone(&host), request));
            }
        })
    });
    let looking = tokio::spawn({
        let trust = Arc::clone(&host.common().trust);
        async move {
            let mut ticks = tokio::time::interval(Duration::from_secs(1));
            loop {
                ticks.tick().await;
                trust.look();
            }
        }
    });
    while let Some(connection) = listener.accept().await {
        let (id, killed) = host.common().connections.welcome(connection.address().ip().to_string());
        tokio::spawn(session::run(Arc::clone(&host), Arc::clone(&responder), connection, id, killed));
    }
    looking.abort();
    if let Some(updates) = updates {
        updates.abort();
    }
}

/// A device asks this host to update itself (section 3), hearing each stage as it comes. One not approved is refused.
async fn update<H: Host>(host: Arc<H>, request: UpdateRequest) {
    let key = request.peer_key().to_owned();
    let (tell, mut stages) = mpsc::unbounded_channel();
    if host.common().trust.is_approved(&key) {
        tokio::spawn(async move { host.update(key, tell).await });
    } else {
        log::info!("Refused an update request from a device not approved");
        let _ = tell.send(UpdateStage::Refused);
        drop(tell);
    }
    while let Some(stage) = stages.recv().await {
        if request.send(stage).await.is_err() {
            return;
        }
    }
}
