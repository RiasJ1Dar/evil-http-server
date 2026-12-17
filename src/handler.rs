//! Scenarios. Every path is a separate trap for a download client.

use crate::ServerState;
use crate::body::{BodyGen, SMALL_BODY_LEN, body_bytes, parse_count, parse_size, path_segments};
use crate::error::Error;
use crate::request::{Request, read_request};
use flate2::Compression;
use flate2::write::GzEncoder;
use std::io::Write as _;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

/// Fixed on purpose: a test that compares response bytes must not fail
/// because the clock ticked.
const DATE: &str = "Thu, 01 Jan 2026 00:00:00 GMT";
const LAST_MODIFIED: &str = "Wed, 31 Dec 2025 23:00:00 GMT";

/// Socket write chunk.
const CHUNK: usize = 64 * 1024;

/// The scenario list shown in the 404 body.
fn scenario_list() -> &'static str {
    if cfg!(feature = "streaming-fixtures") {
        "/plain /norange /cut /flaky /changing /liar-length /gzip /slow /slow-range \
         /redirect /auth /disposition /head-only /no-head \
         /hls/vod /hls/live /hls/range /hls/aes /hls/media /hls/drm /dash/vod"
    } else {
        "/plain /norange /cut /flaky /changing /liar-length /gzip /slow /slow-range \
         /redirect /auth /disposition /head-only /no-head \
         (HLS/DASH fixtures need the `streaming-fixtures` feature)"
    }
}

pub(crate) type Writer = tokio::net::tcp::OwnedWriteHalf;

/// One connection, one request. Keep-alive is deliberately not supported:
/// every response carries `Connection: close`. That removes a whole class of
/// ambiguity (where did the body end if `Content-Length` lied?) and makes the
/// cut in `/cut` unambiguous for the client.
pub(crate) async fn handle_connection(
    stream: TcpStream,
    peer: SocketAddr,
    state: &ServerState,
) -> Result<(), Error> {
    let (rd, mut wr) = stream.into_split();
    let mut reader = BufReader::new(rd);
    let req = read_request(&mut reader).await?;
    let outcome = route(&mut wr, &req, state).await;
    if let Err(err @ (Error::InvalidNumber { .. } | Error::InvalidScenario(_))) = &outcome {
        // Bad parameters are found before anything is written: answer
        // loudly instead of just closing the socket.
        let msg = format!("evil-http-server: {err}");
        if let Err(send_err) = serve_status(&mut wr, 400, &[], msg.as_bytes()).await {
            // Keep both: the caller records `outcome`, this one goes in now.
            state.record(Some(peer), send_err);
        }
    }
    // Keep the reader alive until the end: dropping it earlier may make the
    // kernel answer RST to data still in flight from the client and destroy
    // the body we already sent.
    drop(reader);
    outcome
}

