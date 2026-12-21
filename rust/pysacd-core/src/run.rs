//! The area run API, back half: [`area_run`] takes a [`Plan`](crate::area::Plan), a frame
//! source and the outputs, and runs the pipeline of `sacdconv_area_run` in `csrc/sacdconv.c`:
//! the reader ([`AreaReader`]) stages batches, the workers convert DSD to PCM where an output
//! carries PCM, and the calling thread writes the batches to the outputs in order
//! ([`OutputWriter`]).
//!
//! The DSD-to-PCM converter is a trait ([`PcmConverter`]) so that this module needs no native
//! library; `area_run` makes one per worker through [`RunSpec::make_converter`].

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::area::Plan;
use crate::engine::{self, Config, ProgressFn, RunError};
use crate::reader::{self, AreaReader, AreaReport, FrameSource, ReadConfig, ReaderError};
use crate::writers::{self, AreaInfo, Counters, OutFormat, OutputSpec, OutputWriter, WriteError};

/// Converts the DSD of one batch to PCM (one converter per worker thread).
pub trait PcmConverter {
    /// `dsd` holds `pre + n + post` frames; write the PCM of the `n` core frames to `out`
    /// (`n * opf * channels` samples). The context frames let the filter see its neighbours.
    /// `tc0` is the timecode of the first core frame (the filter of `pysacd` depends on it).
    /// Returns the number of samples clipped to 24 bits.
    fn convert(&mut self, dsd: &[u8], tc0: u32, pre: usize, n: usize, post: usize, out: &mut [i32])
        -> Result<u64, String>;
}

/// Makes a worker's converter.
pub type MakeConverter<'a> = &'a (dyn Fn() -> Result<Box<dyn PcmConverter>, String> + Sync);

/// Why a run failed.
#[derive(Debug)]
pub enum RunFailure {
    Read(ReaderError),
    Write(WriteError),
    /// The PCM converter failed at the batch starting at frame `tc0` (or could not be made, 0).
    Convert { tc0: u32, message: String },
    Cancelled,
    Panicked(String),
    Spawn(String),
}

impl fmt::Display for RunFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunFailure::Read(e) => write!(f, "{e}"),
            RunFailure::Write(e) => write!(f, "{e}"),
            RunFailure::Convert { tc0, message } => write!(f, "PCM conversion failed at frame {tc0}: {message}"),
            RunFailure::Cancelled => f.write_str("cancelled"),
            RunFailure::Panicked(m) => write!(f, "internal error: {m}"),
            RunFailure::Spawn(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for RunFailure {}

/// The reader's and workers' error type inside the pipeline.
#[derive(Debug)]
enum Inner {
    Read(ReaderError),
    Write(WriteError),
    Convert { tc0: u32, message: String },
}

/// What one output ended with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputResult {
    pub frames_written: u32,
    pub frames_missing: u32,
    pub dst_errors: u32,
    pub data_bytes: u64,
    pub samples: u64,
    pub dst_offsets: Vec<u64>,
    pub dst_lengths: Vec<u32>,
    pub dst_count: usize,
}

/// What a finished run reports.
#[derive(Debug)]
pub struct RunReport {
    pub area: AreaReport,
    pub counters: Counters,
    /// Samples clipped to 24 bits over the whole run (`pcm_clipped`).
    pub pcm_clipped: u64,
    /// One per output, in the order of [`RunSpec::outputs`].
    pub outputs: Vec<OutputResult>,
}

/// Everything a run needs besides the frame source.
pub struct RunSpec<'a> {
    pub plan: Plan,
    /// Reader settings; `need_*`, `threads` and `outputs` are overwritten from the plan and
    /// `outputs` below so the two cannot disagree.
    pub read: ReadConfig,
    pub outputs: Vec<OutputSpec>,
    pub area: AreaInfo,
    /// Set from outside to stop the run (the reader's own token is `read.cancel`).
    pub cancel: &'a AtomicBool,
    pub progress: Option<ProgressFn<'a>>,
    /// Needed when the plan has PCM.
    pub make_converter: Option<MakeConverter<'a>>,
}

struct Slot {
    batch: Option<reader::Batch>,
    pcm: Vec<i32>,
}

fn to_reader_format(f: OutFormat) -> reader::OutFormat {
    match f {
        OutFormat::Dsf => reader::OutFormat::Dsf,
        OutFormat::Flac => reader::OutFormat::Flac,
        OutFormat::Wav => reader::OutFormat::Wav,
        OutFormat::DffDsd => reader::OutFormat::DffDsd,
        OutFormat::DffDst => reader::OutFormat::DffDst,
    }
}

