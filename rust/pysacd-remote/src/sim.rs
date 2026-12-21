//! A simulator of the PS3 SACD Ripper server, serving an already-decrypted ISO.
//!
//! Faithful to the PS3's `src/server.c`, including its quirks: one client at a time, reads capped
//! at 512 sectors and cut at the boundaries of the audio areas (the server's block-size bookkeeping
//! is carried between requests), the zero-byte message terminator, and the connection closing after
//! DISC_CLOSE. Unlike the Python simulator it does not parse the table of contents: the audio areas
//! are given in [`SimOptions::areas`] (up to two `(track_start, track_end)` pairs).

use crate::client::{send_all, CancelToken};
use crate::codec::{decode_message, encode_message, Field, Source, Value};
use crate::error::RemoteError;
use crate::{DEFAULT_PORT, MAX_BLOCK, REQ_CLOSE, REQ_OPEN, REQ_READ, REQ_SIZE, RESP_CLOSED, RESP_OPENED, RESP_READ, RESP_SIZE, SECTOR_SIZE};
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Test knobs, as the Python simulator has them.
#[derive(Clone, Debug)]
pub struct SimOptions {
    pub iso: PathBuf,
    pub bind: SocketAddr,
    /// First two audio areas as `(track_start, track_end)` (inclusive), in LSN.
    pub areas: Vec<(i64, i64)>,
    /// Bytes/s to emulate the PS3 drive (0 = unlimited).
    pub rate: f64,
    /// Seconds of delay per request.
    pub latency: Duration,
    /// Close each connection after this many reads (0 = never).
    pub drop_after: u64,
    /// Reads covering this LSN return result -1.
    pub fail_lsn: Option<i64>,
    /// DISC_OPEN fails.
    pub no_disc: bool,
    /// Send this many sectors more than requested, to test that clients reject it.
    pub over_return: i64,
    /// Report this DISC_SIZE instead of the real one.
    pub disc_size: Option<i64>,
    /// A connection that sends nothing for this long is closed.
    pub idle_timeout: Duration,
}

impl SimOptions {
    pub fn new(iso: impl Into<PathBuf>) -> Self {
        SimOptions {
            iso: iso.into(),
            bind: SocketAddr::from(([127, 0, 0, 1], DEFAULT_PORT)),
            areas: Vec::new(),
            rate: 0.0,
            latency: Duration::ZERO,
            drop_after: 0,
            fail_lsn: None,
            no_disc: false,
            over_return: 0,
            disc_size: None,
            idle_timeout: Duration::from_secs(60),
        }
    }
}

/// A running simulator. Dropping it stops it.
pub struct Simulator {
    pub address: SocketAddr,
    stop: CancelToken,
    reads: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

struct Reader<'a> {
    stream: &'a mut TcpStream,
    buf: Vec<u8>,
    deadline: Instant,
    stop: &'a CancelToken,
}

