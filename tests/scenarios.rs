//! Self-tests of the evil server.
//!
//! A test rig you cannot trust is worthless: these tests prove that `/cut`
//! really cuts, `/changing` really changes the `ETag` and `/liar-length`
//! really lies.

mod common;

use anyhow::{Context, Result, bail};
use common::{get, parse_response, req};
use evil_http_server::{EvilServer, body_bytes, expected_sha256, expected_sha256_of_size};
use flate2::read::GzDecoder;
use std::io::Read as _;
use std::time::Duration;

// ── /plain: the reference ───────────────────────────────────────────────────

#[tokio::test]
async fn plain_serves_whole_body_and_206_on_range() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let full = get(a, "/plain/4k").await?;
    assert_eq!(full.status, 200);
    assert_eq!(full.require("accept-ranges")?, "bytes");
    assert_eq!(full.body.len(), 4096);
    assert_eq!(full.claimed_len(), Some(4096));
    assert_eq!(full.sha256(), expected_sha256("/plain/4k")?);
    let etag = full.require("etag")?.to_string();
    full.require("last-modified")?;

    // A stable ETag is what makes /plain differ from /changing.
    let again = get(a, "/plain/4k").await?;
    assert_eq!(
        again.require("etag")?,
        etag,
        "an honest ETag does not change"
    );

    let part = req(a, "GET", "/plain/4k", &[("Range", "bytes=1000-1099")]).await?;
    assert_eq!(part.status, 206);
    assert_eq!(part.require("content-range")?, "bytes 1000-1099/4096");
    assert_eq!(part.body.len(), 100);
    assert_eq!(
        part.body,
        &body_bytes(4096)[1000..1100],
        "206 bytes must match the same bytes of the 200"
    );

    let suffix = req(a, "GET", "/plain/4k", &[("Range", "bytes=-10")]).await?;
    assert_eq!(suffix.status, 206);
    assert_eq!(suffix.require("content-range")?, "bytes 4086-4095/4096");

    let bad = req(a, "GET", "/plain/4k", &[("Range", "bytes=99999-")]).await?;
    assert_eq!(bad.status, 416, "range outside the body → 416");
    assert_eq!(bad.require("content-range")?, "bytes */4096");

    let matching = req(
        a,
        "GET",
        "/plain/4k",
        &[("Range", "bytes=10-19"), ("If-Range", etag.as_str())],
    )
    .await?;
    assert_eq!(matching.status, 206, "If-Range with the current ETag → 206");

    assert!(s.take_connection_errors().is_empty());
    s.shutdown().await;
    Ok(())
}

// ── /norange: ignores Range ─────────────────────────────────────────────────

#[tokio::test]
async fn norange_ignores_range_and_always_sends_everything() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let r = req(
        a,
        "GET",
        "/norange/2k/payload.bin",
        &[("Range", "bytes=100-199")],
    )
    .await?;
    assert_eq!(r.status, 200, "Range must be ignored, not satisfied");
    assert_eq!(r.require("accept-ranges")?, "none");
    assert!(r.header("content-range").is_none());
    assert_eq!(r.body.len(), 2048);
    assert_eq!(r.sha256(), expected_sha256("/norange/2k/payload.bin")?);

    s.shutdown().await;
    Ok(())
}

// ── /cut: dropped mid-body ──────────────────────────────────────────────────

#[tokio::test]
async fn cut_drops_the_connection_every_time() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    for attempt in 1..=2 {
        let r = get(a, "/cut/8k/1000").await?;
        assert_eq!(r.status, 200);
        assert_eq!(
            r.claimed_len(),
            Some(8192),
            "attempt {attempt}: the full size was promised"
        );
        assert_eq!(
            r.body.len(),
            1000,
            "attempt {attempt}: the server had to stop at exactly 1000 bytes"
        );
        assert_eq!(
            r.body,
            &body_bytes(8192)[..1000],
            "attempt {attempt}: the bytes sent are the start of the real body"
        );
    }

    s.shutdown().await;
    Ok(())
}

// ── /flaky: 503 with Retry-After ────────────────────────────────────────────

