//! The request layer of the MusicBrainz client (ported from `_get` and `_Redirects` in
//! `src/pysacd/musicbrainz.py`), without a network: the bytes move through a [`Transport`],
//! which a caller supplies (the TLS one is a separate change). This layer owns the rules:
//! request spacing, retries with back-off on 429 and 503, redirects only to https URLs (and, for
//! covers, only to the allowed hosts), and the size cap of every body.

use super::{allowed_url, host_allowed, MbError, Throttle};
use std::time::{Duration, Instant};

pub const MAX_REDIRECTS: usize = 5;
pub const DEFAULT_RETRIES: usize = 5;
pub const JSON_DEADLINE: Duration = Duration::from_secs(60);
pub const COVER_DEADLINE: Duration = Duration::from_secs(300);

/// One request the transport must send. It must not follow redirects, must stop reading after
/// `limit` bytes (and report more with `truncated`), and must give up at `deadline`.
#[derive(Debug, Clone)]
pub struct Request<'a> {
    pub url: &'a str,
    pub user_agent: &'a str,
    pub accept: &'a str,
    pub limit: usize,
    pub deadline: Duration,
}

#[derive(Debug, Clone, Default)]
pub struct Response {
    pub status: u16,
    pub location: Option<String>,
    pub content_type: String,
    pub body: Vec<u8>,
    /// The body was longer than `limit`.
    pub truncated: bool,
}

pub trait Transport {
    /// Send one GET. `Err` is a network failure (connect, TLS, timeout, reset); it is retried.
    fn get(&mut self, req: &Request<'_>) -> Result<Response, String>;
    fn now(&self) -> Instant;
    fn sleep(&mut self, d: Duration);
}

pub struct Client<T: Transport> {
    pub transport: T,
    throttle: Throttle,
    user_agent: String,
}

/// The origin (`https://host`) of an absolute URL, for resolving a redirect to a path.
fn origin(url: &str) -> Option<&str> {
    let rest = url.get(8..)?;
    let end = rest.find(|c| c == '/' || c == '?' || c == '#').unwrap_or(rest.len());
    Some(&url[..8 + end])
}

/// The URL a `Location` header names: absolute, or a path on the same origin. Anything else is
/// returned as is and fails the https check.
fn resolve(base: &str, location: &str) -> String {
    if location.starts_with('/') && !location.starts_with("//") {
        if let Some(o) = origin(base) {
            return format!("{o}{location}");
        }
    }
    location.to_string()
}

fn host_of(url: &str) -> &str {
    let rest = url.get(8..).unwrap_or("");
    let netloc = rest.split(|c| c == '/' || c == '?' || c == '#').next().unwrap_or("");
    netloc.strip_suffix(":443").unwrap_or(netloc)
}

impl<T: Transport> Client<T> {
    pub fn new(transport: T, user_agent: String) -> Self {
        Self { transport, throttle: Throttle::new(), user_agent }
    }

