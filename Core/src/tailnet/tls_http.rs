//! Minimal HTTP/1.1 + rustls transport for Tailscale `/key`, `/ts2021` Upgrade, and `/derp` Upgrade.
//! Supports standard WebPKI roots as well as Tailscale custom DERP `CertName: "sha256-raw:<hex>"` self-signed pins.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bytes::{Buf, BytesMut};
use ring::digest::{SHA256, digest};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio_rustls::TlsConnector;
use url::Url;

use super::Error;
use crate::transport::{Exit, ShallowTcp, exits, fastest, note_fastest, resolve_direct};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// How long the way out known to be the fastest has to itself before all are tried again.
const HEAD_START: Duration = Duration::from_secs(3);
const MAX_HTTP_HEADER_LEN: usize = 16 * 1024;
const MAX_HTTP_BODY_LEN: usize = 1024 * 1024;

pub trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncStream for T {}
pub type BoxStream = Box<dyn AsyncStream>;

static WEBPKI_TLS_CONFIG: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
    let provider = crate::tls::webpki_provider();
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
});

#[derive(Debug, Clone)]
pub enum CertVerify {
    WebPki,
    Sha256Raw([u8; 32]),
    Insecure,
}

impl CertVerify {
    pub fn from_derp_node(cert_name: &str, insecure_for_tests: bool) -> Result<Self, Error> {
        if insecure_for_tests {
            return Ok(Self::Insecure);
        }
        if let Some(hex_hash) = cert_name.strip_prefix("sha256-raw:") {
            let raw: [u8; 32] = hex::decode(hex_hash)
                .map_err(|e| Error::Protocol(format!("invalid sha256-raw CertName: {e}")))?
                .try_into()
                .map_err(|_| Error::Protocol("sha256-raw CertName must be 32 bytes".into()))?;
            return Ok(Self::Sha256Raw(raw));
        }
        Ok(Self::WebPki)
    }
}

fn build_tls_config(verify: CertVerify) -> Result<Arc<ClientConfig>, Error> {
    let expected_sha256 = match verify {
        CertVerify::WebPki => return Ok(Arc::clone(&WEBPKI_TLS_CONFIG)),
        CertVerify::Sha256Raw(expected) => Some(expected),
        CertVerify::Insecure => None,
    };
    let provider = crate::tls::webpki_provider();
    let algorithms = provider.signature_verification_algorithms;
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::Tls(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(CustomVerifier { expected_sha256, algorithms }))
        .with_no_client_auth();
    Ok(Arc::new(config))
}

