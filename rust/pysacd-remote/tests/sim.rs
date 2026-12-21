//! The Python tests of the protocol (tests/test_remote.py) ported: client against the Rust
//! simulator, hostile servers, resume, pace limits, cancellation.

use pysacd_remote::codec::{encode_message, Field};
use pysacd_remote::sim::{SimOptions, Simulator};
use pysacd_remote::{
    fetch, needed_ranges, parse_address, Area, CancelToken, Client, Disc, FetchOptions, Options, RemoteError, Stage,
    MAX_BLOCK, MAX_DISC_SECTORS, REQ_READ, RESP_READ,
};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const S: usize = 2048;
const TOTAL: u64 = 2600;

fn image() -> Vec<u8> {
    let mut img = vec![0u8; TOTAL as usize * S];
    for lsn in 0..TOTAL as usize {
        img[lsn * S..lsn * S + 4].copy_from_slice(&(lsn as u32).to_be_bytes());
        img[lsn * S + 4..lsn * S + 8].copy_from_slice(&((lsn as u32).wrapping_mul(2654435761)).to_be_bytes());
    }
    img
}

struct Env {
    dir: PathBuf,
    iso: PathBuf,
    data: Vec<u8>,
}

impl Env {
    fn new(tag: &str) -> Env {
        let dir = std::env::temp_dir().join(format!("pysacd-remote-sim-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (iso, data) = (dir.join("disc.iso"), image());
        std::fs::write(&iso, &data).unwrap();
        Env { dir, iso, data }
    }
    fn sim(&self, f: impl FnOnce(&mut SimOptions)) -> Simulator {
        let mut o = SimOptions::new(&self.iso);
        o.bind = "127.0.0.1:0".parse().unwrap();
        o.areas = vec![(600, 1000)];
        f(&mut o);
        Simulator::start(o).unwrap()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn opts(secs: u64) -> Options {
    Options { timeout: Duration::from_secs(secs), ..Options::default() }
}

fn connect(s: &Simulator) -> Client {
    Client::connect(&s.address.ip().to_string(), s.address.port(), opts(10)).unwrap()
}

fn fast() -> FetchOptions {
    FetchOptions { connection: opts(10), backoff: Duration::ZERO, ..FetchOptions::default() }
}

fn noprogress(_: u64, _: u64, _: Stage) {}

#[test]
fn remote_disc_reads_whole_image() {
    let env = Env::new("whole");
    let s = env.sim(|_| {});
    let mut d = Disc::open("127.0.0.1", s.address.port(), opts(10)).unwrap();
    assert_eq!(d.sectors, TOTAL);
    assert_eq!(d.master_toc, env.data[510 * S..520 * S]);
    assert_eq!(d.read_sectors(0, TOTAL).unwrap(), env.data);
    d.close();
}

#[test]
fn reads_capped_and_cut_at_area_boundaries() {
    let env = Env::new("cuts");
    let s = env.sim(|_| {});
    let mut c = connect(&s);
    c.open().unwrap();
    let mut raw = |lsn, n| c.raw(REQ_READ, lsn, n, RESP_READ).unwrap().0;
    assert_eq!(raw(0, 2000), MAX_BLOCK as i64); // capped at 512
    assert_eq!(raw(590, 100), 10); // stops at the area start (600)
    assert_eq!(raw(600, 1000), 401); // the area 600..1000 inclusive
    assert_eq!(raw(990, 100), 11); // stops after the area end
    assert_eq!(c.read(590, 500).unwrap(), env.data[590 * S..1090 * S]); // the client loops
    c.close();
}

#[test]
fn failures() {
    let env = Env::new("fail");
    let s = env.sim(|o| o.fail_lsn = Some(700));
    let mut c = connect(&s);
    c.open().unwrap();
    assert!(matches!(c.read(650, 100), Err(RemoteError::Server(_))));
    c.close();
    let s = env.sim(|o| o.no_disc = true);
    assert!(Disc::open("127.0.0.1", s.address.port(), opts(10)).is_err());
    let s = env.sim(|o| o.drop_after = 1);
    let mut c = connect(&s);
    c.open().unwrap();
    c.read(0, 10).unwrap();
    assert!(matches!(c.read(10, 10), Err(RemoteError::Io(_))));
    c.close();
}

#[test]
fn over_returning_server_rejected() {
    let env = Env::new("over");
    let s = env.sim(|o| o.over_return = 5);
    let mut c = connect(&s);
    c.open().unwrap();
    assert!(c.read(0, 10).is_err());
}

#[test]
fn disc_size_cap() {
    let env = Env::new("cap");
    let s = env.sim(|o| o.disc_size = Some(MAX_DISC_SECTORS + 1));
    let e = Disc::open("127.0.0.1", s.address.port(), opts(10)).err().unwrap();
    assert!(e.to_string().contains("exceeds the largest SACD"), "{e}");
}

#[test]
fn idle_connection_is_closed_and_next_client_served() {
    let env = Env::new("idle");
    let s = env.sim(|o| o.idle_timeout = Duration::from_millis(300));
    let mut idle = std::net::TcpStream::connect(s.address).unwrap();
    std::thread::sleep(Duration::from_millis(900));
    idle.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    assert_eq!(idle.read(&mut [0u8; 1]).unwrap(), 0); // the server hung up
    let mut c = connect(&s);
    c.open().unwrap();
    assert_eq!(c.size().unwrap(), TOTAL);
    c.close();
}

#[test]
fn close_ends_session_and_next_client_is_served() {
    let env = Env::new("close");
    let s = env.sim(|_| {});
    let mut c = connect(&s);
    c.open().unwrap();
    c.close();
    let mut c2 = connect(&s);
    c2.open().unwrap();
    assert_eq!(c2.size().unwrap(), TOTAL);
    c2.close();
}

/// A server that answers the first request with `reply`, then waits for the client to go.
fn odd_server(reply: Vec<u8>) -> (u16, std::thread::JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let mut b = [0u8; 64];
        let _ = c.read(&mut b);
        let _ = c.write_all(&reply);
        let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = c.read(&mut b);
    });
    (port, h)
}

#[test]
fn bytes_type_field_not_dumped() {
    let reply = encode_message(&[(1, Field::Bytes(&vec![0x1b; 1_000_000])), (2, Field::Int(0))]);
    let (port, h) = odd_server(reply);
    let mut c = Client::connect("127.0.0.1", port, opts(5)).unwrap();
    let e = c.size().unwrap_err();
    assert!(matches!(e, RemoteError::Protocol(_)));
    assert!(e.to_string().contains("<1000000 bytes>"), "{e}");
    assert!(e.to_string().len() < 200);
    drop(c);
    h.join().unwrap();
}

#[test]
fn malformed_result_and_data_fields_rejected() {
    for reply in [
        encode_message(&[(1, Field::Int(4)), (2, Field::Bytes(b"x"))]),
        encode_message(&[(1, Field::Int(4)), (2, Field::Int(5)), (3, Field::Int(1))]),
        encode_message(&[(1, Field::Int(3)), (2, Field::Int(5))]), // wrong type
    ] {
        let (port, h) = odd_server(reply);
        let mut c = Client::connect("127.0.0.1", port, opts(5)).unwrap();
        assert!(matches!(c.size(), Err(RemoteError::Protocol(_))));
        drop(c);
        h.join().unwrap();
    }
}

#[test]
fn hostile_length_rejected_before_allocating() {
    let (port, h) = odd_server(vec![0x1a, 0xff, 0xff, 0xff, 0xff, 0x0f]); // field 3: 4 GiB
    let mut c = Client::connect("127.0.0.1", port, opts(5)).unwrap();
    assert!(matches!(c.size(), Err(RemoteError::Protocol(_))));
    drop(c);
    h.join().unwrap();
}

#[test]
fn trickling_server_times_out() {
    // A valid header (field 3, 40 bytes) then one byte every 100 ms: the message cannot finish
    // inside the 1 s deadline, and the bytes are never malformed, so only the timeout can end it.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let mut b = [0u8; 64];
        let _ = c.read(&mut b);
        if c.write_all(&[0x1a, 40]).is_err() {
            return;
        }
        for _ in 0..40 {
            if c.write_all(&[0x00]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let mut c = Client::connect("127.0.0.1", port, opts(1)).unwrap();
    let t = Instant::now();
    assert!(matches!(c.size(), Err(RemoteError::Timeout(_))));
    assert!(t.elapsed() < Duration::from_secs(3));
    drop(c);
    h.join().unwrap();
}

#[test]
fn fetch_whole_disc_copy_is_identical() {
    let env = Env::new("copy");
    let s = env.sim(|_| {});
    let out = env.dir.join("out.iso");
    let mut last = (0, 0, Stage::Connecting);
    let n = fetch("127.0.0.1", s.address.port(), &out, None, &fast(), &mut |d, t, st| last = (d, t, st)).unwrap();
    assert_eq!(n, TOTAL);
    assert_eq!(std::fs::read(&out).unwrap(), env.data);
    assert_eq!(last, (TOTAL, TOTAL, Stage::Done));
    // nothing but the copy is left in the folder
    assert_eq!(std::fs::read_dir(&env.dir).unwrap().count(), 2);
}

#[test]
fn fetch_resumes_after_dropped_connections() {
    let env = Env::new("resume");
    let s = env.sim(|o| o.drop_after = 4);
    let out = env.dir.join("out.iso");
    let fo = FetchOptions { chunk: 100, ..fast() };
    fetch("127.0.0.1", s.address.port(), &out, None, &fo, &mut noprogress).unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), env.data);
}

#[test]
fn fetch_gives_up_after_the_retries_and_leaves_no_file() {
    let env = Env::new("giveup");
    let s = env.sim(|o| o.drop_after = 1); // only the master TOC read is answered, every session: no chunk ever arrives
    let out = env.dir.join("out.iso");
    let fo = FetchOptions { chunk: 4, retries: 1, ..fast() };
    let r = fetch("127.0.0.1", s.address.port(), &out, Some(&[(0, 400)]), &fo, &mut noprogress);
    assert!(r.is_err());
    assert!(!out.exists());
    assert_eq!(std::fs::read_dir(&env.dir).unwrap().count(), 1); // the ISO served; no temp file
}

#[test]
fn fetch_clamps_ranges_to_the_disc() {
    let env = Env::new("clamp");
    let s = env.sim(|_| {});
    let out = env.dir.join("out.iso");
    fetch("127.0.0.1", s.address.port(), &out, Some(&[(2590, 5000)]), &fast(), &mut noprogress).unwrap();
    let got = std::fs::read(&out).unwrap();
    assert_eq!(got.len(), env.data.len());
    assert_eq!(got[2590 * S..], env.data[2590 * S..]);
    assert!(got[..2590 * S].iter().all(|b| *b == 0)); // the rest is a hole
}

#[test]
fn fetch_reconnect_to_a_different_disc_is_rejected() {
    // Serve the disc, then another one of the same size on the same port.
    let env = Env::new("changed");
    let other = env.dir.join("other.iso");
    let mut d2 = env.data.clone();
    d2[515 * S] ^= 0xff; // the master TOC differs
    std::fs::write(&other, d2).unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let mut s1 = env.sim(|o| {
        o.bind = format!("127.0.0.1:{port}").parse().unwrap();
        o.drop_after = 2;
    });
    let swap = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        s1.stop(); // the first server goes away during the back-off
        let mut o = SimOptions::new(other);
        o.bind = format!("127.0.0.1:{port}").parse().unwrap();
        o.areas = vec![(600, 1000)];
        Simulator::start(o).unwrap()
    });
    let out = env.dir.join("out.iso");
    let fo = FetchOptions { chunk: 8, backoff: Duration::from_millis(600), ..fast() };
    let r = fetch("127.0.0.1", port, &out, Some(&[(0, 100)]), &fo, &mut noprogress);
    let _second = swap.join().unwrap();
    assert!(matches!(r, Err(RemoteError::DiscChanged)), "{r:?}");
    assert!(!out.exists());
}

