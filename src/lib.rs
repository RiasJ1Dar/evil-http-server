//! A deliberately misbehaving HTTP/1.1 server for testing download clients.
//!
//! The server behaves the way real servers do on their worst day: it ignores
//! `Range`, drops the connection mid-body, answers `503`, changes the `ETag`
//! between requests, lies in `Content-Length`, sends gzip, drips bytes,
//! leads through a chain of redirects, demands cookies, and suggests file
//! names that break Windows file systems.
//!
//! Start it inside a test, point your client at [`EvilServer::url`], and
//! compare what landed on disk with [`expected_sha256`]. It listens on
//! `127.0.0.1` with a random port, so tests can run in parallel, and stops
//! when the value is dropped.
//!
//! ```
//! use evil_http_server::{EvilServer, expected_sha256, sha256_hex};
//! use tokio::io::{AsyncReadExt, AsyncWriteExt};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let server = EvilServer::start().await?;
//! let url = server.url("/cut/8k/1000/payload.bin"); // promises 8 KiB, sends 1000 bytes
//! assert!(url.starts_with("http://127.0.0.1:"));
//!
//! // Any HTTP client works; a raw socket keeps the example dependency-free.
//! let mut tcp = tokio::net::TcpStream::connect(server.addr()).await?;
//! tcp.write_all(b"GET /plain/1k HTTP/1.1\r\nHost: x\r\n\r\n").await?;
//! let mut raw = Vec::new();
//! tcp.read_to_end(&mut raw).await?;
//! let body = &raw[raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("no head")? + 4..];
//! assert_eq!(sha256_hex(body), expected_sha256("/plain/1k")?);
//!
//! assert!(server.take_connection_errors().is_empty());
//! # Ok(())
//! # }
//! ```
//!
//! # Scenarios
//!
//! Sizes are `N`, `Nk` or `Nm` (binary). A trailing segment with a dot is
//! ignored, so `/norange/1m/payload.bin` is the same as `/norange/1m` but
//! gives the client a plausible file name.
//!
//! | Path | Behaviour |
//! |------|-----------|
//! | `/plain/<size>` | Honest reference: `Accept-Ranges: bytes`, correct `206`, `416`, `If-Range`, stable `ETag`. |
//! | `/norange/<size>` | Ignores `Range`, always `200` with the full body, `Accept-Ranges: none`. |
//! | `/cut/<size>/<at>` | Promises `<size>` in `Content-Length`, sends `<at>` bytes, closes. Every time. `Range` works, so a client can resume, and will be cut again. |
//! | `/flaky/<size>/<n>` | First `<n>` requests get `503` with `Retry-After: 1`, then honest. Counted per path and per server. |
//! | `/changing/<size>` | New `ETag` on every request; `If-Range` with an old one gets `200` + full body. |
//! | `/liar-length/<size>/<claimed>` | `Content-Length: <claimed>`, `<size>` bytes on the wire (both directions). |
//! | `/gzip/<size>` | `Content-Encoding: gzip`; `Content-Length` is the compressed size. |
//! | `/slow/<size>/<bytes-per-sec>` | Throttled, no `Range` handling. |
//! | `/slow-range/<size>/<bytes-per-sec>` | Throttled **and** honest `Range`: time to interrupt and resume. |
//! | `/redirect/<n>/<size>` | `n` × `302` (absolute `Location`), ending at `/plain/<size>`. |
//! | `/auth/<size>` | `403` unless `Cookie: session=ok` **and** a non-empty `Referer`. |
//! | `/disposition/<case>` | 64-byte body with a nasty `Content-Disposition`: `cyrillic`, `spaces`, `reserved` (`CON.txt`), `trailing-dot`, `traversal` (`..\..\evil.exe`), `long` (300 chars), `rfc5987`, `broken-encoding`, `semicolon`, `none`. |
//! | `/head-only/<size>` | Honest, for `HEAD` probing. |
//! | `/no-head/<size>` | `HEAD` → `405`; the client must fall back to `GET` with `Range: bytes=0-0`. |
//!
//! With the `streaming-fixtures` feature, `/hls/*` and `/dash/*` serve HLS and
//! DASH fixtures; see the [`streaming`] module.
//!
//! An unknown path gets a `404` whose body lists the scenarios; malformed
//! parameters (`/plain/abc`) get a `400` with the reason.
//!
//! # Deliberate simplifications
//!
//! * One connection, one request: every response has `Connection: close`.
//! * A single range in `Range`, no `multipart/byteranges`.
//! * `Date` and `Last-Modified` are fixed, so tests do not depend on the clock.
//!
//! # Why not hyper or axum
//!
//! The whole point of this server is the right to lie. A library that
//! respects the protocol would refuse to write a wrong `Content-Length` or to
//! stop a body halfway. So it is a bare [`tokio::net::TcpListener`] with
//! hand-written responses.

