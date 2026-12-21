//! The SACD Ripper network protocol (PS3 server, TCP port 2002): client, simulator and copy.
//!
//! A port of pysacd's `remote.py`. The wire format is the same: each message is a protobuf
//! (proto2) message without length prefix, followed by one zero byte. See `docs/ps3-protocol.md`.
//!
//! The API does not depend on any shell: plain functions and types, a progress callback
//! `(done, total, stage)`, a [`CancelToken`] honoured within a second (also while connecting or
//! waiting for a slow server), typed errors ([`RemoteError`]), and no threads at all in the
//! client (the simulator uses one thread per connection it serves, one at a time).

pub mod client;
pub mod codec;
pub mod error;
pub mod fetch;
pub mod fuzz;
pub mod logging;
pub mod sim;

pub use client::{parse_address, CancelToken, Client, Disc, Options};
pub use error::RemoteError;
pub use fetch::{fetch, needed_ranges, Area, FetchOptions, Stage};

/// Bytes in one disc sector.
pub const SECTOR_SIZE: usize = 2048;
/// The PS3 server's `MAX_PROCESSING_BLOCK_SIZE`: most sectors in one read.
pub const MAX_BLOCK: u64 = 512;
/// Default port of the SACD Ripper server.
pub const DEFAULT_PORT: u16 = 2002;
/// Largest field a message may carry: one 512-sector read plus slack.
pub const MAX_FIELD: u64 = MAX_BLOCK * SECTOR_SIZE as u64 + 1024;
/// A protocol message has three fields; anything beyond this many is hostile.
pub const MAX_FIELDS: usize = 16;
/// Largest disc a server may report: 8 GiB, just above a dual-layer SACD.
pub const MAX_DISC_SECTORS: i64 = 1 << 22;
/// Where the master TOC starts, and its length in sectors.
pub const START_OF_MASTER_TOC: u64 = 510;
pub const MASTER_TOC_LEN: u64 = 10;

pub const REQ_OPEN: u64 = 1;
pub const REQ_CLOSE: u64 = 2;
pub const REQ_READ: u64 = 3;
pub const REQ_SIZE: u64 = 4;
pub const RESP_OPENED: u64 = 1;
pub const RESP_CLOSED: u64 = 2;
pub const RESP_READ: u64 = 3;
pub const RESP_SIZE: u64 = 4;