#[test]
fn slow_server_abandoned() {
    let env = Env::new("slow");
    let s = env.sim(|o| o.rate = 100_000.0); // 100 kB/s
    let out = env.dir.join("out.iso");
    let fo = FetchOptions { chunk: 8, min_rate: 4_000_000.0, grace: Duration::from_millis(500), ..fast() };
    let r = fetch("127.0.0.1", s.address.port(), &out, Some(&[(0, 600)]), &fo, &mut noprogress);
    assert!(matches!(r, Err(RemoteError::TooSlow { .. })), "{r:?}");
    assert!(!out.exists());
}

#[test]
fn cancel_is_honoured_within_a_second() {
    let env = Env::new("cancel");
    let s = env.sim(|o| o.rate = 20_000.0); // a copy that would take minutes
    let out = env.dir.join("out.iso");
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        c2.cancel();
    });
    let fo = FetchOptions {
        connection: Options { timeout: Duration::from_secs(30), cancel },
        chunk: 8,
        ..fast()
    };
    let t = Instant::now();
    let r = fetch("127.0.0.1", s.address.port(), &out, Some(&[(0, 600)]), &fo, &mut noprogress);
    let waited = t.elapsed();
    canceller.join().unwrap();
    assert!(matches!(r, Err(RemoteError::Cancelled)), "{r:?}");
    assert!(waited < Duration::from_millis(700 + 1000), "cancel took {waited:?}");
    assert!(!out.exists());
}

