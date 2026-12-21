//! The Python gate (`tests/test_musicbrainz_match.py`, `tests/test_isrcsubmit.py`) ported, on the
//! same fixtures.

use super::*;
use crate::json;
use std::path::PathBuf;

const HYBRID: &str = "21800000-0000-4000-8000-000000000001";
const SET: &str = "21800000-0000-4000-8000-000000000002";
const CD_ONLY: &str = "21800000-0000-4000-8000-000000000003";
const STEREO_AREA: [f64; 4] = [4.25, 4.35, 4.05, 4.55];
const MC_AREA: [f64; 4] = [0.2, 0.3, 0.2, 0.4];

fn fixture(name: &str) -> Release {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/musicbrainz").join(name);
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    clean_release(&json::parse(&text).expect("fixture is JSON")).expect("fixture is a release")
}

fn area(secs: &[f64], mc: bool) -> AreaInfo {
    AreaInfo { tracks: secs.iter().map(|s| AreaTrack { duration_seconds: *s, isrc: String::new() }).collect(), is_multichannel: mc }
}

fn disc(stereo: Option<&[f64]>, set: u32, seq: u32) -> DiscInfo {
    DiscInfo { album_set_size: set, album_sequence_number: seq, stereo: stereo.map(|s| area(s, false)) }
}

fn rels(which: &[(&str, &str)]) -> Vec<(Release, String)> {
    which.iter().map(|(f, m)| (fixture(f), m.to_string())).collect()
}

#[test]
fn ids_and_arguments() {
    assert!(is_mbid(HYBRID));
    for bad in ["", "21800000-0000-4000-8000-00000000000G", "21800000-0000-4000-8000-0000000000011", "21800000000040008000000000000001"] {
        assert!(!is_mbid(bad), "{bad}");
    }
    let lettered = "0f0f0f0f-1111-4222-8333-44444444abcd";
    assert!(is_mbid(lettered));
    assert!(!is_mbid(&lettered.to_uppercase()));
    assert_eq!(release_id_arg(&format!(" {} ", lettered.to_uppercase())).unwrap(), lettered);
    assert!(release_id_arg("nope").is_err());
}

#[test]
fn user_agent_and_server() {
    assert_eq!(user_agent("1.2.3", Some("me@example.org")), "pysacd/1.2.3 ( me@example.org )");
    assert_eq!(user_agent("1.2.3", None), "pysacd/1.2.3 ( https://musicbrainz.org/doc/MusicBrainz_API )");
    assert_eq!(set_server("https://test.musicbrainz.org").unwrap(), "https://test.musicbrainz.org/ws/2");
    assert_eq!(set_server("https://h:8443/x").unwrap(), "https://h:8443/ws/2");
    for bad in ["http://test.musicbrainz.org", "https://", "ftp://x", "musicbrainz.org", "https:///x"] {
        assert!(set_server(bad).is_err(), "{bad}");
    }
}

#[test]
fn cover_hosts_are_strict() {
    let ok = ["https://coverartarchive.org/release/x", "https://ia800.us.archive.org/1/x.jpg", "https://archive.org:443/x", "https://ARCHIVE.org./x"];
    for u in ok {
        assert!(host_allowed(u, &COVER_HOSTS), "{u}");
    }
    let bad = [
        "http://archive.org/x",
        "https://evilarchive.org/x",
        "https://archive.org.evil.com/x",
        "https://archive.org@evil.com/x",
        "https://evil.com\\@archive.org/x",
        "https://archive.org:8443/x",
        "https://archive.org%2f.evil.com/x",
        "https://a..archive.org/x",
        "https://archive.org/x\n",
        "https://[::1]/x",
        "https:///x",
    ];
    for u in bad {
        assert!(!host_allowed(u, &COVER_HOSTS), "{u}");
    }
    assert!(allowed_url("https://musicbrainz.org/ws/2/x"));
    assert!(!allowed_url("http://musicbrainz.org/ws/2/x"));
}

#[test]
fn throttle_spaces_musicbrainz_only() {
    let t0 = Instant::now();
    let mut t = Throttle::new();
    assert_eq!(t.wait_for("musicbrainz.org", t0), Duration::ZERO);
    assert_eq!(t.wait_for("musicbrainz.org", t0 + Duration::from_millis(100)), Duration::from_millis(1000));
    // the second request is taken as sent after its wait: 1100 ms from t0 + 100 ms + 1000 ms
    assert_eq!(t.wait_for("test.musicbrainz.org", t0 + Duration::from_millis(1100)), Duration::from_millis(1100));
    assert_eq!(t.wait_for("coverartarchive.org", t0 + Duration::from_millis(1100)), Duration::ZERO);
    assert_eq!(t.wait_for("musicbrainz.org", t0 + Duration::from_millis(9000)), Duration::ZERO);
}

