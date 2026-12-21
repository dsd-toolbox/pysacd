//! Typed errors.

use std::fmt;

/// Everything that can go wrong talking to a server or copying a disc.
#[derive(Debug)]
pub enum RemoteError {
    /// The server could not be reached.
    Connect(String),
    /// A network failure on an open connection (closed, reset, ...).
    Io(String),
    /// No complete response within the per-request timeout.
    Timeout(String),
    /// The server sent something the protocol does not allow.
    Protocol(String),
    /// The server refused or reported a failure (open failed, read failed, no disc size).
    Server(String),
    /// The disc's table of contents puts an area outside the disc.
    MalformedToc(String),
    /// The copy does not reach the minimum average rate.
    TooSlow { done: u64, todo: u64, elapsed_secs: u64 },
    /// After a reconnect the server offered another disc.
    DiscChanged,
    /// The caller cancelled through the [`crate::CancelToken`].
    Cancelled,
    /// Writing the local file failed.
    Local(std::io::Error),
}

impl RemoteError {
    /// True for failures worth a reconnect during a copy (not slowness, a changed disc, or a cancel).
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            RemoteError::Connect(_)
                | RemoteError::Io(_)
                | RemoteError::Timeout(_)
                | RemoteError::Protocol(_)
                | RemoteError::Server(_)
        )
    }
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteError::Connect(s)
            | RemoteError::Io(s)
            | RemoteError::Timeout(s)
            | RemoteError::Protocol(s)
            | RemoteError::Server(s)
            | RemoteError::MalformedToc(s) => f.write_str(s),
            RemoteError::TooSlow { done, todo, elapsed_secs } => {
                write!(f, "copy too slow ({done} of {todo} sectors in {elapsed_secs} s)")
            }
            RemoteError::DiscChanged => f.write_str("the disc changed during the copy"),
            RemoteError::Cancelled => f.write_str("cancelled"),
            RemoteError::Local(e) => write!(f, "local file: {e}"),
        }
    }
}

impl std::error::Error for RemoteError {}

impl From<std::io::Error> for RemoteError {
    fn from(e: std::io::Error) -> Self {
        RemoteError::Local(e)
    }
}
