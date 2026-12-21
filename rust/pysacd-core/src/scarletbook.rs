//! [`FrameSource`] over the scarletbook C library: the "reader: scarletbook" part of
//! `csrc/sacdconv.c` (open the image, find the areas, set the seek policy, read decoded or
//! stored frames, the background check of a provisional start, the warnings and progress).
//!
//! Only built with the `scarletbook` feature, which links the library's shared build (see
//! `build.rs`). The calls are declared by hand from `scarletbook.h` (ABI 2, the release pinned
//! in `scarletbook.lock`); nothing here reads the library's source.
//!
//! An image comes from a file ([`ScarletbookSource::open_file`]; a provisional start can then be
//! checked in the background on a clone) or from a [`SectorSource`]
//! ([`ScarletbookSource::open_sectors`], through [`PositionalReader`] and its salvage mode; a
//! handle over callbacks can't be cloned, so a provisional start is not checked).

use std::ffi::{c_void, CStr, CString};
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::reader::{
    AreaInfo, CancelToken, FrameKind, FrameRead, FrameSource, FrameStatus, LogLevel, Logger, MalformedSector,
    PositionalReader, RangeRequest, ReaderError, SeekPolicy, SectorSource, SpecState, Speculation, VERIFY_STEP,
};

#[allow(dead_code, non_camel_case_types)]
mod ffi {
    use super::*;

    #[repr(C)]
    pub struct SbDisc {
        _p: [u8; 0],
    }
    #[repr(C)]
    pub struct SbCancel {
        _p: [u8; 0],
    }
    #[repr(C)]
    pub struct SbPool {
        _p: [u8; 0],
    }
    #[repr(C)]
    pub struct SbProgress {
        _p: [u8; 0],
    }
    #[repr(C)]
    pub struct SbRawFrames {
        _p: [u8; 0],
    }
    #[repr(C)]
    pub struct SbTrackAudio {
        _p: [u8; 0],
    }

    pub const OK: i32 = 0;
    pub const END: i32 = 1;
    pub const CANCELLED: i32 = -19;

