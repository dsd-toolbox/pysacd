//! Tags without mutagen: Vorbis comments and PICTURE blocks for FLAC, ID3v2.3 and ID3v2.4 tags
//! for DSF and WAV, and readers for both. Port of the tag half of `src/pysacd/tagging.py`
//! (`_ID3_TEXT`, `_ID3_TXXX`, `_fill_id3`, `read_tags`). No dependencies.
//!
//! Tags are Vorbis-comment style: an ordered list of `(KEY, values)`. The ID3 mapping is
//! Picard's, as in the Python code: known keys become text frames, the MusicBrainz ids
//! `TXXX` frames with Picard's descriptions, `MUSICBRAINZ_TRACKID` a `UFID`, `COMMENT` a
//! `COMM`, track and disc numbers `TRCK` and `TPOS` (`n/total`), and every other key a `TXXX`
//! frame named by the key.
//!
//! Assumptions (undo: change [`write_id3`]): ID3v2.3 text is UTF-16 with a byte order mark and
//! several values of one frame are joined with `/`; ID3v2.4 text is UTF-8 and the values are
//! separated by NUL. ID3v2.3 has no `TDRC` or `TDOR`, so the date is written as `TYER` (and
//! `TDAT`, `DDMM`, when the date has month and day) and the original date as `TORY`. No
//! unsynchronisation, no extended header, no padding, as the Python code asks for.

use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Vorbis-style tags in insertion order.
pub type Tags = Vec<(String, Vec<String>)>;

/// A front cover: the image bytes and their MIME type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cover {
    pub data: Vec<u8>,
    pub mime: String,
}

/// Vorbis key to ID3 text frame.
const ID3_TEXT: [(&str, &str); 16] = [
    ("TITLE", "TIT2"),
    ("ARTIST", "TPE1"),
    ("ALBUM", "TALB"),
    ("ALBUMARTIST", "TPE2"),
    ("DATE", "TDRC"),
    ("ORIGINALDATE", "TDOR"),
    ("GENRE", "TCON"),
    ("COMPOSER", "TCOM"),
    ("LYRICIST", "TEXT"),
    ("LABEL", "TPUB"),
    ("ISRC", "TSRC"),
    ("COPYRIGHT", "TCOP"),
    ("MEDIA", "TMED"),
    ("ENCODER", "TSSE"),
    ("ARTISTSORT", "TSOP"),
    ("ALBUMARTISTSORT", "TSO2"),
];

/// Vorbis key to the description of the `TXXX` frame (Picard's).
const ID3_TXXX: [(&str, &str); 8] = [
    ("MUSICBRAINZ_ALBUMID", "MusicBrainz Album Id"),
    ("MUSICBRAINZ_RELEASEGROUPID", "MusicBrainz Release Group Id"),
    ("MUSICBRAINZ_ARTISTID", "MusicBrainz Artist Id"),
    ("MUSICBRAINZ_ALBUMARTISTID", "MusicBrainz Album Artist Id"),
    ("MUSICBRAINZ_RELEASETRACKID", "MusicBrainz Release Track Id"),
    ("RELEASECOUNTRY", "MusicBrainz Album Release Country"),
    ("RELEASESTATUS", "MusicBrainz Album Status"),
    ("RELEASETYPE", "MusicBrainz Album Type"),
];

const MB_OWNER: &str = "http://musicbrainz.org";

fn lookup<'a>(table: &'a [(&'a str, &'a str)], key: &str) -> Option<&'a str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// The values of `key` in `tags`, empty if absent.
pub fn get<'a>(tags: &'a Tags, key: &str) -> &'a [String] {
    tags.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_slice()).unwrap_or(&[])
}

/// Set `key` to `values` (replacing it, keeping its place); an empty list removes it.
pub fn set(tags: &mut Tags, key: &str, values: Vec<String>) {
    match tags.iter().position(|(k, _)| k == key) {
        Some(i) if values.is_empty() => {
            tags.remove(i);
        }
        Some(i) => tags[i].1 = values,
        None if values.is_empty() => {}
        None => tags.push((key.to_string(), values)),
    }
}

