//! The reader of `csrc/sacdconv.c` (the sections "batches", "reader" and "reader: scarletbook"),
//! ported: staging of frames into batches with their context, the gap report, the salvage
//! sector source, the seek policy, the DSD silence check of issue 93 and the cancellation token.
//!
//! Like [`crate::engine`] the module has no dependencies. What the scarletbook library does
//! (open the image, find the area, decode DST, read frames) sits behind the [`FrameSource`]
//! trait; a binding to the scarletbook crate implements it, and the tests here use a fake. A
//! sector source (`read_fn` in the C engine) is a [`SectorSource`]; [`PositionalReader`] makes it
//! the positional reader scarletbook wants, with the salvage mode.
//!
//! Differences from the C code, none visible in the output: batches own their buffers (the
//! engine's pool recycles them in a later part), and decoded DSD is copied once from the
//! source's buffer into the batch.

use std::error::Error;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Bytes in a sector.
pub const LSN_SIZE: usize = 2048;
/// Sectors per read of a sector source (2 MiB).
pub const READ_SECTORS: usize = 1024;
/// Frames per second (the timecode's frame rate).
pub const FRAME_RATE: u32 = 75;
/// Core frames of a batch.
pub const BATCH_FRAMES: usize = 32;
/// Context frames kept before a batch.
pub const PRE_FRAMES: usize = 2;
/// Context frames after a batch.
pub const POST_FRAMES: usize = 1;
/// Frames a batch holds at most.
pub const SLOT_FRAMES: usize = PRE_FRAMES + BATCH_FRAMES + POST_FRAMES;
/// The most bytes of one stored frame.
pub const MAX_FRAME_SIZE: usize = 64 * 1024;
/// The byte DSD silence is written as.
pub const DSD_SILENCE: u8 = 0x69;
/// DSD bytes of one channel in one frame.
pub const DSD_CHANNEL_BYTES: usize = 4704;
/// Consecutive failures of single sectors before salvage reads ahead.
pub const SALVAGE_TRIES: u32 = 32;
/// Sectors per background verification step (16 MiB).
pub const VERIFY_STEP: u32 = 8192;

/// Why a run stopped or a source failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReaderError {
    /// The cancel token was set.
    Cancelled,
    /// The sector source failed; the message is the source's.
    Source(String),
    /// scarletbook failed: what was being done, the status name and its message.
    Scarletbook { what: String, status: String, message: String },
    /// No area has its TOC at this LSN.
    NoSuchArea(u32),
    /// The area has another channel count than the caller's.
    ChannelMismatch { found: u32, expected: u32 },
    /// The library returned another frame than the next one.
    FrameOutOfOrder { got: u32, expected: u32 },
    /// The consumer of the batches failed.
    Sink(String),
}

impl fmt::Display for ReaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReaderError::Cancelled => write!(f, "cancelled"),
            ReaderError::Source(m) => write!(f, "{}", m),
            ReaderError::Scarletbook { what, status, message } => {
                write!(f, "{}: {}", what, status)?;
                if !message.is_empty() {
                    write!(f, ": {}", message)?;
                }
                Ok(())
            }
            ReaderError::NoSuchArea(lsn) => write!(f, "no area with its TOC at LSN {}", lsn),
            ReaderError::ChannelMismatch { found, expected } => {
                write!(f, "the area has {} channels, not {}", found, expected)
            }
            ReaderError::FrameOutOfOrder { got, expected } => {
                write!(f, "scarletbook returned frame {} where {} was expected", got, expected)
            }
            ReaderError::Sink(m) => write!(f, "{}", m),
        }
    }
}

impl Error for ReaderError {}

/// Cancellation: a flag that every wait and read loop looks at, plus hooks that wake what a flag
/// cannot (scarletbook's own token). Clones share the state. Loops that poll it do so at least
/// once per sector read, so a cancel is honoured within a second of the source's own latency.
#[derive(Clone, Default)]
pub struct CancelToken {
    inner: Arc<CancelInner>,
}

#[derive(Default)]
struct CancelInner {
    flag: AtomicBool,
    hooks: Mutex<Vec<Box<dyn Fn() + Send + Sync>>>,
}

impl CancelToken {
    /// A token that is not set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set it and run the hooks.
    pub fn cancel(&self) {
        self.inner.flag.store(true, Ordering::SeqCst);
        if let Ok(hooks) = self.inner.hooks.lock() {
            for h in hooks.iter() {
                h();
            }
        }
    }

    /// Is it set?
    pub fn is_cancelled(&self) -> bool {
        self.inner.flag.load(Ordering::SeqCst)
    }

    /// Register a hook, run by [`cancel`](Self::cancel). A hook added after the cancel runs at
    /// once, so that a token handed out late is never missed.
    pub fn on_cancel<F: Fn() + Send + Sync + 'static>(&self, f: F) {
        if let Ok(mut hooks) = self.inner.hooks.lock() {
            hooks.push(Box::new(f));
            if self.is_cancelled() {
                if let Some(h) = hooks.last() {
                    h();
                }
            }
        }
    }
}

/// Log levels (`SC_DEBUG` ... `SC_ERROR`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Debug,
    Info,
    Warning,
    Error,
}

/// A log sink with a minimum level; messages below it are not formatted by [`Logger::log`]'s
/// callers that use [`Logger::enabled`].
#[derive(Clone)]
pub struct Logger {
    level: LogLevel,
    sink: Option<Arc<dyn Fn(LogLevel, &str) + Send + Sync>>,
}

impl Logger {
    /// A logger that drops everything.
    pub fn off() -> Self {
        Logger { level: LogLevel::Error, sink: None }
    }

    /// A logger that passes messages of `level` and above to `f`.
    pub fn new<F: Fn(LogLevel, &str) + Send + Sync + 'static>(level: LogLevel, f: F) -> Self {
        Logger { level, sink: Some(Arc::new(f)) }
    }

    /// Would a message of this level be passed on?
    pub fn enabled(&self, level: LogLevel) -> bool {
        self.sink.is_some() && level >= self.level
    }

    /// Pass a message on.
    pub fn log(&self, level: LogLevel, msg: &str) {
        if let Some(s) = &self.sink {
            if level >= self.level {
                s(level, msg);
            }
        }
    }
}

/// Timecode as `mm:ss:ff` (75 frames per second).
pub fn tc_str(tc: u32) -> String {
    format!("{:02}:{:02}:{:02}", tc / (60 * FRAME_RATE), tc / FRAME_RATE % 60, tc % FRAME_RATE)
}

// ---------------------------------------------------------------- gap report

/// Why frames are lost (`SC_GAP_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GapReason {
    /// Not found in the image (cut short, zeroed or lost sectors): written as silence.
    Missing = 1,
    /// A DST frame that does not decode: written as 0x55 filler.
    Undecodable = 2,
}

