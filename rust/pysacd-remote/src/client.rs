//! The client: one connection to a SACD Ripper server (a PS3, or [`crate::sim`]).

use crate::codec::{decode_message, encode_request, signed64, Source, Value};
use crate::error::RemoteError;
use crate::logging::{log, Level};
use crate::{
    MASTER_TOC_LEN, MAX_DISC_SECTORS, REQ_CLOSE, REQ_OPEN, REQ_READ, REQ_SIZE, RESP_CLOSED, RESP_OPENED,
    RESP_READ, RESP_SIZE, SECTOR_SIZE, START_OF_MASTER_TOC,
};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Blocking calls wake at least this often to look at the cancel token.
pub(crate) const SLICE: Duration = Duration::from_millis(250);

/// A flag the caller sets to stop a running call. Clones share the flag.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Connection settings.
#[derive(Clone, Debug)]
pub struct Options {
    /// Per-request limit: connecting, and a whole response must arrive within it.
    pub timeout: Duration,
    pub cancel: CancelToken,
}

impl Default for Options {
    fn default() -> Self {
        Options { timeout: Duration::from_secs(60), cancel: CancelToken::new() }
    }
}

/// (host, port) of a `host:port` address as `sacd_extract -i` accepts it, or `None` if it looks like a path.
pub fn parse_address(spec: &str) -> Option<(String, u16)> {
    if Path::new(spec).exists() || !spec.contains(':') || spec.starts_with('/') || spec.starts_with('.') {
        return None;
    }
    let (host, port) = spec.rsplit_once(':')?;
    if host.is_empty() || port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let host = host.trim_matches(|c| c == '[' || c == ']');
    Some((host.to_string(), port.parse().ok()?))
}

/// Buffered, deadline- and cancel-aware reads from the socket.
struct Reader {
    stream: TcpStream,
    buf: Vec<u8>,
    deadline: Option<Instant>,
    cancel: CancelToken,
}

impl Source for Reader {
    fn take(&mut self, n: usize) -> Result<Vec<u8>, RemoteError> {
        let mut scratch = [0u8; 65536];
        while self.buf.len() < n {
            if self.cancel.is_cancelled() {
                return Err(RemoteError::Cancelled);
            }
            if self.deadline.is_some_and(|d| Instant::now() > d) {
                return Err(RemoteError::Timeout("response not complete before the deadline".into()));
            }
            match self.stream.read(&mut scratch) {
                Ok(0) => return Err(RemoteError::Io("connection closed".into())),
                Ok(k) => self.buf.extend_from_slice(&scratch[..k]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => return Err(RemoteError::Io(e.to_string())),
            }
        }
        Ok(self.buf.drain(..n).collect())
    }
}

/// Write all of `data`, waking to check the cancel token and the deadline.
pub(crate) fn send_all(
    stream: &mut TcpStream,
    data: &[u8],
    deadline: Instant,
    cancel: &CancelToken,
) -> Result<(), RemoteError> {
    let mut sent = 0;
    while sent < data.len() {
        if cancel.is_cancelled() {
            return Err(RemoteError::Cancelled);
        }
        if Instant::now() > deadline {
            return Err(RemoteError::Timeout("request not sent before the deadline".into()));
        }
        match stream.write(&data[sent..]) {
            Ok(0) => return Err(RemoteError::Io("connection closed".into())),
            Ok(k) => sent += k,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(e) => return Err(RemoteError::Io(e.to_string())),
        }
    }
    Ok(())
}

fn connect(host: &str, port: u16, opts: &Options) -> Result<TcpStream, RemoteError> {
    let deadline = Instant::now() + opts.timeout;
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|e| RemoteError::Connect(format!("cannot connect to {host}:{port}: {e}")))?
        .collect();
    let mut last = String::from("no address");
    for addr in addrs {
        loop {
            if opts.cancel.is_cancelled() {
                return Err(RemoteError::Cancelled);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                last = "timed out".into();
                break;
            }
            match TcpStream::connect_timeout(&addr, left.min(SLICE)) {
                Ok(s) => return Ok(s),
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {}
                Err(e) => {
                    last = e.to_string();
                    break;
                }
            }
        }
    }
    Err(RemoteError::Connect(format!("cannot connect to {host}:{port}: {last}")))
}

/// Talks to a SACD Ripper server.
pub struct Client {
    writer: TcpStream,
    reader: Reader,
    address: String,
    opts: Options,
    open: bool,
    pub requests: u64,
    pub bytes_read: u64,
    /// Time spent waiting for responses.
    pub busy: Duration,
    started: Instant,
}

