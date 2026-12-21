//! Copying a disc (or the ranges of it that are wanted) into a local plain ISO file.

use crate::client::{CancelToken, Disc, Options};
use crate::error::RemoteError;
use crate::logging::{log, Level};
use crate::{MAX_BLOCK, MAX_DISC_SECTORS, SECTOR_SIZE};
use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Where a copy is, for the progress callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Connecting and reading the table of contents.
    Connecting,
    /// Copying sectors.
    Copying,
    /// Reconnecting after a dropped connection.
    Reconnecting,
    /// The copy is complete and in place.
    Done,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Connecting => "connecting",
            Stage::Copying => "copying",
            Stage::Reconnecting => "reconnecting",
            Stage::Done => "done",
        }
    }
}

/// An audio area as the table of contents (parsed elsewhere) describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Area {
    pub kind: String,
    pub toc_start: i64,
    pub track_start: i64,
    pub track_end: i64,
}

/// LSN ranges `[start, end)` to fetch so that the areas `wanted` accepts can be converted locally:
/// everything except the audio of areas that are not wanted. `wanted = None` means the whole disc.
pub fn needed_ranges(
    areas: &[Area],
    total_sectors: i64,
    wanted: Option<&dyn Fn(&Area) -> bool>,
) -> Result<Vec<(u64, u64)>, RemoteError> {
    if !(0 < total_sectors && total_sectors <= MAX_DISC_SECTORS) {
        log(Level::Error, &format!("implausible disc size {total_sectors} sectors"));
        return Err(RemoteError::MalformedToc(format!("implausible disc size {total_sectors} sectors")));
    }
    for a in areas {
        // The TOC came over the network: reject areas outside the disc.
        if !(0 <= a.toc_start && a.toc_start < total_sectors && 0 <= a.track_start && a.track_start <= a.track_end && a.track_end < total_sectors) {
            log(Level::Error, &format!("malformed TOC: {} area at LSN {}..{} outside a disc of {total_sectors} sectors", a.kind, a.track_start, a.track_end));
            return Err(RemoteError::MalformedToc(format!(
                "malformed TOC: {} area at LSN {}..{} (TOC at {}) lies outside a disc of {total_sectors} sectors",
                a.kind, a.track_start, a.track_end, a.toc_start
            )));
        }
    }
    let total = total_sectors as u64;
    let Some(wanted) = wanted else { return Ok(vec![(0, total)]) };
    let mut skip: Vec<(u64, u64)> = areas
        .iter()
        .filter(|a| !wanted(a))
        .map(|a| (a.track_start as u64, a.track_end as u64 + 1))
        .collect();
    skip.sort();
    let (mut out, mut pos) = (Vec::new(), 0u64);
    for (s, e) in skip {
        if s > pos {
            out.push((pos, s));
        }
        pos = pos.max(e);
    }
    if pos < total {
        out.push((pos, total));
    }
    Ok(out)
}

/// Settings of [`fetch`].
pub struct FetchOptions {
    pub connection: Options,
    /// Reconnects in a row before giving up.
    pub retries: u32,
    /// Wait before the n-th reconnect: `backoff * 2^(n-1)`, at most 10 s.
    pub backoff: Duration,
    /// Sectors per request.
    pub chunk: u64,
    /// The copy must average this many bytes/s after `grace` ...
    pub min_rate: f64,
    pub grace: Duration,
}

/// `PYSACD_PS3_MIN_KIBPS` (1 to 1048576 KiB/s) or the default of 256 KiB/s.
pub fn min_fetch_rate(value: Option<&str>) -> f64 {
    let default = 256.0 * 1024.0;
    match value.and_then(|v| v.trim().parse::<f64>().ok()) {
        Some(kib) if (1.0..=(1u64 << 20) as f64).contains(&kib) => kib * 1024.0,
        _ => default,
    }
}

impl Default for FetchOptions {
    fn default() -> Self {
        FetchOptions {
            connection: Options::default(),
            retries: 3,
            backoff: Duration::from_secs(1),
            chunk: MAX_BLOCK * 4,
            min_rate: min_fetch_rate(std::env::var("PYSACD_PS3_MIN_KIBPS").ok().as_deref()),
            grace: Duration::from_secs(300),
        }
    }
}