#[derive(Debug)]
struct CustomVerifier {
    expected_sha256: Option<[u8; 32]>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for CustomVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if let Some(expected) = &self.expected_sha256
            && digest(&SHA256, end_entity.as_ref()).as_ref() != expected
        {
            return Err(rustls::Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Connects over the way out that gets through first (`transport::exits`), which is tried alone from then on: the
/// Cloudflare mailbox is read every few seconds, each time over a connection of its own. Through means past the TLS
/// handshake, as a tunnel or a router's proxy may accept any connection itself, long before the server does. Without
/// TLS nothing shows who answered, so the system's route is taken.
pub async fn dial_stream(
    connect_host: &str,
    port: u16,
    tls_server_name: Option<&str>,
    verify: CertVerify,
) -> Result<BoxStream, Error> {
    let Some(sni) = tls_server_name else {
        return dial_by(&Exit::System, connect_host, port, None, verify).await;
    };
    // A name is looked up for IPv4 on every way out but the system's.
    let exits = exits(connect_host.parse::<IpAddr>().is_ok_and(|ip| ip.is_ipv6()));
    dial_over(exits, connect_host, port, sni, verify).await
}

async fn dial_over(
    exits: Vec<Exit>,
    connect_host: &str,
    port: u16,
    sni: &str,
    verify: CertVerify,
) -> Result<BoxStream, Error> {
    let server = (connect_host.to_owned(), port);
    if let Some(exit) = fastest(&server) {
        let dial = dial_by(&exit, connect_host, port, Some(sni), verify.clone());
        if let Ok(Ok(stream)) = tokio::time::timeout(HEAD_START, dial).await {
            return Ok(stream);
        }
    }
    let mut dialling: JoinSet<_> = exits
        .into_iter()
        .map(|exit| {
            let (host, sni, verify) = (connect_host.to_owned(), sni.to_owned(), verify.clone());
            async move { (dial_by(&exit, &host, port, Some(&sni), verify).await, exit) }
        })
        .collect();
    let mut failure = Error::Protocol(format!("no way out to {connect_host}:{port}"));
    while let Some(Ok((dialled, exit))) = dialling.join_next().await {
        match dialled {
            Ok(stream) => {
                log::info!("{connect_host}:{port} is reached over {exit}");
                note_fastest(server, exit);
                return Ok(stream);
            }
            Err(err) => failure = err,
        }
    }
    Err(failure)
}

/// Connects over `exit`, whose own way the name is looked up as well.
async fn dial_by(
    exit: &Exit,
    connect_host: &str,
    port: u16,
    tls_server_name: Option<&str>,
    verify: CertVerify,
) -> Result<BoxStream, Error> {
    let connect = async {
        if *exit == Exit::System {
            return TcpStream::connect((connect_host, port)).await;
        }
        let ip = match connect_host.parse() {
            Ok(ip) => ip,
            Err(_) => resolve_direct(connect_host, exit, false)
                .await
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no address for {connect_host}")))?,
        };
        exit.tcp(SocketAddr::new(ip, port)).await
    };
    let tcp = tokio::time::timeout(CONNECT_TIMEOUT, connect)
        .await
        .map_err(|_| Error::Io(io::Error::new(io::ErrorKind::TimedOut, format!("connect {connect_host}:{port} timed out"))))??;
    let _ = tcp.set_nodelay(true);
    let tcp = ShallowTcp::new(tcp);

    let Some(sni) = tls_server_name else {
        return Ok(Box::new(tcp));
    };
    let server_name = ServerName::try_from(sni.to_owned())
        .map_err(|_| Error::Tls(format!("invalid TLS server name: {sni}")))?;
    let connector = TlsConnector::from(build_tls_config(verify)?);
    let tls = tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(server_name, tcp))
        .await
        .map_err(|_| Error::Io(io::Error::new(io::ErrorKind::TimedOut, format!("TLS {sni}:{port} timed out"))))??;
    Ok(Box::new(tls))
}

/// Performs a one-shot HTTP/1.1 `GET` or `HEAD` request (e.g. `/key?v=115`).
pub async fn http1_request(method: &str, url: &Url) -> Result<(u16, Vec<u8>), Error> {
    http1_send(method, url, &[], None).await
}

/// Performs a one-shot HTTP/1.1 request with `headers` and, when given, a body of the content type paired with it:
/// the status and the body of the reply, up to 1 MiB.
pub(crate) async fn http1_send(
    method: &str,
    url: &Url,
    headers: &[(&str, &str)],
    body: Option<(&str, &[u8])>,
) -> Result<(u16, Vec<u8>), Error> {
    let host = url.host_str().ok_or_else(|| Error::Protocol("URL missing host".into()))?;
    let is_https = url.scheme() == "https";
    let port = url.port_or_known_default().unwrap_or(if is_https { 443 } else { 80 });
    let mut path = url.path().to_owned();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(q) = url.query() {
        path.push('?');
        path.push_str(q);
    }

    let mut stream = dial_stream(host, port, is_https.then_some(host), CertVerify::WebPki).await?;
    let host_hdr = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    };
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {host_hdr}\r\nConnection: close\r\nUser-Agent: pinnace\r\n");
    for (name, value) in headers {
        if name.contains(['\r', '\n']) || value.contains(['\r', '\n']) {
            return Err(Error::Protocol(format!("HTTP header {name} has a line break")));
        }
        req.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some((content_type, bytes)) = body {
        req.push_str(&format!("Content-Type: {content_type}\r\nContent-Length: {}\r\n", bytes.len()));
    } else if method == "POST" || method == "PUT" {
        req.push_str("Content-Length: 0\r\n");
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await?;
    if let Some((_, bytes)) = body {
        stream.write_all(bytes).await?;
    }
    stream.flush().await?;

    let (status, headers, mut body_buf) = read_http_headers(&mut stream).await?;
    if method == "HEAD" {
        return Ok((status, Vec::new()));
    }

    let is_chunked = headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked"));
    let content_len = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok());

    if let Some(len) = content_len {
        let cap = len.min(MAX_HTTP_BODY_LEN);
        while body_buf.len() < cap && stream.read_buf(&mut body_buf).await? > 0 {}
        body_buf.truncate(cap);
        return Ok((status, body_buf.to_vec()));
    }
    while body_buf.len() < MAX_HTTP_BODY_LEN && stream.read_buf(&mut body_buf).await? > 0 {}
    if is_chunked {
        Ok((status, decode_chunked(&body_buf)?))
    } else {
        Ok((status, body_buf.to_vec()))
    }
}

/// Sends an HTTP/1.1 `Upgrade` request and returns the underlying stream plus any bytes received past `\r\n\r\n`.
pub async fn http1_upgrade<S>(
    mut stream: S,
    method: &str,
    path: &str,
    host: &str,
    upgrade_proto: &str,
    extra_headers: &[(&str, &str)],
) -> Result<(S, Vec<u8>), Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: {upgrade_proto}\r\nConnection: Upgrade\r\nContent-Length: 0\r\n"
    );
    for (k, v) in extra_headers {
        req.push_str(k);
        req.push_str(": ");
        req.push_str(v);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");

    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;

    let (status, headers, leftover) = read_http_headers(&mut stream).await?;
    if status != 101 {
        let preview = String::from_utf8_lossy(&leftover);
        return Err(Error::Protocol(format!("HTTP Upgrade to {upgrade_proto} failed with status {status}: {preview}")));
    }
    if let Some((_, proto)) = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("upgrade"))
        && !proto.eq_ignore_ascii_case(upgrade_proto)
    {
        return Err(Error::Protocol(format!("unexpected Upgrade protocol: {proto}")));
    }
    Ok((stream, leftover.to_vec()))
}

