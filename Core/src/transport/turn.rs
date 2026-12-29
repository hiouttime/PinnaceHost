//! TURN over TCP and TLS (RFC 8656 section 3.1), for a network that carries no UDP: a connection to the server as the
//! socket webrtc's TURN client speaks over. The server relays UDP as ever, so nothing past it changes.

use std::any::Any;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, BufReader, ReadHalf};
use tokio::sync::{Mutex, mpsc};
use webrtc_ice::agent::agent_config::RelayDialer;
use webrtc_ice::url::{SchemeType, Url};
use webrtc_util::Conn;

use super::tcp::{BATCH, QUEUED, write_queued};
use crate::tailnet::tls_http::{CertVerify, dial_stream};

/// Reaches the TURN servers whose URLs say TCP, over the way out that gets through to each first.
pub(super) fn dialer() -> RelayDialer {
    Arc::new(|url: Url| {
        Box::pin(async move {
            let name = (url.scheme == SchemeType::Turns).then_some(url.host.as_str());
            let stream = dial_stream(&url.host, url.port, name, CertVerify::WebPki)
                .await
                .map_err(|error| webrtc_util::Error::Other(error.to_string()))?;
            Ok(Arc::new(TurnStream::new(stream)) as Arc<dyn Conn + Send + Sync>)
        })
    })
}

/// A byte stream to a TURN server, whose messages are told apart by the lengths they hold.
struct TurnStream<S> {
    read: Mutex<BufReader<ReadHalf<S>>>,
    queue: mpsc::Sender<Bytes>,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> TurnStream<S> {
    fn new(stream: S) -> Self {
        let (read, write) = tokio::io::split(stream);
        let (queue, queued) = mpsc::channel(QUEUED);
        tokio::spawn(write_queued(write, queued));
        TurnStream { read: Mutex::new(BufReader::with_capacity(BATCH, read)), queue }
    }
}

/// How long the message that begins with `head` is, and how much of the stream it takes: channel data is padded to a
/// multiple of four bytes (RFC 8656 section 12.5).
fn lengths(head: [u8; 4]) -> (usize, usize) {
    let body = usize::from(u16::from_be_bytes([head[2], head[3]]));
    // STUN's messages begin with two zero bits and count the bytes past a header of 20.
    if head[0] & 0xC0 == 0 { (20 + body, 20 + body) } else { (4 + body, (4 + body).next_multiple_of(4)) }
}

#[async_trait::async_trait]
impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Conn for TurnStream<S> {
    async fn connect(&self, _: SocketAddr) -> webrtc_util::Result<()> {
        Ok(())
    }

    async fn recv(&self, buffer: &mut [u8]) -> webrtc_util::Result<usize> {
        let mut read = self.read.lock().await;
        let mut head = [0; 4];
        read.read_exact(&mut head).await?;
        let (length, padded) = lengths(head);
        let message = buffer.get_mut(..padded).ok_or(webrtc_util::Error::ErrBufferShort)?;
        message[..4].copy_from_slice(&head);
        read.read_exact(&mut message[4..]).await?;
        Ok(length)
    }

    async fn recv_from(&self, buffer: &mut [u8]) -> webrtc_util::Result<(usize, SocketAddr)> {
        Ok((self.recv(buffer).await?, self.local_addr()?))
    }

    /// Drops the message while the queue is full, as a socket that takes no more would.
    async fn send(&self, message: &[u8]) -> webrtc_util::Result<usize> {
        let mut padded = message.to_vec();
        padded.resize(message.len().next_multiple_of(4), 0);
        match self.queue.try_send(padded.into()) {
            Err(mpsc::error::TrySendError::Closed(_)) => Err(io::Error::from(io::ErrorKind::BrokenPipe).into()),
            _ => Ok(message.len()),
        }
    }

    async fn send_to(&self, message: &[u8], _: SocketAddr) -> webrtc_util::Result<usize> {
        self.send(message).await
    }

    /// The client asks only for its family.
    fn local_addr(&self) -> webrtc_util::Result<SocketAddr> {
        Ok((Ipv4Addr::UNSPECIFIED, 0).into())
    }

    fn remote_addr(&self) -> Option<SocketAddr> {
        None
    }

    async fn close(&self) -> webrtc_util::Result<()> {
        Ok(())
    }

    fn as_any(&self) -> &(dyn Any + Send + Sync) {
        self
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::AsyncWriteExt;
    use tokio::net::{TcpListener, TcpStream};
    use webrtc_ice::agent::Agent;
    use webrtc_ice::agent::agent_config::AgentConfig;
    use webrtc_ice::candidate::CandidateType;
    use webrtc_ice::network_type::NetworkType;

    use super::*;

    #[tokio::test]
    async fn the_connection_to_a_server_that_never_answers_is_closed() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut url = Url::parse_url(&format!("turn:{address}?transport=tcp")).unwrap();
        url.username = "user".into();
        url.password = "password".into();
        let agent = Agent::new(AgentConfig {
            urls: vec![url],
            candidate_types: vec![CandidateType::Relay],
            network_types: vec![NetworkType::Udp4],
            relay_dialer: Some(Arc::new(move |_| {
                Box::pin(async move {
                    let stream = TcpStream::connect(address).await?;
                    Ok(Arc::new(TurnStream::new(stream)) as Arc<dyn Conn + Send + Sync>)
                })
            })),
            ..Default::default()
        })
        .await
        .unwrap();
        agent.on_candidate(Box::new(|_| Box::pin(std::future::ready(()))));
        agent.gather_candidates().unwrap();

        let (mut server, _) = listener.accept().await.unwrap();
        let mut asked = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), server.read_to_end(&mut asked))
            .await
            .expect("the connection is still open")
            .unwrap();
        assert!(!asked.is_empty());
        agent.close().await.unwrap();
    }

    #[tokio::test]
    async fn messages_come_off_the_stream_one_by_one_without_their_padding() {
        let (near, mut far) = tokio::io::duplex(4096);
        let conn = TurnStream::new(near);
        let binding = [&[0x01, 0x01, 0, 4][..], &[7; 16], &[1, 2, 3, 4]].concat();
        let channel = [0x40, 0x00, 0, 5, 1, 2, 3, 4, 5];
        far.write_all(&[&channel[..], &[0; 3], &binding].concat()).await.unwrap();
        let mut buffer = [0; 1500];
        let length = conn.recv(&mut buffer).await.unwrap();
        assert_eq!(buffer[..length], channel);
        let length = conn.recv(&mut buffer).await.unwrap();
        assert_eq!(buffer[..length], binding[..]);

        conn.send(&channel).await.unwrap();
        let mut sent = [0xff; 12];
        far.read_exact(&mut sent).await.unwrap();
        assert_eq!((&sent[..9], &sent[9..]), (&channel[..], &[0; 3][..]));
    }
}