#[tokio::test]
async fn flaky_fails_the_first_n_times() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    for i in 1..=2 {
        let r = get(a, "/flaky/1k/2").await?;
        assert_eq!(r.status, 503, "request {i} had to fail");
        assert_eq!(r.require("retry-after")?, "1");
    }

    let ok = get(a, "/flaky/1k/2").await?;
    assert_eq!(ok.status, 200, "the third request had to succeed");
    assert_eq!(ok.body.len(), 1024);
    assert_eq!(ok.sha256(), expected_sha256("/flaky/1k/2")?);

    // Every path has its own counter.
    let other = get(a, "/flaky/1k/1").await?;
    assert_eq!(other.status, 503, "another path has its own counter");

    s.shutdown().await;
    Ok(())
}

// ── /changing: the ETag changes ─────────────────────────────────────────────

#[tokio::test]
async fn changing_changes_etag_and_refuses_if_range() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let first = get(a, "/changing/4k").await?;
    let etag1 = first.require("etag")?.to_string();
    let second = get(a, "/changing/4k").await?;
    let etag2 = second.require("etag")?.to_string();
    assert_ne!(etag1, etag2, "the ETag must change between requests");

    // Resume with If-Range on the old ETag: the server must send 200 and the
    // whole body, not 206. The client must conclude that nothing can be glued.
    let resume = req(
        a,
        "GET",
        "/changing/4k",
        &[("Range", "bytes=2000-"), ("If-Range", etag1.as_str())],
    )
    .await?;
    assert_eq!(resume.status, 200, "stale If-Range → 200, not 206");
    assert!(resume.header("content-range").is_none());
    assert_eq!(resume.body.len(), 4096, "the whole body from the start");
    assert_eq!(resume.sha256(), expected_sha256("/changing/4k")?);

    // Without If-Range the server still does 206; otherwise the test above
    // would prove nothing.
    let partial = req(a, "GET", "/changing/4k", &[("Range", "bytes=2000-2099")]).await?;
    assert_eq!(partial.status, 206);
    assert_eq!(partial.require("content-range")?, "bytes 2000-2099/4096");

    s.shutdown().await;
    Ok(())
}

// ── /liar-length: lying Content-Length ──────────────────────────────────────

#[tokio::test]
async fn liar_length_lies_both_ways() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    // Claims more than it sends.
    let more = get(a, "/liar-length/1k/4k").await?;
    assert_eq!(more.claimed_len(), Some(4096));
    assert_eq!(more.body.len(), 1024, "only 1 KiB actually came");
    assert_eq!(more.sha256(), expected_sha256("/liar-length/1k/4k")?);

    // Claims less than it sends.
    let less = get(a, "/liar-length/4k/1k").await?;
    assert_eq!(less.claimed_len(), Some(1024));
    assert_eq!(less.body.len(), 4096, "4 KiB actually came");
    assert_eq!(less.sha256(), expected_sha256("/liar-length/4k/1k")?);

    s.shutdown().await;
    Ok(())
}

// ── /gzip ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn gzip_length_is_compressed_but_disk_gets_decompressed() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let r = get(a, "/gzip/16k").await?;
    assert_eq!(r.status, 200);
    assert_eq!(r.require("content-encoding")?, "gzip");
    assert_eq!(
        r.claimed_len(),
        Some(r.body.len() as u64),
        "Content-Length describes the compressed body and matches it"
    );
    // The bodies are pseudo-random, i.e. incompressible: gzip adds ~20 bytes
    // instead of saving. What matters is that the declared length is NOT
    // what ends up on disk.
    assert_ne!(
        r.body.len() as u64,
        16 * 1024,
        "Content-Length must differ from the decompressed size"
    );

    let mut decompressed = Vec::new();
    GzDecoder::new(&r.body[..])
        .read_to_end(&mut decompressed)
        .context("gunzip")?;
    assert_eq!(decompressed, body_bytes(16 * 1024));
    assert_eq!(
        evil_http_server::sha256_hex(&decompressed),
        expected_sha256("/gzip/16k")?,
        "expected_sha256 for /gzip is the hash of the DECOMPRESSED body"
    );

    s.shutdown().await;
    Ok(())
}