async fn read_http_headers<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<(u16, Vec<(String, String)>, BytesMut), Error> {
    let mut buf = BytesMut::with_capacity(2048);
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head_bytes = buf.split_to(end + 4);
            let head_str = std::str::from_utf8(&head_bytes[..end])
                .map_err(|_| Error::Protocol("non-UTF8 HTTP response headers".into()))?;
            let mut lines = head_str.split("\r\n");
            let status_line = lines.next().ok_or_else(|| Error::Protocol("empty HTTP response".into()))?;
            let status = status_line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok())
                .ok_or_else(|| Error::Protocol(format!("malformed HTTP status line: {status_line}")))?;
            let headers = lines
                .filter_map(|line| line.split_once(':').map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned())))
                .collect();
            return Ok((status, headers, buf));
        }
        if buf.len() >= MAX_HTTP_HEADER_LEN {
            return Err(Error::Protocol("HTTP headers exceeded 16 KiB".into()));
        }
        if stream.read_buf(&mut buf).await? == 0 {
            return Err(Error::Protocol("EOF before HTTP response headers completed".into()));
        }
    }
}

fn decode_chunked(mut raw: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    while !raw.is_empty() {
        let Some(line_end) = raw.windows(2).position(|w| w == b"\r\n") else { break };
        let len_str = std::str::from_utf8(&raw[..line_end])
            .map_err(|_| Error::Protocol("invalid chunk header".into()))?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(len_str, 16)
            .map_err(|_| Error::Protocol(format!("invalid chunk size: {len_str}")))?;
        raw.advance(line_end + 2);
        if chunk_len == 0 {
            break;
        }
        if raw.len() < chunk_len + 2 {
            return Err(Error::Protocol("truncated chunked HTTP body".into()));
        }
        out.extend_from_slice(&raw[..chunk_len]);
        raw.advance(chunk_len + 2);
    }
    Ok(out)
}

#[cfg(test)]
pub(super) mod tests {
    use rustls::pki_types::PrivateKeyDer;
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::*;
    use crate::identity::Identity;

    /// All ways out are tried at once, so one that is silent or cut off costs nothing. The one that got through is the
    /// only one tried the next time.
    #[tokio::test]
    async fn the_first_way_out_to_shake_hands_is_taken_and_then_tried_alone() {
        let acceptor = acceptor();
        for silent in [true, false] {
            let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let port = server.local_addr().unwrap().port();
            let acceptor = acceptor.clone();
            let served = tokio::spawn(async move {
                let (first, _) = server.accept().await.unwrap();
                let _held = silent.then_some(first);
                for _ in 0..2 {
                    let (next, _) = server.accept().await.unwrap();
                    acceptor.accept(next).await.unwrap().write_all(b"through").await.unwrap();
                }
                tokio::time::timeout(Duration::from_millis(200), server.accept()).await.is_err()
            });
            for _ in 0..2 {
                let exits = vec![network(|_, _| Ok(())), Exit::System];
                let mut stream =
                    dial_over(exits, "127.0.0.1", port, "host.test", CertVerify::Insecure).await.unwrap();
                let mut said = [0u8; 7];
                stream.read_exact(&mut said).await.unwrap();
                assert_eq!(&said, b"through", "silent: {silent}");
            }
            assert!(served.await.unwrap(), "the second time only one way out was tried");
        }
    }

    #[tokio::test]
    async fn the_fastest_way_out_gives_way_to_the_others_once_it_no_longer_answers() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = ("127.0.0.1".to_owned(), port);
        note_fastest(server.clone(), network(|_, _| Ok(())));
        let acceptor = acceptor();
        tokio::spawn(async move {
            let (_silent, _) = listener.accept().await.unwrap();
            let (next, _) = listener.accept().await.unwrap();
            let _up = acceptor.accept(next).await.unwrap();
            std::future::pending::<()>().await;
        });
        dial_over(vec![Exit::System], "127.0.0.1", port, "host.test", CertVerify::Insecure).await.unwrap();
        assert_eq!(fastest(&server), Some(Exit::System));
    }

    pub(in crate::tailnet) fn acceptor() -> TlsAcceptor {
        let identity = Identity::generate().unwrap();
        let key = PrivateKeyDer::try_from(identity.private_key_der().to_vec()).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(crate::tls::webpki_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![identity.certificate().clone()], key)
            .unwrap();
        TlsAcceptor::from(Arc::new(config))
    }

    fn network(tie: crate::transport::Tie) -> Exit {
        Exit::Network(crate::transport::Network { handle: 7, link: "wlan0".to_owned(), tie })
    }
}