    pub const MAX_FRAME_BYTES: usize = 65536;
    pub const MAX_POOL_THREADS: usize = 256;
    pub const LOG_OFF: i32 = 0;
    pub const LOG_ERROR: i32 = 1;
    pub const LOG_DEBUG: i32 = 4;
    pub const SEEK_POLICY_EXACT: u32 = 0;
    pub const SEEK_POLICY_SPECULATIVE: u32 = 1;
    pub const SEEK_DEFAULT_MIN_GAP: u64 = 2048;
    pub const SEEK_DEFAULT_INTERVAL: u32 = 64;
    pub const SEEK_DEFAULT_INLINE_BUDGET: u64 = 1_048_576;
    pub const SPECULATION_EXACT: u32 = 0;
    pub const SPECULATION_CONFIRMED: u32 = 2;
    pub const SPECULATION_REFUTED: u32 = 3;
    pub const FRAME_STATUS_DSD: u32 = 0;
    pub const FRAME_STATUS_DECODED: u32 = 1;
    pub const FRAME_STATUS_MISSING: u32 = 2;
    pub const FRAME_STATUS_INVALID: u32 = 3;
    pub const FRAME_KIND_DSD: u32 = 0;
    pub const FRAME_KIND_DST: u32 = 1;
    pub const FRAME_KIND_MISSING: u32 = 2;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct SbDiscInfo {
        pub sectors: u64,
        pub sector_size: u32,
        pub version_major: u8,
        pub version_minor: u8,
        pub album_set_size: u16,
        pub album_sequence_number: u16,
        pub hybrid: u8,
        pub manufacturer_sector: u8,
        pub year: u16,
        pub month: u8,
        pub day: u8,
        pub area_count: u32,
        pub warning_count: u32,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct SbAreaInfo {
        pub slot: u32,
        pub kind_channels: u32,
        pub toc_lsn: u32,
        pub toc_sectors: u32,
        pub channel_count: u32,
        pub area_config: u32,
        pub sample_frequency_code: u32,
        pub frame_format: u32,
        pub max_byte_rate: u32,
        pub playtime_frames: u32,
        pub audio_start_lsn: u32,
        pub audio_end_lsn: u32,
        pub track_count: u32,
    }

    #[repr(C)]
    pub struct SbWarning {
        pub lsn: i64,
        pub slot: i32,
        pub track: u32,
        pub code: *const c_char,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct SbFrameInfo {
        pub number: u32,
        pub status: u32,
        pub dst_rule: u32,
        pub size: u32,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct SbRawFrameInfo {
        pub number: u32,
        pub kind: u32,
        pub size: u32,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct SbSpeculation {
        pub claim: u64,
        pub lsn: u64,
        pub slot: u32,
        pub state: u32,
        pub first: u32,
        pub last_returned: u32,
        pub exact_from: u32,
        pub reserved: u32,
    }

    pub type SbLogFn = unsafe extern "C" fn(user: *mut c_void, level: i32, message: *const c_char);
    pub type SbReadAtFn = unsafe extern "C" fn(user: *mut c_void, offset: u64, buf: *mut u8, len: usize) -> i64;

    extern "C" {
        pub fn sb_last_error_message() -> *const c_char;
        pub fn sb_status_name(status: i32) -> *const c_char;
        pub fn sb_disc_open_file_with_log(
            path: *const c_char,
            log: Option<SbLogFn>,
            log_user: *mut c_void,
            level: i32,
            out: *mut *mut SbDisc,
        ) -> i32;
        pub fn sb_disc_open_callbacks_at_with_log(
            read_at: SbReadAtFn,
            size: u64,
            user: *mut c_void,
            log: Option<SbLogFn>,
            log_user: *mut c_void,
            level: i32,
            out: *mut *mut SbDisc,
        ) -> i32;
        pub fn sb_disc_free(disc: *mut SbDisc);
        pub fn sb_disc_clone(disc: *const SbDisc, out: *mut *mut SbDisc) -> i32;
        pub fn sb_disc_cancel_token(disc: *const SbDisc, out: *mut *mut SbCancel) -> i32;
        pub fn sb_cancel_request(token: *const SbCancel) -> i32;
        pub fn sb_cancel_free(token: *mut SbCancel);
        pub fn sb_disc_info(disc: *const SbDisc, out: *mut SbDiscInfo) -> i32;
        pub fn sb_disc_area(disc: *const SbDisc, index: u32, out: *mut SbAreaInfo) -> i32;
        pub fn sb_disc_seek_policy_set(disc: *const SbDisc, slot: u32, policy: u32, min_gap_sectors: u64) -> i32;
        pub fn sb_disc_seek_index_enable(disc: *const SbDisc, slot: u32, interval: u32, inline_budget: u64) -> i32;
        pub fn sb_disc_seek_verify(disc: *const SbDisc, slot: u32, max_sectors: u64, complete: *mut u8) -> i32;
        pub fn sb_disc_seek_event_next(disc: *const SbDisc, slot: u32, out: *mut SbSpeculation) -> i32;
        pub fn sb_range_audio_open(
            disc: *const SbDisc,
            slot: u32,
            first: u32,
            end: u32,
            out: *mut *mut SbTrackAudio,
        ) -> i32;
        pub fn sb_pool_new(threads: u32, out: *mut *mut SbPool) -> i32;
        pub fn sb_pool_free(pool: *mut SbPool);
        pub fn sb_track_audio_set_pool(audio: *const SbTrackAudio, pool: *const SbPool) -> i32;
        pub fn sb_track_audio_keep_stored(audio: *const SbTrackAudio) -> i32;
        pub fn sb_track_audio_progress(audio: *const SbTrackAudio, out: *mut *mut SbProgress) -> i32;
        pub fn sb_track_audio_read(
            audio: *const SbTrackAudio,
            disc: *const SbDisc,
            buf: *mut u8,
            cap: usize,
            info: *mut SbFrameInfo,
        ) -> i32;
        #[allow(clippy::too_many_arguments)]
        pub fn sb_track_audio_read_with_stored(
            audio: *const SbTrackAudio,
            disc: *const SbDisc,
            buf: *mut u8,
            cap: usize,
            info: *mut SbFrameInfo,
            raw_buf: *mut u8,
            raw_cap: usize,
            raw_info: *mut SbRawFrameInfo,
            dst_equivalent: u8,
        ) -> i32;
        pub fn sb_track_audio_speculation(audio: *const SbTrackAudio, out: *mut SbSpeculation) -> i32;
        pub fn sb_track_audio_warning(audio: *const SbTrackAudio, index: u32, out: *mut SbWarning) -> i32;
        pub fn sb_track_audio_free(audio: *mut SbTrackAudio);
        pub fn sb_raw_frames_open(
            disc: *const SbDisc,
            slot: u32,
            first: u32,
            end: u32,
            out: *mut *mut SbRawFrames,
        ) -> i32;
        pub fn sb_raw_frames_progress(raw: *const SbRawFrames, out: *mut *mut SbProgress) -> i32;
        pub fn sb_raw_frames_read(
            raw: *const SbRawFrames,
            disc: *const SbDisc,
            buf: *mut u8,
            cap: usize,
            info: *mut SbRawFrameInfo,
        ) -> i32;
        pub fn sb_raw_frames_speculation(raw: *const SbRawFrames, out: *mut SbSpeculation) -> i32;
        pub fn sb_raw_frames_warning(raw: *const SbRawFrames, index: u32, out: *mut SbWarning) -> i32;
        pub fn sb_raw_frames_free(raw: *mut SbRawFrames);
        pub fn sb_progress_get(progress: *const SbProgress, read: *mut u64, expected: *mut u64) -> i32;
        pub fn sb_progress_free(progress: *mut SbProgress);
    }
}

/// A raw pointer moved to another thread. The library's handles may be used from any one
/// thread at a time (`scarletbook.h`, "Threads").
struct SendPtr<T>(*mut T);
unsafe impl<T> Send for SendPtr<T> {}

/// The text of a C string the library owns, or "".
fn text(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: the library returns NUL-terminated strings.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

/// An error for a failed call: the status name and the library's message for the thread.
fn fail(what: &str, status: i32) -> ReaderError {
    if status == ffi::CANCELLED {
        return ReaderError::Cancelled;
    }
    // SAFETY: both functions return static or thread-local NUL-terminated strings.
    let (name, message) = unsafe { (text(ffi::sb_status_name(status)), text(ffi::sb_last_error_message())) };
    ReaderError::Scarletbook { what: what.to_string(), status: name, message }
}

fn spec_state(s: u32) -> SpecState {
    match s {
        ffi::SPECULATION_EXACT => SpecState::Exact,
        ffi::SPECULATION_CONFIRMED => SpecState::Confirmed,
        ffi::SPECULATION_REFUTED => SpecState::Refuted,
        _ => SpecState::Provisional, // pending, or unverified
    }
}

fn speculation_of(sp: &ffi::SbSpeculation) -> Speculation {
    Speculation { state: spec_state(sp.state), first: sp.first, lsn: sp.lsn, exact_from: sp.exact_from }
}

/// scarletbook's log into ours: its errors as warnings, the rest at debug level (the reader
/// reports missing frames, invalid DST frames and malformed sectors itself, from the statuses).
unsafe extern "C" fn log_cb(user: *mut c_void, level: i32, message: *const c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `user` is the boxed Logger the source keeps until the disc is freed.
        let log = &*(user as *const Logger);
        let lv = if level <= ffi::LOG_ERROR { LogLevel::Warning } else { LogLevel::Debug };
        if log.enabled(lv) {
            log.log(lv, &format!("scarletbook: {}", text(message)));
        }
    }));
}

type ReadAt = dyn FnMut(u64, &mut [u8]) -> Result<usize, ReaderError> + Send;

/// What `read_at_cb` calls: the positional reader over the caller's sector source.
struct ReadCtx {
    read: Mutex<Box<ReadAt>>,
}

unsafe extern "C" fn read_at_cb(user: *mut c_void, offset: u64, buf: *mut u8, len: usize) -> i64 {
    catch_unwind(AssertUnwindSafe(|| {
        if buf.is_null() || len == 0 {
            return 0;
        }
        // SAFETY: `user` is the boxed ReadCtx the source keeps until the disc is freed; the
        // library gives a buffer of `len` bytes.
        let ctx = &*(user as *const ReadCtx);
        let out = std::slice::from_raw_parts_mut(buf, len);
        match ctx.read.lock() {
            Ok(mut f) => match (*f)(offset, out) {
                Ok(n) => n as i64,
                Err(_) => -1,
            },
            Err(_) => -1,
        }
    }))
    .unwrap_or(-1)
}

/// The disc's cancellation token, shared with the hook of the caller's [`CancelToken`]; the
/// pointer is zeroed (under the lock) before the token is freed, so a late cancel is harmless.
struct TokenCell(Mutex<usize>);

/// The background check of a provisional start.
struct Verifier {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

/// A [`FrameSource`] over an image, read through the scarletbook library.
pub struct ScarletbookSource {
    disc: *mut ffi::SbDisc,
    token: Arc<TokenCell>,
    cancel: CancelToken,
    file_backed: bool,
    // freed after the disc: the library calls them while the disc lives
    ctx: *mut ReadCtx,
    log_user: *mut Logger,
    // the open range
    slot: u32,
    keep_stored: bool,
    audio: *mut ffi::SbTrackAudio,
    raw: *mut ffi::SbRawFrames,
    pool: *mut ffi::SbPool,
    progress: *mut ffi::SbProgress,
    policy_set: bool,
    verifiable: bool,
    nwarn: u32,
    verifier: Option<Verifier>,
}

// SAFETY: the library's handles may be moved between threads and used by one at a time;
// the source is used by `&mut self` only, and the pointers it owns are not shared.
unsafe impl Send for ScarletbookSource {}

impl ScarletbookSource {
    fn log_level(log: &Logger) -> i32 {
        if log.enabled(LogLevel::Debug) {
            ffi::LOG_DEBUG
        } else if log.enabled(LogLevel::Error) {
            ffi::LOG_ERROR
        } else {
            ffi::LOG_OFF
        }
    }

    fn finish_open(
        disc: *mut ffi::SbDisc,
        cancel: CancelToken,
        file_backed: bool,
        ctx: *mut ReadCtx,
        log_user: *mut Logger,
    ) -> Self {
        let mut src = ScarletbookSource {
            disc,
            token: Arc::new(TokenCell(Mutex::new(0))),
            cancel: cancel.clone(),
            file_backed,
            ctx,
            log_user,
            slot: 0,
            keep_stored: false,
            audio: ptr::null_mut(),
            raw: ptr::null_mut(),
            pool: ptr::null_mut(),
            progress: ptr::null_mut(),
            policy_set: false,
            verifiable: false,
            nwarn: 0,
            verifier: None,
        };
        let mut token: *mut ffi::SbCancel = ptr::null_mut();
        // SAFETY: `disc` is live; `token` is valid for a write.
        if unsafe { ffi::sb_disc_cancel_token(disc, &mut token) } == ffi::OK && !token.is_null() {
            if let Ok(mut cell) = src.token.0.lock() {
                *cell = token as usize;
            }
            let cell = Arc::clone(&src.token);
            // runs at once if the caller's token is already set
            cancel.on_cancel(move || {
                if let Ok(t) = cell.0.lock() {
                    if *t != 0 {
                        // SAFETY: the pointer is zeroed under this lock before it is freed.
                        unsafe { ffi::sb_cancel_request(*t as *const ffi::SbCancel) };
                    }
                }
            });
        }
        src
    }

    /// Open the image file at `path`.
    pub fn open_file(path: &Path, cancel: CancelToken, log: Logger) -> Result<Self, ReaderError> {
        let cpath = path
            .to_str()
            .and_then(|s| CString::new(s).ok())
            .ok_or_else(|| ReaderError::Source(format!("not a usable path: {}", path.display())))?;
        let level = Self::log_level(&log);
        let log_user = Box::into_raw(Box::new(log));
        let mut disc: *mut ffi::SbDisc = ptr::null_mut();
        // SAFETY: `cpath` is NUL-terminated; `log_user` lives until the disc is freed.
        let st = unsafe {
            ffi::sb_disc_open_file_with_log(cpath.as_ptr(), Some(log_cb), log_user as *mut c_void, level, &mut disc)
        };
        if st < 0 || disc.is_null() {
            // SAFETY: the library keeps no pointer to a failed open's user data.
            drop(unsafe { Box::from_raw(log_user) });
            return Err(fail("opening the image", st));
        }
        Ok(Self::finish_open(disc, cancel, true, ptr::null_mut(), log_user))
    }

    /// Open an image of `image_sectors` sectors read through `source`; `salvage` reads what
    /// can be read of a damaged source (see [`PositionalReader`]).
    pub fn open_sectors<S: SectorSource + Send + 'static>(
        source: S,
        image_sectors: u64,
        salvage: bool,
        cancel: CancelToken,
        log: Logger,
    ) -> Result<Self, ReaderError> {
        let level = Self::log_level(&log);
        let mut reader = PositionalReader::new(source, image_sectors, salvage, cancel.clone(), log.clone());
        let size = reader.len();
        let read: Box<ReadAt> = Box::new(move |off, buf| reader.read_at(off, buf));
        let ctx = Box::into_raw(Box::new(ReadCtx { read: Mutex::new(read) }));
        let log_user = Box::into_raw(Box::new(log));
        let mut disc: *mut ffi::SbDisc = ptr::null_mut();
        // SAFETY: `ctx` and `log_user` live until the disc is freed; the callbacks are `Send`
        // and do not unwind.
        let st = unsafe {
            ffi::sb_disc_open_callbacks_at_with_log(
                read_at_cb,
                size,
                ctx as *mut c_void,
                Some(log_cb),
                log_user as *mut c_void,
                level,
                &mut disc,
            )
        };
        if st < 0 || disc.is_null() {
            // SAFETY: the library keeps no pointer to a failed open's user data.
            unsafe {
                drop(Box::from_raw(ctx));
                drop(Box::from_raw(log_user));
            }
            return Err(if cancel.is_cancelled() { ReaderError::Cancelled } else { fail("opening the image", st) });
        }
        Ok(Self::finish_open(disc, cancel, false, ctx, log_user))
    }

    /// Free the handles of the open range (not the disc).
    fn release_range(&mut self) {
        // SAFETY: each pointer is null or a live handle of this source, freed once.
        unsafe {
            ffi::sb_progress_free(self.progress);
            ffi::sb_track_audio_free(self.audio);
            ffi::sb_raw_frames_free(self.raw);
            ffi::sb_pool_free(self.pool);
        }
        self.progress = ptr::null_mut();
        self.audio = ptr::null_mut();
        self.raw = ptr::null_mut();
        self.pool = ptr::null_mut();
        self.nwarn = 0;
    }

    /// The error of a failed read: a set token is a cancel, whatever the library says of it.
    fn read_error(&self, st: i32) -> ReaderError {
        if self.cancel.is_cancelled() {
            ReaderError::Cancelled
        } else {
            fail("reading the area", st)
        }
    }
}

impl FrameSource for ScarletbookSource {
    fn areas(&mut self) -> Result<Vec<AreaInfo>, ReaderError> {
        let mut di = ffi::SbDiscInfo::default();
        // SAFETY: `disc` is live; `di` is valid for a write.
        let st = unsafe { ffi::sb_disc_info(self.disc, &mut di) };
        if st < 0 {
            return Err(fail("reading the disc", st));
        }
        let mut out = Vec::new();
        for i in 0..di.area_count {
            let mut ai = ffi::SbAreaInfo::default();
            // SAFETY: as above.
            if unsafe { ffi::sb_disc_area(self.disc, i, &mut ai) } == ffi::OK {
                out.push(AreaInfo {
                    slot: ai.slot,
                    toc_lsn: ai.toc_lsn,
                    channel_count: ai.channel_count,
                    playtime_frames: ai.playtime_frames,
                });
            }
        }
        Ok(out)
    }

    fn open_range(&mut self, req: &RangeRequest) -> Result<(), ReaderError> {
        self.release_range();
        self.slot = req.slot;
        self.keep_stored = req.decode && req.keep_stored;
        self.verifiable = false;
        let disc = self.disc;
        match req.policy {
            SeekPolicy::Speculative { min_gap } => {
                let gap = min_gap.unwrap_or(ffi::SEEK_DEFAULT_MIN_GAP);
                // SAFETY: `disc` is live.
                let st = unsafe { ffi::sb_disc_seek_policy_set(disc, req.slot, ffi::SEEK_POLICY_SPECULATIVE, gap) };
                if st < 0 {
                    return Err(fail("setting the seek policy", st));
                }
                self.policy_set = true;
                // With a file the area's seek index is kept so that a clone can check the
                // provisional start while the run reads (a sector source can't be cloned).
                self.verifiable = self.file_backed
                    && unsafe {
                        ffi::sb_disc_seek_index_enable(
                            disc,
                            req.slot,
                            ffi::SEEK_DEFAULT_INTERVAL,
                            ffi::SEEK_DEFAULT_INLINE_BUDGET,
                        )
                    } >= 0;
            }
            SeekPolicy::Exact => {
                if self.policy_set {
                    // SAFETY: `disc` is live.
                    let st = unsafe { ffi::sb_disc_seek_policy_set(disc, req.slot, ffi::SEEK_POLICY_EXACT, 0) };
                    if st < 0 {
                        return Err(fail("setting the seek policy", st));
                    }
                    self.policy_set = false;
                }
            }
        }
        if req.decode {
            // SAFETY: `disc` is live; the out pointers are valid for writes; the handles stored
            // in `self` are freed by `release_range` or `drop`.
            unsafe {
                let st = ffi::sb_range_audio_open(disc, req.slot, req.lo, req.end, &mut self.audio);
                if st < 0 {
                    self.audio = ptr::null_mut();
                    return Err(fail("opening the area's audio", st));
                }
                let threads = req.threads.clamp(1, ffi::MAX_POOL_THREADS) as u32;
                let mut st = ffi::sb_pool_new(threads, &mut self.pool);
                if st < 0 {
                    self.pool = ptr::null_mut();
                } else {
                    st = ffi::sb_track_audio_set_pool(self.audio, self.pool);
                }
                if st >= 0 && self.keep_stored {
                    st = ffi::sb_track_audio_keep_stored(self.audio);
                }
                if st >= 0 {
                    st = ffi::sb_track_audio_progress(self.audio, &mut self.progress);
                }
                if st < 0 {
                    self.progress = ptr::null_mut();
                    return Err(fail("setting up the area's audio", st));
                }
            }
        } else {
            // SAFETY: as above.
            unsafe {
                let mut st = ffi::sb_raw_frames_open(disc, req.slot, req.lo, req.end, &mut self.raw);
                if st < 0 {
                    self.raw = ptr::null_mut();
                } else {
                    st = ffi::sb_raw_frames_progress(self.raw, &mut self.progress);
                    if st < 0 {
                        self.progress = ptr::null_mut();
                    }
                }
                if st < 0 {
                    return Err(fail("opening the area's frames", st));
                }
            }
        }
        Ok(())
    }

    fn read_frame(&mut self, dsd: &mut [u8], stored: &mut [u8]) -> Result<Option<FrameRead>, ReaderError> {
        let scap = stored.len().min(ffi::MAX_FRAME_BYTES);
        let mut fi = ffi::SbFrameInfo::default();
        let mut ri = ffi::SbRawFrameInfo::default();
        // SAFETY: the handles are live and belong to `disc`; the buffers are valid for the
        // capacities passed.
        let st = unsafe {
            if !self.audio.is_null() && self.keep_stored {
                ffi::sb_track_audio_read_with_stored(
                    self.audio,
                    self.disc,
                    dsd.as_mut_ptr(),
                    dsd.len(),
                    &mut fi,
                    stored.as_mut_ptr(),
                    scap,
                    &mut ri,
                    0,
                )
            } else if !self.audio.is_null() {
                ffi::sb_track_audio_read(self.audio, self.disc, dsd.as_mut_ptr(), dsd.len(), &mut fi)
            } else if !self.raw.is_null() {
                ffi::sb_raw_frames_read(self.raw, self.disc, stored.as_mut_ptr(), scap, &mut ri)
            } else {
                return Err(ReaderError::Source("no range is open".to_string()));
            }
        };
        if st == ffi::END {
            return Ok(None);
        }
        if st < 0 {
            return Err(self.read_error(st));
        }
        let kind_of = |k: u32| match k {
            ffi::FRAME_KIND_DST => FrameKind::Dst,
            ffi::FRAME_KIND_MISSING => FrameKind::Missing,
            _ => FrameKind::Dsd,
        };
        if !self.audio.is_null() {
            let status = match fi.status {
                ffi::FRAME_STATUS_DSD => FrameStatus::Dsd,
                ffi::FRAME_STATUS_DECODED => FrameStatus::Decoded,
                ffi::FRAME_STATUS_MISSING => FrameStatus::Missing,
                ffi::FRAME_STATUS_INVALID => FrameStatus::Invalid,
                other => return Err(ReaderError::Source(format!("unknown frame status {other}"))),
            };
            let (kind, stored_len) = if self.keep_stored {
                (kind_of(ri.kind), ri.size as usize)
            } else {
                (if status == FrameStatus::Missing { FrameKind::Missing } else { FrameKind::Dsd }, 0)
            };
            Ok(Some(FrameRead { number: fi.number, status, kind, stored_len, dst_rule: fi.dst_rule }))
        } else {
            let kind = kind_of(ri.kind);
            let status = if kind == FrameKind::Missing { FrameStatus::Missing } else { FrameStatus::Decoded };
            Ok(Some(FrameRead { number: ri.number, status, kind, stored_len: ri.size as usize, dst_rule: 0 }))
        }
    }

    fn speculation(&mut self) -> Option<Speculation> {
        let mut sp = ffi::SbSpeculation::default();
        // SAFETY: the handle is live; `sp` is valid for a write.
        let st = unsafe {
            if !self.audio.is_null() {
                ffi::sb_track_audio_speculation(self.audio, &mut sp)
            } else if !self.raw.is_null() {
                ffi::sb_raw_frames_speculation(self.raw, &mut sp)
            } else {
                return None;
            }
        };
        (st == ffi::OK).then(|| speculation_of(&sp))
    }

    fn start_verify(&mut self) -> bool {
        if !self.verifiable || self.verifier.is_some() {
            return false;
        }
        let mut clone: *mut ffi::SbDisc = ptr::null_mut();
        // SAFETY: `disc` is live; `clone` is valid for a write.
        if unsafe { ffi::sb_disc_clone(self.disc, &mut clone) } != ffi::OK || clone.is_null() {
            return false;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let slot = self.slot;
        let handle = SendPtr(clone);
        let spawned = std::thread::Builder::new().name("scarletbook-verify".into()).spawn(move || {
            let handle = handle;
            let clone = handle.0;
            let mut complete: u8 = 0;
            while !flag.load(Ordering::SeqCst) && complete == 0 {
                // SAFETY: the clone is this thread's alone until it is freed below.
                if unsafe { ffi::sb_disc_seek_verify(clone, slot, VERIFY_STEP as u64, &mut complete) } < 0 {
                    break;
                }
            }
            // SAFETY: freed once, by the thread that used it.
            unsafe { ffi::sb_disc_free(clone) };
        });
        match spawned {
            Ok(thread) => {
                self.verifier = Some(Verifier { stop, thread });
                true
            }
            Err(_) => {
                // SAFETY: the closure never ran, so the clone is still ours (it was moved into
                // the failed spawn and dropped without a free: free it by the pointer we kept).
                unsafe { ffi::sb_disc_free(clone) };
                false
            }
        }
    }

    fn stop_verify(&mut self) {
        if let Some(v) = self.verifier.take() {
            v.stop.store(true, Ordering::SeqCst);
            let _ = v.thread.join();
        }
    }

    fn seek_events(&mut self) -> Vec<Speculation> {
        let mut out = Vec::new();
        loop {
            let mut sp = ffi::SbSpeculation::default();
            // SAFETY: `disc` is live; `sp` is valid for a write.
            if unsafe { ffi::sb_disc_seek_event_next(self.disc, self.slot, &mut sp) } != ffi::OK {
                break;
            }
            out.push(speculation_of(&sp));
        }
        out
    }

    fn progress(&mut self) -> Option<(u64, u64)> {
        if self.progress.is_null() {
            return None;
        }
        let (mut done, mut expected) = (0u64, 0u64);
        // SAFETY: the handle is live; the out pointers are valid for writes.
        let st = unsafe { ffi::sb_progress_get(self.progress, &mut done, &mut expected) };
        (st == ffi::OK).then_some((done, expected))
    }

    fn take_malformed(&mut self) -> Vec<MalformedSector> {
        let mut out = Vec::new();
        loop {
            let mut w = ffi::SbWarning { lsn: 0, slot: 0, track: 0, code: ptr::null() };
            // SAFETY: the handle is live; `w` is valid for a write.
            let st = unsafe {
                if !self.audio.is_null() {
                    ffi::sb_track_audio_warning(self.audio, self.nwarn, &mut w)
                } else if !self.raw.is_null() {
                    ffi::sb_raw_frames_warning(self.raw, self.nwarn, &mut w)
                } else {
                    break;
                }
            };
            if st != ffi::OK {
                break;
            }
            out.push(MalformedSector { lsn: w.lsn, code: text(w.code) });
            self.nwarn += 1;
        }
        out
    }
}

impl Drop for ScarletbookSource {
    fn drop(&mut self) {
        self.stop_verify();
        if let Ok(mut t) = self.token.0.lock() {
            if *t != 0 {
                // SAFETY: freed once; the hook sees zero from now on.
                unsafe { ffi::sb_cancel_free(*t as *mut ffi::SbCancel) };
                *t = 0;
            }
        }
        self.release_range();
        // SAFETY: the disc is freed first, then the user data its callbacks used.
        unsafe {
            ffi::sb_disc_free(self.disc);
            if !self.ctx.is_null() {
                drop(Box::from_raw(self.ctx));
            }
            drop(Box::from_raw(self.log_user));
        }
    }
}