/// One stretch of frames a run could not take from the image: `count` frames from `first`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gap {
    pub first: u32,
    pub count: u32,
    pub reason: GapReason,
}

/// The gap report. Frames arrive in order, so a frame next to the last gap, lost for the same
/// reason, extends it. Gaps past the capacity are counted, not stored.
#[derive(Clone, Debug, Default)]
pub struct GapReport {
    cap: usize,
    count: u32,
    stored: Vec<Gap>,
    last: Option<Gap>,
}

impl GapReport {
    /// A report that stores at most `cap` gaps.
    pub fn with_capacity(cap: usize) -> Self {
        GapReport { cap, count: 0, stored: Vec::new(), last: None }
    }

    /// Frame `tc` is lost for `reason`.
    pub fn note(&mut self, tc: u32, reason: GapReason) {
        let extend = match self.last {
            Some(g) => g.reason == reason && g.first + g.count == tc,
            None => false,
        };
        if extend {
            if let Some(g) = self.last.as_mut() {
                g.count += 1;
            }
        } else {
            self.last = Some(Gap { first: tc, count: 1, reason });
            self.count += 1;
        }
        let idx = (self.count - 1) as usize;
        if let Some(g) = self.last {
            if idx < self.cap {
                if idx < self.stored.len() {
                    self.stored[idx] = g;
                } else {
                    self.stored.push(g);
                }
            }
        }
    }

    /// Gaps seen, including those past the capacity.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// The gaps stored (at most the capacity).
    pub fn gaps(&self) -> &[Gap] {
        &self.stored
    }
}

// ---------------------------------------------------------------- sector source and salvage

/// A source of 2048-byte sectors by LSN (`read_fn`): fill `buf` with `count` sectors from `lsn`,
/// or fail with a message.
pub trait SectorSource {
    fn read_sectors(&mut self, lsn: u32, count: u32, buf: &mut [u8]) -> Result<(), String>;
}

impl<F> SectorSource for F
where
    F: FnMut(u32, u32, &mut [u8]) -> Result<(), String>,
{
    fn read_sectors(&mut self, lsn: u32, count: u32, buf: &mut [u8]) -> Result<(), String> {
        self(lsn, count, buf)
    }
}

/// A sector source as scarletbook's positional reader (`read_at`), with the salvage mode.
///
/// Salvage: the source is read a [`READ_SECTORS`] block at a time, whatever the size of the
/// reads asked for, and the block is kept until a read lies elsewhere. A block that does not read
/// whole is read sector by sector; a sector that fails reads as zeros, which scarletbook then
/// reports as frames not found. The work is bounded: after [`SALVAGE_TRIES`] failures in a row
/// the next sector is asked for that far ahead, then twice as far, and so on; a sector read there
/// ends the run of failures and the end is found by halving. A source that is gone costs about
/// `SALVAGE_TRIES + log2(READ_SECTORS)` calls per block, not one per sector.
pub struct PositionalReader<S: SectorSource> {
    source: S,
    image_sectors: u64,
    salvage: bool,
    cancel: CancelToken,
    log: Logger,
    scratch: Vec<u8>,
    /// 1 + the block held in `scratch`, 0 for none.
    blk: u64,
    bad: Vec<bool>,
    unreadable: u64,
}

impl<S: SectorSource> PositionalReader<S> {
    /// A reader over `source`, an image of `image_sectors` sectors.
    pub fn new(source: S, image_sectors: u64, salvage: bool, cancel: CancelToken, log: Logger) -> Self {
        PositionalReader {
            source,
            image_sectors,
            salvage,
            cancel,
            log,
            scratch: vec![0u8; READ_SECTORS * LSN_SIZE],
            blk: 0,
            bad: vec![false; READ_SECTORS],
            unreadable: 0,
        }
    }

    /// Size of the image in bytes.
    pub fn len(&self) -> u64 {
        self.image_sectors * LSN_SIZE as u64
    }

    /// Is the image empty?
    pub fn is_empty(&self) -> bool {
        self.image_sectors == 0
    }

    /// Sectors that read as zeros in salvage mode, so far.
    pub fn unreadable_sectors(&self) -> u64 {
        self.unreadable
    }

    /// Give the source back.
    pub fn into_source(self) -> S {
        self.source
    }

    fn salvage_try(&mut self, lsn: u32, i: u32) -> bool {
        let off = i as usize * LSN_SIZE;
        if !self.cancel.is_cancelled() {
            let ok = self
                .source
                .read_sectors(lsn + i, 1, &mut self.scratch[off..off + LSN_SIZE])
                .is_ok();
            if ok {
                self.bad[i as usize] = false;
                return true;
            }
        }
        for b in &mut self.scratch[off..off + LSN_SIZE] {
            *b = 0;
        }
        self.bad[i as usize] = true;
        false
    }

    /// Fill the cache with block `blk`.
    fn salvage_fill(&mut self, blk: u64) -> Result<(), ReaderError> {
        let lsn = (blk * READ_SECTORS as u64) as u32;
        let left = self.image_sectors - lsn as u64;
        let m = if left < READ_SECTORS as u64 { left as u32 } else { READ_SECTORS as u32 };
        self.blk = 0;
        for b in &mut self.bad {
            *b = false;
        }
        let whole = self
            .source
            .read_sectors(lsn, m, &mut self.scratch[..m as usize * LSN_SIZE]);
        if whole.is_err() {
            if self.cancel.is_cancelled() {
                return Err(ReaderError::Cancelled);
            }
            let mut i: u32 = 0;
            let mut row: u32 = 0;
            while i < m {
                if self.cancel.is_cancelled() {
                    return Err(ReaderError::Cancelled);
                }
                if row < SALVAGE_TRIES {
                    row = if self.salvage_try(lsn, i) { 0 } else { row + 1 };
                    i += 1;
                    continue;
                }
                let mut lo = i - 1; // known bad
                let mut step = SALVAGE_TRIES;
                loop {
                    let mut j = if lo + step < m - 1 { lo + step } else { m - 1 };
                    if self.salvage_try(lsn, j) {
                        while j - lo > 1 {
                            let mid = lo + (j - lo) / 2;
                            if self.salvage_try(lsn, mid) {
                                j = mid;
                            } else {
                                lo = mid;
                            }
                        }
                        break;
                    }
                    lo = j;
                    if j == m - 1 {
                        break;
                    }
                    step *= 2;
                }
                for k in i..=lo {
                    let off = k as usize * LSN_SIZE;
                    for b in &mut self.scratch[off..off + LSN_SIZE] {
                        *b = 0;
                    }
                    self.bad[k as usize] = true;
                }
                i = lo + 1;
                row = 0;
            }
            let mut bad = 0u32;
            let mut first = 0u32;
            let mut last = 0u32;
            for k in 0..m {
                if self.bad[k as usize] {
                    if bad == 0 {
                        first = lsn + k;
                    }
                    bad += 1;
                    last = lsn + k;
                }
            }
            self.unreadable += bad as u64;
            if bad > 0 {
                self.log.log(
                    LogLevel::Warning,
                    &format!(
                        "salvage: {} unreadable sector{} between LSN {} and {} read as zeros",
                        bad,
                        if bad == 1 { "" } else { "s" },
                        first,
                        last
                    ),
                );
            }
        }
        self.blk = blk + 1;
        Ok(())
    }

