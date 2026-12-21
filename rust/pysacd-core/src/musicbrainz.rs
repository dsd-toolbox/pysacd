//! MusicBrainz matching and ISRC submission planning, ported from `src/pysacd/musicbrainz.py`
//! and `src/pysacd/isrcsubmit.py` (P5). The Python modules stay the reference and the gate:
//! the tests here read the same fixtures (`tests/fixtures/musicbrainz`).
//!
//! What is here: validation of a release reply into well-typed data ([`clean_release`]), medium
//! scoring and the choice of release and medium ([`find_release`], with the multichannel route
//! through the stereo area), the ISRC submission plan and its XML body ([`plan`], [`body`]), the
//! URL and host rules, the request throttle and the User-Agent text.
//!
//! Also here: the request layer ([`client`]: spacing, retries, redirect rules, size caps, over a
//! [`client::Transport`] a caller supplies) and the OAuth token file ([`token`]).
//!
//! What is not here yet: a `Transport` that speaks TLS. It needs a TLS dependency, which gets its
//! own vetting in its own change. Nothing in this module opens a socket.
//!
//! Everything read from MusicBrainz is hostile text. This module keeps ids only in MBID form and
//! never builds a path, URL or XML from anything else; text for a terminal or a file name goes
//! through the caller's sanitiser.

use std::fmt;
use std::time::{Duration, Instant};

use crate::json::Json;

pub const API: &str = "https://musicbrainz.org/ws/2";
pub const CAA: &str = "https://coverartarchive.org";
pub const RELEASE_INC: &str = "artist-credits+labels+recordings+release-groups+isrcs";
/// The only hosts a cover download may be redirected to (subdomains included).
pub const COVER_HOSTS: [&str; 2] = ["coverartarchive.org", "archive.org"];
/// Largest MusicBrainz response read.
pub const MAX_JSON: usize = 8 << 20;
/// Largest cover image read.
pub const MAX_COVER: usize = 25 << 20;
/// Minimum spacing of requests to MusicBrainz (the service allows about one a second).
pub const MIN_SPACING: Duration = Duration::from_millis(1100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MbError(pub String);

impl fmt::Display for MbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MbError {}

fn err<T>(s: impl Into<String>) -> Result<T, MbError> {
    Err(MbError(s.into()))
}

// ---------------------------------------------------------------- ids, hosts, requests

/// A MusicBrainz id: a lowercase UUID.
pub fn is_mbid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, &c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(&c),
        })
}

/// A user-supplied release id in canonical form, or an error that says what is expected.
pub fn release_id_arg(value: &str) -> Result<String, MbError> {
    let rid = value.trim().to_lowercase();
    if !is_mbid(&rid) {
        return err("--mb-release is not a MusicBrainz release id (expected the 36-character id \
                    from the release's URL, like 0a1b2c3d-...-...)");
    }
    Ok(rid)
}

/// The text of the User-Agent header: `pysacd/<version> ( <contact or the API documentation> )`.
pub fn user_agent(version: &str, contact: Option<&str>) -> String {
    let c = match contact {
        Some(c) if !c.is_empty() => c,
        _ => "https://musicbrainz.org/doc/MusicBrainz_API",
    };
    format!("pysacd/{version} ( {c} )")
}

/// The API base for another server (for trying submissions); https only.
pub fn set_server(base: &str) -> Result<String, MbError> {
    let rest = match base.strip_prefix("https://") {
        Some(r) => r,
        None => return err("MusicBrainz server must be an https:// URL"),
    };
    let netloc = rest.split(|c| c == '/' || c == '?' || c == '#').next().unwrap_or("");
    if netloc.is_empty() || netloc.starts_with(':') || netloc.starts_with('@') || netloc.chars().any(|c| c <= ' ' || c == '\\') {
        return err("MusicBrainz server must be an https:// URL with a host");
    }
    Ok(format!("https://{netloc}/ws/2"))
}

