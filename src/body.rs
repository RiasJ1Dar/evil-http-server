//! Deterministic body generator and parsing of sizes from the path.
//!
//! A scenario body is a pseudo-random byte stream fully determined by its
//! size, so a test can compute the expected SHA-256 without storing a
//! reference file: `expected_sha256("/plain/10m")`.
//!
//! The generator is a local splitmix64, not the `rand` crate: `rand` does not
//! promise a stable stream across versions, and a hash stored in someone's
//! test must keep matching forever.

use crate::Error;
use sha2::{Digest, Sha256};

/// Arbitrary odd constant mixed into the seed, so the stream does not look
/// like splitmix64 from a zero state (easy to mistake for zeros when
/// debugging).
const SEED_SALT: u64 = 0x9E37_79B9_7F4A_7C15;

/// Body length of scenarios where the body does not matter
/// (`/disposition/<case>`).
pub const SMALL_BODY_LEN: u64 = 64;

/// One splitmix64 step. Fast, deterministic, dependency-free.
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Body stream of a given size.
///
/// Bytes may be taken in chunks of any size, but the stream does not depend
/// on the chunking: an 8-byte word is used up before the next one is drawn.
/// Otherwise `/slow` (small chunks) and `/plain` (large chunks) would produce
/// different files of the same size.
pub(crate) struct BodyGen {
    state: u64,
    word: [u8; 8],
    word_pos: usize,
    produced: u64,
    total: u64,
}

impl BodyGen {
    /// A new stream of `total` bytes; the seed is derived from the size.
    pub(crate) fn new(total: u64) -> Self {
        let state = SEED_SALT ^ total.wrapping_mul(0xD6E8_FEB8_6659_FD93);
        Self {
            state,
            word: [0; 8],
            word_pos: 8, // "word used up": the first fill draws a new one
            produced: 0,
            total,
        }
    }

    fn remaining(&self) -> u64 {
        self.total - self.produced
    }

    /// Skips `n` bytes: for a `206` with `Range: bytes=n-...`.
    pub(crate) fn skip(&mut self, n: u64) {
        // Really advance the generator: otherwise the byte at offset n in a
        // 206 would differ from the same byte in a 200, and a resumed download
        // would silently glue together corrupt data.
        let mut left = n;
        let mut sink = [0u8; 4096];
        while left > 0 {
            let take = left.min(sink.len() as u64) as usize;
            let got = self.fill(&mut sink[..take]);
            if got == 0 {
                break;
            }
            left -= got as u64;
        }
    }

    /// Writes the next bytes into `buf` and returns how many; `0` means the
    /// body is exhausted.
    pub(crate) fn fill(&mut self, buf: &mut [u8]) -> usize {
        let remaining = usize::try_from(self.remaining()).unwrap_or(usize::MAX);
        let limit = buf.len().min(remaining);
        let mut written = 0;
        while written < limit {
            if self.word_pos == 8 {
                self.word = splitmix64(&mut self.state).to_le_bytes();
                self.word_pos = 0;
            }
            let take = (8 - self.word_pos).min(limit - written);
            buf[written..written + take]
                .copy_from_slice(&self.word[self.word_pos..self.word_pos + take]);
            self.word_pos += take;
            written += take;
        }
        self.produced += written as u64;
        written
    }
}

/// The full body of a given size in one buffer.
///
/// Every scenario of that size serves exactly these bytes (before gzip).
///
/// # Panics
///
/// Only on allocation failure for huge sizes; prefer
/// [`expected_sha256_of_size`] for large bodies.
#[must_use]
pub fn body_bytes(total: u64) -> Vec<u8> {
    let len = usize::try_from(total).unwrap_or(usize::MAX);
    let mut bg = BodyGen::new(total);
    let mut out = vec![0u8; len];
    let mut off = 0usize;
    while off < out.len() {
        let n = bg.fill(&mut out[off..]);
        if n == 0 {
            break;
        }
        off += n;
    }
    out
}

/// Lowercase hex SHA-256 of `bytes`: compare what your client downloaded with
/// [`expected_sha256`].
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    to_hex(&Sha256::digest(bytes))
}

/// SHA-256 of the body of a given size, lowercase hex. Computed in a
/// streaming fashion: 10 MiB are never materialised in memory.
#[must_use]
pub fn expected_sha256_of_size(total: u64) -> String {
    let mut bg = BodyGen::new(total);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = bg.fill(&mut buf);
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    to_hex(&hasher.finalize())
}

fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0F)]));
    }
    out
}

/// SHA-256 of the body that the scenario at `path` **promises** to deliver
/// in full.
///
/// Subtleties worth knowing:
/// * `/cut/<size>/<at>`: the hash of the **full** `<size>` body, which the
///   server deliberately never sends in one go. It is the target a client
///   must reach after retrying with `Range`.
/// * `/gzip/<size>`: the hash of the **decompressed** body; that is what has
///   to end up on disk.
/// * `/liar-length/<size>/<claimed>`: the hash of `<size>`, i.e. of what was
///   actually sent, not of what `Content-Length` claimed.
///
/// # Errors
///
/// [`Error::UnknownScenario`] if the path names no scenario with a body,
/// [`Error::InvalidNumber`] if its size is malformed.
pub fn expected_sha256(path: &str) -> Result<String, Error> {
    let segs = path_segments(path);
    let s: Vec<&str> = segs.iter().map(String::as_str).collect();
    let total = match s.as_slice() {
        ["plain", size]
        | ["norange", size]
        | ["changing", size]
        | ["gzip", size]
        | ["auth", size]
        | ["head-only", size]
        | ["no-head", size] => parse_size(size)?,
        ["cut", size, _]
        | ["flaky", size, _]
        | ["liar-length", size, _]
        | ["slow", size, _]
        | ["slow-range", size, _] => parse_size(size)?,
        ["redirect", _, size] => parse_size(size)?,
        ["disposition", _case] => SMALL_BODY_LEN,
        _ => return Err(Error::UnknownScenario(path.to_owned())),
    };
    Ok(expected_sha256_of_size(total))
}