/// Parses the path and dispatches to a scenario.
async fn route(wr: &mut Writer, req: &Request, state: &ServerState) -> Result<(), Error> {
    let segs = path_segments(&req.target);
    let s: Vec<&str> = segs.iter().map(String::as_str).collect();
    // Counter key: the scenario without the trailing file name, so
    // `/flaky/1k/2` and `/flaky/1k/2/file.bin` count together.
    let key = format!("/{}", segs.join("/"));

    match s.as_slice() {
        ["plain", size] => {
            let total = parse_size(size)?;
            serve_honest(wr, req, total, &format!("\"plain-{total}\"")).await
        }
        ["norange", size] => serve_norange(wr, req, parse_size(size)?).await,
        ["cut", size, at] => serve_cut(wr, req, parse_size(size)?, parse_size(at)?).await,
        ["flaky", size, n] => {
            let (total, fails) = (parse_size(size)?, parse_count(n)?);
            if state.bump(&key) <= fails {
                serve_status(wr, 503, &[("Retry-After", "1")], b"flaky: not yet").await
            } else {
                serve_honest(wr, req, total, &format!("\"flaky-{total}\"")).await
            }
        }
        ["changing", size] => {
            let total = parse_size(size)?;
            // The ETag changes on EVERY request: a client sending If-Range
            // must get 200 instead of 206 and understand there is nothing to
            // resume.
            let etag = format!("\"changing-{}\"", state.bump(&key));
            serve_honest(wr, req, total, &etag).await
        }
        ["liar-length", size, claimed] => {
            serve_liar_length(wr, req, parse_size(size)?, parse_size(claimed)?).await
        }
        ["gzip", size] => serve_gzip(wr, req, parse_size(size)?).await,
        ["slow", size, bps] => serve_slow(wr, req, parse_size(size)?, parse_size(bps)?).await,
        // Honest Range plus throttling: the one scenario where a test has
        // time to interrupt a download and check resuming.
        ["slow-range", size, bps] => {
            let total = parse_size(size)?;
            let portion = throttle_portion("/slow-range", parse_size(bps)?)?;
            serve_honest_throttled(
                wr,
                req,
                total,
                &format!("\"slow-range-{total}\""),
                Some((portion, Duration::from_millis(100))),
            )
            .await
        }
        ["redirect", n, size] => serve_redirect(wr, req, parse_count(n)?, size).await,
        ["auth", size] => serve_auth(wr, req, parse_size(size)?).await,
        ["disposition", case] => serve_disposition(wr, req, case).await,
        ["head-only", size] => {
            let total = parse_size(size)?;
            serve_honest(wr, req, total, &format!("\"head-only-{total}\"")).await
        }
        ["no-head", size] => {
            let total = parse_size(size)?;
            if req.is_head() {
                // The client must be able to fall back to `GET Range: bytes=0-0`.
                return serve_status(wr, 405, &[("Allow", "GET")], b"HEAD is not allowed here")
                    .await;
            }
            serve_honest(wr, req, total, &format!("\"no-head-{total}\"")).await
        }
        #[cfg(feature = "streaming-fixtures")]
        ["hls", ..] | ["dash", ..] => crate::streaming::route(wr, req, &s, state).await,
        _ => {
            // Loud: a silent 404 in a test rig means hours of "why did the
            // client download 9 bytes".
            let msg = format!(
                "unknown scenario: target={:?}, segments={:?}. Available: {}",
                req.target,
                segs,
                scenario_list()
            );
            serve_status(wr, 404, &[], msg.as_bytes()).await
        }
    }
}

/// Portion size for a throttle of `bps` bytes/s with 100 ms pauses.
fn throttle_portion(scenario: &str, bps: u64) -> Result<u64, Error> {
    if bps == 0 {
        return Err(Error::InvalidScenario(format!(
            "{scenario}: 0 bytes/s would never finish"
        )));
    }
    Ok((bps / 10).max(1))
}

// ── Honest serving (/plain and the "normal" branch of other scenarios) ──────

/// Honest server: `Accept-Ranges: bytes`, correct 206 with `Content-Range`,
/// 416 for an unsatisfiable range, `If-Range` respected.
async fn serve_honest(wr: &mut Writer, req: &Request, total: u64, etag: &str) -> Result<(), Error> {
    serve_honest_throttled(wr, req, total, etag, None).await
}

