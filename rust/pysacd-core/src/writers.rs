//! Output writers of the streaming engine: DSF (through a scarletbook layout), DSDIFF (DSD and
//! DST), WAV and FLAC. A plain Rust port of the writer half of `csrc/sacdconv.c`.
//!
//! The DSF layout and the FLAC encoder are traits ([`DsfLayout`], [`PcmEncoder`]) so that this
//! module needs no native library; the engine binds them to the `scarletbook` crate and to a
//! FLAC encoder. Errors are typed ([`WriteError`]) and carry the path.

use std::fmt;
use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Bytes of one channel in one frame (588 samples * 64 bits / 8).
pub const FRAME_BYTES_PER_CH: usize = 4704;
/// Frames one batch slot holds at most (pre + batch + post), as in the C engine.
pub const SLOT_FRAMES: usize = 64 + 128 + 16;
/// DSF bytes asked of the layout per fill call.
pub const FILL_CHUNK: usize = 1 << 20;
/// Buffer size of the non-DSF outputs.
pub const OUT_BUFFER: usize = 1 << 20;

/// The output formats, in the order the C engine numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutFormat {
    Dsf,
    Flac,
    Wav,
    DffDsd,
    DffDst,
}

/// Why a writer failed.
#[derive(Debug)]
pub enum WriteError {
    /// An I/O error on `path`.
    Io { path: PathBuf, source: io::Error },
    /// The layout or the encoder refused (`what` names the call).
    Backend { path: PathBuf, what: &'static str, message: String },
    /// Anything else (bad arguments, bytes missing, WAV too long).
    Other { path: PathBuf, message: String },
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::Io { path, source } => write!(f, "{}: {}", path.display(), source),
            WriteError::Backend { path, what, message } => {
                write!(f, "{}: {}: {}", path.display(), what, message)
            }
            WriteError::Other { path, message } => write!(f, "{}: {}", path.display(), message),
        }
    }
}

impl std::error::Error for WriteError {}

/// One input position handed to the DSF layout.
pub struct Position<'a> {
    pub number: u32,
    pub content: &'a [u8],
}