#[test]
fn queries() {
    assert_eq!(barcode_of("0 12345 67890 5").as_deref(), Some("012345678905"));
    assert_eq!(barcode_of("PYSACD-MB-218"), None);
    assert_eq!(barcode_of("000000000000"), None);
    assert_eq!(lucene_quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
    let q = search_queries("012345678905", "ABC 1", Some("T"), Some("A"));
    assert_eq!(q[0], ("barcode", "barcode:012345678905".to_string(), 25));
    assert_eq!(q[1], ("catno", "catno:\"ABC 1\"".to_string(), 25));
    assert_eq!(q.len(), 3, "the barcode is not asked again as a catalog number");
    assert_eq!(q[2], ("text", "release:\"T\" AND artist:\"A\"".to_string(), 10));
    assert_eq!(search_queries("0000", "", None, None).len(), 0);
}

#[test]
fn clean_release_drops_what_is_not_typed() {
    let v = json::parse(
        r#"{"id":"21800000-0000-4000-8000-000000000001","title":["x"],"date":null,"barcode":5,
            "artist-credit":[{"name":"A","artist":{"id":"bad","name":"A"}},{"artist":{"id":"0f0f0f0f-1111-4222-8333-444444444444","name":"B"},"joinphrase":" & "}],
            "media":[{"format":3,"position":"2","tracks":[{"id":"x","title":"T","length":-1,"position":4.0,
                       "recording":{"id":"21800000-0000-4000-8000-000000000009","isrcs":["USABC0412345",7]}},5,
                       {"length":"9"}]}, "x"]}"#,
    )
    .unwrap();
    let r = clean_release(&v).unwrap();
    assert_eq!((r.title, r.date, r.barcode), (None, None, None));
    assert_eq!(r.artist_credit.len(), 1);
    assert_eq!(credit_name(&r.artist_credit), "B & ");
    assert_eq!(r.media.len(), 1);
    let m = &r.media[0];
    assert_eq!((m.format.clone(), m.position), (None, Some(2)));
    assert_eq!(m.tracks.len(), 2);
    assert_eq!(m.tracks[0].id, None);
    assert_eq!((m.tracks[0].length, m.tracks[0].position), (None, None));
    assert_eq!(m.tracks[0].recording.as_ref().unwrap().isrcs, vec!["USABC0412345".to_string()]);
    assert_eq!(m.tracks[1].length, None);
    assert!(clean_release(&json::parse(r#"{"id":"nope"}"#).unwrap()).is_none());
    assert!(clean_release(&json::parse("[]").unwrap()).is_none());
}

#[test]
fn fixtures_parse() {
    let r = fixture("release-hybrid.json");
    assert_eq!(r.id, HYBRID);
    assert_eq!(r.media.len(), 3);
    assert_eq!(r.label_info[0].catalog_number.as_deref(), Some("PYSACD-MB-218"));
    assert_eq!(cover_urls(&r, "1200")[0], format!("{CAA}/release/{HYBRID}/front-1200"));
    assert!(cover_urls(&r, "full")[1].ends_with("/front"));
}

#[test]
fn physical_disc_numbers() {
    let r = fixture("release-two-disc-set.json");
    assert_eq!(physical_discs(&r.media), vec![1, 1, 1, 2, 2, 2]);
    assert_eq!(physical_discs(&fixture("release-cd-only.json").media), vec![1]);
}

#[test]
fn stereo_area_matches_its_layer() {
    let r = rels(&[("release-hybrid.json", "catno")]);
    let m = find_release(&r, &disc(Some(&STEREO_AREA), 1, 1), &area(&STEREO_AREA, false), 3.0).unwrap();
    assert_eq!((m.release.id.as_str(), m.medium.format.as_deref(), m.method.as_str()), (HYBRID, Some("Hybrid SACD (SACD layer, 2 channels)"), "catno"));
    assert!((m.score - 0.05).abs() < 1e-9);
    assert!(!m.via_stereo && m.warnings.is_empty());
}

#[test]
fn multichannel_matches_through_stereo_with_warning() {
    let r = rels(&[("release-hybrid.json", "catno")]);
    let m = find_release(&r, &disc(Some(&STEREO_AREA), 1, 1), &area(&MC_AREA, true), 3.0).unwrap();
    assert_eq!(m.medium.format.as_deref(), Some("Hybrid SACD (SACD layer, multichannel)"));
    assert!(m.via_stereo);
    assert!((m.score - 4.025).abs() < 1e-9);
    assert_eq!(m.warnings.len(), 1);
    assert!(m.warnings[0].contains("4.0 s on average (limit 3.0 s)"), "{}", m.warnings[0]);
    assert!(m.warnings[0].contains("stereo area"));
    // such a match is never submitted
    let e = plan(&m, &area(&MC_AREA, true), None).unwrap_err();
    assert!(e.0.contains("matched through the stereo area"), "{e}");
}

#[test]
fn multichannel_within_the_limit_needs_no_fallback() {
    let r = rels(&[("release-hybrid.json", "catno")]);
    let m = find_release(&r, &disc(Some(&STEREO_AREA), 1, 1), &area(&[4.0, 4.2, 4.0, 4.4], true), 3.0).unwrap();
    assert_eq!(m.medium.format.as_deref(), Some("Hybrid SACD (SACD layer, multichannel)"));
    assert!(!m.via_stereo && m.warnings.is_empty());
}

#[test]
fn track_count_mismatch_is_no_match() {
    let r = rels(&[("release-hybrid.json", "catno")]);
    let d = disc(Some(&STEREO_AREA), 1, 1);
    assert!(find_release(&r, &d, &area(&[0.2, 0.3, 0.2, 0.4, 0.3], true), 3.0).is_none());
    assert!(find_release(&r, &d, &area(&MC_AREA[..3], true), 3.0).is_none());
}

#[test]
fn stereo_must_pass_the_normal_limit() {
    let r = rels(&[("release-hybrid.json", "catno")]);
    for off in [3.1, 5.0] {
        let far: Vec<f64> = STEREO_AREA.iter().map(|x| x + off).collect();
        assert!(find_release(&r, &disc(Some(&far), 1, 1), &area(&MC_AREA, true), 3.0).is_none(), "{off}");
    }
}

#[test]
fn a_named_release_is_accepted_whatever_the_lengths() {
    let r = rels(&[("release-hybrid.json", "release-id")]);
    let m = find_release(&r, &disc(None, 1, 1), &area(&MC_AREA, true), 3.0).unwrap();
    assert_eq!((m.method.as_str(), m.medium.format.as_deref()), ("release-id", Some("Hybrid SACD (SACD layer, multichannel)")));
    assert!(!m.via_stereo);
}

#[test]
fn text_match_warns_and_is_refused_for_submission() {
    let r = rels(&[("release-hybrid.json", "text")]);
    let a = area(&STEREO_AREA, false);
    let m = find_release(&r, &disc(None, 1, 1), &a, 3.0).unwrap();
    assert!(m.warnings.iter().any(|w| w.contains("title search")));
    assert!(plan(&m, &a, None).unwrap_err().0.contains("refusing to submit"));
}

#[test]
fn cd_only_release_warns_about_its_format() {
    let r = rels(&[("release-cd-only.json", "catno")]);
    let m = find_release(&r, &disc(None, 1, 1), &area(&STEREO_AREA, false), 3.0).unwrap();
    assert_eq!(m.release.id, CD_ONLY);
    assert!(m.warnings.iter().any(|w| w.contains("not SACD")), "{:?}", m.warnings);
    // a multichannel area has no layer to match on a CD-only release
    assert!(find_release(&r, &disc(Some(&STEREO_AREA), 1, 1), &area(&MC_AREA, true), 3.0).is_none());
}

#[test]
fn second_disc_of_a_set_takes_its_own_layers() {
    let r = rels(&[("release-two-disc-set.json", "catno")]);
    let secs = [5.2, 5.4, 5.0, 5.6];
    let m = find_release(&r, &disc(None, 2, 2), &area(&secs, true), 3.0).unwrap();
    assert_eq!(m.release.id, SET);
    assert_eq!(m.medium.position, Some(6));
    assert_eq!(m.medium.tracks[0].length, Some(5200.0));
    assert_eq!(m.medium.format.as_deref(), Some("Hybrid SACD (SACD layer, multichannel)"));
}

fn isrc_match<'a>(rel: &'a Release, method: &str) -> Match<'a> {
    Match { release: rel, medium: &rel.media[0], score: 0.1, isrc_hits: 0, method: method.into(), warnings: vec![], via_stereo: false }
}

fn rec(n: usize, have: &[&str]) -> Track {
    Track {
        title: Some(format!("t{n}")),
        recording: Some(Recording {
            id: Some(format!("{n:08}-0000-4000-8000-000000000000")),
            isrcs: have.iter().map(|s| s.to_string()).collect(),
            ..Recording::default()
        }),
        ..Track::default()
    }
}

fn disc_area(isrcs: &[&str]) -> AreaInfo {
    AreaInfo { tracks: isrcs.iter().map(|i| AreaTrack { duration_seconds: 1.0, isrc: i.to_string() }).collect(), is_multichannel: false }
}

#[test]
fn isrc_normalising() {
    assert_eq!(normalise_isrc("usabc0412345").as_deref(), Some("USABC0412345"));
    assert_eq!(normalise_isrc(" US-AB1-04-12345 ").as_deref(), Some("USAB10412345"));
    for bad in ["", "000000000000", "USABC0000000", "USABC04123", "USABC041234567", "1SABC0412345", "US\x1b[2JC04123", "USABC04I2345", "US\"/><x0412345"] {
        assert_eq!(normalise_isrc(bad), None, "{bad:?}");
    }
}

#[test]
fn plan_actions() {
    let mut rel = Release { id: HYBRID.into(), ..Release::default() };
    let mut tracks: Vec<Track> = (0..6).map(|n| rec(n, &[])).collect();
    tracks[1].recording.as_mut().unwrap().isrcs = vec!["GBAAA0400002".into()];
    tracks[5].recording.as_mut().unwrap().id = None;
    rel.media.push(Medium { format: Some("Hybrid SACD (SACD layer, 2 channels)".into()), tracks, ..Medium::default() });
    let a = disc_area(&["GBAAA0400001", "GBAAA0400002", "", "000000000000", "GBAAA0400001", "GBAAA0400006"]);
    let p = plan(&isrc_match(&rel, "barcode"), &a, None).unwrap();
    let acts: Vec<Action> = p.items.iter().map(|i| i.action).collect();
    assert_eq!(acts, [Action::Submit, Action::Present, Action::None, Action::Invalid, Action::Duplicate, Action::Invalid]);
    assert_eq!(p.items[4].note, "same ISRC as track 1 on this disc");
    let sub = p.to_submit();
    assert_eq!(sub.len(), 1);
    assert_eq!(sub[0].isrc.as_deref(), Some("GBAAA0400001"));
}

#[test]
fn plan_conflict_with_another_recording() {
    let mut rel = Release { id: HYBRID.into(), ..Release::default() };
    rel.media.push(Medium { tracks: vec![rec(0, &[]), rec(1, &[])], ..Medium::default() });
    let a = disc_area(&["GBAAA0400001", "GBAAA0400002"]);
    let other = "99999999-0000-4000-8000-000000000000".to_string();
    let own = format!("{:08}-0000-4000-8000-000000000000", 1);
    let mut asked = Vec::new();
    let mut lookup = |isrc: &str| -> Result<Vec<String>, MbError> {
        asked.push(isrc.to_string());
        Ok(if isrc.ends_with('1') { vec![other.clone()] } else { vec![own.clone()] })
    };
    let p = plan(&isrc_match(&rel, "catno"), &a, Some(&mut lookup)).unwrap();
    assert_eq!((p.items[0].action, p.items[1].action), (Action::Conflict, Action::Submit));
    assert_eq!(p.items[0].note, format!("already on recording {other}"));
    assert_eq!(asked.len(), 2);
}

#[test]
fn plan_refuses_a_count_mismatch() {
    let mut rel = Release { id: HYBRID.into(), ..Release::default() };
    rel.media.push(Medium { tracks: vec![rec(0, &[])], ..Medium::default() });
    let e = plan(&isrc_match(&rel, "barcode"), &disc_area(&["GBAAA0400001", "GBAAA0400002"]), None).unwrap_err();
    assert_eq!(e.0, "medium has 1 tracks, the disc area 2");
}

#[test]
fn body_is_the_expected_xml() {
    let p = Plan {
        release_id: HYBRID.into(),
        medium: "m".into(),
        items: vec![
            Item { track: 1, title: String::new(), recording: Some(HYBRID.into()), isrc: Some("USABC0412345".into()), action: Action::Submit, note: String::new() },
            Item { track: 2, title: String::new(), recording: None, isrc: None, action: Action::None, note: String::new() },
        ],
    };
    assert_eq!(
        body(&p),
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><metadata xmlns=\"http://musicbrainz.org/ns/mmd-2.0#\"><recording-list count=\"1\"><recording id=\"{HYBRID}\"><isrc-list count=\"1\"><isrc id=\"USABC0412345\"/></isrc-list></recording></recording-list></metadata>"
        )
    );
    assert_eq!(xml_attr("a\"<&>"), "a&quot;&lt;&amp;&gt;");
    assert!(reply_ok(b"<message><text>OK</text></message>"));
    assert!(!reply_ok(b"<text>Bad</text>"));
}

#[test]
fn isrc_reply_keeps_only_mbids() {
    let v = json::parse(&format!(r#"{{"recordings":[{{"id":"{HYBRID}"}},{{"id":"x"}},3,{{}}]}}"#)).unwrap();
    assert_eq!(isrc_recordings(&v), vec![HYBRID.to_string()]);
    assert!(isrc_recordings(&json::parse("{\"recordings\":5}").unwrap()).is_empty());
    assert!(isrc_recordings(&json::parse("[]").unwrap()).is_empty());
}