/// Same, optionally dripping the body. Needed where a test must have time to
/// **intervene** mid-download: on localhost an honest server delivers
/// megabytes before the test even wakes up.
async fn serve_honest_throttled(
    wr: &mut Writer,
    req: &Request,
    total: u64,
    etag: &str,
    throttle: Option<(u64, Duration)>,
) -> Result<(), Error> {
    // `If-Range` with another ETag means "the resource may have changed":
    // per RFC 9110 the server must send 200 with the whole body. This is
    // what /changing tests.
    let if_range_ok = req.header("if-range").is_none_or(|v| v.trim() == etag);
    let range = req.range().filter(|_| if_range_ok);

    if let Some(spec) = range {
        let Some((start, end)) = spec.resolve(total) else {
            return serve_status(
                wr,
                416,
                &[("Content-Range", &format!("bytes */{total}"))],
                b"range outside the body",
            )
            .await;
        };
        let len = end - start + 1;
        let head = build_head(
            206,
            &[
                ("Accept-Ranges", "bytes"),
                ("Content-Type", "application/octet-stream"),
                ("Content-Length", &len.to_string()),
                ("Content-Range", &format!("bytes {start}-{end}/{total}")),
                ("ETag", etag),
                ("Last-Modified", LAST_MODIFIED),
            ],
        );
        write_all(wr, &head, "writing the 206 head").await?;
        if !req.is_head() {
            let mut bg = BodyGen::new(total);
            bg.skip(start);
            write_body(wr, &mut bg, len, throttle).await?;
        }
        return flush(wr).await;
    }

    let head = build_head(
        200,
        &[
            ("Accept-Ranges", "bytes"),
            ("Content-Type", "application/octet-stream"),
            ("Content-Length", &total.to_string()),
            ("ETag", etag),
            ("Last-Modified", LAST_MODIFIED),
        ],
    );
    write_all(wr, &head, "writing the 200 head").await?;
    if !req.is_head() {
        let mut bg = BodyGen::new(total);
        write_body(wr, &mut bg, total, throttle).await?;
    }
    flush(wr).await
}

// ── /norange: ignores Range ─────────────────────────────────────────────────

/// Always 200 and the full body, whatever the client asked for, with
/// `Accept-Ranges: none`. The client must fall back to one stream and must
/// not try to resume.
async fn serve_norange(wr: &mut Writer, req: &Request, total: u64) -> Result<(), Error> {
    let head = build_head(
        200,
        &[
            ("Accept-Ranges", "none"),
            ("Content-Type", "application/octet-stream"),
            ("Content-Length", &total.to_string()),
            ("ETag", &format!("\"norange-{total}\"")),
            ("Last-Modified", LAST_MODIFIED),
        ],
    );
    write_all(wr, &head, "writing the norange head").await?;
    if !req.is_head() {
        let mut bg = BodyGen::new(total);
        write_body(wr, &mut bg, total, None).await?;
    }
    flush(wr).await
}

// ── /cut: connection dropped mid-body ───────────────────────────────────────

/// Promises `<size>`, sends `<at>` bytes and closes the connection.
///
/// Closed with FIN (normal close), not RST via `SO_LINGER=0`: on some
/// platforms RST discards bytes already delivered to the receive buffer and
/// the test would see zero instead of `<at>`. A FIN before `Content-Length`
/// is reached is just as unexpected for the client.
async fn serve_cut(wr: &mut Writer, req: &Request, total: u64, at: u64) -> Result<(), Error> {
    let head = build_head(
        200,
        &[
            ("Accept-Ranges", "bytes"),
            ("Content-Type", "application/octet-stream"),
            ("Content-Length", &total.to_string()),
            ("ETag", &format!("\"cut-{total}\"")),
            ("Last-Modified", LAST_MODIFIED),
        ],
    );
    write_all(wr, &head, "writing the cut head").await?;
    if !req.is_head() {
        let mut bg = BodyGen::new(total);
        write_body(wr, &mut bg, at.min(total), None).await?;
    }
    // Then silence: the socket is closed with the connection and the client
    // sees EOF long before the promised Content-Length.
    flush(wr).await
}

// ── /liar-length: lying Content-Length ──────────────────────────────────────