impl Client {
    pub fn connect(host: &str, port: u16, opts: Options) -> Result<Client, RemoteError> {
        let address = format!("{host}:{port}");
        log(Level::Debug, &format!("connecting to {address} (timeout {} s)", opts.timeout.as_secs()));
        let t0 = Instant::now();
        let stream = connect(host, port, &opts).inspect_err(|e| {
            if !matches!(e, RemoteError::Cancelled) {
                log(Level::Error, &format!("cannot connect to the server after {:.1} s", t0.elapsed().as_secs_f64()));
            }
        })?;
        let _ = stream.set_nodelay(true);
        let setup = |e: std::io::Error| RemoteError::Connect(format!("cannot connect to {address}: {e}"));
        stream.set_read_timeout(Some(SLICE)).map_err(setup)?;
        stream.set_write_timeout(Some(SLICE)).map_err(setup)?;
        let writer = stream.try_clone().map_err(setup)?;
        log(Level::Info, &format!("connected to the server in {:.0} ms", t0.elapsed().as_secs_f64() * 1e3));
        Ok(Client {
            writer,
            reader: Reader { stream, buf: Vec::new(), deadline: None, cancel: opts.cancel.clone() },
            address,
            opts,
            open: false,
            requests: 0,
            bytes_read: 0,
            busy: Duration::ZERO,
            started: Instant::now(),
        })
    }

    /// One request and its response; checks the response type and the result and data fields.
    /// Returns (result, data).
    fn call(&mut self, req: u64, offset: u64, count: u64, want: u64, quiet: bool) -> Result<(i64, Vec<u8>), RemoteError> {
        let name = match req {
            REQ_OPEN => "DISC_OPEN",
            REQ_CLOSE => "DISC_CLOSE",
            REQ_READ => "DISC_READ",
            REQ_SIZE => "DISC_SIZE",
            _ => "UNKNOWN",
        };
        let fail = if quiet { Level::Debug } else { Level::Error };
        let t0 = Instant::now();
        let deadline = t0 + self.opts.timeout;
        let sent = send_all(&mut self.writer, &encode_request(req, offset, count), deadline, &self.opts.cancel);
        let resp = match sent {
            Ok(()) => {
                self.reader.deadline = Some(deadline);
                let r = decode_message(&mut self.reader);
                self.reader.deadline = None;
                r
            }
            Err(e) => Err(e),
        };
        let resp = resp.map_err(|e| match e {
            RemoteError::Cancelled => e,
            RemoteError::Timeout(_) => {
                log(fail, &format!("{name}(offset={offset}, count={count}): no response within {} s", self.opts.timeout.as_secs()));
                RemoteError::Timeout(format!("{}: {name} timed out after {} s", self.address, self.opts.timeout.as_secs()))
            }
            RemoteError::Io(m) => {
                log(fail, &format!("{name}(offset={offset}, count={count}) failed after {:.0} ms: {m}", t0.elapsed().as_secs_f64() * 1e3));
                RemoteError::Io(format!("{}: {name}: {m}", self.address))
            }
            other => other, // a malformed message from the server: a protocol error already
        })?;
        let elapsed = t0.elapsed();
        self.requests += 1;
        self.busy += elapsed;
        let data_len = match resp.get(&3) {
            Some(Value::Bytes(b)) => b.len(),
            _ => 0,
        };
        log(
            Level::Debug,
            &format!("{name}(offset={offset}, count={count}) -> {} data bytes, {:.1} ms", data_len, elapsed.as_secs_f64() * 1e3),
        );
        match resp.get(&1) {
            Some(Value::Int(t)) if *t == want => {}
            other => {
                let shown = match other {
                    Some(Value::Bytes(b)) => format!("<{} bytes>", b.len()), // not megabytes of escapes
                    Some(Value::Int(t)) => t.to_string(),
                    None => "None".to_string(),
                };
                log(Level::Error, &format!("{name}: unexpected response (wanted type {want})"));
                return Err(RemoteError::Protocol(format!("{}: unexpected response type {shown} (wanted {want})", self.address)));
            }
        }
        let result = match resp.get(&2) {
            None => 0,
            Some(Value::Int(r)) => signed64(*r),
            Some(Value::Bytes(_)) => {
                log(Level::Error, &format!("{name}: malformed result field"));
                return Err(RemoteError::Protocol(format!("{}: malformed result field", self.address)));
            }
        };
        let data = match resp.get(&3) {
            None => Vec::new(),
            Some(Value::Bytes(b)) => b.clone(),
            Some(Value::Int(_)) => {
                log(Level::Error, &format!("{name}: malformed data field"));
                return Err(RemoteError::Protocol(format!("{}: malformed data field", self.address)));
            }
        };
        Ok((result, data))
    }

    pub fn open(&mut self) -> Result<(), RemoteError> {
        let (r, _) = self.call(REQ_OPEN, 0, 0, RESP_OPENED, false)?;
        if r != 0 {
            log(Level::Error, &format!("disc open/authentication failed (result {r}); is a disc in the drive?"));
            return Err(RemoteError::Server(format!("{}: disc open/authentication failed (result {r})", self.address)));
        }
        log(Level::Info, "disc opened");
        self.open = true;
        Ok(())
    }