/// scarletbook's layout of one DSF file (`sb_output_layout_*`).
pub trait DsfLayout {
    /// First and end frame of the file; must equal the output's `tc_start..tc_end`.
    fn frames(&self) -> (u32, u32);
    /// Size of the whole file.
    fn size(&self) -> u64;
    /// Length of the sound data inside it.
    fn sound_len(&self) -> u64;
    /// The positions `[first, end)` that bytes `off..off + len` need.
    fn positions(&self, off: u64, len: usize) -> Result<(u32, u32), String>;
    /// Fill `out` with the file's bytes from `off`; returns the number written.
    fn fill(&self, off: u64, out: &mut [u8], pos: &[Position<'_>]) -> Result<usize, String>;
}

/// A PCM encoder that owns its file (FLAC).
pub trait PcmEncoder {
    /// Encode `frames` interleaved 24-bit samples held in `i32`s.
    fn process(&mut self, pcm: &[i32], frames: usize) -> Result<(), String>;
    /// Finish the stream and close the file.
    fn finish(&mut self) -> Result<(), String>;
}

/// What the writer needs to know about one output.
pub struct OutputSpec {
    pub path: PathBuf,
    pub format: OutFormat,
    /// First frame (inclusive) and end frame (exclusive) of the file.
    pub tc_start: u32,
    pub tc_end: u32,
    /// `-z`: the frame whose bytes this file carries in (position `tc_start - 1`).
    pub head_frame: Option<u32>,
    /// DSDIFF: bytes written before and after the data.
    pub header: Vec<u8>,
    pub footer: Vec<u8>,
    /// DSDIFF DST: room for the frame index (offsets and lengths).
    pub dst_cap: usize,
    pub layout: Option<Box<dyn DsfLayout>>,
    /// Creates the FLAC encoder when the output opens (path, total samples estimate).
    pub flac: Option<Box<dyn FnOnce(&Path, u64) -> Result<Box<dyn PcmEncoder>, String>>>,
}

/// The engine's counters the writers feed.
#[derive(Default, Debug, Clone, Copy)]
pub struct Counters {
    pub audio_written: u64,
    pub silence_written: u64,
}

/// One decoded batch, as the workers produce it. `dsd`, `missing`, `bad` hold `pre + n + post`
/// frames; `raw`, `off`, `len` the DST data of those frames; `pcm` holds the `n` core frames.
pub struct Batch<'a> {
    pub tc0: u32,
    pub pre: usize,
    pub n: usize,
    pub post: usize,
    pub dsd: &'a [u8],
    pub raw: &'a [u8],
    pub off: &'a [u32],
    pub len: &'a [u32],
    pub missing: &'a [bool],
    pub bad: &'a [bool],
    pub pcm: &'a [i32],
}

/// Facts about the area the outputs are cut from.
#[derive(Clone, Copy, Debug)]
pub struct AreaInfo {
    pub channels: usize,
    /// Bytes of one frame over all channels.
    pub frame_bytes: usize,
    /// PCM samples per channel in one frame (`opf`).
    pub opf: usize,
    pub pcm_rate: u32,
}

enum Sink {
    None,
    File(BufWriter<File>),
    Raw(File),
    Flac(Box<dyn PcmEncoder>),
}

/// The state of one output file.
pub struct OutputWriter {
    spec: OutputSpec,
    area: AreaInfo,
    sink: Sink,
    opened: bool,
    closed: bool,
    // DSF
    off: u64,
    size: u64,
    sound_len: u64,
    head: Option<Vec<u8>>,
    fbuf: Vec<u8>,
    // WAV
    wbuf: Vec<u8>,
    // results
    pub frames_written: u32,
    pub frames_missing: u32,
    pub dst_errors: u32,
    pub data_bytes: u64,
    pub samples: u64,
    pub dst_offsets: Vec<u64>,
    pub dst_lengths: Vec<u32>,
    pub dst_count: usize,
}

/// The 68-byte WAVE_FORMAT_EXTENSIBLE header of 24-bit PCM.
pub fn wav_header(channels: usize, rate: u32, data_bytes: u64) -> Result<[u8; 68], String> {
    const MASKS: [u32; 7] = [0, 0x4, 0x3, 0x7, 0x33, 0x37, 0x3F];
    const GUID: [u8; 16] = [1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71];
    if channels == 0 || channels >= MASKS.len() {
        return Err(format!("WAV with {channels} channels"));
    }
    if data_bytes > 0xFFFF_FFFF - 60 {
        return Err("track too long for WAV".into());
    }
    let ch = channels as u64;
    let mut h = [0u8; 68];
    let mut put = |at: usize, v: u64, n: usize| {
        for i in 0..n {
            h[at + i] = (v >> (8 * i)) as u8;
        }
    };
    put(4, 60 + data_bytes, 4);
    put(16, 40, 4);
    put(20, 0xFFFE, 2);
    put(22, ch, 2);
    put(24, rate as u64, 4);
    put(28, rate as u64 * ch * 3, 4);
    put(32, ch * 3, 2);
    put(34, 24, 2);
    put(36, 22, 2);
    put(38, 24, 2);
    put(40, MASKS[channels] as u64, 4);
    put(64, data_bytes, 4);
    h[0..4].copy_from_slice(b"RIFF");
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[44..60].copy_from_slice(&GUID);
    h[60..64].copy_from_slice(b"data");
    Ok(h)
}

/// Pack samples as little-endian 24-bit.
pub fn pack_pcm24(pcm: &[i32], out: &mut Vec<u8>) {
    out.clear();
    for &s in pcm {
        let v = s as u32;
        out.extend_from_slice(&[v as u8, (v >> 8) as u8, (v >> 16) as u8]);
    }
}

impl OutputWriter {
    pub fn new(spec: OutputSpec, area: AreaInfo) -> Self {
        OutputWriter {
            spec,
            area,
            sink: Sink::None,
            opened: false,
            closed: false,
            off: 0,
            size: 0,
            sound_len: 0,
            head: None,
            fbuf: Vec::new(),
            wbuf: Vec::new(),
            frames_written: 0,
            frames_missing: 0,
            dst_errors: 0,
            data_bytes: 0,
            samples: 0,
            dst_offsets: Vec::new(),
            dst_lengths: Vec::new(),
            dst_count: 0,
        }
    }

