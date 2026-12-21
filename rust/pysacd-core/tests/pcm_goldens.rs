//! The PCM gate (`tests/fixtures/pcm-goldens.json`, made by `tools/pcm_goldens.py`): the
//! SHA-256 of the 24-bit PCM that the `dsd2pcm` crate gives for the generated inputs that need
//! no random generator: DSD silence (0x69), all ones (0xFF) and the synthetic music (two sines
//! through a first-order modulator, made as `tools/pcm_goldens.py` makes it), 20 frames,
//! converted in batches with their neighbours as the engine does. The noise inputs (Python's
//! seeded generator) stay with the Python gate (`tests/test_pcm_dsd2pcm.py`).

use pysacd_core::json;
use pysacd_core::pcm::{PcmConverter, PcmCutoff, PcmFilter, PcmSettings};
use pysacd_core::writers::pack_pcm24;

const FRAMES: usize = 20;
const BATCH: usize = 7;
const FRAME: usize = 4704;

/// (cos, sin) of 2 pi f / 2822400 for 1 kHz and 7 kHz, as written out in `tools/pcm_goldens.py`.
const TONES: [(u64, u64); 2] = [(0x3feffffacda93a18, 0x3f623ca52113ba91), (0x3fefff015eaeedae, 0x3f8fe9ce0d86cd11)];
/// (cos, sin) of each channel's phase.
const PHASES: [(u64, u64); 6] = [
    (0x3ff0000000000000, 0),
    (0x3fee921dd42f09ba, 0x3fd2e9cd95baba33),
    (0x3fea69263c485b15, 0x3fe2118d17a54159),
    (0x3fe3e43a9692e21d, 0x3fe91103985da840),
    (0x3fd730de943b79d4, 0x3fedd343a21a55c4),
    (0x3fb21bd54fc5f9a7, 0x3fefeb7a9b2c6d8b),
];

/// One channel of the music input: 0.25 sin(w1 i + p) + 0.25 sin(w2 i + p) through a first-order
/// 1-bit modulator, MSB first (the sines by rotation, in IEEE double arithmetic only).
fn modulate(nbits: usize, phase: (u64, u64)) -> Vec<u8> {
    let mut out = vec![0u8; nbits / 8];
    let ph = (f64::from_bits(phase.0), f64::from_bits(phase.1));
    let mut osc = [[ph.0, ph.1], [ph.0, ph.1]];
    let (mut integ, mut prev) = (0.0f64, 1.0f64);
    for i in 0..nbits {
        let x = 0.25 * osc[0][1] + 0.25 * osc[1][1];
        integ += x - prev;
        let bit = integ >= 0.0;
        prev = if bit { 1.0 } else { -1.0 };
        if bit {
            out[i >> 3] |= 1 << (7 - (i & 7));
        }
        for (o, t) in osc.iter_mut().zip(TONES) {
            let (c, s) = (f64::from_bits(t.0), f64::from_bits(t.1));
            let (a, b) = (o[0], o[1]);
            o[0] = a * c - b * s;
            o[1] = a * s + b * c;
        }
    }
    out
}

fn music_frames(channels: usize) -> Vec<Vec<u8>> {
    let chans: Vec<Vec<u8>> = (0..channels).map(|c| modulate(FRAMES * FRAME * 8, PHASES[c])).collect();
    (0..FRAMES)
        .map(|f| {
            let mut frame = vec![0u8; FRAME * channels];
            for (c, ch) in chans.iter().enumerate() {
                for (j, b) in ch[f * FRAME..(f + 1) * FRAME].iter().enumerate() {
                    frame[j * channels + c] = *b;
                }
            }
            frame
        })
        .collect()
}

fn sha256(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for chunk in m.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [t1.wrapping_add(t2), v[0], v[1], v[2], v[3].wrapping_add(t1), v[4], v[5], v[6]];
        }
        for i in 0..8 {
            h[i] = h[i].wrapping_add(v[i]);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

#[test]
fn sha256_known_answer() {
    assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

/// The whole area's PCM, converted `BATCH` frames at a time with the frames around each batch.
fn convert(frames: &[Vec<u8>], channels: usize, s: &PcmSettings) -> Vec<u8> {
    let mut c = PcmConverter::new(s, channels).unwrap();
    assert_eq!(c.frame_bytes(), frames[0].len());
    let per = c.samples_per_frame() * channels;
    let mut pcm = Vec::new();
    let mut at = 0;
    while at < FRAMES {
        let n = BATCH.min(FRAMES - at);
        let run = frames[at..at + n].concat();
        let before = (at > 0).then(|| frames[at - 1].as_slice());
        let after = (at + n < FRAMES).then(|| frames[at + n].as_slice());
        let mut out = vec![0i32; n * per];
        c.convert(before, &run, after, at as u64, &mut out).unwrap();
        let mut packed = Vec::new();
        pack_pcm24(&out, &mut packed);
        pcm.extend_from_slice(&packed);
        at += n;
    }
    pcm
}

#[test]
fn silence_and_ones_match_the_goldens() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/pcm-goldens.json");
    let goldens = json::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let cases = goldens.get("cases").unwrap();
    let combos: [(u32, PcmFilter, &str, PcmCutoff, &str); 7] = [
        (88_200, PcmFilter::Precise, "precise", PcmCutoff::Standard, "standard"),
        (88_200, PcmFilter::Precise, "precise", PcmCutoff::Low, "low"),
        (88_200, PcmFilter::Pysacd, "pysacd", PcmCutoff::Standard, "standard"),
        (176_400, PcmFilter::Precise, "precise", PcmCutoff::Standard, "standard"),
        (176_400, PcmFilter::Precise, "precise", PcmCutoff::Low, "low"),
        (176_400, PcmFilter::Precise, "precise", PcmCutoff::Wide, "wide"),
        (176_400, PcmFilter::Pysacd, "pysacd", PcmCutoff::Standard, "standard"),
    ];
    let mut checked = 0;
    for channels in [2usize, 6] {
        for source in ["silence", "ff", "music"] {
            let frames: Vec<Vec<u8>> = match source {
                "silence" => vec![vec![0x69u8; FRAME * channels]; FRAMES],
                "ff" => vec![vec![0xFFu8; FRAME * channels]; FRAMES],
                _ => music_frames(channels),
            };
            let mut runs: Vec<(u32, PcmFilter, &str, PcmCutoff, &str, f64)> = Vec::new();
            for (rate, f, fname, c, cname) in combos {
                for gain in [0.0, -3.0] {
                    runs.push((rate, f, fname, c, cname, gain));
                }
            }
            if source != "silence" {
                for (f, fname) in [(PcmFilter::Precise, "precise"), (PcmFilter::Pysacd, "pysacd")] {
                    for gain in [6.0, 24.0] {
                        runs.push((88_200, f, fname, PcmCutoff::Standard, "standard", gain));
                    }
                }
            }
            for (rate, filter, fname, cutoff, cname, gain_db) in runs {
                let name = format!("{source}-{channels}ch-{rate}-{fname}-{cname}-{gain_db:+}dB");
                let want = cases.get(&name).and_then(|v| v.as_str()).unwrap_or_else(|| panic!("{name} is not in the goldens"));
                let got = sha256(&convert(&frames, channels, &PcmSettings { rate, filter, cutoff, gain_db }));
                assert_eq!(got, want, "{name}");
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 100, "cases checked");
}
