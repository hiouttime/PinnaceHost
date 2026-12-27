//! The HTTPS requests the Cloudflare layer makes, over the core's own HTTP/1.1 client.

use std::time::Duration;

use tokio::time::timeout;
use url::Url;

use super::Error;
use crate::tailnet::tls_http::http1_send;

/// How long a request may take, reply included: a connection that died without a word would otherwise hold its caller,
/// and everyone waiting for the same refresh, forever.
const TIMEOUT: Duration = Duration::from_secs(30);

/// A request's body and its content type.
pub(super) enum Body {
    None,
    Json(Vec<u8>),
    Form(String),
}

/// Sends a request: the reply's status and body.
pub(super) async fn send(method: &str, url: &Url, bearer: Option<&str>, body: Body) -> Result<(u16, Vec<u8>), Error> {
    let authorization = bearer.map(|token| format!("Bearer {token}"));
    let mut headers = vec![("Accept", "application/json")];
    if let Some(authorization) = &authorization {
        headers.push(("Authorization", authorization));
    }
    let body = match &body {
        Body::None => None,
        Body::Json(bytes) => Some(("application/json", bytes.as_slice())),
        Body::Form(form) => Some(("application/x-www-form-urlencoded", form.as_bytes())),
    };
    timeout(TIMEOUT, http1_send(method, url, &headers, body))
        .await
        .map_err(|_| Error::Network("no reply in time".into()))?
        .map_err(|error| Error::Network(error.to_string()))
}

/// The start of a reply's body as text, for an error.
pub(super) fn excerpt(body: &[u8]) -> String {
    String::from_utf8_lossy(&body[..body.len().min(500)]).into_owned()
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn a_request_carries_its_token_and_body_and_reads_a_chunked_reply() {
        let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = Url::parse(&format!("http://127.0.0.1:{}/v4/query?name=pinnace", server.local_addr().unwrap().port())).unwrap();
        let serving = tokio::spawn(async move {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !String::from_utf8_lossy(&request).ends_with("{\"sql\":\"SELECT 1\"}") {
                let read = stream.read(&mut chunk).await.unwrap();
                assert!(read > 0, "the request ended early: {}", String::from_utf8_lossy(&request));
                request.extend_from_slice(&chunk[..read]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2\r\n1}\r\n0\r\n\r\n")
                .await
                .unwrap();
            String::from_utf8(request).unwrap()
        });
        let (status, body) = send("POST", &url, Some("t0ken"), Body::Json(br#"{"sql":"SELECT 1"}"#.to_vec())).await.unwrap();
        assert_eq!((status, body.as_slice()), (200, br#"{"a":1}"#.as_slice()));
        let request = serving.await.unwrap();
        assert!(request.starts_with("POST /v4/query?name=pinnace HTTP/1.1\r\n"), "{request}");
        assert!(request.contains("Authorization: Bearer t0ken\r\n"));
        assert!(request.contains("Content-Type: application/json\r\nContent-Length: 18\r\n"));
    }
}