    /// GET `url`: the body and its content type. `redirect_hosts` limits where a redirect may go.
    pub fn get(
        &mut self,
        url: &str,
        accept: &str,
        retries: usize,
        limit: usize,
        deadline: Duration,
        redirect_hosts: Option<&[&str]>,
    ) -> Result<(Vec<u8>, String), MbError> {
        if !allowed_url(url) {
            return Err(MbError(format!("{url}: only https:// URLs are used")));
        }
        for attempt in 0..retries {
            let wait = self.throttle.wait_for(host_of(url), self.transport.now());
            if !wait.is_zero() {
                self.transport.sleep(wait);
            }
            let last = attempt + 1 == retries;
            let mut current = url.to_string();
            let mut hops = 0;
            let outcome = loop {
                let req = Request { url: &current, user_agent: &self.user_agent, accept, limit, deadline };
                let resp = match self.transport.get(&req) {
                    Ok(r) => r,
                    Err(e) => break Err(e),
                };
                if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                    let Some(loc) = resp.location.as_deref() else {
                        return Err(MbError(format!("HTTP {} for {url}", resp.status)));
                    };
                    let next = resolve(&current, loc);
                    if allowed_url(&next) {
                        if let Some(hosts) = redirect_hosts {
                            if !host_allowed(&next, hosts) {
                                return Err(MbError(format!(
                                    "redirect to {} refused: only {} hosts are followed here",
                                    host_of(&next).chars().take(80).collect::<String>(),
                                    hosts.join(" and ")
                                )));
                            }
                        }
                    } else {
                        return Err(MbError(format!(
                            "{current}: HTTP {}: redirect to a non-https or malformed URL refused",
                            resp.status
                        )));
                    }
                    hops += 1;
                    if hops > MAX_REDIRECTS {
                        return Err(MbError(format!("{url}: more than {MAX_REDIRECTS} redirects")));
                    }
                    current = next;
                    continue;
                }
                break Ok(resp);
            };
            match outcome {
                Ok(r) if (200..300).contains(&r.status) => {
                    if r.truncated || r.body.len() > limit {
                        return Err(MbError(format!("{url}: response larger than {limit} bytes")));
                    }
                    let ct = r.content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
                    return Ok((r.body, ct));
                }
                Ok(r) if r.status == 404 => return Err(MbError(format!("not found: {url}"))),
                Ok(r) if matches!(r.status, 429 | 503) && !last => {
                    self.transport.sleep(Duration::from_secs(2u64 << attempt));
                }
                Ok(r) => return Err(MbError(format!("HTTP {} for {url}", r.status))),
                Err(e) if !last => {
                    let _ = e;
                    self.transport.sleep(Duration::from_secs(2));
                }
                Err(e) => {
                    let e: String = e.chars().take(200).collect();
                    return Err(MbError(format!("{url}: {e}")));
                }
            }
        }
        Err(MbError(format!("giving up on {url}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct Fake {
        replies: VecDeque<Result<Response, String>>,
        seen: Vec<String>,
        slept: Vec<Duration>,
        t0: Instant,
    }

    impl Fake {
        fn new(replies: Vec<Result<Response, String>>) -> Self {
            Self { replies: replies.into(), seen: vec![], slept: vec![], t0: Instant::now() }
        }
    }

    impl Transport for Fake {
        fn get(&mut self, req: &Request<'_>) -> Result<Response, String> {
            self.seen.push(req.url.to_string());
            self.replies.pop_front().expect("unexpected request")
        }
        fn now(&self) -> Instant {
            self.t0 + self.slept.iter().sum::<Duration>()
        }
        fn sleep(&mut self, d: Duration) {
            self.slept.push(d);
        }
    }

    fn ok(body: &[u8]) -> Result<Response, String> {
        Ok(Response { status: 200, content_type: "Application/JSON; charset=utf-8".into(), body: body.to_vec(), ..Default::default() })
    }

    fn status(code: u16) -> Result<Response, String> {
        Ok(Response { status: code, ..Default::default() })
    }

    fn redirect(to: &str) -> Result<Response, String> {
        Ok(Response { status: 302, location: Some(to.into()), ..Default::default() })
    }

    fn client(replies: Vec<Result<Response, String>>) -> Client<Fake> {
        Client::new(Fake::new(replies), "ua".into())
    }

    const URL: &str = "https://musicbrainz.org/ws/2/release/x";

    fn get(c: &mut Client<Fake>, hosts: Option<&[&str]>) -> Result<(Vec<u8>, String), MbError> {
        c.get(URL, "application/json", 3, 100, JSON_DEADLINE, hosts)
    }

    #[test]
    fn returns_body_and_bare_content_type() {
        let mut c = client(vec![ok(b"{}")]);
        assert_eq!(get(&mut c, None).unwrap(), (b"{}".to_vec(), "application/json".to_string()));
    }

    #[test]
    fn plain_http_is_refused_before_any_request() {
        let mut c = client(vec![]);
        let e = c.get("http://musicbrainz.org/x", "a", 3, 10, JSON_DEADLINE, None).unwrap_err();
        assert!(e.0.contains("only https://"));
        assert!(c.transport.seen.is_empty());
    }

    #[test]
    fn not_found_is_not_retried() {
        let mut c = client(vec![status(404)]);
        assert_eq!(get(&mut c, None).unwrap_err().0, format!("not found: {URL}"));
    }

    #[test]
    fn rate_limit_backs_off_then_succeeds() {
        let mut c = client(vec![status(429), status(503), ok(b"{}")]);
        assert!(get(&mut c, None).is_ok());
        assert!(c.transport.slept.contains(&Duration::from_secs(2)));
        assert!(c.transport.slept.contains(&Duration::from_secs(4)));
    }

    #[test]
    fn last_attempt_reports_the_status() {
        let mut c = client(vec![status(503), status(503), status(503)]);
        assert_eq!(get(&mut c, None).unwrap_err().0, format!("HTTP 503 for {URL}"));
    }

    #[test]
    fn network_errors_are_retried_then_reported() {
        let mut c = client(vec![Err("reset".into()), Err("reset".into()), Err("timed out".into())]);
        assert_eq!(get(&mut c, None).unwrap_err().0, format!("{URL}: timed out"));
        let mut c = client(vec![Err("reset".into()), ok(b"{}")]);
        assert!(get(&mut c, None).is_ok());
    }

    #[test]
    fn requests_to_musicbrainz_are_spaced() {
        let mut c = client(vec![ok(b"{}"), ok(b"{}")]);
        get(&mut c, None).unwrap();
        get(&mut c, None).unwrap();
        assert!(c.transport.slept.iter().any(|d| *d >= Duration::from_millis(1000)));
    }

    #[test]
    fn follows_https_redirects_and_resolves_paths() {
        let mut c = client(vec![redirect("/other"), redirect("https://archive.org/img"), ok(b"x")]);
        let hosts = ["coverartarchive.org", "archive.org"];
        let url = "https://coverartarchive.org/release/a/front";
        c.get(url, "image/*", 3, 100, COVER_DEADLINE, Some(&hosts)).unwrap();
        assert_eq!(c.transport.seen[1], "https://coverartarchive.org/other");
        assert_eq!(c.transport.seen[2], "https://archive.org/img");
    }

    #[test]
    fn refuses_redirects_off_https_or_off_the_allowed_hosts() {
        let mut c = client(vec![redirect("http://archive.org/x")]);
        assert!(get(&mut c, None).unwrap_err().0.contains("non-https"));
        let mut c = client(vec![redirect("https://evil.example/x")]);
        let e = get(&mut c, Some(&["archive.org"])).unwrap_err();
        assert!(e.0.contains("redirect to evil.example refused"), "{}", e.0);
        let mut c = client(vec![redirect("https://archive.org.evil.example/x")]);
        assert!(get(&mut c, Some(&["archive.org"])).is_err());
    }

    #[test]
    fn redirect_loops_end() {
        let mut c = client((0..10).map(|_| redirect("https://musicbrainz.org/a")).collect());
        assert!(get(&mut c, None).unwrap_err().0.contains("redirects"));
    }

    #[test]
    fn oversize_bodies_are_refused() {
        let mut c = client(vec![ok(&[0u8; 101])]);
        assert!(get(&mut c, None).unwrap_err().0.contains("larger than 100"));
        let mut c = client(vec![Ok(Response { status: 200, truncated: true, ..Default::default() })]);
        assert!(get(&mut c, None).unwrap_err().0.contains("larger than"));
    }
}