    pub fn path(&self) -> &Path {
        &self.spec.path
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn is_open(&self) -> bool {
        self.opened && !self.closed
    }

    fn other(&self, message: String) -> WriteError {
        WriteError::Other { path: self.spec.path.clone(), message }
    }

    fn io(&self, source: io::Error) -> WriteError {
        WriteError::Io { path: self.spec.path.clone(), source }
    }

    fn backend(&self, what: &'static str, message: String) -> WriteError {
        WriteError::Backend { path: self.spec.path.clone(), what, message }
    }

    fn open(&mut self) -> Result<(), WriteError> {
        self.opened = true;
        let a = self.area;
        if self.spec.format == OutFormat::Flac {
            let total = (self.spec.tc_end - self.spec.tc_start) as u64 * a.opf as u64;
            let make = self.spec.flac.take().ok_or_else(|| self.other("built without FLAC".into()))?;
            let enc = make(&self.spec.path, total).map_err(|m| self.backend("FLAC init", m))?;
            self.sink = Sink::Flac(enc);
            return Ok(());
        }
        let f = File::create(&self.spec.path).map_err(|e| self.io(e))?;
        match self.spec.format {
            OutFormat::Dsf => {
                self.sink = Sink::Raw(f);
                self.dsf_open()
            }
            OutFormat::Wav => {
                self.sink = Sink::File(BufWriter::with_capacity(OUT_BUFFER, f));
                self.wbuf = Vec::with_capacity(a.opf * a.channels * 3);
                self.write_wav_header(0)
            }
            _ => {
                self.sink = Sink::File(BufWriter::with_capacity(OUT_BUFFER, f));
                let h = std::mem::take(&mut self.spec.header);
                let r = self.put(&h);
                self.spec.header = h;
                r
            }
        }
    }

    fn put(&mut self, data: &[u8]) -> Result<(), WriteError> {
        let r = match &mut self.sink {
            Sink::File(w) => w.write_all(data),
            Sink::Raw(w) => w.write_all(data),
            _ => Ok(()),
        };
        r.map_err(|e| self.io(e))
    }

    fn write_wav_header(&mut self, data_bytes: u64) -> Result<(), WriteError> {
        let h = wav_header(self.area.channels, self.area.pcm_rate, data_bytes).map_err(|m| self.other(m))?;
        let r = match &mut self.sink {
            Sink::File(w) => w.seek(SeekFrom::Start(0)).and_then(|_| w.write_all(&h)),
            _ => Ok(()),
        };
        r.map_err(|e| self.io(e))
    }

    fn dsf_open(&mut self) -> Result<(), WriteError> {
        let layout = self.spec.layout.as_ref().ok_or_else(|| self.other("no DSF layout".into()))?;
        if layout.frames() != (self.spec.tc_start, self.spec.tc_end) {
            let (s, e) = (self.spec.tc_start, self.spec.tc_end);
            return Err(self.other(format!("the layout is not a DSF file of frames {s}-{e}")));
        }
        self.size = layout.size();
        self.sound_len = layout.sound_len();
        self.fbuf = vec![0; FILL_CHUNK];
        Ok(())
    }

    /// The content of position `p`, from batch `b` or the `-z` head frame.
    fn dsf_position<'a>(&'a self, b: &'a Batch<'a>, p: u32) -> Option<&'a [u8]> {
        let fb = self.area.frame_bytes;
        if self.spec.head_frame.is_some() && p.wrapping_add(1) == self.spec.tc_start {
            return self.head.as_deref();
        }
        let lo = b.tc0 as i64 - b.pre as i64;
        let hi = b.tc0 as i64 + (b.n + b.post) as i64;
        let p = p as i64;
        if p >= lo && p < hi {
            let at = (p - lo) as usize * fb;
            b.dsd.get(at..at + fb)
        } else {
            None
        }
    }