impl Source for Reader<'_> {
    fn take(&mut self, n: usize) -> Result<Vec<u8>, RemoteError> {
        let mut scratch = [0u8; 65536];
        while self.buf.len() < n {
            if self.stop.is_cancelled() {
                return Err(RemoteError::Cancelled);
            }
            if Instant::now() > self.deadline {
                return Err(RemoteError::Timeout("idle".into()));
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

impl Simulator {
    /// Bind and serve on a background thread (one connection at a time, as the PS3 does).
    pub fn start(opts: SimOptions) -> std::io::Result<Simulator> {
        let listener = TcpListener::bind(opts.bind)?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let stop = CancelToken::new();
        let reads = Arc::new(AtomicU64::new(0));
        let (stop2, reads2) = (stop.clone(), reads.clone());
        let thread = std::thread::spawn(move || {
            while !stop2.is_cancelled() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = session(stream, &opts, &stop2, &reads2);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(20)),
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        });
        Ok(Simulator { address, stop, reads, thread: Some(thread) })
    }

    /// Run in the foreground until `stop` is cancelled.
    pub fn serve(opts: SimOptions, stop: &CancelToken) -> std::io::Result<()> {
        let sim = Simulator::start(opts)?;
        while !stop.is_cancelled() {
            std::thread::sleep(Duration::from_millis(100));
        }
        drop(sim);
        Ok(())
    }

    /// Reads answered so far.
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::SeqCst)
    }

    pub fn stop(&mut self) {
        self.stop.cancel();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Simulator {
    fn drop(&mut self) {
        self.stop();
    }
}

fn session(mut stream: TcpStream, o: &SimOptions, stop: &CancelToken, reads: &AtomicU64) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_millis(100)))?;
    stream.set_write_timeout(Some(Duration::from_millis(250)))?;
    let _ = stream.set_nodelay(true);
    let mut img: Option<(File, i64)> = None;
    let mut enc = [0i64; 4]; // encrypted_start_1, end_1, start_2, end_2
    let mut block_size: i64 = 0; // carried across requests, as in server.c
    let mut session_reads = 0u64;
    let mut rbuf: Vec<u8> = Vec::new();
    loop {
        let req = {
            let mut r = Reader { stream: &mut stream, buf: std::mem::take(&mut rbuf), deadline: Instant::now() + o.idle_timeout, stop };
            let m = decode_message(&mut r);
            rbuf = r.buf;
            match m {
                Ok(m) => m,
                Err(_) => break,
            }
        };
        let int = |k: u64| match req.get(&k) {
            None => Some(0i128),
            Some(Value::Int(v)) => Some(i128::from(*v)),
            Some(Value::Bytes(_)) => None,
        };
        let (Some(rtype), Some(offset), Some(count)) = (int(1), int(2), int(3)) else { break };
        if !o.latency.is_zero() {
            std::thread::sleep(o.latency);
        }
        let (mut result, mut data): (i64, Option<Vec<u8>>) = (-1, None);
        let resp_type;
        match rtype as u64 {
            REQ_READ => {
                resp_type = RESP_READ;
                if let Some((file, total)) = img.as_mut() {
                    let total = i128::from(*total);
                    let off = offset;
                    let end_lsn = off + count;
                    let e = |i: usize| i128::from(enc[i]);
                    let maxb = i128::from(MAX_BLOCK);
                    let mut bs = i128::from(block_size);
                    if off < e(0) {
                        bs = (e(0) - off).min(maxb);
                    } else if e(0) <= off && off <= e(1) {
                        bs = (e(1) + 1 - off).min(maxb);
                    } else if e(1) < off && off < e(2) {
                        bs = (e(2) - off).min(maxb);
                    } else if e(2) <= off && off <= e(3) {
                        bs = (e(3) + 1 - off).min(maxb);
                    }
                    bs = bs.min(end_lsn - off);
                    block_size = bs as i64;
                    let mut n = bs.min(total - off).max(0);
                    if o.over_return > 0 {
                        n = (n + i128::from(o.over_return)).min(total - off);
                    }
                    let fail = o.fail_lsn.is_some_and(|f| off <= i128::from(f) && i128::from(f) < off + n.max(1));
                    if fail {
                        result = -1;
                    } else if n > 0 {
                        let mut buf = vec![0u8; n as usize * SECTOR_SIZE];
                        file.seek(SeekFrom::Start(off as u64 * SECTOR_SIZE as u64))?;
                        file.read_exact(&mut buf)?;
                        data = Some(buf);
                        result = n as i64;
                    } else {
                        result = 0;
                    }
                    reads.fetch_add(1, Ordering::SeqCst);
                    session_reads += 1;
                    if o.rate > 0.0 {
                        if let Some(d) = &data {
                            std::thread::sleep(Duration::from_secs_f64(d.len() as f64 / o.rate));
                        }
                    }
                } else {
                    // no disc open: the server answers with result -1
                }
            }
            REQ_OPEN => {
                resp_type = RESP_OPENED;
                if !o.no_disc {
                    if let Ok(f) = File::open(&o.iso) {
                        let total = (f.metadata()?.len() / SECTOR_SIZE as u64) as i64;
                        enc = [0; 4];
                        for (i, a) in o.areas.iter().take(2).enumerate() {
                            enc[2 * i] = a.0;
                            enc[2 * i + 1] = a.1;
                        }
                        img = Some((f, total));
                        result = 0;
                    }
                }
            }
            REQ_CLOSE => {
                resp_type = RESP_CLOSED;
                img = None;
                result = 0;
            }
            REQ_SIZE => {
                resp_type = RESP_SIZE;
                if let Some((_, total)) = &img {
                    result = o.disc_size.unwrap_or(*total);
                }
            }
            _ => break,
        }
        let mut fields = vec![(1u64, Field::Int(resp_type as i64)), (2, Field::Int(result))];
        if let Some(d) = data.as_deref().filter(|d| !d.is_empty()) {
            fields.push((3, Field::Bytes(d)));
        }
        let msg = encode_message(&fields);
        if send_all(&mut stream, &msg, Instant::now() + o.idle_timeout.max(Duration::from_secs(5)), stop).is_err() {
            break;
        }
        if rtype as u64 == REQ_CLOSE {
            break;
        }
        if o.drop_after > 0 && session_reads >= o.drop_after {
            break;
        }
    }
    Ok(())
}