    /// Read up to `buf.len()` bytes at `offset`; fewer only at the end of the image.
    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, ReaderError> {
        let total = self.len();
        if offset >= total {
            return Ok(0);
        }
        let len = std::cmp::min(buf.len() as u64, total - offset) as usize;
        let mut done = 0usize;
        while done < len {
            let pos = offset + done as u64;
            let lsn = pos / LSN_SIZE as u64;
            let skip = (pos % LSN_SIZE as u64) as usize;
            if self.salvage {
                let blk = lsn / READ_SECTORS as u64;
                if self.blk != blk + 1 {
                    self.salvage_fill(blk)?;
                }
                let at = (lsn % READ_SECTORS as u64) as usize * LSN_SIZE + skip;
                let mut k = READ_SECTORS * LSN_SIZE - at;
                if pos + k as u64 > total {
                    k = (total - pos) as usize;
                }
                if k > len - done {
                    k = len - done;
                }
                buf[done..done + k].copy_from_slice(&self.scratch[at..at + k]);
                done += k;
                continue;
            }
            let mut n = (skip + (len - done) + LSN_SIZE - 1) / LSN_SIZE;
            if n > READ_SECTORS {
                n = READ_SECTORS;
            }
            if self.cancel.is_cancelled() {
                return Err(ReaderError::Cancelled);
            }
            self.source
                .read_sectors(lsn as u32, n as u32, &mut self.scratch[..n * LSN_SIZE])
                .map_err(ReaderError::Source)?;
            let mut k = n * LSN_SIZE - skip;
            if k > len - done {
                k = len - done;
            }
            buf[done..done + k].copy_from_slice(&self.scratch[skip..skip + k]);
            done += k;
        }
        Ok(done)
    }
}

// ---------------------------------------------------------------- DSD silence (issue 93)

/// DSD silence, for the issue 93 workaround: in every window of 384 bits of every channel the
/// count of ones is within 2 of half (a DC level within about 1 % of full scale). `p` holds one
/// frame, its channels interleaved by byte.
pub fn dsd_silent(p: &[u8], channels: usize) -> bool {
    if channels == 0 || p.len() != channels * DSD_CHANNEL_BYTES {
        return false;
    }
    for c in 0..channels {
        let mut w = 0;
        while w < DSD_CHANNEL_BYTES {
            let mut ones = 0u32;
            for j in w..w + 48 {
                ones += p[j * channels + c].count_ones();
            }
            if !(190..=194).contains(&ones) {
                return false;
            }
            w += 48;
        }
    }
    true
}

// ---------------------------------------------------------------- seek policy

/// How scarletbook finds the start of a range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekPolicy {
    /// Read the area up to the range.
    Exact,
    /// Start provisionally when the range is at least `min_gap` sectors in (`None`: the
    /// library's default).
    Speculative { min_gap: Option<u64> },
}

/// The policy for a run: a range far into the area starts provisionally unless the caller asked
/// for exact reading (on a well-formed disc that is exact by the specification, and it avoids
/// reading the area up to the range). The flag says a background check of the provisional start
/// is possible: not with a sector source, which can't be read from two threads.
pub fn seek_policy(exact: bool, want_lo: u32, has_sector_source: bool, min_gap: Option<u64>) -> (SeekPolicy, bool) {
    let speculative = !exact && want_lo > 0;
    if speculative {
        (SeekPolicy::Speculative { min_gap }, !has_sector_source)
    } else {
        (SeekPolicy::Exact, false)
    }
}

// ---------------------------------------------------------------- outputs and batches

/// The formats an output can have (what the reader needs to know of them).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutFormat {
    Dsf,
    DffDsd,
    DffDst,
    Flac,
    Wav,
}

/// The frames an output wants: `[tc_start, tc_end)`, and the frame a header is written for.
#[derive(Clone, Copy, Debug)]
pub struct OutputRange {
    pub format: OutFormat,
    pub tc_start: u32,
    pub tc_end: u32,
    /// A frame whose batch the output needs even outside its range, if any.
    pub head_frame: Option<u32>,
}

/// Does any output want a frame in `[lo, hi)`?
pub fn range_wanted(outs: &[OutputRange], lo: u32, hi: u32) -> bool {
    outs.iter().any(|o| o.tc_start < hi && o.tc_end > lo)
}

/// What the outputs need of a batch of core frames `[lo, hi)`: `(dsd, pcm)`.
pub fn batch_overlaps(outs: &[OutputRange], lo: u32, hi: u32) -> (bool, bool) {
    let mut need_dsd = false;
    let mut need_pcm = false;
    for o in outs {
        let mut hit = o.tc_start < hi && o.tc_end > lo;
        if let Some(h) = o.head_frame {
            if h >= lo && h < hi {
                hit = true;
            }
        }
        if !hit {
            continue;
        }
        if o.format != OutFormat::DffDst {
            need_dsd = true;
        }
        if o.format == OutFormat::Flac || o.format == OutFormat::Wav {
            need_pcm = true;
        }
    }
    (need_dsd || need_pcm, need_pcm)
}

/// Frames staged for the workers: `pre` context frames, `n` core frames and `post` context
/// frames, in the arrays below (index 0 is the first context frame).
#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub seq: u64,
    /// Timecode of the first core frame.
    pub tc0: u32,
    pub pre: usize,
    pub n: usize,
    pub post: usize,
    pub need_dsd: bool,
    pub need_pcm: bool,
    /// `dsd` already holds every frame, decoded by scarletbook.
    pub decoded: bool,
    /// The stored frames, concatenated.
    pub raw: Vec<u8>,
    pub off: Vec<u32>,
    pub len: Vec<u32>,
    pub dst: Vec<bool>,
    pub missing: Vec<bool>,
    pub bad: Vec<bool>,
    /// `SLOT_FRAMES * frame_bytes` bytes when decoded, else empty.
    pub dsd: Vec<u8>,
}

struct Frame {
    tc: u32,
    dst: bool,
    missing: bool,
    bad: bool,
    data: Vec<u8>,
}

// ---------------------------------------------------------------- the frame source