    fn dsf_fill(&mut self, b: &Batch<'_>, to: u64) -> Result<(), WriteError> {
        let mut fbuf = std::mem::take(&mut self.fbuf);
        let r = self.dsf_fill_with(b, to, &mut fbuf);
        self.fbuf = fbuf;
        r
    }

    fn dsf_fill_with(&mut self, b: &Batch<'_>, to: u64, fbuf: &mut [u8]) -> Result<(), WriteError> {
        while self.off < to {
            let len = ((to - self.off) as usize).min(FILL_CHUNK);
            let layout = self.spec.layout.as_ref().ok_or_else(|| self.other("no DSF layout".into()))?;
            let (first, end) = layout.positions(self.off, len).map_err(|m| self.backend("layout positions", m))?;
            if (end - first) as usize > SLOT_FRAMES + 1 {
                return Err(self.other(format!(
                    "bytes {}-{} need {} positions",
                    self.off,
                    self.off + len as u64,
                    end - first
                )));
            }
            let mut pos = Vec::with_capacity((end - first) as usize);
            for p in first..end {
                let c = self.dsf_position(b, p).ok_or_else(|| {
                    self.other(format!(
                        "position {p} is not at hand for bytes {}-{}",
                        self.off,
                        self.off + len as u64
                    ))
                })?;
                pos.push(Position { number: p, content: c });
            }
            let got = layout
                .fill(self.off, &mut fbuf[..len], &pos)
                .map_err(|m| self.backend("layout fill", m))?;
            if got != len {
                return Err(self.other(format!("{got} of {len} bytes at {}", self.off)));
            }
            drop(pos);
            if let Sink::Raw(f) = &mut self.sink {
                f.write_all(&fbuf[..len]).map_err(|e| WriteError::Io { path: self.spec.path.clone(), source: e })?;
            }
            self.off += len as u64;
        }
        Ok(())
    }

    /// Write what batch `b` completes of the DSF file: all of it once `b` reaches `tc_end`, else
    /// up to the last byte whose positions end in `b`'s core frames (found by bisection).
    fn dsf_write(&mut self, b: &Batch<'_>) -> Result<(), WriteError> {
        let hi = b.tc0 + b.n as u32;
        let mut to = self.size;
        if hi < self.spec.tc_end {
            let (mut ok, mut bad) = (self.off, self.size);
            while bad - ok > 1 {
                let mid = ok + (bad - ok) / 2;
                let layout = self.spec.layout.as_ref().ok_or_else(|| self.other("no DSF layout".into()))?;
                let (first, end) = layout
                    .positions(self.off, (mid - self.off) as usize)
                    .map_err(|m| self.backend("layout positions", m))?;
                if first == end || end <= hi {
                    ok = mid;
                } else {
                    bad = mid;
                }
            }
            to = ok;
        }
        self.dsf_fill(b, to)
    }

    fn pcm_put(&mut self, pcm: &[i32], count: usize) -> Result<(), WriteError> {
        let ch = self.area.channels;
        let n = count * ch;
        match self.spec.format {
            OutFormat::Wav => {
                let mut buf = std::mem::take(&mut self.wbuf);
                pack_pcm24(&pcm[..n], &mut buf);
                let r = self.put(&buf);
                self.data_bytes += buf.len() as u64;
                self.wbuf = buf;
                r?;
            }
            _ => {
                if let Sink::Flac(enc) = &mut self.sink {
                    enc.process(&pcm[..n], count).map_err(|m| WriteError::Backend {
                        path: self.spec.path.clone(),
                        what: "FLAC",
                        message: m,
                    })?;
                }
            }
        }
        self.samples += count as u64;
        Ok(())
    }