// ── /slow and /slow-range ───────────────────────────────────────────────────

#[tokio::test]
async fn slow_is_not_faster_than_requested() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let start = std::time::Instant::now();
    let r = get(a, "/slow/8192/8192").await?;
    let took = start.elapsed();

    assert_eq!(r.status, 200);
    assert_eq!(r.body.len(), 8192);
    assert_eq!(r.sha256(), expected_sha256_of_size(8192));
    assert!(
        took >= Duration::from_millis(700),
        "8 KiB at 8192 B/s should take about a second, took {took:?}"
    );

    s.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn slow_range_is_throttled_and_honours_range() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let start = std::time::Instant::now();
    let r = req(a, "GET", "/slow-range/4k/4k", &[("Range", "bytes=1024-")]).await?;
    let took = start.elapsed();

    assert_eq!(r.status, 206);
    assert_eq!(r.require("content-range")?, "bytes 1024-4095/4096");
    assert_eq!(r.body, &body_bytes(4096)[1024..]);
    assert!(
        took >= Duration::from_millis(500),
        "3 KiB at 4 KiB/s should take ~0.7 s, took {took:?}"
    );

    s.shutdown().await;
    Ok(())
}

// ── /redirect ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn redirect_chain_ends_with_the_file() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let mut target = "/redirect/3/2k".to_string();
    let mut hops = 0;
    let body = loop {
        let r = get(a, &target).await?;
        if r.status == 302 {
            hops += 1;
            if hops > 10 {
                bail!("the redirect chain does not end");
            }
            let loc = r.require("location")?.to_string();
            // Location must be absolute because the client sent Host.
            assert!(
                loc.starts_with(&format!("http://{a}/")),
                "expected an absolute Location on this server, got {loc:?}"
            );
            target = loc
                .strip_prefix(&format!("http://{a}"))
                .context("Location points elsewhere")?
                .to_string();
            continue;
        }
        assert_eq!(r.status, 200);
        break r;
    };

    assert_eq!(hops, 3, "exactly 3 redirects");
    assert_eq!(
        target, "/plain/2k",
        "the last hop leads to another path of the same server"
    );
    assert_eq!(body.body.len(), 2048);
    assert_eq!(body.sha256(), expected_sha256("/redirect/3/2k")?);

    s.shutdown().await;
    Ok(())
}

// ── /auth ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn auth_requires_cookie_and_referer() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let nothing = get(a, "/auth/1k").await?;
    assert_eq!(nothing.status, 403, "nothing → 403");
    assert!(nothing.text().contains("MISSING"), "{}", nothing.text());

    let cookie_only = req(a, "GET", "/auth/1k", &[("Cookie", "session=ok")]).await?;
    assert_eq!(cookie_only.status, 403, "no Referer → 403");

    let referer_only = req(a, "GET", "/auth/1k", &[("Referer", "http://example.test/")]).await?;
    assert_eq!(referer_only.status, 403, "no Cookie → 403");

    let wrong_cookie = req(
        a,
        "GET",
        "/auth/1k",
        &[
            ("Cookie", "session=bad"),
            ("Referer", "http://example.test/"),
        ],
    )
    .await?;
    assert_eq!(wrong_cookie.status, 403, "wrong session → 403");

    let ok = req(
        a,
        "GET",
        "/auth/1k",
        &[
            ("Cookie", "other=1; session=ok; more=2"),
            ("Referer", "http://example.test/page"),
        ],
    )
    .await?;
    assert_eq!(ok.status, 200);
    assert_eq!(ok.body.len(), 1024);
    assert_eq!(ok.sha256(), expected_sha256("/auth/1k")?);

    s.shutdown().await;
    Ok(())
}

// ── /disposition ────────────────────────────────────────────────────────────