/// What scarletbook knows of an area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AreaInfo {
    pub slot: u32,
    pub toc_lsn: u32,
    pub channel_count: u32,
    pub playtime_frames: u32,
}

/// Status of a decoded frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameStatus {
    /// A plain DSD frame, passed through.
    Dsd,
    Decoded,
    Missing,
    /// A DST frame that does not decode (the DSD holds 0x55 filler).
    Invalid,
}

/// Kind of a stored frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    Dsd,
    Dst,
    Missing,
}

/// One frame as read. `status` is meaningful when the source decodes, `kind` and `stored_len`
/// when it returns stored bytes (always without decoding, with decoding only if stored frames
/// were asked for).
#[derive(Clone, Copy, Debug)]
pub struct FrameRead {
    pub number: u32,
    pub status: FrameStatus,
    pub kind: FrameKind,
    pub stored_len: usize,
    pub dst_rule: u32,
}

/// State of a provisional start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecState {
    Exact,
    Provisional,
    Confirmed,
    Refuted,
}

/// A report on a provisional start.
#[derive(Clone, Copy, Debug)]
pub struct Speculation {
    pub state: SpecState,
    pub first: u32,
    pub lsn: u64,
    pub exact_from: u32,
}

/// What a read of the range asks of the source.
#[derive(Clone, Copy, Debug)]
pub struct RangeRequest {
    pub slot: u32,
    pub lo: u32,
    pub end: u32,
    /// Decode (DST to DSD); otherwise raw stored frames only.
    pub decode: bool,
    /// With decoding, keep the stored frames too (DSDIFF DST).
    pub keep_stored: bool,
    /// Decoding threads (already one fewer than the CPUs or `--threads`, at least 1).
    pub threads: usize,
    pub policy: SeekPolicy,
}

/// A malformed sector the library dropped.
#[derive(Clone, Debug)]
pub struct MalformedSector {
    pub lsn: i64,
    pub code: String,
}

/// The scarletbook library as the reader uses it. Implemented by the binding to the scarletbook
/// crate. A source cancelled through the token returns [`ReaderError::Cancelled`].
pub trait FrameSource {
    /// The areas of the disc.
    fn areas(&mut self) -> Result<Vec<AreaInfo>, ReaderError>;
    /// Start reading a range.
    fn open_range(&mut self, req: &RangeRequest) -> Result<(), ReaderError>;
    /// The next frame, or `None` at the end. When the request decodes, `dsd` (`frame_bytes`
    /// long) receives the DSD; stored bytes go to `stored` ([`MAX_FRAME_SIZE`] long).
    fn read_frame(&mut self, dsd: &mut [u8], stored: &mut [u8]) -> Result<Option<FrameRead>, ReaderError>;
    /// The state of the provisional start, once the first frame is read.
    fn speculation(&mut self) -> Option<Speculation>;
    /// Start checking the provisional start in the background; false if that is not possible.
    fn start_verify(&mut self) -> bool {
        false
    }
    /// Stop the background check and wait for it.
    fn stop_verify(&mut self) {}
    /// The seek events since the last call (refuted or confirmed starts).
    fn seek_events(&mut self) -> Vec<Speculation> {
        Vec::new()
    }
    /// Sectors read and expected, if known.
    fn progress(&mut self) -> Option<(u64, u64)> {
        None
    }
    /// The malformed-sector warnings collected since the last call.
    fn take_malformed(&mut self) -> Vec<MalformedSector> {
        Vec::new()
    }
}

// ---------------------------------------------------------------- the reader

/// Settings of a read (the parts of `sc_area_t` the reader uses).
pub struct ReadConfig {
    pub toc_lsn: u32,
    pub channels: usize,
    /// Frame range any output needs.
    pub need_lo: u32,
    pub need_hi: u32,
    pub need_decode: bool,
    pub need_stored: bool,
    pub exact: bool,
    pub has_sector_source: bool,
    pub seek_min_gap: Option<u64>,
    /// Threads wanted (0 for one per CPU) and the CPUs of the host.
    pub threads: usize,
    pub ncpus: usize,
    /// Frame to test for DSD silence (issue 93).
    pub check_frame: Option<u32>,
    pub outputs: Vec<OutputRange>,
    /// Capacity of the gap report.
    pub gaps_cap: usize,
    pub cancel: CancelToken,
    pub log: Logger,
}

/// What a read found out.
#[derive(Clone, Debug)]
pub struct AreaReport {
    pub gaps: GapReport,
    /// 0 exact, 1 provisional, 2 provisional and confirmed.
    pub provisional: u8,
    /// The frame from which a refuted provisional reading was exact (`u32::MAX`: not refuted).
    pub refuted_from: u32,
    pub missing_count: u32,
    pub missing_first: u32,
    pub missing_last: u32,
    /// 1 silence, 0 not, -1 not read or not testable.
    pub check_silent: i8,
    pub sectors_done: u64,
    pub sectors_total: u64,
    /// Batches handed to the sink.
    pub batches: u64,
}

/// Progress that another thread may read while the run goes on.
#[derive(Default)]
pub struct ReadProgress {
    pub sectors_done: AtomicU64,
    pub sectors_total: AtomicU64,
}

/// The reader of one area.
pub struct AreaReader {
    cfg: ReadConfig,
    frame_bytes: usize,
    decoded: bool,
    gaps: GapReport,
    stage: Vec<Frame>,
    cur: Batch,
    pre: usize,
    next_tc: u32,
    seq: u64,
    report: AreaReport,
    /// Readable by other threads.
    pub progress: Arc<ReadProgress>,
}

type Sink<'a> = &'a mut dyn FnMut(Batch) -> Result<(), ReaderError>;

impl AreaReader {
    /// A reader for `cfg`.
    pub fn new(cfg: ReadConfig) -> Self {
        let frame_bytes = cfg.channels * DSD_CHANNEL_BYTES;
        let decoded = cfg.need_decode;
        let gaps = GapReport::with_capacity(cfg.gaps_cap);
        let cur = new_batch(decoded, frame_bytes);
        let report = AreaReport {
            gaps: gaps.clone(),
            provisional: 0,
            refuted_from: u32::MAX,
            missing_count: 0,
            missing_first: 0,
            missing_last: 0,
            check_silent: -1,
            sectors_done: 0,
            sectors_total: 0,
            batches: 0,
        };
        AreaReader {
            cfg,
            frame_bytes,
            decoded,
            gaps,
            stage: Vec::with_capacity(SLOT_FRAMES),
            cur,
            pre: 0,
            next_tc: 0,
            seq: 0,
            report,
            progress: Arc::new(ReadProgress::default()),
        }
    }

    fn wanted(&self, lo: u32, hi: u32) -> bool {
        range_wanted(&self.cfg.outputs, lo, hi)
    }