    fn close(&mut self) -> Result<(), WriteError> {
        self.closed = true;
        let mut res: Result<(), WriteError> = Ok(());
        match self.spec.format {
            OutFormat::Dsf => {
                if self.off != self.size {
                    res = Err(self.other(format!("{} of {} bytes written", self.off, self.size)));
                }
                self.data_bytes = self.sound_len;
                self.samples = self.frames_written as u64 * FRAME_BYTES_PER_CH as u64 * 8;
            }
            OutFormat::Wav => {
                res = self.write_wav_header(self.data_bytes).map_err(|e| match e {
                    WriteError::Other { path, message } => {
                        WriteError::Other { path, message: format!("WAV header failed ({message})") }
                    }
                    e => e,
                });
            }
            OutFormat::Flac => {
                if let Sink::Flac(enc) = &mut self.sink {
                    res = enc.finish().map_err(|m| WriteError::Backend {
                        path: self.spec.path.clone(),
                        what: "FLAC finish",
                        message: m,
                    });
                }
            }
            OutFormat::DffDsd | OutFormat::DffDst => {
                // the data is padded to an even length; Python finishes DST files
                if self.data_bytes % 2 == 1 {
                    res = self.put(&[0]);
                    self.data_bytes += 1;
                }
                if res.is_ok() && !self.spec.footer.is_empty() {
                    let f = std::mem::take(&mut self.spec.footer);
                    res = self.put(&f);
                    self.spec.footer = f;
                }
            }
        }
        let flushed = match std::mem::replace(&mut self.sink, Sink::None) {
            Sink::File(mut w) => w.flush().map_err(|e| self.io(e)),
            Sink::Raw(_) => Ok(()),
            _ => Ok(()),
        };
        if res.is_ok() {
            res = flushed;
        }
        self.wbuf = Vec::new();
        self.fbuf = Vec::new();
        self.head = None;
        res
    }

