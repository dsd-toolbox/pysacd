//! Golden transcripts: the bytes the Python client (src/pysacd/remote.py) sends for each case of
//! its tests, recorded by tools/remote_golden.py. The Rust client must send identical requests
//! against a server that replays the recorded replies, and the codec must agree on every vector.

use pysacd_remote::codec::{decode_message, encode_message, Field, SliceSource, Value};
use pysacd_remote::{fetch, Client, Disc, FetchOptions, Options, RemoteError, Stage, REQ_READ, RESP_READ};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn golden(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

type Conn = Vec<(char, Vec<u8>)>;

struct Case {
    ops: Vec<String>,
    conns: Vec<Conn>,
}

fn parse_case(name: &str) -> Case {
    let (mut ops, mut conns): (Vec<String>, Vec<Conn>) = (Vec::new(), Vec::new());
    for line in golden(&format!("{name}.txt")).lines() {
        if let Some(op) = line.strip_prefix("op ") {
            ops.push(op.to_string());
        } else if line == "conn" {
            conns.push(Vec::new());
        } else if let Some(h) = line.strip_prefix("C ") {
            conns.last_mut().unwrap().push(('C', unhex(h)));
        } else if let Some(h) = line.strip_prefix("S ") {
            conns.last_mut().unwrap().push(('S', unhex(h)));
        }
    }
    Case { ops, conns }
}

/// Replays the server side of each recorded connection; fails on the first differing request byte.
fn replay(conns: Vec<Conn>) -> (SocketAddr, std::thread::JoinHandle<Result<(), String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let h = std::thread::spawn(move || {
        for (ci, steps) in conns.into_iter().enumerate() {
            let t0 = Instant::now();
            let mut s = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(_) if t0.elapsed() < Duration::from_secs(20) => std::thread::sleep(Duration::from_millis(5)),
                    Err(e) => return Err(format!("connection {ci} never came: {e}")),
                }
            };
            s.set_nonblocking(false).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            for (si, (dir, bytes)) in steps.iter().enumerate() {
                if *dir == 'S' {
                    s.write_all(bytes).map_err(|e| format!("conn {ci} step {si}: {e}"))?;
                } else {
                    let mut got = vec![0u8; bytes.len()];
                    s.read_exact(&mut got).map_err(|e| format!("conn {ci} step {si}: reading request: {e}"))?;
                    if &got != bytes {
                        return Err(format!("conn {ci} step {si}: client sent {} expected {}", hex(&got), hex(bytes)));
                    }
                }
            }
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        Ok(())
    });
    (addr, h)
}

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pysacd-remote-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run_case(name: &str) {
    let case = parse_case(name);
    let (addr, server) = replay(case.conns);
    let (host, port) = (addr.ip().to_string(), addr.port());
    let opts = || Options { timeout: Duration::from_secs(10), ..Options::default() };
    let (mut client, mut disc): (Option<Client>, Option<Disc>) = (None, None);
    let dir = tmp_dir(name);
    for op in &case.ops {
        let must_fail = op.ends_with(" !err");
        let op = op.trim_end_matches(" !err");
        let p: Vec<&str> = op.split_whitespace().collect();
        let n = |i: usize| p[i].parse::<u64>().unwrap();
        let r: Result<(), RemoteError> = (|| {
            if p[0] == "fetch" {
                let fo = FetchOptions { connection: opts(), backoff: Duration::ZERO, chunk: n(3), ..FetchOptions::default() };
                let out = dir.join("o.iso");
                let total = fetch(&host, port, &out, Some(&[(n(1), n(2))]), &fo, &mut |_, _, _: Stage| {})?;
                let data = std::fs::read(&out)?;
                assert_eq!(data.len() as u64, total * 2048);
                for lsn in n(1)..n(2).min(total) {
                    let o = lsn as usize * 2048;
                    assert_eq!(&data[o..o + 4], &(lsn as u32).to_be_bytes(), "sector {lsn} of the copy");
                }
                return Ok(());
            }
            if p[0] == "disc" {
                disc = Some(Disc::open(&host, port, opts())?);
                return Ok(());
            }
            if p[0] == "close" {
                match (&mut disc, &mut client) {
                    (Some(d), _) => d.close(),
                    (None, Some(c)) => c.close(),
                    _ => panic!("close before connecting"),
                }
                return Ok(());
            }
            if client.is_none() {
                client = Some(Client::connect(&host, port, opts())?);
            }
            let c = client.as_mut().unwrap();
            match p[0] {
                "open" => c.open(),
                "size" => c.size().map(|_| ()),
                "read" => c.read(n(1), n(2)).map(|_| ()),
                "raw_read" => c.raw(REQ_READ, n(1), n(2), RESP_READ).map(|_| ()),
                other => panic!("unknown op {other}"),
            }
        })();
        assert_eq!(r.is_err(), must_fail, "op `{op}`: {r:?}");
    }
    drop((client, disc));
    server.join().unwrap().unwrap_or_else(|e| panic!("{name}: {e}"));
    let _ = std::fs::remove_dir_all(dir);
}

macro_rules! cases {
    ($($f:ident),*) => { $( #[test] fn $f() { run_case(stringify!($f)); } )* };
}

cases!(
    open_size_close, area_cuts, no_disc, read_fails, over_returning_server, disc_size_cap, disc_size_zero,
    remote_disc, fetch_range, fetch_resumes_after_drop, fetch_clamps_ranges
);

#[test]
fn codec_vectors() {
    let mut seen = (0, 0, 0);
    for line in golden("codec.txt").lines().filter(|l| !l.starts_with('#')) {
        let w: Vec<&str> = line.split(' ').collect();
        match w[0] {
            "enc" => {
                let owned: Vec<(u64, Vec<u8>, Option<i64>)> = if w[2] == "-" {
                    Vec::new()
                } else {
                    w[2].split(',')
                        .map(|f| {
                            let q: Vec<&str> = f.split(':').collect();
                            let num = q[1].parse().unwrap();
                            if q[0] == "b" { (num, unhex(q[2]), None) } else { (num, Vec::new(), Some(q[2].parse().unwrap())) }
                        })
                        .collect()
                };
                let fields: Vec<(u64, Field)> = owned
                    .iter()
                    .map(|(n, b, i)| (*n, if let Some(i) = i { Field::Int(*i) } else { Field::Bytes(b) }))
                    .collect();
                assert_eq!(hex(&encode_message(&fields)), w[1], "{line}");
                seen.0 += 1;
            }
            "dec_ok" => {
                let raw = unhex(w[1]);
                let m = decode_message(&mut SliceSource(&raw)).unwrap();
                let got: Vec<String> = m
                    .iter()
                    .map(|(k, v)| match v {
                        Value::Int(i) => format!("{k}=i{i}"),
                        Value::Bytes(b) => format!("{k}=b{}", hex(b)),
                    })
                    .collect();
                assert_eq!(if got.is_empty() { "-".to_string() } else { got.join(" ") }, w[2..].join(" "), "{line}");
                seen.1 += 1;
            }
            "dec_err" => {
                let raw = unhex(w[1]);
                assert!(decode_message(&mut SliceSource(&raw)).is_err(), "{line}");
                seen.2 += 1;
            }
            _ => panic!("{line}"),
        }
    }
    assert!(seen.0 >= 5 && seen.1 >= 4 && seen.2 >= 5, "{seen:?}");
}