#[test]
fn cancel_while_waiting_for_a_silent_server() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut b = [0u8; 64];
        let _ = c.read(&mut b);
        let _ = c.read(&mut b);
    });
    let cancel = CancelToken::new();
    let mut c = Client::connect("127.0.0.1", port, Options { timeout: Duration::from_secs(60), cancel: cancel.clone() }).unwrap();
    let c2 = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        c2.cancel();
    });
    let t = Instant::now();
    assert!(matches!(c.size(), Err(RemoteError::Cancelled)));
    assert!(t.elapsed() < Duration::from_secs(1));
    drop(c);
    h.join().unwrap();
}

#[test]
fn connect_failure_is_a_typed_error() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l); // nothing listens there now
    let e = Client::connect("127.0.0.1", port, opts(5)).err().unwrap();
    assert!(matches!(e, RemoteError::Connect(_)), "{e}");
}

#[test]
fn parse_address_cases() {
    assert_eq!(parse_address("192.0.2.10:2002"), Some(("192.0.2.10".to_string(), 2002)));
    assert_eq!(parse_address("[::1]:2002"), Some(("::1".to_string(), 2002)));
    assert_eq!(parse_address("disc.iso"), None);
    assert_eq!(parse_address("/srv/a:b/disc.iso"), None);
    assert_eq!(parse_address("host:port"), None);
    assert_eq!(parse_address(":2002"), None);
}

