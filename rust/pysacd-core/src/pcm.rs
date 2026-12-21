//! DSD to 24-bit PCM through the `dsd2pcm` crate (the same library the C engine links, pinned
//! in `dsd2pcm.lock`; here the Rust crate, without its FLAC reader). A thin wrapper: it maps
//! pysacd's settings to the crate's types and turns its errors into strings, as the writers'
//! traits do. Every sample depends only on the disc, the settings and its position, so any
//! batching gives the same bytes (`tests/fixtures/pcm-goldens.json` is the gate).

use dsd2pcm::frames::{Converter, Gain, PcmConfig, PcmOut, Run, FRAME_BYTES_PER_CHANNEL};
use dsd2pcm::{Cutoff, Filter, PcmRate};

/// pysacd's PCM settings (`pysacd._native.pcm_settings`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PcmSettings {
    /// Output rate in Hz: 88200, 176400 or 352800.
    pub rate: u32,
    /// `precise` (default) or `pysacd`.
    pub filter: PcmFilter,
    pub cutoff: PcmCutoff,
    pub gain_db: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcmFilter {
    Precise,
    Pysacd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcmCutoff {
    Standard,
    Low,
    Wide,
}

impl PcmFilter {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "precise" => Ok(Self::Precise),
            "pysacd" => Ok(Self::Pysacd),
            _ => Err(format!("unknown PCM filter {s:?} (precise or pysacd)")),
        }
    }
}

impl PcmCutoff {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "standard" => Ok(Self::Standard),
            "low" => Ok(Self::Low),
            "wide" => Ok(Self::Wide),
            _ => Err(format!("unknown PCM cutoff {s:?} (standard, low or wide)")),
        }
    }
}

fn rate_of(hz: u32) -> Result<PcmRate, String> {
    match hz {
        88_200 => Ok(PcmRate::Hz88200),
        176_400 => Ok(PcmRate::Hz176400),
        352_800 => Ok(PcmRate::Hz352800),
        _ => Err(format!("PCM rate {hz} Hz is not offered (88200, 176400 or 352800)")),
    }
}

/// The dsd2pcm release `dsd2pcm.lock` pins and `Cargo.toml` requires with `=`: the Rust crate is
/// linked at build time, so there is no run-time ABI to query (the C engine's `abi` field is for
/// its static library). `tests::pin_matches_lock` keeps the three in step.
pub const DSD2PCM_VERSION: &str = "0.2.1";

/// 1:1 with the C engine's `sacdconv_dsd2pcm_version_ok`: `MAJOR.MINOR.PATCH` (digits only) of
/// release 0.2.0 or later; a pre-release (`-...`) passes only with `allow_prerelease`; build
/// metadata (`+...`) is fine.
pub fn version_ok(v: &str, allow_prerelease: bool) -> bool {
    let (core, rest) = match v.find(['-', '+']) {
        Some(i) => v.split_at(i),
        None => (v, ""),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    let num = |p: &str| p.parse::<u64>().ok().filter(|&n| n <= 100_000);
    let (Some(major), Some(minor), Some(_)) = (num(parts[0]), num(parts[1]), num(parts[2])) else {
        return false;
    };
    if let Some(pre) = rest.strip_prefix('-') {
        if !allow_prerelease || pre.is_empty() {
            return false;
        }
    }
    major > 0 || minor >= 2
}

/// One converter; one per worker thread.
pub struct PcmConverter {
    conv: Converter,
    channels: usize,
    spf: usize,
}

impl PcmConverter {
    pub fn new(settings: &PcmSettings, channels: usize) -> Result<Self, String> {
        if !version_ok(DSD2PCM_VERSION, false) {
            return Err(format!("pysacd requires a dsd2pcm release, 0.2.0 or later; this build has {DSD2PCM_VERSION}"));
        }
        let ch = u8::try_from(channels).map_err(|_| format!("{channels} channels"))?;
        let gain = Gain::from_db(settings.gain_db).map_err(|e| e.to_string())?;
        let cutoff = match settings.cutoff {
            PcmCutoff::Standard => Cutoff::Standard,
            PcmCutoff::Low => Cutoff::Low,
            PcmCutoff::Wide => Cutoff::Wide,
        };
        let filter = match settings.filter {
            PcmFilter::Precise => Filter::Precise,
            PcmFilter::Pysacd => Filter::Pysacd,
        };
        let cfg = PcmConfig::new(rate_of(settings.rate)?, cutoff, ch).with_gain(gain).with_filter(filter);
        let conv = Converter::new(cfg).map_err(|e| e.to_string())?;
        let spf = conv.samples_per_frame();
        Ok(Self { conv, channels, spf })
    }

    /// PCM samples per channel in one frame.
    pub fn samples_per_frame(&self) -> usize {
        self.spf
    }

    /// Bytes of one frame over all channels.
    pub fn frame_bytes(&self) -> usize {
        self.channels * FRAME_BYTES_PER_CHANNEL
    }

    /// Convert the run `frames` (whole frames, interleaved) that starts at frame `first_frame`
    /// of the area, with the frames before and after it (`None` at the edge of the area). `out`
    /// must hold `frames * samples_per_frame * channels` samples. Returns the clipped samples.
    pub fn convert(
        &mut self,
        before: Option<&[u8]>,
        frames: &[u8],
        after: Option<&[u8]>,
        first_frame: u64,
        out: &mut [i32],
    ) -> Result<u64, String> {
        let run = Run::new(frames).with_before(before).with_after(after).at_frame(first_frame);
        let stats = self.conv.convert(run, PcmOut::I32(out), None).map_err(|e| e.to_string())?;
        Ok(stats.clipped_total())
    }
}

impl crate::run::PcmConverter for PcmConverter {
    /// The run API's view: `dsd` holds `pre + n + post` frames (`pre` and `post` are 0 or 1 at
    /// the edges of the area, more when the reader stages more context; only the nearest frame
    /// on each side matters to the crate).
    fn convert(&mut self, dsd: &[u8], tc0: u32, pre: usize, n: usize, post: usize, out: &mut [i32]) -> Result<u64, String> {
        let fb = self.frame_bytes();
        if dsd.len() != (pre + n + post) * fb {
            return Err(format!("{} DSD bytes for {pre}+{n}+{post} frames of {fb}", dsd.len()));
        }
        let before = (pre > 0).then(|| &dsd[(pre - 1) * fb..pre * fb]);
        let after = (post > 0).then(|| &dsd[(pre + n) * fb..(pre + n + 1) * fb]);
        let core = &dsd[pre * fb..(pre + n) * fb];
        self.convert(before, core, after, u64::from(tc0), out)
    }
}

#[cfg(test)]
mod tests;
