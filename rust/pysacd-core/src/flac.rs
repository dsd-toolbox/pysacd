//! FLAC output with the pure-Rust encoder `flacenc`, behind the writers' [`PcmEncoder`] trait.
//!
//! Gate (owner's choice, #1451): the decoded samples, the tags and the STREAMINFO MD5 equal
//! those of the input; the file bytes may differ from libFLAC's (`sacd_extract` writes no
//! FLAC, so byte identity never covered it). The file is written in one pass: `fLaC`, a
//! STREAMINFO placeholder, the tag blocks (VORBIS_COMMENT, PICTURE, PADDING, from
//! [`crate::tags`]), the frames; at the end STREAMINFO is rewritten with the totals and the MD5.
//! Tags are therefore known when the file opens; the PADDING block lets a later re-tag fit.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

use flacenc::bitsink::MemSink;
use flacenc::component::{BitRepr, StreamInfo};
use flacenc::config;
use flacenc::error::Verify;
use flacenc::source::{Context, Fill, FrameBuf};

use crate::tags::{flac_block, flac_blocks, Cover, Tags};
use crate::writers::{PcmEncoder, OUT_BUFFER};

/// Bits per sample of every output.
const BITS: usize = 24;
/// STREAMINFO block body length.
const STREAMINFO_LEN: usize = 34;

/// What the encoder writes besides the audio.
#[derive(Clone, Debug)]
pub struct FlacParams {
    pub channels: usize,
    pub rate: u32,
    pub tags: Tags,
    pub cover: Option<Cover>,
    /// The VORBIS_COMMENT vendor string.
    pub vendor: String,
    /// PADDING block size in bytes (0 for none).
    pub padding: usize,
    /// Samples per channel in a block (4096 is libFLAC's default).
    pub block_size: usize,
}

impl FlacParams {
    pub fn new(channels: usize, rate: u32) -> Self {
        Self { channels, rate, tags: Vec::new(), cover: None, vendor: "pysacd".into(), padding: 0, block_size: 4096 }
    }
}

/// The encoder; owns its file.
pub struct FlacEncoder {
    out: BufWriter<File>,
    channels: usize,
    block: usize,
    config: flacenc::error::Verified<config::Encoder>,
    info: StreamInfo,
    ctx: Context,
    fb: FrameBuf,
    pending: Vec<i32>,
    sink: MemSink<u8>,
    frame_no: usize,
    total: u64,
    min_block: usize,
    max_block: usize,
    min_frame: usize,
    max_frame: usize,
    rate: u32,
    done: bool,
}

fn put_streaminfo(e: &FlacEncoder, md5: [u8; 16]) -> [u8; STREAMINFO_LEN] {
    let mut b = [0u8; STREAMINFO_LEN];
    let (minb, maxb) = if e.total == 0 { (0, 0) } else { (e.min_block, e.max_block) };
    let (minf, maxf) = if e.total == 0 { (0, 0) } else { (e.min_frame, e.max_frame) };
    b[0..2].copy_from_slice(&(minb as u16).to_be_bytes());
    b[2..4].copy_from_slice(&(maxb as u16).to_be_bytes());
    b[4..7].copy_from_slice(&(minf as u32).to_be_bytes()[1..]);
    b[7..10].copy_from_slice(&(maxf as u32).to_be_bytes()[1..]);
    // 20 bits rate, 3 bits channels - 1, 5 bits bits per sample - 1, 36 bits total samples
    let packed: u64 = (u64::from(e.rate) << 44)
        | (((e.channels as u64) - 1) << 41)
        | (((BITS as u64) - 1) << 36)
        | (e.total & 0xF_FFFF_FFFF);
    b[10..18].copy_from_slice(&packed.to_be_bytes());
    b[18..34].copy_from_slice(&md5);
    b
}