    /// Hand the staged frames (pre context + core [+ post context]) to the sink. Unless this is
    /// the last batch, the next one starts with the frames kept as its context.
    fn emit_batch(&mut self, ncore: usize, npost: usize, last: bool, sink: Sink<'_>) -> Result<(), ReaderError> {
        let fb = self.frame_bytes;
        let nf = self.pre + ncore + npost;
        let next = if last { Batch::default() } else { new_batch(self.decoded, fb) };
        let mut b = std::mem::replace(&mut self.cur, next);

        let mut pos: usize = 0;
        for f in &self.stage[..nf] {
            b.off.push(pos as u32);
            b.len.push(f.data.len() as u32);
            b.dst.push(f.dst);
            b.missing.push(f.missing);
            b.bad.push(f.bad);
            b.raw.extend_from_slice(&f.data);
            pos += f.data.len();
        }
        b.decoded = self.decoded;
        b.seq = self.seq;
        self.seq += 1;
        b.tc0 = self.stage[self.pre].tc;
        b.pre = self.pre;
        b.n = ncore;
        b.post = npost;
        let (dsd, pcm) = batch_overlaps(&self.cfg.outputs, b.tc0, b.tc0 + ncore as u32);
        b.need_dsd = dsd || pcm;
        b.need_pcm = pcm;

        // keep the last PRE_FRAMES core frames (+ the post frames) for the next batch
        let keep_from = (self.pre + ncore).saturating_sub(PRE_FRAMES);
        let keep = nf - keep_from;
        if !last && self.decoded {
            self.cur.dsd[..keep * fb].copy_from_slice(&b.dsd[keep_from * fb..(keep_from + keep) * fb]);
        }
        self.report.batches += 1;
        sink(b)?;
        self.stage.drain(..keep_from);
        self.pre = keep - npost;
        Ok(())
    }

    /// Stage one position: its stored bytes and, when decoding, its decoded DSD. A missing
    /// position has no stored bytes; decoded, it is silence.
    #[allow(clippy::too_many_arguments)]
    fn stage_frame(
        &mut self,
        tc: u32,
        data: &[u8],
        dst: bool,
        missing: bool,
        dsd: Option<&[u8]>,
        bad: bool,
        sink: Sink<'_>,
    ) -> Result<(), ReaderError> {
        let n = self.stage.len();
        if self.decoded {
            let fb = self.frame_bytes;
            let slot = &mut self.cur.dsd[n * fb..(n + 1) * fb];
            match dsd {
                Some(d) => slot.copy_from_slice(&d[..fb]),
                None => {
                    for b in slot.iter_mut() {
                        *b = DSD_SILENCE;
                    }
                }
            }
        }
        let data = if missing { Vec::new() } else { data.to_vec() };
        self.stage.push(Frame { tc, dst, missing, bad, data });
        if self.stage.len() == self.pre + BATCH_FRAMES + POST_FRAMES {
            return self.emit_batch(BATCH_FRAMES, POST_FRAMES, false, sink);
        }
        Ok(())
    }

    fn note_gap(&mut self, tc: u32, reason: GapReason) {
        self.gaps.note(tc, reason);
    }

    fn log_missing(&self, from: u32, to: u32) {
        self.cfg.log.log(
            LogLevel::Warning,
            &format!(
                "frames {}-{} ({}) not found on the disc; filled with silence",
                tc_str(from),
                tc_str(to - 1),
                to - from
            ),
        );
    }

    /// Positions up to `tc` that the source did not return become silence.
    fn fill_until(&mut self, tc: u32, sink: Sink<'_>) -> Result<(), ReaderError> {
        if self.next_tc < tc && self.wanted(self.next_tc, tc) {
            self.log_missing(self.next_tc, tc);
        }
        while self.next_tc < tc {
            let t = self.next_tc;
            if self.wanted(t, t + 1) {
                self.note_gap(t, GapReason::Missing);
            }
            self.stage_frame(t, &[], false, true, None, false, sink)?;
            self.next_tc += 1;
        }
        Ok(())
    }

    fn log_malformed<S: FrameSource>(&self, src: &mut S) {
        for w in src.take_malformed() {
            let code = if w.code.is_empty() { "?" } else { w.code.as_str() };
            self.cfg.log.log(
                LogLevel::Warning,
                &format!("malformed audio sector at LSN {}: part or all of it dropped ({})", w.lsn, code),
            );
        }
    }

    fn update_progress<S: FrameSource>(&mut self, src: &mut S, finished: bool) {
        if let Some((done, expected)) = src.progress() {
            self.report.sectors_done = done;
            self.report.sectors_total = if finished { done } else { expected };
            self.progress.sectors_done.store(done, Ordering::Relaxed);
            self.progress.sectors_total.store(self.report.sectors_total, Ordering::Relaxed);
        }
    }

    /// Read the area and hand its batches to `sink` in order. Returns [`ReaderError::Cancelled`]
    /// when the token was set.
    pub fn run<S: FrameSource>(
        mut self,
        src: &mut S,
        sink: &mut dyn FnMut(Batch) -> Result<(), ReaderError>,
    ) -> Result<AreaReport, ReaderError> {
        let result = self.run_inner(src, sink);
        src.stop_verify();
        result?;
        self.report.gaps = self.gaps;
        Ok(self.report)
    }

    fn run_inner<S: FrameSource>(&mut self, src: &mut S, sink: Sink<'_>) -> Result<(), ReaderError> {
        let log = self.cfg.log.clone();
        if self.cfg.cancel.is_cancelled() {
            return Err(ReaderError::Cancelled);
        }
        let areas = src.areas()?;
        let ai = areas
            .iter()
            .find(|a| a.toc_lsn == self.cfg.toc_lsn)
            .copied()
            .ok_or(ReaderError::NoSuchArea(self.cfg.toc_lsn))?;
        if ai.channel_count as usize != self.cfg.channels {
            return Err(ReaderError::ChannelMismatch { found: ai.channel_count, expected: self.cfg.channels as u32 });
        }

        let want_lo = self.cfg.need_lo.saturating_sub(PRE_FRAMES as u32);
        let want_hi = self.cfg.need_hi + POST_FRAMES as u32;
        self.next_tc = want_lo;
        // scarletbook reads the area's timeline, [0, play time); positions past it are silence
        let end = std::cmp::min(want_hi, ai.playtime_frames);
        log.log(
            LogLevel::Debug,
            &format!(
                "scarletbook: area slot {}, frames {}-{} of {}, {}{}",
                ai.slot,
                want_lo,
                end,
                ai.playtime_frames,
                if self.cfg.need_decode { "decoded" } else { "stored frames only" },
                if self.cfg.need_decode && self.cfg.need_stored { " and stored" } else { "" }
            ),
        );

        let (policy, verifiable) =
            seek_policy(self.cfg.exact, want_lo, self.cfg.has_sector_source, self.cfg.seek_min_gap);
        let speculative = policy != SeekPolicy::Exact;

        if want_lo < end {
            // One decoding thread fewer than the CPUs (or than the request): the reader thread
            // does real work with every frame, and a full-size pool plus the reader is one
            // runnable thread more than CPUs.
            let wanted = if self.cfg.threads > 0 { self.cfg.threads } else { self.cfg.ncpus };
            let threads = std::cmp::max(1, wanted.saturating_sub(1));
            if self.cfg.need_decode {
                log.log(LogLevel::Debug, &format!("decoding pool: {} threads", threads));
            }
            src.open_range(&RangeRequest {
                slot: ai.slot,
                lo: want_lo,
                end,
                decode: self.cfg.need_decode,
                keep_stored: self.cfg.need_stored,
                threads,
                policy,
            })?;
            self.read_frames(src, sink, speculative, verifiable)?;
        }
        if self.cfg.cancel.is_cancelled() {
            return Err(ReaderError::Cancelled);
        }
        // positions past the play time (or past the area's end) become silence
        self.fill_until(want_hi, sink)?;
        let ncore = self.stage.len() - self.pre;
        if ncore > 0 {
            self.emit_batch(ncore, 0, true, sink)?;
        }
        Ok(())
    }

