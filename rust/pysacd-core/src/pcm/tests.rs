use super::*;

fn settings(rate: u32) -> PcmSettings {
    PcmSettings { rate, filter: PcmFilter::Precise, cutoff: PcmCutoff::Standard, gain_db: 0.0 }
}

/// Idle DSD (0x69) is silence in PCM.
#[test]
fn silence_is_zero() {
    let mut c = PcmConverter::new(&settings(88_200), 2).unwrap();
    let area: Vec<Vec<u8>> = (0..4).map(|_| vec![0x69u8; c.frame_bytes()]).collect();
    let both = [area[1].as_slice(), area[2].as_slice()].concat();
    let mut out = vec![1i32; 2 * c.samples_per_frame() * 2];
    let clipped = c.convert(Some(&area[0]), &both, Some(&area[3]), 1, &mut out).unwrap();
    assert_eq!(clipped, 0);
    assert!(out.iter().all(|&s| s == 0));
}

/// Converting a run in two pieces, each with its neighbours, gives the bytes of the whole run.
#[test]
fn batching_does_not_change_samples() {
    for filter in [PcmFilter::Precise, PcmFilter::Pysacd] {
        let s = PcmSettings { filter, ..settings(88_200) };
        let mut c = PcmConverter::new(&s, 2).unwrap();
        let fb = c.frame_bytes();
        let mut seed = 12345u32;
        let mut frames: Vec<Vec<u8>> = Vec::new();
        for _ in 0..6 {
            frames.push(
                (0..fb)
                    .map(|_| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (seed >> 24) as u8
                    })
                    .collect(),
            );
        }
        let per = c.samples_per_frame() * 2;
        let whole = frames.concat();
        let mut a = vec![0i32; 6 * per];
        c.convert(None, &whole, None, 0, &mut a).unwrap();
        let first = frames[..3].concat();
        let second = frames[3..].concat();
        let mut b = vec![0i32; 6 * per];
        c.convert(None, &first, Some(&frames[3]), 0, &mut b[..3 * per]).unwrap();
        c.convert(Some(&frames[2]), &second, None, 3, &mut b[3 * per..]).unwrap();
        assert_eq!(a, b, "{filter:?}");
    }
}

#[test]
fn bad_settings_are_refused() {
    assert!(PcmConverter::new(&settings(44_100), 2).is_err());
    assert!(PcmConverter::new(&settings(88_200), 0).is_err());
    assert!(PcmConverter::new(&PcmSettings { gain_db: 99.0, ..settings(88_200) }, 2).is_err());
    assert!(PcmFilter::parse("fast").is_err());
    assert!(PcmCutoff::parse("wide").is_ok());
}

/// The run API's converter (`run::PcmConverter`) gives the samples of the direct call.
#[test]
fn run_trait_matches_direct_call() {
    use crate::run::PcmConverter as RunConverter;
    let s = PcmSettings { filter: PcmFilter::Pysacd, ..settings(88_200) };
    let mut c = PcmConverter::new(&s, 2).unwrap();
    let fb = c.frame_bytes();
    let mut seed = 99u32;
    let dsd: Vec<u8> = (0..4 * fb)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        })
        .collect();
    let per = c.samples_per_frame() * 2;
    let mut direct = vec![0i32; 2 * per];
    let clipped = c.convert(Some(&dsd[..fb]), &dsd[fb..3 * fb], Some(&dsd[3 * fb..]), 5, &mut direct).unwrap();
    let mut via = vec![0i32; 2 * per];
    assert_eq!(RunConverter::convert(&mut c, &dsd, 5, 1, 2, 1, &mut via).unwrap(), clipped);
    assert_eq!(direct, via);
    assert!(RunConverter::convert(&mut c, &dsd[1..], 5, 1, 2, 1, &mut via).is_err());
}

#[test]
fn version_rules_match_the_engine() {
    for ok in ["0.2.0", "0.2.1", "0.10.0", "1.0.0", "0.2.0+build5"] {
        assert!(version_ok(ok, false), "{ok}");
    }
    for bad in ["0.1.9", "0.2", "0.2.0.1", "", "v0.2.0", "0.2.x", "+0.2.0", "0.2.0-rc.1", "0.2.0-", "1000000.0.0"] {
        assert!(!version_ok(bad, false), "{bad}");
    }
    assert!(version_ok("0.2.0-rc.1", true));
    assert!(!version_ok("0.2.0-", true));
}

/// The version constant, the `=` pin in Cargo.toml and `dsd2pcm.lock` name one release.
#[test]
fn pin_matches_lock() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let toml = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(toml.contains(&format!("dsd2pcm = {{ version = \"={DSD2PCM_VERSION}\"")), "Cargo.toml pin");
    let lock = std::fs::read_to_string(root.join("../../dsd2pcm.lock")).unwrap();
    assert!(lock.contains(&format!("\"version\": \"{DSD2PCM_VERSION}\"")), "dsd2pcm.lock version");
}