fn host_name_ok(h: &str) -> bool {
    // [a-z0-9-]+(\.[a-z0-9-]+)*\.?
    let h = h.strip_suffix('.').unwrap_or(h);
    !h.is_empty()
        && h.split('.').all(|l| !l.is_empty() && l.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'))
}

/// Whether `url` is an https URL whose host is one of `hosts` or a subdomain of one.
///
/// Only a netloc that is exactly a plain host name, or that name and `:443`, passes: no user
/// information, `%`, backslash, empty label or other port, because a client may connect to
/// something other than the host a parser reports.
pub fn host_allowed(url: &str, hosts: &[&str]) -> bool {
    if url.chars().any(|c| c <= ' ' || c == '\u{7f}') {
        return false;
    }
    let rest = match url.get(..8) {
        Some(p) if p.eq_ignore_ascii_case("https://") => &url[8..],
        _ => return false,
    };
    let netloc = rest.split(|c| c == '/' || c == '?' || c == '#').next().unwrap_or("").to_ascii_lowercase();
    let host = netloc.strip_suffix(":443").unwrap_or(&netloc);
    if !host_name_ok(host) {
        return false;
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    hosts.iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

/// `https://` only (the Python client's loopback `http` exception is test scaffolding of its own
/// and is not ported).
pub fn allowed_url(url: &str) -> bool {
    url.get(..8).map_or(false, |p| p.eq_ignore_ascii_case("https://"))
}

/// Request spacing: tracks when the last request went out and says how long to wait before the
/// next. Only MusicBrainz hosts are delayed; others are only recorded. The caller sleeps.
#[derive(Debug, Default)]
pub struct Throttle {
    last: Option<Instant>,
}

impl Throttle {
    pub fn new() -> Self {
        Self { last: None }
    }

    /// The wait before a request to `host` made at `now`; the request is recorded as sent after it.
    pub fn wait_for(&mut self, host: &str, now: Instant) -> Duration {
        let host = host.to_ascii_lowercase();
        let mb = host == "musicbrainz.org" || host.ends_with(".musicbrainz.org");
        let wait = match self.last {
            Some(t) if mb => (t + MIN_SPACING).saturating_duration_since(now),
            _ => Duration::ZERO,
        };
        self.last = Some(now + wait);
        wait
    }
}

/// A Lucene phrase: the text in double quotes, with `\` and `"` escaped.
pub fn lucene_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The album catalog number as a UPC/EAN, when it is 12 to 14 digits and not all zeros.
pub fn barcode_of(album_catalog_number: &str) -> Option<String> {
    let s: String = album_catalog_number.chars().filter(|&c| c != ' ').collect();
    let digits = (12..=14).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit());
    if digits && !s.bytes().all(|c| c == b'0') {
        Some(s)
    } else {
        None
    }
}

/// Search queries for a disc, best methods first: `(method, query, limit)`. The caller runs them
/// as `release?query=...&limit=...` and gathers the release ids of the answers in order.
pub fn search_queries(
    album_catalog_number: &str,
    disc_catalog_number: &str,
    album_title: Option<&str>,
    album_artist: Option<&str>,
) -> Vec<(&'static str, String, u32)> {
    let mut out = Vec::new();
    let barcode = barcode_of(album_catalog_number);
    if let Some(b) = &barcode {
        out.push(("barcode", format!("barcode:{b}"), 25));
    }
    let mut seen: Vec<&str> = Vec::new();
    for c in [disc_catalog_number, album_catalog_number] {
        if c.is_empty() || seen.contains(&c) {
            continue;
        }
        seen.push(c);
        let blank = c.chars().filter(|&x| x != ' ').all(|x| x == '0');
        if !blank && Some(c) != barcode.as_deref() {
            out.push(("catno", format!("catno:{}", lucene_quote(c)), 25));
        }
    }
    if let Some(t) = album_title.filter(|t| !t.is_empty()) {
        let mut q = format!("release:{}", lucene_quote(t));
        if let Some(a) = album_artist.filter(|a| !a.is_empty()) {
            q.push_str(&format!(" AND artist:{}", lucene_quote(a)));
        }
        out.push(("text", q, 10));
    }
    out
}

/// "image/jpeg" or "image/png" from the magic bytes, whatever the server said.
pub fn image_type(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else {
        None
    }
}

// ---------------------------------------------------------------- validated release data

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Credit {
    pub name: String,
    pub joinphrase: String,
    pub artist_id: String,
    pub artist_name: String,
}

/// The artist credit as MusicBrainz displays it: names with their join phrases.
pub fn credit_name(credits: &[Credit]) -> String {
    credits.iter().map(|c| format!("{}{}", c.name, c.joinphrase)).collect()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recording {
    pub id: Option<String>,
    pub title: Option<String>,
    pub length: Option<f64>,
    pub isrcs: Vec<String>,
    pub artist_credit: Vec<Credit>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub id: Option<String>,
    pub title: Option<String>,
    pub number: Option<String>,
    /// Milliseconds.
    pub length: Option<f64>,
    pub position: Option<i64>,
    pub artist_credit: Vec<Credit>,
    pub recording: Option<Recording>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Medium {
    pub format: Option<String>,
    pub position: Option<i64>,
    pub tracks: Vec<Track>,
}

impl Medium {
    fn format_str(&self) -> &str {
        self.format.as_deref().unwrap_or("")
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LabelInfo {
    pub label_name: Option<String>,
    pub catalog_number: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Release {
    pub id: String,
    pub title: Option<String>,
    pub date: Option<String>,
    pub barcode: Option<String>,
    pub country: Option<String>,
    pub status: Option<String>,
    pub artist_credit: Vec<Credit>,
    pub release_group_id: Option<String>,
    pub first_release_date: Option<String>,
    pub primary_type: Option<String>,
    pub label_info: Vec<LabelInfo>,
    pub media: Vec<Medium>,
}

fn s(v: Option<&Json>) -> Option<String> {
    v.and_then(Json::as_str).map(str::to_owned)
}

fn mbid(v: Option<&Json>) -> Option<String> {
    v.and_then(Json::as_str).filter(|x| is_mbid(x)).map(str::to_owned)
}

fn num(v: Option<&Json>) -> Option<f64> {
    let f = match v? {
        Json::Int(i) => *i as f64,
        Json::Float(f) => *f,
        _ => return None,
    };
    if (0.0..1e12).contains(&f) {
        Some(f)
    } else {
        None
    }
}

fn int(v: Option<&Json>) -> Option<i64> {
    match v? {
        Json::Int(i) => (0..1i64 << 31).contains(i).then_some(*i),
        // bound the length first: only short all-digit strings count
        Json::Str(t) if t.len() <= 10 && !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit()) => {
            t.parse::<i64>().ok().filter(|n| *n < 1i64 << 31)
        }
        _ => None,
    }
}

fn credits(v: Option<&Json>) -> Vec<Credit> {
    let mut out = Vec::new();
    for c in v.map(|x| x.dicts()).unwrap_or_default() {
        let artist = match c.get("artist") {
            Some(a) if a.is_obj() => a,
            _ => continue,
        };
        let (id, name) = match (mbid(artist.get("id")), s(artist.get("name"))) {
            (Some(i), Some(n)) => (i, n),
            _ => continue,
        };
        out.push(Credit {
            name: s(c.get("name")).unwrap_or_else(|| name.clone()),
            joinphrase: s(c.get("joinphrase")).unwrap_or_default(),
            artist_id: id,
            artist_name: name,
        });
    }
    out
}

fn recording(v: Option<&Json>) -> Option<Recording> {
    let v = v.filter(|x| x.is_obj())?;
    let isrcs: Vec<String> = match v.get("isrcs") {
        Some(Json::Arr(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect(),
        _ => Vec::new(),
    };
    Some(Recording {
        id: mbid(v.get("id")),
        title: s(v.get("title")),
        length: num(v.get("length")),
        isrcs,
        artist_credit: credits(v.get("artist-credit")),
    })
}

fn track(v: &Json) -> Track {
    Track {
        id: mbid(v.get("id")),
        title: s(v.get("title")),
        number: s(v.get("number")),
        length: num(v.get("length")),
        position: int(v.get("position")),
        artist_credit: credits(v.get("artist-credit")),
        recording: recording(v.get("recording")),
    }
}

/// A release with only well-typed fields, or `None` without an MBID. Any field of third-party
/// data can be null, a list where a string belongs or a string where a number belongs; such a
/// field is dropped.
pub fn clean_release(v: &Json) -> Option<Release> {
    if !v.is_obj() {
        return None;
    }
    let id = mbid(v.get("id"))?;
    let mut rel = Release {
        id,
        title: s(v.get("title")),
        date: s(v.get("date")),
        barcode: s(v.get("barcode")),
        country: s(v.get("country")),
        status: s(v.get("status")),
        artist_credit: credits(v.get("artist-credit")),
        ..Release::default()
    };
    if let Some(rg) = v.get("release-group").filter(|x| x.is_obj()) {
        rel.release_group_id = mbid(rg.get("id"));
        rel.first_release_date = s(rg.get("first-release-date"));
        rel.primary_type = s(rg.get("primary-type"));
    }
    if let Some(li) = v.get("label-info") {
        for l in li.dicts() {
            rel.label_info.push(LabelInfo {
                label_name: l.get("label").filter(|x| x.is_obj()).and_then(|x| s(x.get("name"))),
                catalog_number: s(l.get("catalog-number")),
            });
        }
    }
    if let Some(m) = v.get("media") {
        for m in m.dicts() {
            rel.media.push(Medium {
                format: s(m.get("format")),
                position: int(m.get("position")),
                tracks: m.get("tracks").map(|t| t.dicts()).unwrap_or_default().into_iter().map(track).collect(),
            });
        }
    }
    Some(rel)
}

// ---------------------------------------------------------------- the disc's side

#[derive(Clone, Debug, Default)]
pub struct AreaTrack {
    pub duration_seconds: f64,
    /// The ISRC as the disc carries it (empty when it has none).
    pub isrc: String,
}

#[derive(Clone, Debug, Default)]
pub struct AreaInfo {
    pub tracks: Vec<AreaTrack>,
    pub is_multichannel: bool,
}

#[derive(Clone, Debug, Default)]
pub struct DiscInfo {
    pub album_set_size: u32,
    pub album_sequence_number: u32,
    /// The disc's stereo area, for a multichannel area to match through. `None` when the area
    /// being matched is the stereo area itself, or the disc has none.
    pub stereo: Option<AreaInfo>,
}

// ---------------------------------------------------------------- matching

/// Physical disc number for each medium. MusicBrainz lists each layer of a disc as its own
/// medium ("Hybrid SACD (CD layer)", "Hybrid SACD (SACD layer, 2 channels)", ...).
pub fn physical_discs(media: &[Medium]) -> Vec<u32> {
    let mut out = Vec::with_capacity(media.len());
    let mut n = 0u32;
    let mut base: Option<String> = None;
    let mut seen: Vec<String> = Vec::new();
    for m in media {
        let f = m.format_str();
        let b = f.split(" (").next().unwrap_or("");
        let layered = f.contains('(') && (f.contains("layer") || f.contains("channel"));
        let new_disc = !layered
            || base.as_deref() != Some(b)
            || seen.iter().any(|x| x == f)
            || (f.contains("(CD layer") && !seen.is_empty());
        if new_disc {
            n += 1;
            base = Some(b.to_owned());
            seen.clear();
        }
        seen.push(f.to_owned());
        out.push(n);
    }
    out
}

/// `(mean |duration difference| in seconds, ISRC hits)` of a medium for an area, or `None` when
/// the track counts differ. 99.0 when no track has a length.
pub fn score_medium(medium: &Medium, area: &AreaInfo) -> Option<(f64, u32)> {
    if medium.tracks.len() != area.tracks.len() {
        return None;
    }
    let mut diffs = Vec::new();
    let mut hits = 0;
    for (mt, at) in medium.tracks.iter().zip(&area.tracks) {
        if let Some(l) = mt.length.filter(|l| *l != 0.0) {
            diffs.push((l / 1000.0 - at.duration_seconds).abs());
        }
        if !at.isrc.is_empty() {
            if let Some(r) = &mt.recording {
                if r.isrcs.iter().any(|x| *x == at.isrc) {
                    hits += 1;
                }
            }
        }
    }
    let score = if diffs.is_empty() { 99.0 } else { diffs.iter().sum::<f64>() / diffs.len() as f64 };
    Some((score, hits))
}

#[derive(Clone, Debug)]
pub struct Match<'a> {
    pub release: &'a Release,
    pub medium: &'a Medium,
    /// Mean |duration difference| in seconds.
    pub score: f64,
    pub isrc_hits: u32,
    /// "barcode", "catno", "text" or "release-id".
    pub method: String,
    pub warnings: Vec<String>,
    /// A multichannel area matched through the disc's stereo area, not its own track lengths.
    pub via_stereo: bool,
}

fn best_medium<'a>(releases: &'a [(Release, String)], disc: &DiscInfo, area: &AreaInfo) -> Option<Match<'a>> {
    let mut best: Option<Match<'a>> = None;
    let mut best_rank = 0.0f64;
    for (rel, method) in releases {
        let discs = physical_discs(&rel.media);
        for (mi, medium) in rel.media.iter().enumerate() {
            let (score, hits) = match score_medium(medium, area) {
                Some(x) => x,
                None => continue,
            };
            let fmt = medium.format_str();
            let mut rank = score - f64::from(hits) * 0.2;
            if fmt.contains("SACD") && !fmt.contains("(CD layer") {
                rank -= 0.5;
            }
            if fmt.contains("(CD layer") {
                rank += 0.5;
            }
            if fmt.contains("multichannel") == area.is_multichannel && fmt.contains("channel") {
                rank -= 0.5;
            }
            if disc.album_set_size > 1 && discs[mi] == disc.album_sequence_number {
                rank -= 1.0;
            }
            if best.is_none() || rank < best_rank {
                best_rank = rank;
                best = Some(Match {
                    release: rel,
                    medium,
                    score,
                    isrc_hits: hits,
                    method: method.clone(),
                    warnings: Vec::new(),
                    via_stereo: false,
                });
            }
        }
    }
    best
}

fn confident(m: &Match, area: &AreaInfo, max_mean_diff: f64) -> bool {
    m.score <= max_mean_diff
        || m.isrc_hits as usize >= std::cmp::max(1, area.tracks.len() / 2)
        || m.method == "release-id"
}

fn via_stereo<'a>(releases: &'a [(Release, String)], disc: &DiscInfo, area: &AreaInfo, max_mean_diff: f64) -> Option<Match<'a>> {
    let stereo = disc.stereo.as_ref()?;
    let sm = best_medium(releases, disc, stereo)?;
    if !confident(&sm, stereo, max_mean_diff) {
        return None;
    }
    let rel = sm.release;
    let fmt = sm.medium.format_str();
    if !fmt.contains("SACD") || fmt.contains("(CD layer") || fmt.contains("multichannel") {
        return None;
    }
    let discs = physical_discs(&rel.media);
    let idx = rel.media.iter().position(|m| std::ptr::eq(m, sm.medium))?;
    let discno = discs[idx];
    let mc: Vec<&Medium> = rel
        .media
        .iter()
        .zip(&discs)
        .filter(|(m, n)| {
            **n == discno && m.format_str().contains("SACD") && m.format_str().contains("multichannel") && m.tracks.len() == area.tracks.len()
        })
        .map(|(m, _)| m)
        .collect();
    if mc.len() != 1 {
        return None;
    }
    let (score, hits) = score_medium(mc[0], area)?;
    let warning = format!(
        "multichannel track lengths differ from MusicBrainz's by {score:.1} s on average (limit {max_mean_diff:.1} s); \
         matched through the disc's stereo area, which matches this release by {:.1} s",
        sm.score
    );
    Some(Match {
        release: rel,
        medium: mc[0],
        score,
        isrc_hits: hits,
        method: sm.method.clone(),
        warnings: vec![warning],
        via_stereo: true,
    })
}

/// The release and medium for `area` among `releases` (each with the method that found it:
/// "barcode", "catno", "text" or "release-id"), or `None` without a confident match.
///
/// A match is confident when the medium has the area's track count and its track lengths are
/// within `max_mean_diff` seconds of the area's on average, or ISRCs match on at least half the
/// tracks, or the release was named. A multichannel area that misses this can still match
/// through the disc's stereo area; the match then has `via_stereo` set and a warning.
pub fn find_release<'a>(
    releases: &'a [(Release, String)],
    disc: &DiscInfo,
    area: &AreaInfo,
    max_mean_diff: f64,
) -> Option<Match<'a>> {
    let mut best = best_medium(releases, disc, area).filter(|m| confident(m, area, max_mean_diff));
    if best.is_none() && area.is_multichannel {
        best = via_stereo(releases, disc, area, max_mean_diff);
    }
    let mut best = best?;
    let fmt = best.medium.format_str();
    if !fmt.contains("SACD") || fmt.contains("(CD layer") {
        best.warnings.push(format!("matched medium format is '{}', not SACD", best.medium.format_str()));
    }
    if best.method == "text" {
        best.warnings.push("matched by title search: release-level data (date, label, catalog) may be a different pressing".into());
    }
    Some(best)
}

/// The Cover Art Archive URLs to try for a release's front cover: the release, then its group.
pub fn cover_urls(release: &Release, size: &str) -> Vec<String> {
    let suffix = if size == "full" { "front".to_owned() } else { format!("front-{size}") };
    let mut urls = vec![format!("{CAA}/release/{}/{suffix}", release.id)];
    if let Some(rg) = &release.release_group_id {
        urls.push(format!("{CAA}/release-group/{rg}/{suffix}"));
    }
    urls
}

// ---------------------------------------------------------------- ISRC submission

/// The canonical 12-character ISRC, or `None` if `raw` is not a plausible one (CCXXXYYNNNNN;
/// the designation part all zeros is refused).
pub fn normalise_isrc(raw: &str) -> Option<String> {
    let t: String = raw.trim().to_ascii_uppercase().replace('-', "");
    let b = t.as_bytes();
    if b.len() != 12 {
        return None;
    }
    let ok = b[..2].iter().all(u8::is_ascii_uppercase)
        && b[2..5].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && b[5..].iter().all(u8::is_ascii_digit)
        && &t[5..] != "0000000";
    ok.then_some(t)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Submit,
    Present,
    Conflict,
    Invalid,
    None,
    Duplicate,
}

impl Action {
    /// The words the Python client shows for an action.
    pub fn text(self) -> &'static str {
        match self {
            Action::Submit => "add",
            Action::Present => "already there",
            Action::Conflict => "skip (conflict)",
            Action::Invalid => "skip",
            Action::None => "no ISRC on disc",
            Action::Duplicate => "skip (duplicate)",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub track: usize,
    pub title: String,
    pub recording: Option<String>,
    pub isrc: Option<String>,
    pub action: Action,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub release_id: String,
    pub medium: String,
    pub items: Vec<Item>,
}

impl Plan {
    pub fn to_submit(&self) -> Vec<&Item> {
        self.items.iter().filter(|i| i.action == Action::Submit).collect()
    }
}

/// Decide, track by track, what to submit. `recordings_with_isrc` asks MusicBrainz which
/// recordings already carry an ISRC (the caller runs `isrc/<ISRC>`; a 404 is an empty list);
/// pass `None` to skip that check. Refuses a title-search match and a multichannel area matched
/// through the stereo area, and a medium whose track count differs from the area's.
pub fn plan(
    m: &Match,
    area: &AreaInfo,
    lookup: Option<&mut dyn FnMut(&str) -> Result<Vec<String>, MbError>>,
) -> Result<Plan, MbError> {
    if !matches!(m.method.as_str(), "barcode" | "catno" | "release-id") {
        return err(format!("refusing to submit ISRCs for a {:?} match; pass --mb-release", m.method));
    }
    if m.via_stereo {
        return err("refusing to submit ISRCs for a multichannel area matched through the stereo area; pass --mb-release");
    }
    let mtracks = &m.medium.tracks;
    if mtracks.len() != area.tracks.len() {
        return err(format!("medium has {} tracks, the disc area {}", mtracks.len(), area.tracks.len()));
    }
    let mut p = Plan {
        release_id: m.release.id.clone(),
        medium: m.medium.format.clone().filter(|f| !f.is_empty()).unwrap_or_else(|| "?".into()),
        items: Vec::new(),
    };
    let mut seen: Vec<(String, usize)> = Vec::new();
    for (i, (mt, at)) in mtracks.iter().zip(&area.tracks).enumerate() {
        let n = i + 1;
        let rec = mt.recording.as_ref();
        let rid = rec.and_then(|r| r.id.clone());
        let title: String = mt.title.as_deref().filter(|t| !t.is_empty()).or(rec.and_then(|r| r.title.as_deref())).unwrap_or("").chars().take(200).collect();
        let isrc = normalise_isrc(&at.isrc);
        let mut it = Item { track: n, title, recording: rid.clone(), isrc: isrc.clone(), action: Action::Submit, note: String::new() };
        let first = isrc.as_ref().and_then(|x| seen.iter().find(|(s, _)| s == x)).map(|(_, t)| *t);
        if at.isrc.is_empty() {
            it.action = Action::None;
        } else if isrc.is_none() {
            it.action = Action::Invalid;
            it.note = "malformed or all-zero ISRC on the disc".into();
        } else if rid.is_none() {
            it.action = Action::Invalid;
            it.note = "no recording id on MusicBrainz".into();
        } else if let Some(t) = first {
            it.action = Action::Duplicate;
            it.note = format!("same ISRC as track {t} on this disc");
        } else if rec.map_or(false, |r| r.isrcs.iter().any(|x| Some(x) == isrc.as_ref())) {
            it.action = Action::Present;
        }
        if let Some(x) = &isrc {
            if it.action != Action::Duplicate && !seen.iter().any(|(s, _)| s == x) {
                seen.push((x.clone(), n));
            }
        }
        p.items.push(it);
    }
    if let Some(lookup) = lookup {
        for it in p.items.iter_mut().filter(|i| i.action == Action::Submit) {
            let isrc = it.isrc.clone().unwrap_or_default();
            let others: Vec<String> = lookup(&isrc)?.into_iter().filter(|r| Some(r) != it.recording.as_ref()).collect();
            if !others.is_empty() {
                it.action = Action::Conflict;
                it.note = format!("already on recording {}", others.iter().take(3).cloned().collect::<Vec<_>>().join(", "));
            }
        }
    }
    Ok(p)
}

/// The recording ids of an `isrc/<ISRC>` reply that are MBIDs (any shape may come back).
pub fn isrc_recordings(reply: &Json) -> Vec<String> {
    match reply.get("recordings") {
        Some(r) => r.dicts().into_iter().filter_map(|x| mbid(x.get("id"))).collect(),
        None => Vec::new(),
    }
}

fn xml_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The XML MusicBrainz expects for `POST /ws/2/recording`.
pub fn body(p: &Plan) -> String {
    let items = p.to_submit();
    let recs: String = items
        .iter()
        .map(|i| {
            format!(
                "<recording id=\"{}\"><isrc-list count=\"1\"><isrc id=\"{}\"/></isrc-list></recording>",
                xml_attr(i.recording.as_deref().unwrap_or("")),
                xml_attr(i.isrc.as_deref().unwrap_or(""))
            )
        })
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><metadata xmlns=\"http://musicbrainz.org/ns/mmd-2.0#\">\
         <recording-list count=\"{}\">{recs}</recording-list></metadata>",
        items.len()
    )
}

/// Whether a submission reply says OK.
pub fn reply_ok(reply: &[u8]) -> bool {
    reply.windows(15).any(|w| w == b"<text>OK</text>")
}

pub mod client;
pub mod token;

#[cfg(test)]
mod tests;
