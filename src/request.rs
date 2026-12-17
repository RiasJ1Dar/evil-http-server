//! Minimal HTTP request parsing.
//!
//! Deliberately hand-written instead of hyper: the server must be able to lie
//! in headers and cut connections mid-body, and a library that respects the
//! protocol would not allow that. Here the wire is fully under our control.

use crate::Error;
use tokio::io::{AsyncRead, AsyncReadExt};

/// Upper bound for the request head, so a runaway client cannot eat memory.
const MAX_HEAD: usize = 64 * 1024;

/// A parsed request. The request body is never read: no scenario has one.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub(crate) method: String,
    /// Full target from the request line, including the query.
    pub(crate) target: String,
    /// Header names lowercased, values as received.
    pub(crate) headers: Vec<(String, String)>,
}

impl Request {
    /// First value of a header (name compared case-insensitively).
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| *k == lower)
            .map(|(_, v)| v.as_str())
    }

    /// The parsed `Range`; `None` if missing or not `bytes=`.
    pub(crate) fn range(&self) -> Option<RangeSpec> {
        RangeSpec::parse(self.header("range")?)
    }

    pub(crate) fn is_head(&self) -> bool {
        self.method.eq_ignore_ascii_case("HEAD")
    }
}

/// One `Range: bytes=...` range. Several comma-separated ranges are not
/// supported on purpose: download clients do not send them and
/// `multipart/byteranges` would only blur the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RangeSpec {
    /// `bytes=N-M`, bounds inclusive.
    FromTo(u64, u64),
    /// `bytes=N-`: from N to the end.
    From(u64),
    /// `bytes=-N`: the last N bytes.
    Suffix(u64),
}

impl RangeSpec {
    /// `None` for anything unclear; the server then acts as if there were no
    /// `Range` at all.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let rest = value.trim().strip_prefix("bytes=")?;
        if rest.contains(',') {
            return None;
        }
        let (a, b) = rest.split_once('-')?;
        let (a, b) = (a.trim(), b.trim());
        match (a.is_empty(), b.is_empty()) {
            (true, false) => b.parse().ok().map(RangeSpec::Suffix),
            (false, true) => a.parse().ok().map(RangeSpec::From),
            (false, false) => Some(RangeSpec::FromTo(a.parse().ok()?, b.parse().ok()?)),
            (true, true) => None,
        }
    }

    /// Inclusive bounds for a body of `total` bytes; `None` means the range
    /// is unsatisfiable and the server must answer `416`.
    pub(crate) fn resolve(&self, total: u64) -> Option<(u64, u64)> {
        if total == 0 {
            return None;
        }
        let (start, end) = match *self {
            RangeSpec::FromTo(a, b) => (a, b.min(total - 1)),
            RangeSpec::From(a) => (a, total - 1),
            RangeSpec::Suffix(0) => return None,
            RangeSpec::Suffix(n) => (total.saturating_sub(n), total - 1),
        };
        if start > end || start >= total {
            None
        } else {
            Some((start, end))
        }
    }
}

/// Reads the request line and headers up to the empty line.
pub(crate) async fn read_request<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Request, Error> {
    let mut raw = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    loop {
        let n = reader
            .read(&mut byte)
            .await
            .map_err(Error::io("reading the request head"))?;
        if n == 0 {
            return Err(Error::BadRequest(format!(
                "client closed the connection before finishing the head ({} bytes read)",
                raw.len()
            )));
        }
        raw.push(byte[0]);
        if raw.len() > MAX_HEAD {
            return Err(Error::BadRequest(format!(
                "request head is longer than {MAX_HEAD} bytes"
            )));
        }
        if raw.ends_with(b"\r\n\r\n") {
            break;
        }
    }

    let text = String::from_utf8_lossy(&raw).into_owned();
    let mut lines = text.split("\r\n");
    let start = lines
        .next()
        .filter(|l| !l.is_empty())
        .ok_or_else(|| Error::BadRequest("empty request line".into()))?;

    let mut parts = start.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| Error::BadRequest("request line has no method".into()))?
        .to_string();
    let target = parts
        .next()
        .ok_or_else(|| Error::BadRequest(format!("request line {start:?} has no target")))?
        .to_string();

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(Error::BadRequest(format!(
                "header without a colon: {line:?}"
            )));
        };
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
    }

    Ok(Request {
        method,
        target,
        headers,
    })
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "a panic is the failure message in tests"
)]
mod tests {
    use super::*;

    #[test]
    fn range_parsing() {
        assert_eq!(
            RangeSpec::parse("bytes=0-99"),
            Some(RangeSpec::FromTo(0, 99))
        );
        assert_eq!(RangeSpec::parse("bytes=100-"), Some(RangeSpec::From(100)));
        assert_eq!(RangeSpec::parse("bytes=-500"), Some(RangeSpec::Suffix(500)));
        assert_eq!(RangeSpec::parse("bytes=0-0"), Some(RangeSpec::FromTo(0, 0)));
        assert_eq!(RangeSpec::parse("items=0-9"), None);
        assert_eq!(RangeSpec::parse("bytes=0-9,20-29"), None);
        assert_eq!(RangeSpec::parse("bytes=-"), None);
    }

    #[test]
    fn range_bounds() {
        assert_eq!(RangeSpec::FromTo(0, 99).resolve(1000), Some((0, 99)));
        assert_eq!(RangeSpec::FromTo(0, 9999).resolve(1000), Some((0, 999)));
        assert_eq!(RangeSpec::From(990).resolve(1000), Some((990, 999)));
        assert_eq!(RangeSpec::Suffix(10).resolve(1000), Some((990, 999)));
        assert_eq!(RangeSpec::Suffix(5000).resolve(1000), Some((0, 999)));
        assert_eq!(
            RangeSpec::From(1000).resolve(1000),
            None,
            "out of bounds → 416"
        );
        assert_eq!(RangeSpec::FromTo(0, 0).resolve(0), None);
    }

    #[tokio::test]
    async fn request_head_is_parsed() {
        let raw: &[u8] = b"GET /plain/1k?x=1 HTTP/1.1\r\nHost: a\r\nRange: bytes=0-9\r\n\r\n";
        let mut reader = raw;
        let req = read_request(&mut reader).await.unwrap();
        assert_eq!(req.method, "GET");
        assert_eq!(req.target, "/plain/1k?x=1");
        assert_eq!(req.header("HOST"), Some("a"));
        assert_eq!(req.range(), Some(RangeSpec::FromTo(0, 9)));
        assert!(!req.is_head());
    }

    #[tokio::test]
    async fn malformed_heads_are_errors() {
        let mut no_colon: &[u8] = b"GET / HTTP/1.1\r\nbroken\r\n\r\n";
        assert!(matches!(
            read_request(&mut no_colon).await,
            Err(Error::BadRequest(_))
        ));
        let mut truncated: &[u8] = b"GET / HTTP/1.1\r\n";
        assert!(matches!(
            read_request(&mut truncated).await,
            Err(Error::BadRequest(_))
        ));
        let mut no_target: &[u8] = b"GET\r\n\r\n";
        assert!(matches!(
            read_request(&mut no_target).await,
            Err(Error::BadRequest(_))
        ));
    }
}