#[tokio::test]
async fn disposition_suggests_dangerous_names() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let expectations: &[(&str, &str)] = &[
        ("cyrillic", "Звіт за 2026 рік.bin"),
        ("spaces", "my report file.bin"),
        ("reserved", "CON.txt"),
        ("trailing-dot", "report.bin."),
        ("traversal", "..\\..\\evil.exe"),
        ("rfc5987", "filename*=UTF-8''%D0%97%D0%B2%D1%96%D1%82.bin"),
        ("broken-encoding", "filename*=UTF-8''%D0%97%ZZ%2"),
        ("semicolon", "\"draft; final.bin\""),
    ];

    for (case, needle) in expectations {
        let r = get(a, &format!("/disposition/{case}")).await?;
        assert_eq!(r.status, 200, "case {case}");
        let cd = r.require("content-disposition")?;
        assert!(
            cd.contains(needle),
            "case {case}: {needle:?} not in Content-Disposition {cd:?}"
        );
        assert_eq!(r.body.len(), 64, "case {case}: small body");
        assert_eq!(r.sha256(), expected_sha256("/disposition/cyrillic")?);
    }

    let long = get(a, "/disposition/long").await?;
    assert!(
        long.require("content-disposition")?.len() > 300,
        "the long case must give a very long name"
    );

    let none = get(a, "/disposition/none").await?;
    assert_eq!(none.status, 200);
    assert!(
        none.header("content-disposition").is_none(),
        "case none: no header at all"
    );

    let unknown = get(a, "/disposition/no-such-case").await?;
    assert_eq!(unknown.status, 404, "an unknown case fails loudly");

    s.shutdown().await;
    Ok(())
}

// ── /head-only and /no-head ─────────────────────────────────────────────────

#[tokio::test]
async fn head_only_answers_head() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let h = req(a, "HEAD", "/head-only/4k", &[]).await?;
    assert_eq!(h.status, 200);
    assert_eq!(h.claimed_len(), Some(4096));
    assert_eq!(h.require("accept-ranges")?, "bytes");
    assert!(h.body.is_empty(), "no body on HEAD");

    let g = get(a, "/head-only/4k").await?;
    assert_eq!(g.status, 200);
    assert_eq!(g.body.len(), 4096);
    assert_eq!(g.sha256(), expected_sha256("/head-only/4k")?);

    s.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn no_head_forces_get_range_probe() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let h = req(a, "HEAD", "/no-head/4k", &[]).await?;
    assert_eq!(h.status, 405, "HEAD is not allowed here");
    assert_eq!(h.require("allow")?, "GET");

    // The client's workaround: one byte via Range to learn the size.
    let probe = req(a, "GET", "/no-head/4k", &[("Range", "bytes=0-0")]).await?;
    assert_eq!(probe.status, 206);
    assert_eq!(probe.require("content-range")?, "bytes 0-0/4096");
    assert_eq!(probe.body.len(), 1);

    let g = get(a, "/no-head/4k").await?;
    assert_eq!(g.body.len(), 4096);
    assert_eq!(g.sha256(), expected_sha256("/no-head/4k")?);

    s.shutdown().await;
    Ok(())
}

// ── Properties of the rig ───────────────────────────────────────────────────