/// Run the plan: read `src`, convert, write every output. Outputs left open by a failure or a
/// cancel are closed (their files are incomplete).
pub fn area_run<S: FrameSource + Send>(src: &mut S, spec: RunSpec<'_>) -> Result<RunReport, RunFailure> {
    let RunSpec { plan, mut read, outputs, area, cancel, progress, make_converter } = spec;
    if plan.want_pcm && make_converter.is_none() {
        return Err(RunFailure::Convert { tc0: 0, message: "no PCM converter given".into() });
    }
    read.need_lo = plan.need_lo;
    read.need_hi = plan.need_hi;
    read.need_decode = plan.need_decode;
    read.need_stored = plan.need_stored;
    read.channels = plan.channels;
    read.threads = plan.workers;
    read.outputs = outputs
        .iter()
        .map(|o| reader::OutputRange {
            format: to_reader_format(o.format),
            tc_start: o.tc_start,
            tc_end: o.tc_end,
            head_frame: o.head_frame,
        })
        .collect();
    let area_reader = AreaReader::new(read);

    let mut writers: Vec<OutputWriter> = outputs.into_iter().map(|o| OutputWriter::new(o, area)).collect();
    let mut counters = Counters::default();
    let pcm_clipped = AtomicU64::new(0);
    let per_frame_pcm = area.opf * area.channels;
    let cfg = Config { threads: plan.workers, ncpus: plan.workers, total: plan.frames_total, cancel, progress };
    let mut report: Option<AreaReport> = None;

    let result = {
        let report_slot = &mut report;
        let src = &mut *src;
        engine::run::<Slot, Inner, Option<Box<dyn PcmConverter>>>(
            &cfg,
            || Slot { batch: None, pcm: Vec::new() },
            |feed| {
                let mut sink = |rb: reader::Batch| -> Result<(), ReaderError> {
                    let mut slot = feed.take().ok_or(ReaderError::Cancelled)?;
                    slot.batch = Some(rb);
                    feed.submit(slot);
                    Ok(())
                };
                let r = area_reader.run(src, &mut sink).map_err(Inner::Read)?;
                *report_slot = Some(r);
                Ok(())
            },
            || match (plan.want_pcm, make_converter) {
                (true, Some(m)) => m().map(Some).map_err(|message| Inner::Convert { tc0: 0, message }),
                _ => Ok(None),
            },
            |conv, slot| {
                let b = slot.batch.as_ref().expect("a submitted slot has a batch");
                if let (true, Some(c)) = (b.need_pcm, conv.as_mut()) {
                    slot.pcm.clear();
                    slot.pcm.resize(b.n * per_frame_pcm, 0);
                    let clipped = c
                        .convert(&b.dsd, b.tc0, b.pre, b.n, b.post, &mut slot.pcm)
                        .map_err(|message| Inner::Convert { tc0: b.tc0, message })?;
                    pcm_clipped.fetch_add(clipped, Ordering::Relaxed);
                }
                Ok(())
            },
            |slot| {
                let b = slot.batch.take().expect("a done slot has a batch");
                let wb = writers::Batch {
                    tc0: b.tc0,
                    pre: b.pre,
                    n: b.n,
                    post: b.post,
                    dsd: &b.dsd,
                    raw: &b.raw,
                    off: &b.off,
                    len: &b.len,
                    missing: &b.missing,
                    bad: &b.bad,
                    pcm: &slot.pcm,
                };
                for w in writers.iter_mut().filter(|w| !w.is_closed()) {
                    w.write_batch(&wb, &mut counters).map_err(Inner::Write)?;
                }
                Ok(b.n as u64)
            },
        )
    };

    if result.is_err() {
        for w in writers.iter_mut() {
            // the run's own error is the one worth reporting
            let _ = w.abandon();
        }
    }
    match result {
        Ok(()) => {}
        Err(RunError::Failed(Inner::Read(ReaderError::Cancelled))) | Err(RunError::Cancelled) => {
            return Err(RunFailure::Cancelled)
        }
        Err(RunError::Failed(Inner::Read(e))) => return Err(RunFailure::Read(e)),
        Err(RunError::Failed(Inner::Write(e))) => return Err(RunFailure::Write(e)),
        Err(RunError::Failed(Inner::Convert { tc0, message })) => return Err(RunFailure::Convert { tc0, message }),
        Err(RunError::Panicked(m)) => return Err(RunFailure::Panicked(m)),
        Err(RunError::Spawn(m)) => return Err(RunFailure::Spawn(m)),
    }
    let area_report = report.ok_or_else(|| RunFailure::Panicked("the reader ended without a report".into()))?;
    let outputs = writers
        .into_iter()
        .map(|w| OutputResult {
            frames_written: w.frames_written,
            frames_missing: w.frames_missing,
            dst_errors: w.dst_errors,
            data_bytes: w.data_bytes,
            samples: w.samples,
            dst_offsets: w.dst_offsets,
            dst_lengths: w.dst_lengths,
            dst_count: w.dst_count,
        })
        .collect();
    Ok(RunReport { area: area_report, counters, pcm_clipped: pcm_clipped.into_inner(), outputs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::{
        AreaInfo as SbArea, CancelToken, FrameKind, FrameRead, FrameStatus, Logger, RangeRequest, Speculation,
        DSD_CHANNEL_BYTES,
    };

    /// A source of `playtime` frames whose bytes are the frame number.
    struct Mock {
        next: u32,
        end: u32,
        playtime: u32,
    }

    impl FrameSource for Mock {
        fn areas(&mut self) -> Result<Vec<SbArea>, ReaderError> {
            Ok(vec![SbArea { slot: 0, toc_lsn: 510, channel_count: 2, playtime_frames: self.playtime }])
        }
        fn open_range(&mut self, req: &RangeRequest) -> Result<(), ReaderError> {
            self.next = req.lo;
            self.end = req.end;
            Ok(())
        }
        fn read_frame(&mut self, dsd: &mut [u8], _stored: &mut [u8]) -> Result<Option<FrameRead>, ReaderError> {
            if self.next >= self.end {
                return Ok(None);
            }
            dsd.fill(self.next as u8);
            let number = self.next;
            self.next += 1;
            Ok(Some(FrameRead { number, status: FrameStatus::Decoded, kind: FrameKind::Dsd, stored_len: 0, dst_rule: 0 }))
        }
        fn speculation(&mut self) -> Option<Speculation> {
            None
        }
    }

    fn read_cfg() -> ReadConfig {
        ReadConfig {
            toc_lsn: 510,
            channels: 2,
            need_lo: 0,
            need_hi: 0,
            need_decode: true,
            need_stored: false,
            exact: true,
            has_sector_source: false,
            seek_min_gap: None,
            threads: 0,
            ncpus: 2,
            check_frame: None,
            outputs: Vec::new(),
            gaps_cap: 16,
            cancel: CancelToken::new(),
            log: Logger::off(),
        }
    }

    fn plan(hi: u32) -> Plan {
        Plan {
            channels: 2,
            frame_bytes: 2 * DSD_CHANNEL_BYTES,
            need_lo: 0,
            need_hi: hi,
            want_pcm: false,
            pcm_rate: 0,
            need_stored: false,
            need_decode: true,
            frames_total: u64::from(hi),
            workers: 2,
            workers_capped: false,
        }
    }

    fn spec(path: std::path::PathBuf, end: u32, cancel: &AtomicBool) -> RunSpec<'_> {
        RunSpec {
            plan: plan(end),
            read: read_cfg(),
            outputs: vec![OutputSpec {
                path,
                format: OutFormat::DffDsd,
                tc_start: 0,
                tc_end: end,
                head_frame: None,
                header: b"HDR".to_vec(),
                footer: Vec::new(),
                dst_cap: 0,
                layout: None,
                flac: None,
            }],
            area: AreaInfo { channels: 2, frame_bytes: 2 * DSD_CHANNEL_BYTES, opf: 1176, pcm_rate: 88_200 },
            cancel,
            progress: None,
            make_converter: None,
        }
    }

    #[test]
    fn writes_dsdiff_frames_in_order() {
        let dir = std::env::temp_dir().join(format!("pysacd-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.dff");
        let cancel = AtomicBool::new(false);
        let mut src = Mock { next: 0, end: 0, playtime: 100 };
        let r = area_run(&mut src, spec(path.clone(), 70, &cancel)).unwrap();
        assert_eq!(r.outputs[0].frames_written, 70);
        assert_eq!(r.counters.audio_written, 70);
        let bytes = std::fs::read(&path).unwrap();
        let fb = 2 * DSD_CHANNEL_BYTES;
        assert_eq!(&bytes[..3], b"HDR");
        assert_eq!(bytes.len(), 3 + 70 * fb);
        for f in [0usize, 31, 32, 33, 69] {
            assert_eq!(bytes[3 + f * fb], f as u8, "frame {f}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pcm_without_converter_is_refused() {
        let cancel = AtomicBool::new(false);
        let mut s = spec("x".into(), 10, &cancel);
        s.plan.want_pcm = true;
        let mut src = Mock { next: 0, end: 0, playtime: 100 };
        assert!(matches!(area_run(&mut src, s), Err(RunFailure::Convert { .. })));
    }
}