/// Writes `<claimed>` into `Content-Length` and `<size>` bytes on the wire.
/// Works both ways: `claimed > size`, the client waits and gets EOF;
/// `claimed < size`, the client thinks it is done and misses the tail.
async fn serve_liar_length(
    wr: &mut Writer,
    req: &Request,
    total: u64,
    claimed: u64,
) -> Result<(), Error> {
    let head = build_head(
        200,
        &[
            ("Accept-Ranges", "bytes"),
            ("Content-Type", "application/octet-stream"),
            ("Content-Length", &claimed.to_string()),
            ("ETag", &format!("\"liar-{total}-{claimed}\"")),
            ("Last-Modified", LAST_MODIFIED),
        ],
    );
    write_all(wr, &head, "writing the liar-length head").await?;
    if !req.is_head() {
        let mut bg = BodyGen::new(total);
        write_body(wr, &mut bg, total, None).await?;
    }
    flush(wr).await
}

// ── /gzip ───────────────────────────────────────────────────────────────────

/// `Content-Encoding: gzip` with `Content-Length` of the **compressed** body.
///
/// Per RFC that is perfectly honest: `Content-Length` describes what is on
/// the wire. The trap is that the decompressed body ends up on disk, so a
/// naive "downloaded / total" counter does not add up and a size check
/// wrongly reports corruption.
///
/// The scenario bodies are pseudo-random, i.e. **incompressible**: gzip adds
/// about twenty bytes of framing instead of saving anything, so here the
/// declared length is slightly **larger** than the decompressed one. For the
/// client it is the same trap: `Content-Length` and the file size differ.
async fn serve_gzip(wr: &mut Writer, req: &Request, total: u64) -> Result<(), Error> {
    let raw = body_bytes(total);
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&raw)
        .map_err(Error::io("gzip: compressing the body"))?;
    let packed = enc
        .finish()
        .map_err(Error::io("gzip: finishing the stream"))?;

    let head = build_head(
        200,
        &[
            // Range over a compressed stream is a can of worms of its own;
            // switched off on purpose.
            ("Accept-Ranges", "none"),
            ("Content-Type", "application/octet-stream"),
            ("Content-Encoding", "gzip"),
            ("Content-Length", &packed.len().to_string()),
            ("ETag", &format!("\"gzip-{total}\"")),
            ("Last-Modified", LAST_MODIFIED),
        ],
    );
    write_all(wr, &head, "writing the gzip head").await?;
    if !req.is_head() {
        write_all(wr, &packed, "writing the gzip body").await?;
    }
    flush(wr).await
}

// ── /slow ───────────────────────────────────────────────────────────────────

/// No faster than `<bps>` bytes per second: a tenth of the limit, then a
/// 100 ms pause. Fine-grained enough for ETA and speed meters to show
/// something meaningful.
async fn serve_slow(wr: &mut Writer, req: &Request, total: u64, bps: u64) -> Result<(), Error> {
    let portion = throttle_portion("/slow", bps)?;
    let head = build_head(
        200,
        &[
            ("Accept-Ranges", "bytes"),
            ("Content-Type", "application/octet-stream"),
            ("Content-Length", &total.to_string()),
            ("ETag", &format!("\"slow-{total}\"")),
            ("Last-Modified", LAST_MODIFIED),
        ],
    );
    write_all(wr, &head, "writing the slow head").await?;
    if !req.is_head() {
        let mut bg = BodyGen::new(total);
        write_body(
            wr,
            &mut bg,
            total,
            Some((portion, Duration::from_millis(100))),
        )
        .await?;
    }
    flush(wr).await
}

// ── /redirect: a chain of redirects ─────────────────────────────────────────

/// `n > 1` → `/redirect/{n-1}/{size}`; `n == 1` → `/plain/{size}` (same
/// server, **different** path); `n == 0` → the file itself. So
/// `/redirect/3/1m` is exactly three 302s, the fourth response is the file.
async fn serve_redirect(wr: &mut Writer, req: &Request, n: u64, size: &str) -> Result<(), Error> {
    let total = parse_size(size)?;
    if n == 0 {
        return serve_honest(wr, req, total, &format!("\"redirect-{total}\"")).await;
    }
    let target = if n == 1 {
        format!("/plain/{size}")
    } else {
        format!("/redirect/{}/{size}", n - 1)
    };
    // Absolute Location if the client sent Host: what most real servers do,
    // and what a client has to be able to follow.
    let location = match req.header("host") {
        Some(host) => format!("http://{host}{target}"),
        None => target,
    };
    serve_status(wr, 302, &[("Location", &location)], b"redirect").await
}