#[tokio::test]
async fn several_servers_live_in_parallel() -> Result<()> {
    let a = EvilServer::start().await?;
    let b = EvilServer::start().await?;
    assert_ne!(a.port(), b.port(), "each instance takes its own port");

    // Counters are separate too: both servers fail the first time.
    assert_eq!(get(a.addr(), "/flaky/1k/1").await?.status, 503);
    assert_eq!(get(b.addr(), "/flaky/1k/1").await?.status, 503);
    assert_eq!(get(a.addr(), "/flaky/1k/1").await?.status, 200);
    assert_eq!(get(b.addr(), "/flaky/1k/1").await?.status, 200);

    a.shutdown().await;
    b.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn urls_and_unknown_scenario() -> Result<()> {
    let s = EvilServer::start().await?;
    let url = s.url("/plain/1k");
    assert_eq!(url, format!("http://{}/plain/1k", s.addr()));
    assert_eq!(s.url("plain/1k"), url, "the leading / is optional");
    assert_eq!(s.base_url(), format!("http://127.0.0.1:{}", s.port()));
    assert!(!s.base_url().ends_with('/'));

    let r = get(s.addr(), "/no-such-scenario/1k").await?;
    assert_eq!(r.status, 404);
    let text = r.text();
    assert!(
        text.contains("unknown scenario") && text.contains("/plain") && text.contains("/no-head"),
        "a 404 must list the scenarios loudly: {text}"
    );
    if cfg!(feature = "streaming-fixtures") {
        assert!(
            text.contains("/hls/media") && text.contains("/dash/vod"),
            "{text}"
        );
    } else {
        assert!(text.contains("streaming-fixtures"), "{text}");
    }

    s.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn bad_parameters_get_400_and_are_recorded() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    let r = get(a, "/plain/abc").await?;
    assert_eq!(r.status, 400);
    assert!(r.text().contains("\"abc\""), "{}", r.text());

    let zero = get(a, "/slow/1k/0").await?;
    assert_eq!(zero.status, 400, "0 bytes/s would never finish");

    // Give the connection tasks a moment to record their errors.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let errors = s.take_connection_errors();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors.iter().all(|e| e.peer.is_some()));
    assert!(
        s.take_connection_errors().is_empty(),
        "take empties the log"
    );

    s.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn malformed_request_is_recorded() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let s = EvilServer::start().await?;
    let mut tcp = tokio::net::TcpStream::connect(s.addr()).await?;
    tcp.write_all(b"GET / HTTP/1.1\r\nno colon here\r\n\r\n")
        .await?;
    let mut sink = Vec::new();
    tcp.read_to_end(&mut sink).await?;

    tokio::time::sleep(Duration::from_millis(50)).await;
    let errors = s.take_connection_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        matches!(errors[0].error, evil_http_server::Error::BadRequest(_)),
        "{errors:?}"
    );
    assert!(errors[0].to_string().contains("colon"));

    s.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn port_is_closed_after_shutdown() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();
    assert_eq!(get(a, "/plain/1k").await?.status, 200);
    s.shutdown().await;

    assert!(
        get(a, "/plain/1k").await.is_err(),
        "the server must not answer after shutdown"
    );
    Ok(())
}

#[tokio::test]
async fn port_is_closed_after_drop() -> Result<()> {
    let a = {
        let s = EvilServer::start().await?;
        assert_eq!(get(s.addr(), "/plain/1k").await?.status, 200);
        s.addr()
    };
    // Abort takes effect at the acceptor's next poll.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        get(a, "/plain/1k").await.is_err(),
        "dropping the server must stop it"
    );
    Ok(())
}

#[tokio::test]
async fn big_file_and_resume_add_up_to_the_original() -> Result<()> {
    let s = EvilServer::start().await?;
    let a = s.addr();

    // Two halves via Range must give the same SHA-256 as the whole file.
    let first = req(a, "GET", "/plain/1m", &[("Range", "bytes=0-524287")]).await?;
    let second = req(a, "GET", "/plain/1m", &[("Range", "bytes=524288-")]).await?;
    assert_eq!(first.status, 206);
    assert_eq!(second.status, 206);

    let mut glued = first.body.clone();
    glued.extend_from_slice(&second.body);
    assert_eq!(glued.len(), 1024 * 1024);
    assert_eq!(
        evil_http_server::sha256_hex(&glued),
        expected_sha256("/plain/1m")?,
        "glued ranges must give the same file as one stream"
    );

    s.shutdown().await;
    Ok(())
}

// ── Blocking mode ───────────────────────────────────────────────────────────

#[test]
fn blocking_server_works_without_a_runtime() -> Result<()> {
    use std::io::{Read as _, Write as _};

    let addr = {
        let s = EvilServer::start_blocking()?;
        let mut tcp = std::net::TcpStream::connect(s.addr())?;
        tcp.write_all(b"GET /cut/4k/100 HTTP/1.1\r\nHost: x\r\n\r\n")?;
        let mut raw = Vec::new();
        tcp.read_to_end(&mut raw)?;
        let r = parse_response(&raw)?;
        assert_eq!(r.status, 200);
        assert_eq!(r.claimed_len(), Some(4096));
        assert_eq!(r.body, &body_bytes(4096)[..100]);
        assert!(s.take_connection_errors().is_empty());
        s.addr()
        // dropped here: the thread is stopped and joined
    };
    assert!(
        std::net::TcpStream::connect(addr).is_err(),
        "dropping the blocking server must close the port"
    );
    Ok(())
}