    /// The disc's size in sectors.
    pub fn size(&mut self) -> Result<u64, RemoteError> {
        let (r, _) = self.call(REQ_SIZE, 0, 0, RESP_SIZE, false)?;
        if r <= 0 {
            log(Level::Error, &format!("no disc size (result {r})"));
            return Err(RemoteError::Server(format!("{}: no disc size (result {r})", self.address)));
        }
        if r > MAX_DISC_SECTORS {
            log(Level::Error, &format!("disc size {r} sectors exceeds the largest SACD ({MAX_DISC_SECTORS})"));
            return Err(RemoteError::Protocol(format!(
                "{}: disc size {r} sectors exceeds the largest SACD ({MAX_DISC_SECTORS})",
                self.address
            )));
        }
        log(Level::Info, &format!("disc has {r} sectors ({:.2} GB)", r as f64 * SECTOR_SIZE as f64 / 1e9));
        Ok(r as u64)
    }

    fn read_checked(&mut self, lsn: u64, count: u64) -> Result<Vec<u8>, RemoteError> {
        let (got, data) = self.call(REQ_READ, lsn, count, RESP_READ, false)?;
        // The server must return between 1 and `count` sectors; over-returning is a protocol error.
        if !(0 < got && got as u64 <= count) || data.len() != got as usize * SECTOR_SIZE {
            log(Level::Error, &format!("read failed at LSN {lsn} (+{count}): result {got}, {} data bytes", data.len()));
            return Err(RemoteError::Server(format!(
                "{}: read failed at LSN {lsn} (result {got}, {} bytes)",
                self.address,
                data.len()
            )));
        }
        self.bytes_read += data.len() as u64;
        Ok(data)
    }

    /// One DISC_READ: up to `count` sectors from `lsn` (at least one), as the server returns them.
    pub fn read_some(&mut self, lsn: u64, count: u64) -> Result<Vec<u8>, RemoteError> {
        self.read_checked(lsn, count)
    }

    /// Read exactly `count` sectors from `lsn`, looping on the server's short reads.
    pub fn read(&mut self, mut lsn: u64, mut count: u64) -> Result<Vec<u8>, RemoteError> {
        let mut out = Vec::new();
        while count > 0 {
            let data = self.read_checked(lsn, count)?;
            let got = (data.len() / SECTOR_SIZE) as u64;
            if got < count {
                log(Level::Debug, &format!("short read at LSN {lsn}: {got} of {count} sectors"));
            }
            out.extend_from_slice(&data);
            lsn += got;
            count -= got;
        }
        Ok(out)
    }

    /// Send a raw request and return (result, data), for tests that drive odd cases.
    pub fn raw(&mut self, req: u64, offset: u64, count: u64, want: u64) -> Result<(i64, Vec<u8>), RemoteError> {
        self.call(req, offset, count, want, false)
    }

    pub fn close(&mut self) {
        if self.open {
            if let Err(e) = self.call(REQ_CLOSE, 0, 0, RESP_CLOSED, true) {
                log(Level::Info, &format!("DISC_CLOSE failed: {e}")); // usually follows an earlier failure
            }
        }
        self.open = false;
        let _ = self.reader.stream.shutdown(std::net::Shutdown::Both);
        let span = self.started.elapsed().as_secs_f64();
        let busy = self.busy.as_secs_f64();
        log(
            Level::Info,
            &format!(
                "connection closed after {span:.1} s: {} requests, {:.1} MB read, {:.1} MB/s while waiting on the server",
                self.requests,
                self.bytes_read as f64 / 1e6,
                if busy > 0.0 { self.bytes_read as f64 / 1e6 / busy } else { 0.0 }
            ),
        );
    }

    pub fn address(&self) -> &str {
        &self.address
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.reader.stream.shutdown(std::net::Shutdown::Both);
    }
}

/// An open disc: a [`Client`] that has opened the disc, asked its size and primed the server.
pub struct Disc {
    pub client: Client,
    /// Size in sectors.
    pub sectors: u64,
    /// The master TOC (or sector 0 of a tiny disc): identifies the disc on reconnect.
    pub master_toc: Vec<u8>,
}

impl Disc {
    pub fn open(host: &str, port: u16, opts: Options) -> Result<Disc, RemoteError> {
        let mut client = Client::connect(host, port, opts)?;
        let setup = (|| {
            client.open()?;
            let sectors = client.size()?;
            // A fresh server session starts with block size 0, and on a single-area disc nothing
            // sets it for reads after the audio area. Reading the master TOC, which lies before the
            // first area, primes it and gives a fingerprint to compare on reconnect.
            let master_toc = if sectors >= START_OF_MASTER_TOC + MASTER_TOC_LEN {
                client.read(START_OF_MASTER_TOC, MASTER_TOC_LEN)?
            } else {
                client.read_some(0, 1)?
            };
            Ok::<_, RemoteError>((sectors, master_toc))
        })();
        match setup {
            Ok((sectors, master_toc)) => Ok(Disc { client, sectors, master_toc }),
            Err(e) => {
                client.close();
                Err(e)
            }
        }
    }

    /// Read exactly `count` sectors from `lsn`.
    pub fn read_sectors(&mut self, lsn: u64, count: u64) -> Result<Vec<u8>, RemoteError> {
        self.client.read(lsn, count)
    }

    pub fn close(&mut self) {
        self.client.close();
    }
}
