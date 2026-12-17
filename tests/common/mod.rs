//! A raw HTTP client for the self-tests.
//!
//! Deliberately raw (plain TCP): any HTTP library would either hide the cut
//! behind its own error or refuse to read a response whose `Content-Length`
//! does not match the body.

#![allow(dead_code, reason = "each test binary uses a different subset")]

use anyhow::{Context, Result};
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Debug)]
pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| *k == lower)
            .map(|(_, v)| v.as_str())
    }

    pub fn require(&self, name: &str) -> Result<&str> {
        self.header(name)
            .with_context(|| format!("response has no {name} header: {:?}", self.headers))
    }

    /// The declared body length, not necessarily the real one.
    pub fn claimed_len(&self) -> Option<u64> {
        self.header("content-length")?.parse().ok()
    }

    pub fn sha256(&self) -> String {
        evil_http_server::sha256_hex(&self.body)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Parses a raw response read until EOF.
pub fn parse_response(raw: &[u8]) -> Result<Resp> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("no empty line after the response head")?;
    let head_text = String::from_utf8_lossy(&raw[..split]).into_owned();
    let body = raw[split + 4..].to_vec();

    let mut lines = head_text.split("\r\n");
    let status_line = lines.next().context("empty response")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .context("no status code")?
        .parse()
        .context("status code is not a number")?;

    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    Ok(Resp {
        status,
        headers,
        body,
    })
}

/// One raw request. Reads until EOF: the server always closes the
/// connection, so EOF, not `Content-Length`, tells where the body really ends.
pub async fn req(
    addr: SocketAddr,
    method: &str,
    target: &str,
    extra: &[(&str, &str)],
) -> Result<Resp> {
    let mut stream = TcpStream::connect(addr)
        .await
        .with_context(|| format!("cannot connect to {addr}"))?;

    let mut head = format!("{method} {target} HTTP/1.1\r\nHost: {addr}\r\n");
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .await
        .context("sending the request")?;
    stream.flush().await.context("flushing the request")?;

    let mut raw = Vec::new();
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            // A reset is a result too: return what was read so far.
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => break,
            Err(e) => return Err(e).context("reading the response"),
        }
    }
    parse_response(&raw)
}

pub async fn get(addr: SocketAddr, target: &str) -> Result<Resp> {
    req(addr, "GET", target, &[]).await
}