#![deny(missing_docs)]

mod body;
mod error;
mod handler;
mod request;
#[cfg(feature = "streaming-fixtures")]
pub mod streaming;

pub use body::{
    SMALL_BODY_LEN, body_bytes, expected_sha256, expected_sha256_of_size, parse_size,
    path_segments, sha256_hex,
};
pub use error::{ConnectionError, Error};

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// State shared by all connections of one server: request counters and the
/// connection error log.
#[derive(Default)]
pub(crate) struct ServerState {
    hits: Mutex<HashMap<String, u64>>,
    errors: Mutex<Vec<ConnectionError>>,
}

/// A poisoned mutex is no reason to break a test server: the data inside are
/// counters and a log, a panic elsewhere cannot leave them inconsistent.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ServerState {
    /// Sequence number of this request for `path`: 1 for the first one.
    pub(crate) fn bump(&self, path: &str) -> u64 {
        let mut hits = lock(&self.hits);
        let counter = hits.entry(path.to_string()).or_insert(0);
        *counter += 1;
        *counter
    }

    /// Generation of the live HLS playlist, by number of manifest requests
    /// rather than by the clock, so test setup does not eat the window.
    ///
    /// 1–2 → only seg0 (a probe and the first fetch see the same thing);
    /// 3 → only seg1 (seg0 fell out of the window);
    /// 4+ → seg1 + ENDLIST.
    #[cfg(feature = "streaming-fixtures")]
    pub(crate) fn live_tick(&self) -> u8 {
        match self.bump("/hls/live/media") {
            1 | 2 => 1,
            3 => 2,
            _ => 3,
        }
    }

    /// Records a server-side error. Also printed to stderr, where the test
    /// harness captures it and shows it on failure.
    pub(crate) fn record(&self, peer: Option<SocketAddr>, error: Error) {
        let entry = ConnectionError { peer, error };
        eprintln!("evil-http-server: {entry}");
        lock(&self.errors).push(entry);
    }
}

async fn accept_loop(listener: TcpListener, state: Arc<ServerState>) {
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    if let Err(err) = handler::handle_connection(stream, peer, &state).await {
                        state.record(Some(peer), err);
                    }
                });
            }
            Err(err) => {
                state.record(None, Error::io("accepting a connection")(err));
                // Transient errors (e.g. too many open files) should not spin
                // the loop at full speed.
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
    }
}

/// How the accept loop is driven.
enum Driver {
    /// A task on the caller's Tokio runtime ([`EvilServer::start`]).
    Task(tokio::task::JoinHandle<()>),
    /// A dedicated thread with its own runtime ([`EvilServer::start_blocking`]).
    Thread {
        stop: Option<oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    },
}

/// A running server instance, listening on `127.0.0.1` with a random port.
///
/// Stops on [`EvilServer::shutdown`] or when dropped. Connections already
/// accepted finish on their own.
pub struct EvilServer {
    addr: SocketAddr,
    state: Arc<ServerState>,
    driver: Driver,
}