    fn read_frames<S: FrameSource>(
        &mut self,
        src: &mut S,
        sink: Sink<'_>,
        speculative: bool,
        verifiable: bool,
    ) -> Result<(), ReaderError> {
        let log = self.cfg.log.clone();
        let audio = self.cfg.need_decode;
        let fb = self.frame_bytes;
        let mut dsd_buf = vec![0u8; if audio { fb } else { 0 }];
        let mut stored = vec![0u8; MAX_FRAME_SIZE];
        let mut miss_from = u32::MAX;
        let mut verify_started = false;
        let mut k: u64 = 0;

        while !self.cfg.cancel.is_cancelled() {
            let fi = match src.read_frame(&mut dsd_buf, &mut stored) {
                Ok(Some(fi)) => fi,
                Ok(None) => break,
                Err(ReaderError::Cancelled) => break, // the token is set: the run ends as cancelled
                Err(e) => return Err(e),
            };
            if k == 0 && speculative {
                if let Some(sp) = src.speculation() {
                    if sp.state != SpecState::Exact {
                        self.report.provisional = 1;
                        log.log(
                            LogLevel::Info,
                            &format!(
                                "scarletbook: frames from {} start provisionally at LSN {}, without reading the \
                                 area before them (exact on a well-formed disc; --exact reads it); {}",
                                sp.first,
                                sp.lsn,
                                if verifiable { "checking it in the background" } else { "not checked (sector source)" }
                            ),
                        );
                        if verifiable {
                            verify_started = src.start_verify();
                        }
                    }
                }
            }
            k += 1;
            let number = fi.number;
            if number != self.next_tc {
                return Err(ReaderError::FrameOutOfOrder { got: number, expected: self.next_tc });
            }
            let missing = if audio { fi.status == FrameStatus::Missing } else { fi.kind == FrameKind::Missing };
            let bad = audio && fi.status == FrameStatus::Invalid;
            let with_stored = !audio || self.cfg.need_stored;
            let is_dst = if with_stored {
                fi.kind == FrameKind::Dst
            } else {
                fi.status == FrameStatus::Decoded || fi.status == FrameStatus::Invalid
            };
            let stored_len = if with_stored && !missing { std::cmp::min(fi.stored_len, MAX_FRAME_SIZE) } else { 0 };

            if self.cfg.check_frame == Some(number) && !missing {
                // issue 93 workaround: is the frame before the area's last one DSD silence?
                self.report.check_silent = if audio {
                    dsd_silent(&dsd_buf, self.cfg.channels) as i8
                } else if !is_dst {
                    dsd_silent(&stored[..std::cmp::min(fi.stored_len, MAX_FRAME_SIZE)], self.cfg.channels) as i8
                } else {
                    -1
                };
            }
            if bad && self.wanted(number, number + 1) {
                log.log(
                    LogLevel::Warning,
                    &format!(
                        "DST frame at {} (frame {}) could not be decoded (rule {}); filled with 0x55",
                        tc_str(number),
                        number,
                        fi.dst_rule
                    ),
                );
                self.note_gap(number, GapReason::Undecodable);
            }
            if missing && self.wanted(number, number + 1) {
                self.note_gap(number, GapReason::Missing);
                if self.report.missing_count == 0 {
                    self.report.missing_first = number;
                }
                self.report.missing_count += 1;
                self.report.missing_last = number;
                if miss_from == u32::MAX {
                    miss_from = number;
                }
            } else if miss_from != u32::MAX {
                self.log_missing(miss_from, number);
                miss_from = u32::MAX;
            }
            let dsd_opt: Option<&[u8]> = if audio && !missing { Some(&dsd_buf[..]) } else { None };
            self.stage_frame(number, &stored[..stored_len], is_dst, missing, dsd_opt, bad, sink)?;
            self.next_tc = number + 1;
            if k % 32 == 0 {
                self.update_progress(src, false);
                self.log_malformed(src);
            }
        }
        if self.cfg.cancel.is_cancelled() {
            return Err(ReaderError::Cancelled);
        }
        if miss_from != u32::MAX {
            self.log_missing(miss_from, self.next_tc);
        }
        self.log_malformed(src);
        if verify_started {
            src.stop_verify();
        }
        if self.report.provisional != 0 {
            let mut verdict = false;
            for ev in src.seek_events() {
                if ev.state == SpecState::Refuted {
                    if ev.exact_from < self.report.refuted_from {
                        self.report.refuted_from = ev.exact_from;
                    }
                    verdict = true;
                } else if ev.state == SpecState::Confirmed && !verdict {
                    self.report.provisional = 2;
                }
            }
            if self.report.refuted_from != u32::MAX {
                log.log(
                    LogLevel::Warning,
                    &format!(
                        "scarletbook: the provisional start was wrong on this image: frames before {} may differ \
                         from an exact read; run again with --exact",
                        self.report.refuted_from
                    ),
                );
            } else {
                log.log(
                    LogLevel::Info,
                    &format!(
                        "scarletbook: provisional start {}",
                        if self.report.provisional == 2 {
                            "confirmed"
                        } else {
                            "not checked before the run ended (exact on a well-formed disc)"
                        }
                    ),
                );
            }
        }
        self.update_progress(src, true);
        Ok(())
    }
}

