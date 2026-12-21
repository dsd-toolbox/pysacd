//! The scarletbook-backed `FrameSource` on the generated disc of `tools/rust_fixtures.py`
//! (`PYSACD_RUST_FIXTURES` names the directory holding `base.iso`). Built only with the
//! `scarletbook` feature; without the variable the tests fail: a skip here would hide a broken gate.

#![cfg(feature = "scarletbook")]

use std::fs;
use std::path::PathBuf;

use pysacd_core::reader::{
    CancelToken, FrameKind, FrameSource, FrameStatus, Logger, RangeRequest, ReaderError, SeekPolicy, DSD_CHANNEL_BYTES,
};
use pysacd_core::scarletbook::ScarletbookSource;

fn image() -> Option<PathBuf> {
    match std::env::var_os("PYSACD_RUST_FIXTURES") {
        Some(d) => Some(PathBuf::from(d).join("base.iso")),
        None => panic!("PYSACD_RUST_FIXTURES not set: the scarletbook feature's tests need the generated disc (tools/rust_fixtures.py)"),
    }
}

/// `tests/sacdgen.py::_dsd_frame`.
fn dsd_frame(channels: usize, seed: usize) -> Vec<u8> {
    (0..channels * DSD_CHANNEL_BYTES).map(|i| ((i * 37 + seed * 101) & 0xFF) as u8).collect()
}

fn request(slot: u32, lo: u32, end: u32, decode: bool, keep_stored: bool, policy: SeekPolicy) -> RangeRequest {
    RangeRequest { slot, lo, end, decode, keep_stored, threads: 2, policy }
}

struct Seen {
    number: u32,
    status: FrameStatus,
    kind: FrameKind,
    stored_len: usize,
    dsd: Vec<u8>,
    stored: Vec<u8>,
}

fn read_all(src: &mut ScarletbookSource, channels: usize, decode: bool) -> Vec<Seen> {
    let mut out = Vec::new();
    loop {
        let mut dsd = vec![0u8; if decode { channels * DSD_CHANNEL_BYTES } else { 0 }];
        let mut stored = vec![0u8; 65536];
        match src.read_frame(&mut dsd, &mut stored).expect("read_frame") {
            None => break,
            Some(f) => {
                stored.truncate(f.stored_len);
                out.push(Seen { number: f.number, status: f.status, kind: f.kind, stored_len: f.stored_len, dsd, stored });
            }
        }
    }
    out
}

fn area(src: &mut ScarletbookSource, channels: u32) -> pysacd_core::reader::AreaInfo {
    let areas = src.areas().expect("areas");
    assert_eq!(areas.len(), 2);
    *areas.iter().find(|a| a.channel_count == channels).expect("area")
}

#[test]
fn areas_and_decoded_dst_frames() {
    let Some(path) = image() else { return };
    let mut src = ScarletbookSource::open_file(&path, CancelToken::new(), Logger::off()).expect("open");
    let a = area(&mut src, 2);
    assert_eq!(a.playtime_frames, 12);
    src.open_range(&request(a.slot, 0, 12, true, false, SeekPolicy::Exact)).expect("open_range");
    let frames = read_all(&mut src, 2, true);
    assert_eq!(frames.len(), 12);
    for (i, f) in frames.iter().enumerate() {
        assert_eq!(f.number, i as u32);
        assert_eq!(f.status, FrameStatus::Decoded);
        assert_eq!(f.dsd, dsd_frame(2, i), "frame {i}");
    }
    assert!(src.progress().is_some());
    assert!(src.take_malformed().is_empty());
}

