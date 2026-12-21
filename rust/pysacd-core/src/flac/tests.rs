use super::*;

fn temp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("pysacd-flac-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

/// A deterministic 24-bit signal: a slow triangle plus noise, full scale at the edges.
fn signal(frames: usize, ch: usize) -> Vec<i32> {
    let mut seed = 7u32;
    let mut v = Vec::with_capacity(frames * ch);
    for i in 0..frames {
        for c in 0..ch {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let tri = ((i * (c + 1)) % 2000) as i32 * 3000 - 3_000_000;
            let s = (tri + ((seed >> 20) as i32 - 2048)).clamp(-8_388_608, 8_388_607);
            v.push(s);
        }
    }
    v[0] = -8_388_608;
    v[ch] = 8_388_607;
    v
}

fn round_trip(frames: usize, ch: usize, feed: usize) {
    let path = temp(&format!("t-{frames}-{ch}-{feed}.flac"));
    let mut p = FlacParams::new(ch, 88_200);
    p.tags = vec![("TITLE".into(), vec!["x".into()]), ("ARTIST".into(), vec!["a".into(), "b".into()])];
    p.cover = Some(Cover { data: vec![1, 2, 3], mime: "image/png".into() });
    p.padding = 512;
    let mut enc = FlacEncoder::create(&path, &p).unwrap();
    let pcm = signal(frames, ch);
    let mut at = 0;
    while at < frames {
        let n = feed.min(frames - at);
        enc.process(&pcm[at * ch..(at + n) * ch], n).unwrap();
        at += n;
    }
    enc.finish().unwrap();
    enc.finish().unwrap();

    // tags through our own reader
    let bytes = std::fs::read(&path).unwrap();
    let tags = crate::tags::read_flac_tags(&bytes).unwrap();
    assert_eq!(tags, p.tags);

    // decoded samples and STREAMINFO MD5 through an independent decoder
    let mut r = claxon::FlacReader::open(&path).unwrap();
    let si = r.streaminfo();
    assert_eq!(si.sample_rate, 88_200);
    assert_eq!(si.channels as usize, ch);
    assert_eq!(si.bits_per_sample, 24);
    assert_eq!(si.samples, Some(frames as u64));
    let md5 = si.md5sum;
    let got: Vec<i32> = r.samples().map(|s| s.unwrap()).collect();
    assert_eq!(got.len(), pcm.len());
    assert_eq!(got, pcm, "decoded samples");
    let mut want_bytes = Vec::new();
    for s in &pcm {
        want_bytes.extend_from_slice(&s.to_le_bytes()[..3]);
    }
    assert_eq!(md5_of(&want_bytes), md5, "STREAMINFO MD5");
    drop(r);
    std::fs::remove_file(&path).unwrap();
}

/// MD5 (RFC 1321), enough for a test.
fn md5_of(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
        14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10,
        15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64).map(|i| ((i as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32).collect();
    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&((data.len() as u64) * 8).to_le_bytes());
    for chunk in m.chunks(64) {
        let w: Vec<u32> = chunk.chunks(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f2 = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(w[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f2.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, v) in [a0, b0, c0, d0].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

#[test]
fn md5_known_answers() {
    let hex = |d: [u8; 16]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
    assert_eq!(hex(md5_of(b"")), "d41d8cd98f00b204e9800998ecf8427e");
    assert_eq!(hex(md5_of(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
}

#[test]
fn stereo_whole_blocks() {
    round_trip(4096 * 3, 2, 1000);
}

#[test]
fn stereo_short_last_block() {
    round_trip(4096 * 2 + 777, 2, 4096);
}

#[test]
fn six_channels_small_feed() {
    round_trip(10_000, 6, 588);
}

#[test]
fn shorter_than_one_block() {
    round_trip(100, 2, 100);
}

#[test]
fn empty_file_has_zero_samples() {
    let path = temp("empty.flac");
    let mut enc = FlacEncoder::create(&path, &FlacParams::new(2, 88_200)).unwrap();
    enc.finish().unwrap();
    // claxon refuses a stream with no frames (block size 0), so read STREAMINFO by hand:
    // "fLaC", a 4-byte block header, then 34 bytes whose total-samples field is the low 4 bits
    // of byte 13 and bytes 14..18 of the block.
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"fLaC");
    let info = &bytes[8..42];
    let samples = (u64::from(info[13] & 0x0f) << 32) | u64::from(u32::from_be_bytes([info[14], info[15], info[16], info[17]]));
    assert_eq!(samples, 0);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn bad_params_are_refused() {
    let path = temp("bad.flac");
    assert!(FlacEncoder::create(&path, &FlacParams::new(0, 88_200)).is_err());
    assert!(FlacEncoder::create(&path, &FlacParams::new(2, 0)).is_err());
}
