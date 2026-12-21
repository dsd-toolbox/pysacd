//! The area run API, front half: the request, its checks and the plan, ported from the start of
//! `sacdconv_area_run` in `csrc/sacdconv.c`.
//!
//! [`plan`] takes what a caller asks for (the area's facts, the outputs' ranges and formats, the
//! PCM settings and the thread count) and returns either a [`Plan`] (the frame range the reader
//! must stage, which conversions the workers do, the worker count) or a typed [`AreaError`]. It
//! starts nothing and touches no file, so every refusal of the C engine is testable here. The
//! reader ([`crate::engine`] on the feed side) and the writers ([`crate::writers`]) run the plan.
//!
//! The messages of [`AreaError`] are the C engine's, word for word, because callers and tests
//! match on them.

use std::fmt;

use crate::writers::OutFormat;

/// Bytes of one sector.
pub const LSN_SIZE: usize = 2048;
/// Most channels an SACD area holds.
pub const MAX_CHANNELS_SACD: usize = 6;
/// Most frames one sector can start (`MAX_FRAMES_PER_SECTOR` in the C engine).
pub const MAX_FRAMES_PER_SECTOR: u64 = 7;
/// How many times one format may cover the image (`RUN_COVERS`; pysacd's tools ask for two).
pub const RUN_COVERS: u64 = 2;
/// The PCM rates the converter delivers.
pub const PCM_RATES: [u32; 2] = [88_200, 176_400];

/// The most worker threads a run uses. Same value as `engine::MAX_WORKERS` (PR 1466); switch to
/// it and to `engine::worker_count` once that module is on master.
pub const MAX_WORKERS: usize = 256;

/// The output formats, as the C engine numbers them (`OUT_DSF` is 0).
pub const OUT_FORMATS: usize = 5;

/// The index of a format in [`OUT_FORMATS`]-sized tables, the same as the C engine's number.
pub fn format_index(f: OutFormat) -> usize {
    match f {
        OutFormat::Dsf => 0,
        OutFormat::Flac => 1,
        OutFormat::Wav => 2,
        OutFormat::DffDsd => 3,
        OutFormat::DffDst => 4,
    }
}

/// The format for a C engine number, if there is one.
pub fn format_from_index(n: i64) -> Option<OutFormat> {
    Some(match n {
        0 => OutFormat::Dsf,
        1 => OutFormat::Flac,
        2 => OutFormat::Wav,
        3 => OutFormat::DffDsd,
        4 => OutFormat::DffDst,
        _ => return None,
    })
}

/// Facts about the sector source of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    /// A caller-supplied sector source (a disc on a network server) instead of a file path.
    pub has_read_fn: bool,
    pub sector_size: usize,
    pub data_offset: usize,
}

/// One output, as the planner needs to see it.
#[derive(Clone, Debug)]
pub struct OutputRange {
    /// Shown in errors.
    pub path: String,
    pub format: OutFormat,
    pub tc_start: u32,
    pub tc_end: u32,
    /// `-z`: a frame before `tc_start` whose bytes the file carries in.
    pub head_frame: Option<u32>,
}

/// What a run is asked to do.
#[derive(Clone, Debug)]
pub struct Request {
    pub source: Source,
    pub channels: usize,
    /// Sectors in the image (bounds the frames the outputs may ask for).
    pub image_sectors: u64,
    /// 0 when no PCM output is wanted.
    pub pcm_rate: u32,
    /// Worker threads wanted (0: one per CPU).
    pub threads: usize,
    pub ncpus: usize,
    /// The caller's build has a FLAC encoder.
    pub has_flac: bool,
    pub outputs: Vec<OutputRange>,
}

/// What the run has to do, once the request is accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub channels: usize,
    /// Bytes of one frame over all channels.
    pub frame_bytes: usize,
    /// First frame the reader stages (including a `-z` head frame).
    pub need_lo: u32,
    /// One past the last frame any output needs.
    pub need_hi: u32,
    /// Some output carries PCM (FLAC or WAV): the workers run the converter.
    pub want_pcm: bool,
    /// The PCM rate to run at, 0 when no output carries PCM.
    pub pcm_rate: u32,
    /// Some output needs the stored (DST) frames.
    pub need_stored: bool,
    /// Some output needs decoded DSD frames.
    pub need_decode: bool,
    /// The total the progress reports are measured against (`frames_total`).
    pub frames_total: u64,
    /// Worker threads to start.
    pub workers: usize,
    /// The thread request was above the cap and was lowered (the caller logs a warning).
    pub workers_capped: bool,
}

/// Why a request was refused. `Display` is the C engine's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AreaError {
    SectorSource,
    Channels(usize),
    EmptyRange(String),
    TooManyFrames { cap: u64, covers: u64, sectors: u64 },
    NoFlac,
    PcmRate,
}