impl EvilServer {
    /// Binds `127.0.0.1:0` and starts serving on the current Tokio runtime.
    ///
    /// # Errors
    ///
    /// [`Error::Start`] if the port cannot be bound (e.g. a firewall closing
    /// loopback).
    ///
    /// # Panics
    ///
    /// If called outside a Tokio runtime (like `tokio::spawn`). Use
    /// [`EvilServer::start_blocking`] in synchronous tests.
    pub async fn start() -> Result<Self, Error> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(Error::Start)?;
        let addr = listener.local_addr().map_err(Error::Start)?;
        let state = Arc::new(ServerState::default());
        let task = tokio::spawn(accept_loop(listener, Arc::clone(&state)));
        Ok(Self {
            addr,
            state,
            driver: Driver::Task(task),
        })
    }

    /// Starts the server on a background thread with its own single-threaded
    /// Tokio runtime, for synchronous tests and blocking HTTP clients.
    ///
    /// Dropping the server stops the thread and waits for it.
    ///
    /// ```
    /// use std::io::{Read, Write};
    ///
    /// let server = evil_http_server::EvilServer::start_blocking()?;
    /// let mut tcp = std::net::TcpStream::connect(server.addr())?;
    /// tcp.write_all(b"GET /flaky/1k/1 HTTP/1.1\r\n\r\n")?;
    /// let mut raw = String::new();
    /// tcp.read_to_string(&mut raw)?;
    /// assert!(raw.starts_with("HTTP/1.1 503"));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Start`] if the port cannot be bound or the runtime or thread
    /// cannot be created.
    pub fn start_blocking() -> Result<Self, Error> {
        let std_listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(Error::Start)?;
        std_listener.set_nonblocking(true).map_err(Error::Start)?;
        let addr = std_listener.local_addr().map_err(Error::Start)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(Error::Start)?;
        let state = Arc::new(ServerState::default());
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        let thread_state = Arc::clone(&state);
        let thread = std::thread::Builder::new()
            .name(format!("evil-http-server-{}", addr.port()))
            .spawn(move || {
                runtime.block_on(async move {
                    let listener = match TcpListener::from_std(std_listener) {
                        Ok(l) => l,
                        Err(e) => {
                            thread_state.record(None, Error::Start(e));
                            return;
                        }
                    };
                    tokio::select! {
                        () = accept_loop(listener, Arc::clone(&thread_state)) => {}
                        // Ok: stop requested; Err: the server was dropped
                        // without sending. Both mean stop.
                        _stopped = stop_rx => {}
                    }
                });
            })
            .map_err(Error::Start)?;

        Ok(Self {
            addr,
            state,
            driver: Driver::Thread {
                stop: Some(stop_tx),
                thread: Some(thread),
            },
        })
    }

    /// The address the server listens on.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The port of this instance.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Base URL without a trailing slash: `http://127.0.0.1:<port>`.
    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// URL of a scenario: `server.url("/plain/10m")`. The leading `/` is
    /// optional.
    #[must_use]
    pub fn url(&self, path: &str) -> String {
        if path.starts_with('/') {
            format!("http://{}{}", self.addr, path)
        } else {
            format!("http://{}/{}", self.addr, path)
        }
    }

    /// Takes the errors recorded so far while serving connections (I/O
    /// failures, malformed requests, bad scenario parameters).
    ///
    /// A client that aborts a download on purpose also produces one (the
    /// server's write fails), so assert on this only where the client is
    /// expected to read responses to the end.
    #[must_use]
    pub fn take_connection_errors(&self) -> Vec<ConnectionError> {
        std::mem::take(&mut *lock(&self.state.errors))
    }

    /// Stops accepting connections and waits until the listener is closed.
    ///
    /// # Panics
    ///
    /// Re-raises a panic of the accept loop, should one happen.
    pub async fn shutdown(mut self) {
        match &mut self.driver {
            Driver::Task(task) => {
                task.abort();
                match task.await {
                    Ok(()) => {}
                    Err(e) if e.is_cancelled() => {}
                    Err(e) => std::panic::resume_unwind(e.into_panic()),
                }
            }
            Driver::Thread { .. } => self.stop_thread(),
        }
    }

    /// Stops the background thread of [`EvilServer::start_blocking`] and
    /// waits for it.
    fn stop_thread(&mut self) {
        if let Driver::Thread { stop, thread } = &mut self.driver {
            if let Some(stop) = stop.take() {
                // Err means the thread already ended (its receiver is gone);
                // joining below is all that is left to do.
                stop.send(()).unwrap_or(());
            }
            if let Some(thread) = thread.take()
                && let Err(panic) = thread.join()
                && !std::thread::panicking()
            {
                std::panic::resume_unwind(panic);
            }
        }
    }
}

impl Drop for EvilServer {
    fn drop(&mut self) {
        match &self.driver {
            // Aborting drops the listener at the task's next poll; the port
            // is closed right after.
            Driver::Task(task) => task.abort(),
            Driver::Thread { .. } => self.stop_thread(),
        }
    }
}

impl std::fmt::Debug for EvilServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EvilServer")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

/// Compiles and runs the examples from the README.
#[cfg(doctest)]
#[doc = include_str!("../README.en.md")]
struct ReadmeDoctests;
