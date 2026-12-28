//! The port a host written in Swift or Kotlin listens on.

use std::sync::Arc;

use pinnace_core::transport;
use tokio::sync::{Mutex, watch};

use crate::host::RelayHost;
use crate::{AnswerOutcome, Connection, IceAgent, Identity, PinnaceError, Tailnet, on_runtime, used_agent};

/// A host's port: TCP and UDP, every address, both handed to the same admission.
#[derive(uniffi::Object)]
pub struct Listener {
    port: u16,
    answerer: transport::Answerer,
    listener: Mutex<Option<transport::Listener>>,
    closed: watch::Sender<bool>,
}

#[uniffi::export]
impl Listener {
    /// Listens on `port`, or on one the system picks if it is 0, as `identity`. Every client key gets through the
    /// handshake; the host decides on it after (section 6).
    #[uniffi::constructor]
    pub async fn bind(identity: Arc<Identity>, port: u16) -> Result<Arc<Self>, PinnaceError> {
        let listener = on_runtime(pinnace_host_common::listen(&identity.0, port)).await?;
        Ok(Arc::new(Listener {
            port: listener.local_addr().port(),
            answerer: listener.answerer(),
            listener: Mutex::new(Some(listener)),
            closed: watch::Sender::new(false),
        }))
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Drops UDP datagrams and TCP connections that reach this host at `addresses` from now on, in place of the ones
    /// before. ICE and the Tailnet are not affected.
    pub fn ignore(&self, addresses: Vec<String>) {
        self.answerer.ignore(addresses.iter().filter_map(|address| address.parse().ok()).collect());
    }

    /// The host's side of ICE: checks the path with the client that sent `remote_ufrag` and `remote_pwd`, then the
    /// client's datagrams over it reach this listener like any others, and its connections come out of `accept` past
    /// the same admission. The attempt runs in the background; `wait` on the outcome says how it ended.
    pub async fn answer(
        &self,
        agent: Arc<IceAgent>,
        remote_ufrag: String,
        remote_pwd: String,
    ) -> Result<Arc<AnswerOutcome>, PinnaceError> {
        on_runtime(async {
            let agent = agent.agent.lock().await.take().ok_or_else(used_agent)?;
            let outcome = self.answerer.answer(agent, remote_ufrag, remote_pwd);
            Ok(Arc::new(AnswerOutcome { outcome: Mutex::new(Some(outcome)) }))
        })
        .await
    }

    /// The next client past TLS and the preamble, by either carrier. `Closed` once the listener is.
    pub async fn accept(&self) -> Result<Arc<Connection>, PinnaceError> {
        on_runtime(async {
            let mut closed = self.closed.subscribe();
            let mut listener = self.listener.lock().await;
            let Some(open) = listener.as_mut() else { return Err(PinnaceError::Closed) };
            let connection = tokio::select! {
                connection = open.accept() => connection,
                _ = closed.wait_for(|closed| *closed) => None,
            };
            if *self.closed.borrow() {
                *listener = None;
            }
            connection.map(Connection::new).ok_or(PinnaceError::Closed)
        })
        .await
    }

    /// Runs `host` for every client that comes, and the update requests beside them, until `close`.
    pub async fn serve(&self, host: Arc<RelayHost>) {
        on_runtime(async {
            let mut closed = self.closed.subscribe();
            let Some(listener) = self.listener.lock().await.take() else { return };
            tokio::select! {
                () = pinnace_host_common::serve(host.adapter(), listener) => {}
                _ = closed.wait_for(|closed| *closed) => {}
            }
        })
        .await;
    }

    /// Stops listening. An `accept` waiting returns `Closed`; connections already accepted go on.
    pub fn close(&self) {
        self.closed.send_replace(true);
        if let Ok(mut listener) = self.listener.try_lock() {
            *listener = None;
        }
    }
}

#[uniffi::export]
impl Tailnet {
    /// Opens the Tailnet as a way into `listener`: what a peer sends to this node's port 5988 reaches it like any
    /// other datagram.
    pub fn attach_listener(&self, listener: Arc<Listener>) {
        self.node.attach_listener(&listener.answerer);
    }
}
