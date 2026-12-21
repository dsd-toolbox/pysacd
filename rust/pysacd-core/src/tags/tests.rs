use super::*;

fn t(pairs: &[(&str, &[&str])]) -> Tags {
    pairs.iter().map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect())).collect()
}

fn sample() -> Tags {
    t(&[
        ("TITLE", &["Caf\u{e9} \u{266a}"]),
        ("ARTIST", &["A"]),
        ("ALBUM", &["Al"]),
        ("DATE", &["2001-02-03"]),
        ("ORIGINALDATE", &["1999"]),
        ("TRACKNUMBER", &["3"]),
        ("TRACKTOTAL", &["12"]),
        ("DISCNUMBER", &["1"]),
        ("MUSICBRAINZ_ALBUMID", &["abc"]),
        ("MUSICBRAINZ_TRACKID", &["rec-1"]),
        ("CATALOGNUMBER", &["CAT 1"]),
        ("COMMENT", &["hello"]),
    ])
}

#[test]
fn id3_v24_round_trip() {
    let tags = sample();
    let bytes = write_id3(&tags, None, 4).unwrap();
    assert_eq!(&bytes[0..5], b"ID3\x04\x00");
    assert_eq!(from_syncsafe(&bytes[6..10]), bytes.len() - 10);
    let back = read_id3(&bytes).unwrap();
    for key in ["TITLE", "ARTIST", "ALBUM", "DATE", "ORIGINALDATE", "TRACKNUMBER", "TRACKTOTAL",
        "MUSICBRAINZ_ALBUMID", "MUSICBRAINZ_TRACKID", "CATALOGNUMBER"] {
        assert_eq!(get(&back, key), get(&tags, key), "{key}");
    }
    assert_eq!(get(&back, "DISCNUMBER"), ["1"]);
    assert!(get(&back, "DISCTOTAL").is_empty());
}

#[test]
fn id3_v23_round_trip_with_cover() {
    let tags = sample();
    let cover = Cover { data: vec![1, 2, 3, 0, 255], mime: "image/jpeg".into() };
    let bytes = write_id3(&tags, Some(&cover), 3).unwrap();
    assert_eq!(bytes[3], 3);
    let back = read_id3(&bytes).unwrap();
    assert_eq!(get(&back, "TITLE"), get(&tags, "TITLE"));
    assert_eq!(get(&back, "DATE"), ["2001-02-03"]);
    assert_eq!(get(&back, "ORIGINALDATE"), ["1999"]);
    assert_eq!(get(&back, "MUSICBRAINZ_TRACKID"), ["rec-1"]);
    assert!(bytes.windows(4).any(|w| w == b"APIC"));
}

#[test]
fn id3_v24_several_values_and_txxx() {
    let tags = t(&[("MUSICBRAINZ_ARTISTID", &["a", "b"]), ("ARTIST", &["x", "y"]), ("MYKEY", &["v"])]);
    let bytes = write_id3(&tags, None, 4).unwrap();
    let back = read_id3(&bytes).unwrap();
    assert_eq!(get(&back, "MUSICBRAINZ_ARTISTID"), ["a", "b"]);
    assert_eq!(get(&back, "ARTIST"), ["x", "y"]);
    assert!(get(&back, "MYKEY").is_empty(), "unknown TXXX keys are not part of the identity");
}

#[test]
fn id3_bad_version_and_garbage() {
    assert!(write_id3(&Vec::new(), None, 2).is_err());
    assert!(read_id3(b"nope").is_none());
    assert!(read_id3(b"ID3\x04\x00\x00\x00\x00\x00\x7f").is_none());
}

#[test]
fn vorbis_comment_round_trip() {
    let tags = t(&[("TITLE", &["a=b"]), ("ARTIST", &["x", "y"])]);
    let body = vorbis_comment_body(&tags, "pysacd");
    assert_eq!(parse_vorbis_comment(&body).unwrap(), tags);
    assert!(parse_vorbis_comment(&body[..body.len() - 1]).is_none());
}

#[test]
fn flac_blocks_have_one_last_flag() {
    let cover = Cover { data: vec![9; 10], mime: "image/png".into() };
    let blocks = flac_blocks(&sample(), Some(&cover), "v", 100).unwrap();
    let mut file = b"fLaC".to_vec();
    // a STREAMINFO block (not last), then ours
    file.extend_from_slice(&flac_block(0, false, &[0u8; 34]).unwrap());
    file.extend_from_slice(&blocks);
    let mut at = 4;
    let mut kinds = Vec::new();
    loop {
        let last = file[at] & 0x80 != 0;
        kinds.push(file[at] & 0x7F);
        let len = (usize::from(file[at + 1]) << 16) | (usize::from(file[at + 2]) << 8) | usize::from(file[at + 3]);
        at += 4 + len;
        if last {
            break;
        }
    }
    assert_eq!(at, file.len());
    assert_eq!(kinds, [0, 4, 6, 1]);
    assert_eq!(get(&read_flac_tags(&file).unwrap(), "TITLE"), get(&sample(), "TITLE"));
    assert!(flac_metadata_size(&sample(), Some(&cover)) > 5000);
    assert!(read_flac_tags(b"RIFF").is_none());
}

#[test]
fn set_replaces_and_removes() {
    let mut x = t(&[("A", &["1"]), ("B", &["2"])]);
    set(&mut x, "A", vec!["3".into()]);
    set(&mut x, "B", vec![]);
    set(&mut x, "C", vec![]);
    assert_eq!(x, t(&[("A", &["3"])]));
}

#[test]
fn wav_chunk_append_and_replace() {
    let dir = std::env::temp_dir().join(format!("pysacd-tags-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.wav");
    let mut wav = vec![0u8; 0];
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(4u32 + 8 + 4).to_le_bytes());
    wav.extend_from_slice(b"WAVEdata");
    wav.extend_from_slice(&4u32.to_le_bytes());
    wav.extend_from_slice(&[1, 2, 3, 4]);
    std::fs::write(&path, &wav).unwrap();
    let id3 = write_id3(&sample(), None, 3).unwrap();
    append_id3_to_wav(&path, &id3).unwrap();
    append_id3_to_wav(&path, &id3).unwrap(); // replaces, does not stack
    let got = std::fs::read(&path).unwrap();
    assert_eq!(u32::from_le_bytes(got[4..8].try_into().unwrap()) as usize, got.len() - 8);
    assert_eq!(got.len() % 2, 0);
    assert_eq!(got.windows(4).filter(|w| *w == b"id3 ").count(), 1);
    let chunk = wav_id3_chunk(&got).unwrap();
    assert_eq!(&chunk[..id3.len()], &id3[..]);
    assert_eq!(get(&read_id3(chunk).unwrap(), "ALBUM"), ["Al"]);
    std::fs::remove_dir_all(&dir).unwrap();
}