    /// Write the part of batch `b` that belongs to this output. Returns `Ok(true)` when the
    /// output is complete and closed. `counters` takes the audio and filler frame counts.
    pub fn write_batch(&mut self, b: &Batch<'_>, counters: &mut Counters) -> Result<bool, WriteError> {
        let fb = self.area.frame_bytes;
        let (lo, hi) = (b.tc0, b.tc0 + b.n as u32);
        let head = matches!(self.spec.head_frame, Some(h) if h >= lo && h < hi);
        let s = self.spec.tc_start.max(lo);
        let t = self.spec.tc_end.min(hi);
        if !head && s >= t {
            return Ok(false);
        }
        if !self.opened {
            self.open()?;
        }
        if head && self.head.is_none() {
            let at = (b.pre as u32 + self.spec.head_frame.unwrap_or(0) - lo) as usize * fb;
            self.head = Some(b.dsd[at..at + fb].to_vec());
        }

        for tc in s..t {
            let i = b.pre + (tc - lo) as usize;
            let missing = b.missing[i];
            if missing {
                self.frames_missing += 1;
            }
            // filler of either kind: silence for a missing frame (a DSDIFF DST output writes
            // nothing for one), 0x55 for one that doesn't decode
            if (missing && self.spec.format != OutFormat::DffDst) || (!missing && b.bad[i]) {
                counters.silence_written += 1;
            } else if !missing {
                counters.audio_written += 1;
            }
            if b.bad[i] {
                self.dst_errors += 1;
            }
            match self.spec.format {
                OutFormat::Dsf => {}
                OutFormat::DffDsd => {
                    self.put(&b.dsd[i * fb..(i + 1) * fb])?;
                    self.data_bytes += fb as u64;
                    self.samples += FRAME_BYTES_PER_CH as u64 * 8;
                }
                OutFormat::DffDst => {
                    if !missing {
                        let len = b.len[i] as usize;
                        let mut hdr = [0u8; 12];
                        hdr[..4].copy_from_slice(b"DSTF");
                        hdr[4..].copy_from_slice(&(len as u64).to_be_bytes());
                        if self.dst_count < self.spec.dst_cap {
                            self.dst_offsets.push(self.spec.header.len() as u64 + self.data_bytes + 12);
                            self.dst_lengths.push(len as u32);
                        }
                        self.dst_count += 1;
                        let at = b.off[i] as usize;
                        self.put(&hdr)?;
                        self.put(&b.raw[at..at + len])?;
                        if len & 1 == 1 {
                            self.put(&[0])?;
                        }
                        self.data_bytes += 12 + len as u64 + (len & 1) as u64;
                        self.samples += FRAME_BYTES_PER_CH as u64 * 8;
                    }
                }
                OutFormat::Wav | OutFormat::Flac => {
                    let per = self.area.opf * self.area.channels;
                    let at = (tc - lo) as usize * per;
                    self.pcm_put(&b.pcm[at..at + per], self.area.opf)?;
                }
            }
            self.frames_written += 1;
        }
        if self.spec.format == OutFormat::Dsf && s < t {
            self.dsf_write(b)?;
        }
        if t == self.spec.tc_end && hi >= self.spec.tc_end {
            self.close()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Close an output left open by an error or a cancel (its file is incomplete).
    pub fn abandon(&mut self) -> Result<(), WriteError> {
        if self.is_open() {
            self.close()
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_fields() {
        let h = wav_header(2, 88200, 1000).unwrap();
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 1060);
        assert_eq!(&h[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes(h[22..24].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 88200 * 6);
        assert_eq!(u32::from_le_bytes(h[40..44].try_into().unwrap()), 3);
        assert_eq!(&h[60..64], b"data");
        assert_eq!(u32::from_le_bytes(h[64..68].try_into().unwrap()), 1000);
        assert!(wav_header(2, 44100, 0xFFFF_FFFF).is_err());
        assert!(wav_header(7, 44100, 0).is_err());
    }

    #[test]
    fn pack24() {
        let mut o = Vec::new();
        pack_pcm24(&[0x010203, -1], &mut o);
        assert_eq!(o, [3, 2, 1, 0xFF, 0xFF, 0xFF]);
    }

    fn area() -> AreaInfo {
        AreaInfo { channels: 2, frame_bytes: 8, opf: 2, pcm_rate: 44100 }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pysacd-writers-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&d);
        d
    }

    fn spec(path: PathBuf, format: OutFormat, end: u32) -> OutputSpec {
        OutputSpec {
            path,
            format,
            tc_start: 0,
            tc_end: end,
            head_frame: None,
            header: b"HD".to_vec(),
            footer: b"FT".to_vec(),
            dst_cap: 8,
            layout: None,
            flac: None,
        }
    }

    #[test]
    fn dff_dsd_with_padding_and_counters() {
        let p = tmp("dsd");
        let mut w = OutputWriter::new(spec(p.clone(), OutFormat::DffDsd, 3), area());
        let dsd: Vec<u8> = (0..24).collect();
        let (missing, bad) = ([false, true, false], [false, false, true]);
        let (off, len) = ([0u32; 3], [0u32; 3]);
        let b = Batch { tc0: 0, pre: 0, n: 3, post: 0, dsd: &dsd, raw: &[], off: &off, len: &len,
                        missing: &missing, bad: &bad, pcm: &[] };
        let mut c = Counters::default();
        assert!(w.write_batch(&b, &mut c).unwrap());
        let out = std::fs::read(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        // header, 24 data bytes (even: no pad), footer
        assert_eq!(&out[..2], b"HD");
        assert_eq!(&out[2..26], &dsd[..]);
        assert_eq!(&out[26..], b"FT");
        assert_eq!((c.audio_written, c.silence_written), (1, 2));
        assert_eq!((w.frames_written, w.frames_missing, w.dst_errors), (3, 1, 1));
    }

    #[test]
    fn dff_dst_skips_missing_and_pads_odd() {
        let p = tmp("dst");
        let mut w = OutputWriter::new(spec(p.clone(), OutFormat::DffDst, 2), area());
        let raw = [1u8, 2, 3];
        let (missing, bad) = ([false, true], [false, false]);
        let (off, len) = ([0u32, 0], [3u32, 0]);
        let b = Batch { tc0: 0, pre: 0, n: 2, post: 0, dsd: &[], raw: &raw, off: &off, len: &len,
                        missing: &missing, bad: &bad, pcm: &[] };
        let mut c = Counters::default();
        assert!(w.write_batch(&b, &mut c).unwrap());
        let out = std::fs::read(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        let mut want = b"HD".to_vec();
        want.extend_from_slice(b"DSTF");
        want.extend_from_slice(&3u64.to_be_bytes());
        want.extend_from_slice(&[1, 2, 3, 0]);
        want.extend_from_slice(b"FT");
        assert_eq!(out, want);
        assert_eq!(w.dst_offsets, [14]);
        assert_eq!(w.dst_count, 1);
        assert_eq!(c.silence_written, 0);
    }

    #[test]
    fn wav_two_batches() {
        let p = tmp("wav");
        let mut w = OutputWriter::new(spec(p.clone(), OutFormat::Wav, 2), area());
        let (missing, bad) = ([false], [false]);
        let (off, len) = ([0u32], [0u32]);
        let mut c = Counters::default();
        for (tc0, v) in [(0u32, 1i32), (1, 2)] {
            let pcm = [v, v, v, v];
            let b = Batch { tc0, pre: 0, n: 1, post: 0, dsd: &[0; 8], raw: &[], off: &off, len: &len,
                            missing: &missing, bad: &bad, pcm: &pcm };
            assert_eq!(w.write_batch(&b, &mut c).unwrap(), tc0 == 1);
        }
        let out = std::fs::read(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert_eq!(out.len(), 68 + 24);
        assert_eq!(u32::from_le_bytes(out[64..68].try_into().unwrap()), 24);
        assert_eq!(&out[68..71], &[1, 0, 0]);
        assert_eq!(w.samples, 4);
    }

    /// A layout whose file is one byte per position, in order.
    struct Flat(u32);
    impl DsfLayout for Flat {
        fn frames(&self) -> (u32, u32) { (0, self.0) }
        fn size(&self) -> u64 { self.0 as u64 }
        fn sound_len(&self) -> u64 { self.0 as u64 }
        fn positions(&self, off: u64, len: usize) -> Result<(u32, u32), String> {
            Ok((off as u32, off as u32 + len as u32))
        }
        fn fill(&self, off: u64, out: &mut [u8], pos: &[Position<'_>]) -> Result<usize, String> {
            for (i, o) in out.iter_mut().enumerate() {
                *o = pos[i].content[0];
                assert_eq!(pos[i].number as u64, off + i as u64);
            }
            Ok(out.len())
        }
    }

    #[test]
    fn dsf_in_two_batches() {
        let p = tmp("dsf");
        let mut sp = spec(p.clone(), OutFormat::Dsf, 4);
        sp.layout = Some(Box::new(Flat(4)));
        let mut w = OutputWriter::new(sp, area());
        let (missing, bad) = ([false; 2], [false; 2]);
        let (off, len) = ([0u32; 2], [0u32; 2]);
        let mut c = Counters::default();
        for tc0 in [0u32, 2] {
            let dsd: Vec<u8> = (0..16).map(|k| (tc0 as u8 + (k / 8) as u8) + 10).collect();
            let b = Batch { tc0, pre: 0, n: 2, post: 0, dsd: &dsd, raw: &[], off: &off, len: &len,
                            missing: &missing, bad: &bad, pcm: &[] };
            assert_eq!(w.write_batch(&b, &mut c).unwrap(), tc0 == 2);
        }
        let out = std::fs::read(&p).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert_eq!(out, [10, 11, 12, 13]);
    }
}