// ── /auth: headers taken from a browser ─────────────────────────────────────

/// Without `Cookie: session=ok` **and** a non-empty `Referer`: 403. Checks
/// that headers taken from a browser reach the server on every request,
/// including retries and parallel connections.
async fn serve_auth(wr: &mut Writer, req: &Request, total: u64) -> Result<(), Error> {
    let cookie_ok = req
        .header("cookie")
        .is_some_and(|c| c.split(';').any(|kv| kv.trim() == "session=ok"));
    let referer_ok = req.header("referer").is_some_and(|r| !r.trim().is_empty());

    if !(cookie_ok && referer_ok) {
        let msg = format!(
            "403: cookie session=ok {}, Referer {}",
            if cookie_ok { "present" } else { "MISSING" },
            if referer_ok { "present" } else { "MISSING" }
        );
        return serve_status(wr, 403, &[], msg.as_bytes()).await;
    }
    serve_honest(wr, req, total, &format!("\"auth-{total}\"")).await
}

// ── /disposition: dangerous file names ──────────────────────────────────────

/// Known `/disposition/<case>` names.
pub(crate) const DISPOSITION_CASES: &[&str] = &[
    "cyrillic",
    "spaces",
    "reserved",
    "trailing-dot",
    "traversal",
    "long",
    "rfc5987",
    "broken-encoding",
    "semicolon",
    "none",
];

/// `Content-Disposition` value for each case: everything a file name
/// sanitizer must survive without crashing or leaving the download folder.
fn disposition_value(case: &str) -> Option<String> {
    Some(match case {
        // Cyrillic as raw UTF-8 bytes: formally a violation (the header
        // should be ISO-8859-1), but half of real servers do it.
        "cyrillic" => "attachment; filename=\"Звіт за 2026 рік.bin\"".to_string(),
        "spaces" => "attachment; filename=\"my report file.bin\"".to_string(),
        // A reserved Windows device name: such a file cannot be created.
        "reserved" => "attachment; filename=\"CON.txt\"".to_string(),
        // Trailing dot: Windows silently drops it, the name on disk differs.
        "trailing-dot" => "attachment; filename=\"report.bin.\"".to_string(),
        // Leaving the folder: the most dangerous case.
        "traversal" => "attachment; filename=\"..\\..\\evil.exe\"".to_string(),
        "long" => format!("attachment; filename=\"{}.bin\"", "a".repeat(300)),
        "rfc5987" => "attachment; filename=\"report.bin\"; \
             filename*=UTF-8''%D0%97%D0%B2%D1%96%D1%82.bin"
            .to_string(),
        // `%ZZ` and a truncated `%2` are not valid percent-encoding: the
        // client must not crash and should fall back to `filename`.
        "broken-encoding" => "attachment; filename=\"fallback.bin\"; \
             filename*=UTF-8''%D0%97%ZZ%2"
            .to_string(),
        // A `;` inside the quoted name must not split the parameter.
        "semicolon" => "attachment; filename=\"draft; final.bin\"".to_string(),
        // No header at all: the name must come from the URL.
        _ => return None,
    })
}