fn area(kind: &str, toc: i64, a: i64, b: i64) -> Area {
    Area { kind: kind.into(), toc_start: toc, track_start: a, track_end: b }
}

#[test]
fn needed_ranges_skip_unwanted_area_audio() {
    let areas = [area("stereo", 540, 600, 1000), area("multichannel", 550, 1100, 1500)];
    let all = needed_ranges(&areas, 2000, None).unwrap();
    assert_eq!(all, vec![(0, 2000)]);
    let stereo = |a: &Area| a.kind == "stereo";
    assert_eq!(needed_ranges(&areas, 2000, Some(&stereo)).unwrap(), vec![(0, 1100), (1501, 2000)]);
    let none = |_: &Area| false;
    assert_eq!(needed_ranges(&areas, 2000, Some(&none)).unwrap(), vec![(0, 600), (1001, 1100), (1501, 2000)]);
}

#[test]
fn malformed_toc_rejected() {
    let bad = [area("stereo", 540, 600, 5000)];
    assert!(matches!(needed_ranges(&bad, 2000, None), Err(RemoteError::MalformedToc(_))));
    assert!(matches!(needed_ranges(&[], 0, None), Err(RemoteError::MalformedToc(_))));
    assert!(matches!(needed_ranges(&[], MAX_DISC_SECTORS + 1, None), Err(RemoteError::MalformedToc(_))));
    let backwards = [area("stereo", 540, 700, 600)];
    assert!(needed_ranges(&backwards, 2000, None).is_err());
}
