//! The crate's error type.

use std::fmt;
use std::io;
use std::net::SocketAddr;

/// Errors of the server and of the helper functions.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Could not bind `127.0.0.1:0` (or set up the runtime for
    /// [`EvilServer::start_blocking`](crate::EvilServer::start_blocking)).
    Start(io::Error),
    /// Socket I/O failed while serving a connection.
    Io {
        /// What the server was doing.
        context: &'static str,
        /// The underlying error.
        source: io::Error,
    },
    /// The request could not be parsed (truncated head, header without a
    /// colon, head over 64 KiB).
    BadRequest(String),
    /// A path segment is not a valid number: sizes are `N`, `Nk` or `Nm`,
    /// counters are plain integers.
    InvalidNumber {
        /// The segment as it appeared in the path.
        raw: String,
        /// What was expected there.
        expected: &'static str,
    },
    /// The path does not name a scenario
    /// (from [`expected_sha256`](crate::expected_sha256)).
    UnknownScenario(String),
    /// The scenario parameters make no sense, e.g. a throttle of 0 bytes/s.
    InvalidScenario(String),
}

impl Error {
    pub(crate) fn io(context: &'static str) -> impl FnOnce(io::Error) -> Self {
        move |source| Self::Io { context, source }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start(e) => write!(f, "could not start the server on 127.0.0.1: {e}"),
            Self::Io { context, source } => write!(f, "{context}: {source}"),
            Self::BadRequest(msg) => write!(f, "bad request: {msg}"),
            Self::InvalidNumber { raw, expected } => {
                write!(f, "{raw:?} in the path is not {expected}")
            }
            Self::UnknownScenario(path) => write!(f, "path {path:?} names no scenario"),
            Self::InvalidScenario(msg) => write!(f, "invalid scenario: {msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Start(e) | Self::Io { source: e, .. } => Some(e),
            _ => None,
        }
    }
}

/// An error that happened while serving one connection.
///
/// The server keeps them so a test can check that nothing went wrong on the
/// server side: see
/// [`EvilServer::take_connection_errors`](crate::EvilServer::take_connection_errors).
#[derive(Debug)]
pub struct ConnectionError {
    /// The client, if the error happened after `accept`.
    pub peer: Option<SocketAddr>,
    /// What went wrong.
    pub error: Error,
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.peer {
            Some(peer) => write!(f, "connection from {peer}: {}", self.error),
            None => write!(f, "listener: {}", self.error),
        }
    }
}