fn sleep_cancellable(total: Duration, cancel: &CancelToken) -> Result<(), RemoteError> {
    let end = Instant::now() + total;
    loop {
        if cancel.is_cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

fn temp_name(path: &Path) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(format!(".{}-{nanos:x}.part", std::process::id()));
    path.with_file_name(name)
}

/// Copy sectors from a SACD Ripper server into a local plain (2048-byte) ISO file.
///
/// `ranges` (`None` = whole disc) are `[start, end)` sector ranges; sectors outside them stay holes.
/// A dropped connection is reopened and the copy resumes where it stopped, up to `retries` times in
/// a row. `progress(done, total, stage)` counts sectors and is called after each reply. The file is
/// written under a temporary name and moved into place at the end; it is removed on any failure.
/// Returns the disc size in sectors.
pub fn fetch(
    host: &str,
    port: u16,
    path: &Path,
    ranges: Option<&[(u64, u64)]>,
    opts: &FetchOptions,
    progress: &mut dyn FnMut(u64, u64, Stage),
) -> Result<u64, RemoteError> {
    let cancel = &opts.connection.cancel;
    progress(0, 0, Stage::Connecting);
    let mut disc = Disc::open(host, port, opts.connection.clone())?;
    let total = disc.sectors;
    // Size plus the master TOC: another pressing of the same album can share the size.
    let ident = (total, disc.master_toc.clone());
    let whole = [(0, total)];
    let asked = ranges.filter(|r| !r.is_empty()).unwrap_or(&whole);
    let ranges: Vec<(u64, u64)> = asked.iter().map(|&(s, e)| (s, e.min(total))).filter(|&(s, e)| e > s).collect();
    if ranges != asked {
        log(Level::Warning, &format!("fetch ranges clamped to the disc's {total} sectors: {asked:?} -> {ranges:?}"));
    }
    let todo: u64 = ranges.iter().map(|(s, e)| e - s).sum();
    let (mut done, mut failures) = (0u64, 0u32);
    let started = Instant::now();
    let deadline = started + opts.grace + Duration::from_secs_f64(todo as f64 * SECTOR_SIZE as f64 / opts.min_rate);
    let tmp = temp_name(path);
    let result = (|| -> Result<(), RemoteError> {
        let mut out = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        out.set_len(total * SECTOR_SIZE as u64)?;
        progress(0, todo, Stage::Copying);
        for &(start, end) in &ranges {
            let mut lsn = start;
            while lsn < end {
                if cancel.is_cancelled() {
                    return Err(RemoteError::Cancelled);
                }
                if Instant::now() > deadline {
                    // outside the retry: a slow server is not retried
                    let elapsed = started.elapsed().as_secs_f64().max(1e-6);
                    log(Level::Error, &format!("copy too slow: {done} of {todo} sectors in {elapsed:.0} s (at least {:.0} kB/s needed)", opts.min_rate / 1e3));
                    return Err(RemoteError::TooSlow { done, todo, elapsed_secs: elapsed as u64 });
                }
                let n = opts.chunk.min(end - lsn);
                match disc.client.read_some(lsn, n) {
                    Ok(data) => {
                        failures = 0;
                        out.seek(SeekFrom::Start(lsn * SECTOR_SIZE as u64))?;
                        out.write_all(&data)?;
                        let got = (data.len() / SECTOR_SIZE) as u64;
                        lsn += got;
                        done += got;
                        progress(done, todo, Stage::Copying);
                    }
                    Err(e) if e.is_retryable() => {
                        failures += 1;
                        if failures > opts.retries {
                            return Err(e);
                        }
                        disc.close();
                        progress(done, todo, Stage::Reconnecting);
                        let wait = opts.backoff.mul_f64(2f64.powi(failures as i32 - 1)).min(Duration::from_secs(10));
                        sleep_cancellable(wait, cancel)?;
                        disc = Disc::open(host, port, opts.connection.clone())?;
                        if (disc.sectors, &disc.master_toc) != (ident.0, &ident.1) {
                            // a different disc: don't splice it into this one
                            log(Level::Error, &format!("the disc changed on reconnect (size {total} -> {} sectors, or a different master TOC)", disc.sectors));
                            return Err(RemoteError::DiscChanged);
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        out.flush()?;
        drop(out);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    disc.close();
    match result {
        Ok(()) => {
            progress(done, todo, Stage::Done);
            Ok(total)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}
