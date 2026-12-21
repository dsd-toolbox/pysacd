//! A minimal log hook, so the library has no dependencies. Mirrors the `pysacd.remote` logger:
//! requests, timings and errors with their context; addresses only at debug level.

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warning,
    Error,
}

static SINK: OnceLock<fn(Level, &str)> = OnceLock::new();

/// Install the log sink, once per process. Returns false if one was already installed.
pub fn set_logger(sink: fn(Level, &str)) -> bool {
    SINK.set(sink).is_ok()
}

pub(crate) fn log(level: Level, msg: &str) {
    if let Some(s) = SINK.get() {
        s(level, msg);
    }
}