#[test]
fn stored_frames_with_and_without_decoding() {
    let Some(path) = image() else { return };
    let mut src = ScarletbookSource::open_file(&path, CancelToken::new(), Logger::off()).expect("open");
    let a = area(&mut src, 2);
    // raw: the stored DST frame is the flag byte and the DSD
    src.open_range(&request(a.slot, 2, 6, false, false, SeekPolicy::Exact)).expect("open_range");
    let raw = read_all(&mut src, 2, false);
    assert_eq!(raw.len(), 4);
    for f in &raw {
        assert_eq!(f.kind, FrameKind::Dst);
        let mut want = vec![0u8];
        want.extend(dsd_frame(2, f.number as usize));
        assert_eq!(f.stored, want);
        assert_eq!(f.stored_len, want.len());
    }
    // decoded and stored
    src.open_range(&request(a.slot, 2, 6, true, true, SeekPolicy::Exact)).expect("open_range");
    let both = read_all(&mut src, 2, true);
    assert_eq!(both.len(), 4);
    for (f, r) in both.iter().zip(&raw) {
        assert_eq!(f.number, r.number);
        assert_eq!(f.kind, FrameKind::Dst);
        assert_eq!(f.stored, r.stored);
        assert_eq!(f.dsd, dsd_frame(2, f.number as usize));
    }
}

#[test]
fn plain_dsd_area_and_provisional_start() {
    let Some(path) = image() else { return };
    let mut src = ScarletbookSource::open_file(&path, CancelToken::new(), Logger::off()).expect("open");
    let a = area(&mut src, 6);
    let policy = SeekPolicy::Speculative { min_gap: Some(0) };
    src.open_range(&request(a.slot, 2, 6, true, true, policy)).expect("open_range");
    let frames = read_all(&mut src, 6, true);
    assert_eq!(frames.len(), 4);
    for f in &frames {
        assert_eq!(f.status, FrameStatus::Dsd);
        assert_eq!(f.kind, FrameKind::Dsd);
        assert_eq!(f.dsd, dsd_frame(6, f.number as usize));
    }
    let _ = src.speculation();
    let _ = src.seek_events();
    src.stop_verify();
}

#[test]
fn sector_source_gives_the_same_frames() {
    let Some(path) = image() else { return };
    let bytes = fs::read(&path).expect("read image");
    let sectors = (bytes.len() / 2048) as u64;
    let data = bytes.clone();
    let source = move |lsn: u32, count: u32, buf: &mut [u8]| -> Result<(), String> {
        let from = lsn as usize * 2048;
        let to = from + count as usize * 2048;
        if to > data.len() {
            return Err("past the end".to_string());
        }
        buf[..to - from].copy_from_slice(&data[from..to]);
        Ok(())
    };
    let mut src = ScarletbookSource::open_sectors(source, sectors, false, CancelToken::new(), Logger::off()).expect("open");
    let a = area(&mut src, 2);
    src.open_range(&request(a.slot, 0, 12, true, false, SeekPolicy::Exact)).expect("open_range");
    let frames = read_all(&mut src, 2, true);
    assert_eq!(frames.len(), 12);
    for (i, f) in frames.iter().enumerate() {
        assert_eq!(f.dsd, dsd_frame(2, i));
    }
    assert!(!src.start_verify(), "a sector source can't be cloned");
}

#[test]
fn a_set_token_ends_the_read_as_cancelled() {
    let Some(path) = image() else { return };
    let cancel = CancelToken::new();
    let mut src = ScarletbookSource::open_file(&path, cancel.clone(), Logger::off()).expect("open");
    let a = area(&mut src, 2);
    src.open_range(&request(a.slot, 0, 12, true, false, SeekPolicy::Exact)).expect("open_range");
    cancel.cancel();
    let mut dsd = vec![0u8; 2 * DSD_CHANNEL_BYTES];
    let mut stored = vec![0u8; 65536];
    assert_eq!(src.read_frame(&mut dsd, &mut stored).err(), Some(ReaderError::Cancelled));
}

#[test]
fn a_file_that_is_not_an_image_fails_with_the_library_message() {
    let Some(path) = image() else { return };
    let dir = path.parent().expect("dir").join("junk.iso");
    fs::write(&dir, vec![0u8; 4096]).expect("write");
    match ScarletbookSource::open_file(&dir, CancelToken::new(), Logger::off()) {
        Err(ReaderError::Scarletbook { what, .. }) => assert_eq!(what, "opening the image"),
        Err(e) => panic!("unexpected error {e:?}"),
        Ok(_) => panic!("opened a file that is no image"),
    }
}