// ------------------------------------------------------------------ FLAC

/// FLAC metadata block types used here.
pub const FLAC_VORBIS_COMMENT: u8 = 4;
pub const FLAC_PICTURE: u8 = 6;
pub const FLAC_PADDING: u8 = 1;

/// The body of a VORBIS_COMMENT block: vendor, then one `KEY=value` per value.
pub fn vorbis_comment_body(tags: &Tags, vendor: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor.as_bytes());
    let n: usize = tags.iter().map(|(_, v)| v.len()).sum();
    out.extend_from_slice(&(n as u32).to_le_bytes());
    for (key, values) in tags {
        for v in values {
            let line = format!("{key}={v}");
            out.extend_from_slice(&(line.len() as u32).to_le_bytes());
            out.extend_from_slice(line.as_bytes());
        }
    }
    out
}

/// The body of a PICTURE block for a front cover (type 3, description "Front"; width, height,
/// depth and colours 0 = unknown, as the Python code leaves them).
pub fn flac_picture_body(cover: &Cover) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&3u32.to_be_bytes());
    out.extend_from_slice(&(cover.mime.len() as u32).to_be_bytes());
    out.extend_from_slice(cover.mime.as_bytes());
    out.extend_from_slice(&5u32.to_be_bytes());
    out.extend_from_slice(b"Front");
    out.extend_from_slice(&[0u8; 16]);
    out.extend_from_slice(&(cover.data.len() as u32).to_be_bytes());
    out.extend_from_slice(&cover.data);
    out
}