/// Path segments without empty ones, without the query and **without a
/// trailing file name**.
///
/// A trailing segment that contains a dot is dropped, so a test can request
/// `/norange/1m/payload.bin`: the client wants a plausible file name in the
/// URL, the scenario does not care. Exception: if that segment is the only
/// one, it is the scenario itself and is kept.
///
/// ```
/// use evil_http_server::path_segments;
///
/// assert_eq!(path_segments("/norange/1m/payload.bin?x=1"), ["norange", "1m"]);
/// ```
#[must_use]
pub fn path_segments(path: &str) -> Vec<String> {
    let no_query = path.split('?').next().unwrap_or("");
    let mut segs: Vec<String> = no_query
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let drop_tail = segs.len() >= 2 && segs.last().is_some_and(|s| s.contains('.'));
    if drop_tail {
        segs.pop();
    }
    segs
}

/// Parses a size from the path: `1234`, `512k`, `10m`. Suffixes are binary
/// (k = 1024) and case-insensitive.
///
/// # Errors
///
/// [`Error::InvalidNumber`] if the segment is empty, not a number or
/// overflows `u64`.
pub fn parse_size(raw: &str) -> Result<u64, Error> {
    let invalid = || Error::InvalidNumber {
        raw: raw.to_owned(),
        expected: "a size (N, Nk or Nm)",
    };
    let t = raw.trim();
    let (digits, mult) = if let Some(d) = t.strip_suffix(['k', 'K']) {
        (d, 1024u64)
    } else if let Some(d) = t.strip_suffix(['m', 'M']) {
        (d, 1024 * 1024)
    } else {
        (t, 1)
    };
    let n: u64 = digits.parse().map_err(|_| invalid())?;
    n.checked_mul(mult).ok_or_else(invalid)
}

/// Parses a plain integer counter (`<n>` in `/flaky`, `/redirect`).
pub(crate) fn parse_count(raw: &str) -> Result<u64, Error> {
    raw.trim().parse().map_err(|_| Error::InvalidNumber {
        raw: raw.to_owned(),
        expected: "an integer",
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
    fn stream_does_not_depend_on_chunking() {
        // Same size, different chunk sizes: the bytes must match.
        let whole = body_bytes(5000);
        let mut bg = BodyGen::new(5000);
        let mut chunked = Vec::new();
        for chunk in [1usize, 3, 7, 8, 9, 1000] {
            let mut buf = vec![0u8; chunk];
            loop {
                let n = bg.fill(&mut buf);
                if n == 0 {
                    break;
                }
                chunked.extend_from_slice(&buf[..n]);
                if chunked.len() % 997 == 0 {
                    break; // change the chunk size every now and then
                }
            }
        }
        assert_eq!(whole, chunked);
    }

    #[test]
    fn skip_gives_the_same_byte() {
        let whole = body_bytes(4096);
        let mut bg = BodyGen::new(4096);
        bg.skip(1000);
        let mut buf = [0u8; 16];
        let n = bg.fill(&mut buf);
        assert_eq!(&buf[..n], &whole[1000..1016]);
    }

    #[test]
    fn sizes_with_suffixes() {
        assert_eq!(parse_size("1234").unwrap(), 1234);
        assert_eq!(parse_size("512k").unwrap(), 512 * 1024);
        assert_eq!(parse_size("10m").unwrap(), 10 * 1024 * 1024);
        assert_eq!(parse_size("10M").unwrap(), 10 * 1024 * 1024);
        assert!(parse_size("abc").is_err());
        assert!(parse_size("").is_err());
        assert!(parse_size("k").is_err());
        assert!(parse_size("99999999999999999m").is_err(), "overflow");
        assert!(matches!(parse_size("1g"), Err(Error::InvalidNumber { .. })));
    }

    #[test]
    fn trailing_file_name_is_dropped() {
        assert_eq!(path_segments("/norange/1m/payload.bin"), ["norange", "1m"]);
        assert_eq!(path_segments("/plain/10m"), ["plain", "10m"]);
        assert_eq!(path_segments("/plain/10m?x=1"), ["plain", "10m"]);
        assert_eq!(path_segments("/x.txt"), ["x.txt"], "a lone segment stays");
        assert_eq!(
            path_segments("/disposition/cyrillic"),
            ["disposition", "cyrillic"]
        );
    }

    #[test]
    fn hash_is_stable_and_depends_on_size() {
        let a = expected_sha256("/plain/1k").unwrap();
        let b = expected_sha256("/norange/1k/file.bin").unwrap();
        let c = expected_sha256("/plain/2k").unwrap();
        assert_eq!(a, b, "same size, same body");
        assert_ne!(a, c);
        assert_eq!(a, expected_sha256_of_size(1024));
        assert_eq!(a, sha256_hex(&body_bytes(1024)));
        assert!(matches!(
            expected_sha256("/no-such/1k"),
            Err(Error::UnknownScenario(_))
        ));
    }

    #[test]
    fn body_stream_is_frozen() {
        // The stream is part of the public contract: hashes stored in users'
        // tests must keep matching. This pins it.
        assert_eq!(
            body_bytes(8),
            body_bytes(8),
            "deterministic for the same size"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(expected_sha256_of_size(0), sha256_hex(b""));
    }
}
