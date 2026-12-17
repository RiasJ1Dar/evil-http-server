# evil-http-server

[Українською](README.md)

A deliberately misbehaving HTTP/1.1 server for testing download clients. It
behaves the way real servers do on their worst day:

| Path | Trap |
|------|------|
| `/plain/<size>` | honest reference: `Range`, `206`, `416`, `If-Range` |
| `/norange/<size>` | ignores `Range`, always `200` + full body |
| `/cut/<size>/<at>` | promises `<size>`, closes after `<at>` bytes, every time |
| `/flaky/<size>/<n>` | `503` + `Retry-After` for the first `<n>` requests |
| `/changing/<size>` | new `ETag` on every request, stale `If-Range` → `200` |
| `/liar-length/<size>/<claimed>` | `Content-Length` lies in either direction |
| `/gzip/<size>` | `Content-Encoding: gzip`, length of the compressed body |
| `/slow/<size>/<bps>`, `/slow-range/<size>/<bps>` | throttled (the latter with honest `Range`, to test resuming) |
| `/redirect/<n>/<size>` | chain of `n` redirects |
| `/auth/<size>` | `403` without a cookie and `Referer` |
| `/disposition/<case>` | nasty `Content-Disposition`: `CON.txt`, trailing dot, `..\..\evil.exe`, Cyrillic, 300 characters, `filename*`, broken percent-encoding, … |
| `/head-only/<size>`, `/no-head/<size>` | `HEAD` probing, and `405` on `HEAD` |

Every body is a deterministic pseudo-random stream determined by its size,
so `expected_sha256("/cut/10m/1000")` tells the hash of what must end up on
disk without any fixture files. Optional HLS/DASH fixtures (master/media
playlists, live sliding window, `EXT-X-BYTERANGE`, AES-128, FairPlay and
Widevine markers) are behind the `streaming-fixtures` feature.

## Why

[`wiremock`](https://crates.io/crates/wiremock) and
[`httpmock`](https://crates.io/crates/httpmock) are the right tools for API
mocking: request matchers, expectations, canned responses. They serve
responses through hyper, which keeps the wire protocol correct, so you
cannot easily make them close the socket in the middle of a body or send a
`Content-Length` that does not match. This crate is the opposite: no matchers,
no configuration, a fixed menu of protocol-level failures written to a raw
socket, aimed at the code paths of a downloader (retry, resume, validation,
file naming). Use one of those for your API and this one for your
downloader; they combine fine.

- starts on `127.0.0.1:0` (parallel tests are fine), `base_url()`/`url()`,
  stops on `Drop`;
- async (`EvilServer::start`, current Tokio runtime) or blocking
  (`EvilServer::start_blocking`, own thread: for `ureq`, blocking `reqwest`,
  `curl`);
- server-side errors are kept: `take_connection_errors()` lets a test assert
  that the server saw no malformed requests;
- one connection per request (`Connection: close`), one range per request,
  fixed `Date`/`Last-Modified`: deliberate simplifications.

## Install

```toml
[dev-dependencies]
evil-http-server = "0.1"
# with HLS/DASH fixtures:
# evil-http-server = { version = "0.1", features = ["streaming-fixtures"] }
```

## Example

```rust
use evil_http_server::{EvilServer, expected_sha256, sha256_hex};
use std::io::{Read, Write};

let server = EvilServer::start_blocking()?;

// Your download client goes here; a raw socket keeps the example small.
let mut tcp = std::net::TcpStream::connect(server.addr())?;
tcp.write_all(b"GET /cut/8k/1000 HTTP/1.1\r\nHost: x\r\n\r\n")?;
let mut raw = Vec::new();
tcp.read_to_end(&mut raw)?;
let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("no head")? + 4;

// The server promised 8 KiB and stopped after 1000 bytes.
assert_eq!(raw.len() - head_end, 1000);
// After a correct resume, the file on disk must have this hash:
let want = expected_sha256("/cut/8k/1000")?;
assert_ne!(sha256_hex(&raw[head_end..]), want);
# Ok::<(), Box<dyn std::error::Error>>(())
```

MSRV: Rust 1.88.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.

---

Extracted from [Downloader](https://github.com/RiasJ1Dar/downloader).