impl fmt::Display for AreaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AreaError::SectorSource => f.write_str("a sector source must deliver plain 2048-byte sectors"),
            AreaError::Channels(n) => write!(f, "unsupported channel count {n}"),
            AreaError::EmptyRange(p) => write!(f, "{p}: empty range"),
            AreaError::TooManyFrames { cap, covers, sectors } => write!(
                f,
                "the outputs need more than {cap} frames in one format, more than {covers} times what the image's {sectors} sectors could hold"
            ),
            AreaError::NoFlac => f.write_str("built without libFLAC (install flac-devel and rebuild)"),
            AreaError::PcmRate => f.write_str("PCM rate must be 88200 or 176400"),
        }
    }
}

impl std::error::Error for AreaError {}

/// Check a request in the order the C engine does and return the plan.
pub fn plan(req: &Request) -> Result<Plan, AreaError> {
    if req.source.has_read_fn && (req.source.sector_size != LSN_SIZE || req.source.data_offset != 0) {
        return Err(AreaError::SectorSource);
    }
    if req.channels < 1 || req.channels > MAX_CHANNELS_SACD {
        return Err(AreaError::Channels(req.channels));
    }
    let run_cap = RUN_COVERS * MAX_FRAMES_PER_SECTOR * req.image_sectors;
    let mut per_format = [0u64; OUT_FORMATS];
    let mut need_lo = u32::MAX;
    let mut need_hi = 0u32;
    let mut want_pcm = false;
    let mut need_stored = false;
    let mut need_decode = false;
    for o in &req.outputs {
        if o.tc_end <= o.tc_start {
            return Err(AreaError::EmptyRange(o.path.clone()));
        }
        let slot = &mut per_format[format_index(o.format)];
        *slot += u64::from(o.tc_end - o.tc_start);
        if *slot > run_cap {
            return Err(AreaError::TooManyFrames { cap: run_cap, covers: RUN_COVERS, sectors: req.image_sectors });
        }
        let lo = match o.head_frame {
            Some(h) if h < o.tc_start => h,
            _ => o.tc_start,
        };
        need_lo = need_lo.min(lo);
        need_hi = need_hi.max(o.tc_end);
        if matches!(o.format, OutFormat::Flac | OutFormat::Wav) {
            want_pcm = true;
        }
        if o.format == OutFormat::DffDst {
            need_stored = true;
        } else {
            need_decode = true;
        }
        if o.format == OutFormat::Flac && !req.has_flac {
            return Err(AreaError::NoFlac);
        }
    }
    if want_pcm && !PCM_RATES.contains(&req.pcm_rate) {
        return Err(AreaError::PcmRate);
    }
    if req.outputs.is_empty() {
        need_lo = 0;
        need_hi = 0;
    }
    let n = if req.threads > 0 { req.threads } else { req.ncpus }.max(1);
    let (workers, workers_capped) = if n > MAX_WORKERS { (MAX_WORKERS, true) } else { (n, false) };
    Ok(Plan {
        channels: req.channels,
        frame_bytes: req.channels * crate::writers::FRAME_BYTES_PER_CH,
        need_lo,
        need_hi,
        want_pcm,
        pcm_rate: if want_pcm { req.pcm_rate } else { 0 },
        need_stored,
        need_decode,
        frames_total: u64::from(need_hi - need_lo),
        workers,
        workers_capped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(path: &str, format: OutFormat, s: u32, e: u32) -> OutputRange {
        OutputRange { path: path.into(), format, tc_start: s, tc_end: e, head_frame: None }
    }

    fn req(outputs: Vec<OutputRange>) -> Request {
        Request {
            source: Source { has_read_fn: false, sector_size: LSN_SIZE, data_offset: 0 },
            channels: 2,
            image_sectors: 1000,
            pcm_rate: 0,
            threads: 0,
            ncpus: 4,
            has_flac: true,
            outputs,
        }
    }

    #[test]
    fn format_numbers_match_the_c_engine() {
        for n in 0..OUT_FORMATS as i64 {
            assert_eq!(format_index(format_from_index(n).unwrap()), n as usize);
        }
        assert!(format_from_index(5).is_none());
        assert!(format_from_index(-1).is_none());
    }

    #[test]
    fn plain_dsf_run() {
        let p = plan(&req(vec![out("a.dsf", OutFormat::Dsf, 10, 110)])).unwrap();
        assert_eq!((p.need_lo, p.need_hi, p.frames_total), (10, 110, 100));
        assert!(p.need_decode && !p.need_stored && !p.want_pcm);
        assert_eq!(p.pcm_rate, 0);
        assert_eq!(p.frame_bytes, 2 * 4704);
        assert_eq!(p.workers, 4);
        assert!(!p.workers_capped);
    }

    #[test]
    fn head_frame_widens_the_range_only_when_before_the_start() {
        let mut o = out("a.dsf", OutFormat::Dsf, 10, 20);
        o.head_frame = Some(9);
        assert_eq!(plan(&req(vec![o.clone()])).unwrap().need_lo, 9);
        o.head_frame = Some(10);
        assert_eq!(plan(&req(vec![o.clone()])).unwrap().need_lo, 10);
        o.head_frame = Some(15);
        assert_eq!(plan(&req(vec![o])).unwrap().need_lo, 10);
    }

    #[test]
    fn several_outputs_span_their_union() {
        let p = plan(&req(vec![out("a.dsf", OutFormat::Dsf, 50, 60), out("b.dff", OutFormat::DffDst, 5, 30)])).unwrap();
        assert_eq!((p.need_lo, p.need_hi, p.frames_total), (5, 60, 55));
        assert!(p.need_decode && p.need_stored);
    }

    #[test]
    fn no_outputs_is_an_empty_plan() {
        let p = plan(&req(vec![])).unwrap();
        assert_eq!((p.need_lo, p.need_hi, p.frames_total), (0, 0, 0));
    }

    #[test]
    fn refusals_carry_the_c_engine_messages() {
        let mut r = req(vec![out("a.dsf", OutFormat::Dsf, 1, 2)]);
        r.source = Source { has_read_fn: true, sector_size: 2352, data_offset: 0 };
        assert_eq!(plan(&r).unwrap_err().to_string(), "a sector source must deliver plain 2048-byte sectors");
        // without a sector source the file layout is the reader's business
        r.source = Source { has_read_fn: false, sector_size: 2352, data_offset: 16 };
        assert!(plan(&r).is_ok());

        let mut r = req(vec![]);
        r.channels = 0;
        assert_eq!(plan(&r).unwrap_err().to_string(), "unsupported channel count 0");
        r.channels = 7;
        assert_eq!(plan(&r).unwrap_err().to_string(), "unsupported channel count 7");

        let e = plan(&req(vec![out("x.dsf", OutFormat::Dsf, 5, 5)])).unwrap_err();
        assert_eq!(e.to_string(), "x.dsf: empty range");
        assert!(plan(&req(vec![out("x.dsf", OutFormat::Dsf, 6, 5)])).is_err());

        let mut r = req(vec![out("a.flac", OutFormat::Flac, 0, 10)]);
        r.has_flac = false;
        r.pcm_rate = 88_200;
        assert_eq!(plan(&r).unwrap_err(), AreaError::NoFlac);
    }

    #[test]
    fn run_cap_is_two_covers_per_format() {
        // 1000 sectors * 7 frames * 2 covers = 14000 frames per format
        let ok = plan(&req(vec![out("a", OutFormat::Dsf, 0, 7000), out("b", OutFormat::Dsf, 0, 7000)]));
        assert!(ok.is_ok());
        let e = plan(&req(vec![out("a", OutFormat::Dsf, 0, 7000), out("b", OutFormat::Dsf, 0, 7001)])).unwrap_err();
        assert_eq!(
            e.to_string(),
            "the outputs need more than 14000 frames in one format, more than 2 times what the image's 1000 sectors could hold"
        );
        // another format has its own allowance
        assert!(plan(&req(vec![out("a", OutFormat::Dsf, 0, 14000), out("b", OutFormat::DffDsd, 0, 14000)])).is_ok());
    }

    #[test]
    fn pcm_needs_a_supported_rate_and_only_then() {
        let mut r = req(vec![out("a.wav", OutFormat::Wav, 0, 10)]);
        assert_eq!(plan(&r).unwrap_err(), AreaError::PcmRate);
        r.pcm_rate = 44_100;
        assert_eq!(plan(&r).unwrap_err().to_string(), "PCM rate must be 88200 or 176400");
        r.pcm_rate = 176_400;
        let p = plan(&r).unwrap();
        assert!(p.want_pcm);
        assert_eq!(p.pcm_rate, 176_400);
        // a rate with no PCM output is ignored and reset, as the C engine does
        let mut r = req(vec![out("a.dsf", OutFormat::Dsf, 0, 10)]);
        r.pcm_rate = 12345;
        assert_eq!(plan(&r).unwrap().pcm_rate, 0);
    }

    #[test]
    fn thread_request_is_capped() {
        let mut r = req(vec![out("a.dsf", OutFormat::Dsf, 0, 10)]);
        r.threads = 1000;
        let p = plan(&r).unwrap();
        assert_eq!((p.workers, p.workers_capped), (256, true));
        r.threads = 3;
        assert_eq!(plan(&r).unwrap().workers, 3);
    }
}