/// A small (64-byte) body with a dangerous `Content-Disposition`.
async fn serve_disposition(wr: &mut Writer, req: &Request, case: &str) -> Result<(), Error> {
    if !DISPOSITION_CASES.contains(&case) {
        let msg = format!("/disposition: unknown case {case:?}, known: {DISPOSITION_CASES:?}");
        return serve_status(wr, 404, &[], msg.as_bytes()).await;
    }

    let total = SMALL_BODY_LEN;
    let len_s = total.to_string();
    let disposition = disposition_value(case);
    let mut headers: Vec<(&str, &str)> = vec![
        ("Accept-Ranges", "bytes"),
        ("Content-Type", "application/octet-stream"),
        ("Content-Length", len_s.as_str()),
        ("ETag", "\"disposition\""),
    ];
    if let Some(v) = disposition.as_deref() {
        headers.push(("Content-Disposition", v));
    }
    let head = build_head(200, &headers);
    write_all(wr, &head, "writing the disposition head").await?;
    if !req.is_head() {
        let mut bg = BodyGen::new(total);
        write_body(wr, &mut bg, total, None).await?;
    }
    flush(wr).await
}

// ── Shared building blocks ──────────────────────────────────────────────────

/// Serves a fixed body without Range support. For short manifests and
/// segments.
#[cfg(feature = "streaming-fixtures")]
pub(crate) async fn serve_bytes(
    wr: &mut Writer,
    req: &Request,
    content_type: &str,
    body: &[u8],
) -> Result<(), Error> {
    let len = body.len().to_string();
    let head = build_head(
        200,
        &[
            ("Content-Type", content_type),
            ("Content-Length", &len),
            ("Accept-Ranges", "bytes"),
        ],
    );
    write_all(wr, &head, "writing a fixture head").await?;
    if !req.is_head() {
        write_all(wr, body, "writing a fixture body").await?;
    }
    flush(wr).await
}

/// A short response with a status and a text body.
pub(crate) async fn serve_status<W: AsyncWrite + Unpin>(
    wr: &mut W,
    code: u16,
    extra: &[(&str, &str)],
    body: &[u8],
) -> Result<(), Error> {
    let len = body.len().to_string();
    let mut headers: Vec<(&str, &str)> = vec![
        ("Content-Type", "text/plain; charset=utf-8"),
        ("Content-Length", &len),
    ];
    headers.extend_from_slice(extra);
    let head = build_head(code, &headers);
    write_all(wr, &head, "writing a status head").await?;
    write_all(wr, body, "writing a status body").await?;
    flush(wr).await
}

/// Builds the status line and headers. `Date` and `Connection: close` are
/// always added.
fn build_head(code: u16, headers: &[(&str, &str)]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {code} {}\r\nDate: {DATE}\r\nConnection: close\r\n",
        reason(code)
    );
    for (k, v) in headers {
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.into_bytes()
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        206 => "Partial Content",
        302 => "Found",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        416 => "Range Not Satisfiable",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

async fn write_all<W: AsyncWrite + Unpin>(
    wr: &mut W,
    bytes: &[u8],
    context: &'static str,
) -> Result<(), Error> {
    wr.write_all(bytes).await.map_err(Error::io(context))
}

async fn flush<W: AsyncWrite + Unpin>(wr: &mut W) -> Result<(), Error> {
    wr.flush().await.map_err(Error::io("flushing the response"))
}

/// Sends `len` bytes from the generator. `throttle` is (portion, pause after
/// each portion).
async fn write_body(
    wr: &mut Writer,
    bg: &mut BodyGen,
    len: u64,
    throttle: Option<(u64, Duration)>,
) -> Result<(), Error> {
    let step = match throttle {
        Some((portion, _)) => usize::try_from(portion).unwrap_or(CHUNK).clamp(1, CHUNK),
        None => CHUNK,
    };
    let mut buf = vec![0u8; step];
    let mut left = len;
    while left > 0 {
        let want = usize::try_from(left).unwrap_or(step).min(step);
        let n = bg.fill(&mut buf[..want]);
        if n == 0 {
            return Err(Error::InvalidScenario(format!(
                "body generator ran out after {} of {len} bytes: a bug in evil-http-server itself",
                len - left
            )));
        }
        write_all(wr, &buf[..n], "writing the body").await?;
        left -= n as u64;
        if let Some((_, pause)) = throttle
            && left > 0
        {
            tokio::time::sleep(pause).await;
        }
    }
    Ok(())
}