impl FlacEncoder {
    /// Create the file at `path` and write the header and the tag blocks.
    pub fn create(path: &Path, p: &FlacParams) -> Result<Self, String> {
        if p.channels == 0 || p.channels > 6 {
            return Err(format!("FLAC with {} channels", p.channels));
        }
        if p.rate == 0 || p.rate >= (1 << 20) {
            return Err(format!("FLAC rate {} Hz is out of range", p.rate));
        }
        // The settings struct is non-exhaustive: fields are set one by one.
        #[allow(clippy::field_reassign_with_default)]
        let mut cfg = config::Encoder::default();
        cfg.block_size = p.block_size;
        cfg.multithread = false;
        let config = cfg.into_verified().map_err(|(_, e)| format!("encoder settings: {e:?}"))?;
        let info = StreamInfo::new(p.rate as usize, p.channels, BITS).map_err(|e| format!("stream info: {e:?}"))?;
        let fb = FrameBuf::with_size(p.channels, p.block_size).map_err(|e| format!("frame buffer: {e:?}"))?;
        let tags = flac_blocks(&p.tags, p.cover.as_ref(), &p.vendor, p.padding)?;
        let file = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut out = BufWriter::with_capacity(OUT_BUFFER, file);
        let head = flac_block(0, false, &[0u8; STREAMINFO_LEN])?;
        let io = |e: std::io::Error| format!("{}: {e}", path.display());
        out.write_all(b"fLaC").map_err(io)?;
        out.write_all(&head).map_err(io)?;
        out.write_all(&tags).map_err(io)?;
        Ok(Self {
            out,
            channels: p.channels,
            block: p.block_size,
            config,
            info,
            ctx: Context::new(BITS, p.channels),
            fb,
            pending: Vec::new(),
            sink: MemSink::<u8>::new(),
            frame_no: 0,
            total: 0,
            min_block: usize::MAX,
            max_block: 0,
            min_frame: usize::MAX,
            max_frame: 0,
            rate: p.rate,
            done: false,
        })
    }

    fn encode_block(&mut self, samples: &[i32]) -> Result<(), String> {
        let n = samples.len() / self.channels;
        self.fb.fill_interleaved(samples).map_err(|e| format!("frame buffer: {e:?}"))?;
        self.ctx.fill_interleaved(samples).map_err(|e| format!("md5: {e:?}"))?;
        let frame = flacenc::encode_fixed_size_frame(&self.config, &self.fb, self.frame_no, &self.info)
            .map_err(|e| format!("encoding frame {}: {e:?}", self.frame_no))?;
        self.sink.clear();
        frame.write(&mut self.sink).map_err(|_| format!("writing frame {}", self.frame_no))?;
        let bytes = self.sink.as_slice();
        self.out.write_all(bytes).map_err(|e| format!("write: {e}"))?;
        self.min_block = self.min_block.min(n);
        self.max_block = self.max_block.max(n);
        self.min_frame = self.min_frame.min(bytes.len());
        self.max_frame = self.max_frame.max(bytes.len());
        self.frame_no += 1;
        self.total += n as u64;
        Ok(())
    }
}

impl PcmEncoder for FlacEncoder {
    fn process(&mut self, pcm: &[i32], frames: usize) -> Result<(), String> {
        let n = frames * self.channels;
        if pcm.len() < n {
            return Err(format!("{} samples for {frames} frames", pcm.len()));
        }
        self.pending.extend_from_slice(&pcm[..n]);
        let step = self.block * self.channels;
        let mut at = 0;
        while self.pending.len() - at >= step {
            let block: Vec<i32> = self.pending[at..at + step].to_vec();
            self.encode_block(&block)?;
            at += step;
        }
        self.pending.drain(..at);
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        if self.done {
            return Ok(());
        }
        self.done = true;
        if !self.pending.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            self.encode_block(&rest)?;
        }
        let md5 = self.ctx.md5_digest();
        let body = put_streaminfo(self, md5);
        let io = |e: std::io::Error| format!("finishing FLAC: {e}");
        self.out.seek(SeekFrom::Start(8)).map_err(io)?;
        self.out.write_all(&body).map_err(io)?;
        self.out.flush().map_err(io)?;
        self.out.get_ref().sync_all().map_err(io)
    }
}

/// The factory [`crate::writers::OutputSpec::flac`] takes.
pub fn encoder_factory(
    params: FlacParams,
) -> Box<dyn FnOnce(&Path, u64) -> Result<Box<dyn PcmEncoder>, String>> {
    Box::new(move |path, _estimate| Ok(Box::new(FlacEncoder::create(path, &params)?) as Box<dyn PcmEncoder>))
}

#[cfg(test)]
mod tests;