/// A metadata block: the four-byte header, then `body`. `last` marks the last block of the file.
/// Fails when the body is longer than the 24-bit length allows.
pub fn flac_block(kind: u8, last: bool, body: &[u8]) -> Result<Vec<u8>, String> {
    if body.len() > 0xFF_FFFF {
        return Err(format!("FLAC metadata block of {} bytes is too long", body.len()));
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.push(kind | if last { 0x80 } else { 0 });
    out.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    out.extend_from_slice(body);
    Ok(out)
}

/// The blocks that follow STREAMINFO, ready to write: VORBIS_COMMENT, PICTURE (if any) and a
/// PADDING block of `padding` bytes (the last block; 0 for none), so that tags can later grow
/// without moving the audio. The caller writes STREAMINFO first, with its last flag clear.
pub fn flac_blocks(
    tags: &Tags,
    cover: Option<&Cover>,
    vendor: &str,
    padding: usize,
) -> Result<Vec<u8>, String> {
    let mut parts: Vec<(u8, Vec<u8>)> = vec![(FLAC_VORBIS_COMMENT, vorbis_comment_body(tags, vendor))];
    if let Some(c) = cover {
        parts.push((FLAC_PICTURE, flac_picture_body(c)));
    }
    if padding > 0 {
        parts.push((FLAC_PADDING, vec![0u8; padding]));
    }
    let mut out = Vec::new();
    let n = parts.len();
    for (i, (kind, body)) in parts.iter().enumerate() {
        out.extend_from_slice(&flac_block(*kind, i + 1 == n, body)?);
    }
    Ok(out)
}

/// Generous PADDING size for `tags` and `cover` (the Python `flac_metadata_size`).
pub fn flac_metadata_size(tags: &Tags, cover: Option<&Cover>) -> usize {
    let mut size = 1024
        + tags
            .iter()
            .map(|(k, vs)| vs.iter().map(|v| k.len() + 1 + v.len() + 4).sum::<usize>())
            .sum::<usize>();
    if let Some(c) = cover {
        size += c.data.len() + c.mime.len() + 64;
    }
    size + 4096
}

/// Parse a VORBIS_COMMENT body into tags (keys upper-cased, as the Python reader does).
pub fn parse_vorbis_comment(body: &[u8]) -> Option<Tags> {
    let mut at = 0usize;
    let u32le = |at: &mut usize| -> Option<usize> {
        let b = body.get(*at..*at + 4)?;
        *at += 4;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    let vendor = u32le(&mut at)?;
    at = at.checked_add(vendor)?;
    let count = u32le(&mut at)?;
    let mut tags: Tags = Vec::new();
    for _ in 0..count {
        let len = u32le(&mut at)?;
        let line = body.get(at..at.checked_add(len)?)?;
        at += len;
        let line = String::from_utf8_lossy(line);
        if let Some((k, v)) = line.split_once('=') {
            let k = k.to_uppercase();
            match tags.iter_mut().find(|(key, _)| *key == k) {
                Some((_, vs)) => vs.push(v.to_string()),
                None => tags.push((k, vec![v.to_string()])),
            }
        }
    }
    Some(tags)
}

/// The tags of a FLAC file's leading bytes (`fLaC` and the metadata blocks); `None` if they
/// are not FLAC metadata, an empty list if there is no comment block.
pub fn read_flac_tags(bytes: &[u8]) -> Option<Tags> {
    if bytes.get(0..4)? != b"fLaC" {
        return None;
    }
    let mut at = 4usize;
    let mut tags: Tags = Vec::new();
    loop {
        let h = bytes.get(at..at + 4)?;
        let last = h[0] & 0x80 != 0;
        let kind = h[0] & 0x7F;
        let len = (usize::from(h[1]) << 16) | (usize::from(h[2]) << 8) | usize::from(h[3]);
        let body = bytes.get(at + 4..at + 4 + len)?;
        if kind == FLAC_VORBIS_COMMENT {
            tags = parse_vorbis_comment(body)?;
        }
        at += 4 + len;
        if last {
            return Some(tags);
        }
    }
}

// ------------------------------------------------------------------ ID3v2

fn syncsafe(n: usize) -> [u8; 4] {
    [((n >> 21) & 0x7F) as u8, ((n >> 14) & 0x7F) as u8, ((n >> 7) & 0x7F) as u8, (n & 0x7F) as u8]
}

fn from_syncsafe(b: &[u8]) -> usize {
    b.iter().take(4).fold(0usize, |a, &x| (a << 7) | usize::from(x & 0x7F))
}

/// Text in the frame encoding: 3 = UTF-8, 1 = UTF-16 with a byte order mark.
fn enc_text(enc: u8, s: &str) -> Vec<u8> {
    if enc == 3 {
        return s.as_bytes().to_vec();
    }
    let mut out = vec![0xFF, 0xFE];
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

fn terminator(enc: u8) -> &'static [u8] {
    if enc == 3 {
        &[0]
    } else {
        &[0, 0]
    }
}

/// Several values as the text of one frame: NUL-separated (v2.4) or joined with `/` (v2.3).
fn join_values(enc: u8, values: &[String]) -> Vec<u8> {
    if enc == 3 {
        let mut out = Vec::new();
        for (i, v) in values.iter().enumerate() {
            if i > 0 {
                out.push(0);
            }
            out.extend_from_slice(v.as_bytes());
        }
        out
    } else {
        enc_text(enc, &values.join("/"))
    }
}

fn frame(id: &str, body: &[u8], version: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + body.len());
    out.extend_from_slice(id.as_bytes());
    if version == 4 {
        out.extend_from_slice(&syncsafe(body.len()));
    } else {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    }
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(body);
    out
}

fn text_frame(id: &str, enc: u8, values: &[String], version: u8) -> Vec<u8> {
    let mut body = vec![enc];
    body.extend_from_slice(&join_values(enc, values));
    frame(id, &body, version)
}

fn txxx_frame(desc: &str, enc: u8, values: &[String], version: u8) -> Vec<u8> {
    let mut body = vec![enc];
    body.extend_from_slice(&enc_text(enc, desc));
    body.extend_from_slice(terminator(enc));
    body.extend_from_slice(&join_values(enc, values));
    frame("TXXX", &body, version)
}

fn latin1(s: &str) -> Vec<u8> {
    s.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect()
}

/// A complete ID3v2 tag (`version` 3 or 4) for `tags` and an optional front cover, with no
/// padding: what the engine appends to a DSF file and what a WAV `id3 ` chunk holds.
pub fn write_id3(tags: &Tags, cover: Option<&Cover>, version: u8) -> Result<Vec<u8>, String> {
    if version != 3 && version != 4 {
        return Err(format!("ID3v2.{version} is not supported (3 or 4)"));
    }
    let enc: u8 = if version == 4 { 3 } else { 1 };
    let mut frames: Vec<u8> = Vec::new();
    for (key, values) in tags {
        if values.is_empty() || matches!(key.as_str(), "TRACKNUMBER" | "TRACKTOTAL" | "DISCNUMBER" | "DISCTOTAL") {
            continue;
        }
        if version == 3 && (key == "DATE" || key == "ORIGINALDATE") {
            let v = &values[0];
            let year: String = v.chars().take(4).collect();
            let id = if key == "DATE" { "TYER" } else { "TORY" };
            frames.extend(text_frame(id, enc, &[year], version));
            if key == "DATE" {
                let b = v.as_bytes();
                // YYYY-MM-DD..., as the Python code writes it
                let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
                if b.len() >= 10 && b[4] == b'-' && b[7] == b'-' && digits(5..7) && digits(8..10) {
                    let ddmm = format!("{}{}", &v[8..10], &v[5..7]);
                    frames.extend(text_frame("TDAT", enc, &[ddmm], version));
                }
            }
        } else if let Some(id) = lookup(&ID3_TEXT, key) {
            frames.extend(text_frame(id, enc, values, version));
        } else if key == "MUSICBRAINZ_TRACKID" {
            let mut body = latin1(MB_OWNER);
            body.push(0);
            body.extend_from_slice(values[0].as_bytes());
            frames.extend(frame("UFID", &body, version));
        } else if key == "COMMENT" {
            let mut body = vec![enc];
            body.extend_from_slice(b"eng");
            body.extend_from_slice(terminator(enc)); // empty description
            body.extend_from_slice(&join_values(enc, values));
            frames.extend(frame("COMM", &body, version));
        } else {
            let desc = lookup(&ID3_TXXX, key).unwrap_or(key.as_str());
            frames.extend(txxx_frame(desc, enc, values, version));
        }
    }
    for (id, num, tot) in [("TRCK", "TRACKNUMBER", "TRACKTOTAL"), ("TPOS", "DISCNUMBER", "DISCTOTAL")] {
        if let Some(n) = get(tags, num).first() {
            let s = match get(tags, tot).first() {
                Some(t) => format!("{n}/{t}"),
                None => n.clone(),
            };
            frames.extend(text_frame(id, enc, &[s], version));
        }
    }
    if let Some(c) = cover {
        let mut body = vec![enc];
        body.extend_from_slice(&latin1(&c.mime));
        body.push(0);
        body.push(3);
        body.extend_from_slice(&enc_text(enc, "Front"));
        body.extend_from_slice(terminator(enc));
        body.extend_from_slice(&c.data);
        frames.extend(frame("APIC", &body, version));
    }
    if frames.len() > 0x0FFF_FFFF {
        return Err("ID3 tag too large".into());
    }
    let mut out = Vec::with_capacity(10 + frames.len());
    out.extend_from_slice(b"ID3");
    out.extend_from_slice(&[version, 0, 0]);
    out.extend_from_slice(&syncsafe(frames.len()));
    out.extend_from_slice(&frames);
    Ok(out)
}

fn decode_text(enc: u8, b: &[u8]) -> String {
    match enc {
        0 => b.iter().map(|&c| c as char).collect(),
        1 | 2 => {
            let (big, rest) = match b {
                [0xFE, 0xFF, r @ ..] => (true, r),
                [0xFF, 0xFE, r @ ..] => (false, r),
                r => (enc == 2, r),
            };
            let units: Vec<u16> = rest
                .chunks_exact(2)
                .map(|p| if big { u16::from_be_bytes([p[0], p[1]]) } else { u16::from_le_bytes([p[0], p[1]]) })
                .collect();
            String::from_utf16_lossy(&units)
        }
        _ => String::from_utf8_lossy(b).into_owned(),
    }
}

/// Split `b` at its first terminator of encoding `enc`: the text before and the rest after.
fn split_term(enc: u8, b: &[u8]) -> (&[u8], &[u8]) {
    if enc == 1 || enc == 2 {
        let mut i = 0;
        while i + 1 < b.len() {
            if b[i] == 0 && b[i + 1] == 0 {
                return (&b[..i], &b[i + 2..]);
            }
            i += 2;
        }
    } else if let Some(i) = b.iter().position(|&c| c == 0) {
        return (&b[..i], &b[i + 1..]);
    }
    (b, &[])
}

/// Text values of a text frame body (after the encoding byte): NUL-separated.
fn text_values(enc: u8, b: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = b;
    loop {
        let (t, r) = split_term(enc, rest);
        out.push(decode_text(enc, t));
        if r.is_empty() {
            break;
        }
        rest = r;
    }
    out
}

/// The tags in an ID3v2.3 or v2.4 tag (what [`write_id3`] makes, and the same frames from other
/// writers), as Vorbis-style keys: the inverse of [`write_id3`]. `None` if `bytes` do not start
/// with a well-formed ID3v2 header.
pub fn read_id3(bytes: &[u8]) -> Option<Tags> {
    let h = bytes.get(0..10)?;
    if &h[0..3] != b"ID3" || !(3..=4).contains(&h[3]) {
        return None;
    }
    let version = h[3];
    let flags = h[5];
    let size = from_syncsafe(&h[6..10]);
    let mut body: Vec<u8> = bytes.get(10..10usize.checked_add(size)?)?.to_vec();
    if flags & 0x80 != 0 {
        // unsynchronisation: FF 00 -> FF
        let mut out = Vec::with_capacity(body.len());
        let mut i = 0;
        while i < body.len() {
            out.push(body[i]);
            if body[i] == 0xFF && body.get(i + 1) == Some(&0) {
                i += 1;
            }
            i += 1;
        }
        body = out;
    }
    let mut at = 0usize;
    if flags & 0x40 != 0 {
        let ext = body.get(0..4)?;
        at = if version == 4 { from_syncsafe(ext) } else { 4 + u32::from_be_bytes([ext[0], ext[1], ext[2], ext[3]]) as usize };
    }
    let mut out: Tags = Vec::new();
    let mut tyer: Option<String> = None;
    let mut tdat: Option<String> = None;
    while let Some(fh) = body.get(at..at + 10) {
        if fh[0] == 0 {
            break;
        }
        let id = std::str::from_utf8(&fh[0..4]).ok()?.to_string();
        let len = if version == 4 { from_syncsafe(&fh[4..8]) } else { u32::from_be_bytes([fh[4], fh[5], fh[6], fh[7]]) as usize };
        let data = body.get(at + 10..at.checked_add(10)?.checked_add(len)?)?;
        at += 10 + len;
        let Some(&enc) = data.first() else { continue };
        let rest = &data[1..];
        if id == "UFID" {
            let (owner, d) = split_term(0, data);
            if owner == MB_OWNER.as_bytes() {
                set(&mut out, "MUSICBRAINZ_TRACKID", vec![String::from_utf8_lossy(d).into_owned()]);
            }
            continue;
        }
        match id.as_str() {
            "TXXX" => {
                let (desc, text) = split_term(enc, rest);
                let desc = decode_text(enc, desc);
                let key = ID3_TXXX.iter().find(|(_, d)| *d == desc).map(|(k, _)| (*k).to_string()).or_else(|| {
                    matches!(desc.as_str(), "CATALOGNUMBER" | "BARCODE").then(|| desc.clone())
                });
                if let Some(k) = key {
                    set(&mut out, &k, text_values(enc, text));
                }
            }
            "TRCK" | "TPOS" => {
                let v = text_values(enc, rest).into_iter().next().unwrap_or_default();
                let (n, t) = v.split_once('/').unwrap_or((v.as_str(), ""));
                let (num, tot) = if id == "TRCK" { ("TRACKNUMBER", "TRACKTOTAL") } else { ("DISCNUMBER", "DISCTOTAL") };
                set(&mut out, num, vec![n.to_string()]);
                if !t.is_empty() {
                    set(&mut out, tot, vec![t.to_string()]);
                }
            }
            "TYER" => tyer = text_values(enc, rest).into_iter().next(),
            "TDAT" => tdat = text_values(enc, rest).into_iter().next(),
            "TORY" => set(&mut out, "ORIGINALDATE", text_values(enc, rest)),
            _ => {
                if let Some(key) = ID3_TEXT.iter().find(|(_, f)| *f == id).map(|(k, _)| *k) {
                    set(&mut out, key, text_values(enc, rest));
                }
            }
        }
    }
    if let Some(y) = tyer {
        let date = match tdat {
            Some(d) if d.len() == 4 && d.bytes().all(|c| c.is_ascii_digit()) => format!("{y}-{}-{}", &d[2..4], &d[0..2]),
            _ => y,
        };
        set(&mut out, "DATE", vec![date]);
    }
    Some(out)
}

// ------------------------------------------------------------------ WAV

/// Append `id3` to the WAV file at `path` as an `id3 ` chunk (padded to an even length) and
/// fix the RIFF size. Replaces an existing `id3 ` chunk only if it is the last chunk.
pub fn append_id3_to_wav(path: &Path, id3: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new().read(true).write(true).open(path)?;
    let mut head = [0u8; 12];
    f.read_exact(&mut head)?;
    if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a WAV file"));
    }
    // Walk the chunks to the end, so a trailing old id3 chunk can be cut off.
    let total = f.metadata()?.len();
    let mut at = 12u64;
    let mut end = 12u64;
    while at + 8 <= total {
        f.seek(SeekFrom::Start(at))?;
        let mut ch = [0u8; 8];
        f.read_exact(&mut ch)?;
        let len = u64::from(u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]));
        let next = at + 8 + len + (len & 1);
        if &ch[0..4] != b"id3 " && &ch[0..4] != b"ID3 " {
            end = next.min(total);
        } else if next < total {
            end = next; // an id3 chunk that is not last stays
        }
        at = next;
    }
    f.set_len(end)?;
    f.seek(SeekFrom::Start(end))?;
    let mut chunk = Vec::with_capacity(8 + id3.len() + 1);
    chunk.extend_from_slice(b"id3 ");
    chunk.extend_from_slice(&(id3.len() as u32).to_le_bytes());
    chunk.extend_from_slice(id3);
    if id3.len() & 1 == 1 {
        chunk.push(0);
    }
    f.write_all(&chunk)?;
    let riff = end + chunk.len() as u64 - 8;
    if riff > u64::from(u32::MAX) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "WAV too long for RIFF"));
    }
    f.seek(SeekFrom::Start(4))?;
    f.write_all(&(riff as u32).to_le_bytes())?;
    f.flush()
}

/// The ID3 tag bytes of the WAV file's `id3 ` chunk, if it has one.
pub fn wav_id3_chunk(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.get(0..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut at = 12usize;
    while let Some(ch) = bytes.get(at..at + 8) {
        let len = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]) as usize;
        let data = bytes.get(at + 8..at + 8 + len)?;
        if &ch[0..4] == b"id3 " || &ch[0..4] == b"ID3 " {
            return Some(data);
        }
        at += 8 + len + (len & 1);
    }
    None
}

#[cfg(test)]
mod tests;