fn new_batch(decoded: bool, frame_bytes: usize) -> Batch {
    Batch { dsd: if decoded { vec![0u8; SLOT_FRAMES * frame_bytes] } else { Vec::new() }, ..Batch::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outs(lo: u32, hi: u32) -> Vec<OutputRange> {
        vec![OutputRange { format: OutFormat::Dsf, tc_start: lo, tc_end: hi, head_frame: None }]
    }

    #[test]
    fn timecode() {
        assert_eq!(tc_str(0), "00:00:00");
        assert_eq!(tc_str(75 * 61 + 3), "01:01:03");
    }

    #[test]
    fn gaps_extend_and_cap() {
        let mut g = GapReport::with_capacity(2);
        g.note(5, GapReason::Missing);
        g.note(6, GapReason::Missing);
        g.note(7, GapReason::Undecodable);
        g.note(9, GapReason::Missing);
        assert_eq!(g.count(), 3);
        assert_eq!(g.gaps().len(), 2);
        assert_eq!(g.gaps()[0], Gap { first: 5, count: 2, reason: GapReason::Missing });
        assert_eq!(g.gaps()[1], Gap { first: 7, count: 1, reason: GapReason::Undecodable });
    }

    #[test]
    fn cancel_runs_hooks_once_set() {
        let t = CancelToken::new();
        let hit = Arc::new(AtomicBool::new(false));
        let h = hit.clone();
        t.on_cancel(move || h.store(true, Ordering::SeqCst));
        assert!(!hit.load(Ordering::SeqCst));
        t.clone().cancel();
        assert!(t.is_cancelled() && hit.load(Ordering::SeqCst));
        let late = Arc::new(AtomicBool::new(false));
        let l = late.clone();
        t.on_cancel(move || l.store(true, Ordering::SeqCst));
        assert!(late.load(Ordering::SeqCst));
    }

    fn pattern_source(bad: Vec<u32>) -> impl FnMut(u32, u32, &mut [u8]) -> Result<(), String> {
        move |lsn, count, buf| {
            for i in 0..count {
                if bad.contains(&(lsn + i)) {
                    return Err("bad sector".to_string());
                }
                for b in &mut buf[i as usize * LSN_SIZE..(i as usize + 1) * LSN_SIZE] {
                    *b = ((lsn + i) % 251) as u8 + 1;
                }
            }
            Ok(())
        }
    }

    #[test]
    fn plain_read_at() {
        let mut r = PositionalReader::new(pattern_source(vec![]), 10, false, CancelToken::new(), Logger::off());
        let mut buf = vec![0u8; 3000];
        assert_eq!(r.read_at(2000, &mut buf).unwrap(), 3000);
        assert_eq!(buf[0], 1);
        assert_eq!(buf[48], 2);
        assert_eq!(buf[48 + 2048], 3);
        let mut tail = vec![0u8; 100];
        assert_eq!(r.read_at(10 * 2048 - 10, &mut tail).unwrap(), 10);
        assert_eq!(r.read_at(10 * 2048, &mut tail).unwrap(), 0);
    }

    #[test]
    fn plain_read_fails_with_the_source_message() {
        let mut r = PositionalReader::new(pattern_source(vec![1]), 10, false, CancelToken::new(), Logger::off());
        let mut buf = vec![0u8; 4096];
        assert_eq!(r.read_at(0, &mut buf), Err(ReaderError::Source("bad sector".to_string())));
    }

    #[test]
    fn salvage_zeros_the_lost_sectors() {
        let bad: Vec<u32> = (100..300).collect();
        let mut r = PositionalReader::new(pattern_source(bad), 2000, true, CancelToken::new(), Logger::off());
        let mut buf = vec![0xffu8; 2048];
        assert_eq!(r.read_at(50 * 2048, &mut buf).unwrap(), 2048);
        assert_eq!(buf[0], 51);
        assert_eq!(r.read_at(150 * 2048, &mut buf).unwrap(), 2048);
        assert!(buf.iter().all(|&b| b == 0));
        assert_eq!(r.read_at(300 * 2048, &mut buf).unwrap(), 2048);
        assert_eq!(buf[0], (300 % 251) as u8 + 1);
        assert_eq!(r.unreadable_sectors(), 200);
    }

    #[test]
    fn salvage_with_a_dead_source_is_bounded() {
        let calls = Arc::new(AtomicU64::new(0));
        let c = calls.clone();
        let src = move |_l: u32, _n: u32, _b: &mut [u8]| -> Result<(), String> {
            c.fetch_add(1, Ordering::SeqCst);
            Err("gone".to_string())
        };
        let mut r = PositionalReader::new(src, 1024, true, CancelToken::new(), Logger::off());
        let mut buf = vec![0u8; 2048];
        assert_eq!(r.read_at(0, &mut buf).unwrap(), 2048);
        assert_eq!(r.unreadable_sectors(), 1024);
        assert!(calls.load(Ordering::SeqCst) < 100);
    }

    #[test]
    fn salvage_honours_cancel() {
        let t = CancelToken::new();
        t.cancel();
        let mut r = PositionalReader::new(pattern_source(vec![0]), 100, true, t, Logger::off());
        let mut buf = vec![0u8; 16];
        assert_eq!(r.read_at(0, &mut buf), Err(ReaderError::Cancelled));
    }

    #[test]
    fn silence_check() {
        let ch = 2;
        let mut p = vec![0x69u8; ch * DSD_CHANNEL_BYTES];
        // 0x69 has four ones: a window of 48 bytes has 192
        assert!(dsd_silent(&p, ch));
        p[0] = 0xff;
        assert!(!dsd_silent(&p, ch));
        assert!(!dsd_silent(&p[..10], ch));
        assert!(!dsd_silent(&p, 0));
    }

    #[test]
    fn policy() {
        assert_eq!(seek_policy(false, 0, false, None), (SeekPolicy::Exact, false));
        assert_eq!(seek_policy(true, 100, false, None), (SeekPolicy::Exact, false));
        assert_eq!(seek_policy(false, 100, false, Some(5)), (SeekPolicy::Speculative { min_gap: Some(5) }, true));
        assert_eq!(seek_policy(false, 100, true, None), (SeekPolicy::Speculative { min_gap: None }, false));
    }

    #[test]
    fn overlaps() {
        let o = vec![
            OutputRange { format: OutFormat::DffDst, tc_start: 10, tc_end: 20, head_frame: None },
            OutputRange { format: OutFormat::Wav, tc_start: 100, tc_end: 110, head_frame: Some(0) },
        ];
        assert_eq!(batch_overlaps(&o, 0, 5), (true, true)); // head frame of the WAV output
        assert_eq!(batch_overlaps(&o, 12, 15), (false, false));
        assert!(range_wanted(&o, 19, 21) && !range_wanted(&o, 20, 100));
    }

    /// A source that returns frames `have` of an area, `total` frames long, decoded.
    struct Fake {
        ai: AreaInfo,
        next: u32,
        end: u32,
        have: Vec<u32>,
        opened: Option<RangeRequest>,
    }

    impl FrameSource for Fake {
        fn areas(&mut self) -> Result<Vec<AreaInfo>, ReaderError> {
            Ok(vec![self.ai])
        }
        fn open_range(&mut self, req: &RangeRequest) -> Result<(), ReaderError> {
            self.next = req.lo;
            self.end = req.end;
            self.opened = Some(*req);
            Ok(())
        }
        fn read_frame(&mut self, dsd: &mut [u8], _stored: &mut [u8]) -> Result<Option<FrameRead>, ReaderError> {
            if self.next >= self.end {
                return Ok(None);
            }
            let n = self.next;
            self.next += 1;
            let present = self.have.contains(&n);
            if present {
                for b in dsd.iter_mut() {
                    *b = (n % 200) as u8;
                }
            }
            Ok(Some(FrameRead {
                number: n,
                status: if present { FrameStatus::Decoded } else { FrameStatus::Missing },
                kind: FrameKind::Dsd,
                stored_len: 0,
                dst_rule: 0,
            }))
        }
        fn speculation(&mut self) -> Option<Speculation> {
            None
        }
    }

    fn config(lo: u32, hi: u32) -> ReadConfig {
        ReadConfig {
            toc_lsn: 7,
            channels: 2,
            need_lo: lo,
            need_hi: hi,
            need_decode: true,
            need_stored: false,
            exact: false,
            has_sector_source: false,
            seek_min_gap: None,
            threads: 0,
            ncpus: 4,
            check_frame: None,
            outputs: outs(lo, hi),
            gaps_cap: 8,
            cancel: CancelToken::new(),
            log: Logger::off(),
        }
    }

    fn fake(have: Vec<u32>, playtime: u32) -> Fake {
        Fake {
            ai: AreaInfo { slot: 0, toc_lsn: 7, channel_count: 2, playtime_frames: playtime },
            next: 0,
            end: 0,
            have,
            opened: None,
        }
    }

    #[test]
    fn batches_cover_the_range_with_context() {
        let have: Vec<u32> = (0..100).collect();
        let mut src = fake(have, 100);
        let mut batches: Vec<Batch> = Vec::new();
        let rep = AreaReader::new(config(0, 80))
            .run(&mut src, &mut |b| {
                batches.push(b);
                Ok(())
            })
            .unwrap();
        // frames 0 .. 80 + POST_FRAMES = 81 positions, 32 per batch
        let core: usize = batches.iter().map(|b| b.n).sum();
        assert_eq!(core, 81);
        assert_eq!(rep.batches, batches.len() as u64);
        let mut tc = 0u32;
        for (i, b) in batches.iter().enumerate() {
            assert_eq!(b.seq, i as u64);
            assert_eq!(b.tc0, tc);
            assert_eq!(b.pre, if i == 0 { 0 } else { PRE_FRAMES });
            // the context frames carry the decoded DSD of the frames before the batch
            if i > 0 {
                assert_eq!(b.dsd[0], ((tc - 2) % 200) as u8);
            }
            assert_eq!(b.dsd[b.pre * 9408], (tc % 200) as u8);
            tc += b.n as u32;
        }
        assert_eq!(rep.gaps.count(), 0);
    }

    #[test]
    fn missing_frames_are_gaps_and_silence() {
        let have: Vec<u32> = (0..40).chain(50..100).collect();
        let mut src = fake(have, 100);
        let mut batches: Vec<Batch> = Vec::new();
        let rep = AreaReader::new(config(0, 90))
            .run(&mut src, &mut |b| {
                batches.push(b);
                Ok(())
            })
            .unwrap();
        assert_eq!(rep.gaps.gaps(), &[Gap { first: 40, count: 10, reason: GapReason::Missing }]);
        assert_eq!(rep.missing_count, 10);
        assert_eq!((rep.missing_first, rep.missing_last), (40, 49));
        let b = &batches[1]; // frames 32 .. 64, context 30, 31
        let slot = (40 - b.tc0 as usize) + b.pre;
        assert_eq!(b.dsd[slot * 9408], DSD_SILENCE);
        assert!(b.missing[slot]);
        assert_eq!(b.len[slot], 0);
    }

    #[test]
    fn positions_past_the_play_time_are_silence() {
        let have: Vec<u32> = (0..10).collect();
        let mut src = fake(have, 10);
        let mut n = 0usize;
        let rep = AreaReader::new(config(0, 20))
            .run(&mut src, &mut |b| {
                n += b.n;
                Ok(())
            })
            .unwrap();
        assert_eq!(n, 21);
        assert_eq!(rep.gaps.gaps(), &[Gap { first: 10, count: 10, reason: GapReason::Missing }]);
    }

    #[test]
    fn wrong_area_and_channels() {
        let mut src = fake(vec![], 10);
        src.ai.toc_lsn = 9;
        let e = AreaReader::new(config(0, 5)).run(&mut src, &mut |_| Ok(())).unwrap_err();
        assert_eq!(e, ReaderError::NoSuchArea(7));
        let mut src = fake(vec![], 10);
        src.ai.channel_count = 6;
        let e = AreaReader::new(config(0, 5)).run(&mut src, &mut |_| Ok(())).unwrap_err();
        assert_eq!(e, ReaderError::ChannelMismatch { found: 6, expected: 2 });
    }

    #[test]
    fn a_range_far_in_asks_for_the_speculative_policy_and_threads() {
        let have: Vec<u32> = (0..2000).collect();
        let mut src = fake(have, 2000);
        let _ = AreaReader::new(config(1000, 1010)).run(&mut src, &mut |_| Ok(())).unwrap();
        let req = src.opened.unwrap();
        assert_eq!(req.lo, 998);
        assert_eq!(req.end, 1011);
        assert_eq!(req.threads, 3);
        assert_eq!(req.policy, SeekPolicy::Speculative { min_gap: None });
    }

    #[test]
    fn cancel_stops_the_run() {
        let have: Vec<u32> = (0..1000).collect();
        let mut src = fake(have, 1000);
        let cfg = config(0, 900);
        let token = cfg.cancel.clone();
        let mut seen = 0;
        let e = AreaReader::new(cfg)
            .run(&mut src, &mut |_| {
                seen += 1;
                token.cancel();
                Ok(())
            })
            .unwrap_err();
        assert_eq!(e, ReaderError::Cancelled);
        assert_eq!(seen, 1);
    }

    #[test]
    fn sink_errors_stop_the_run() {
        let have: Vec<u32> = (0..100).collect();
        let mut src = fake(have, 100);
        let e = AreaReader::new(config(0, 90))
            .run(&mut src, &mut |_| Err(ReaderError::Sink("disk full".into())))
            .unwrap_err();
        assert_eq!(e, ReaderError::Sink("disk full".into()));
    }
}
