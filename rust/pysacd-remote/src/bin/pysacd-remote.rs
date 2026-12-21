//! `pysacd-remote`: read a disc from a SACD Ripper server.
//!
//! pysacd-remote size HOST:PORT
//! pysacd-remote fetch HOST:PORT OUT.iso [--range START:END]... [--json]
//!
//! `--json` writes one JSON object per progress step to standard output, for a front end:
//! `{"stage":"copying","done":123,"total":4000}`, then `{"stage":"done",...}`; a failure ends
//! with `{"stage":"error","kind":"timeout","message":"..."}` and exit status 1.

use pysacd_remote::{fetch, parse_address, Client, FetchOptions, Options, RemoteError, Stage};
use std::path::Path;
use std::time::{Duration, Instant};

fn usage() -> ! {
    eprintln!("usage: pysacd-remote size HOST:PORT\n       pysacd-remote fetch HOST:PORT OUT.iso [--range START:END]... [--json]");
    std::process::exit(2)
}

fn kind(e: &RemoteError) -> &'static str {
    match e {
        RemoteError::Connect(_) => "connect",
        RemoteError::Io(_) => "io",
        RemoteError::Timeout(_) => "timeout",
        RemoteError::Protocol(_) => "protocol",
        RemoteError::Server(_) => "server",
        RemoteError::MalformedToc(_) => "malformed-toc",
        RemoteError::TooSlow { .. } => "too-slow",
        RemoteError::DiscChanged => "disc-changed",
        RemoteError::Cancelled => "cancelled",
        RemoteError::Local(_) => "local",
    }
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let addr = |s: &str| parse_address(s).unwrap_or_else(|| usage());
    match args.first().map(String::as_str) {
        Some("size") if args.len() == 2 => {
            let (host, port) = addr(&args[1]);
            let r = Client::connect(&host, port, Options::default()).and_then(|mut c| {
                let r = c.open().and_then(|_| c.size());
                c.close();
                r
            });
            match r {
                Ok(n) => println!("{n}"),
                Err(e) => {
                    eprintln!("pysacd-remote: {e}");
                    std::process::exit(1)
                }
            }
        }
        Some("fetch") if args.len() >= 3 => {
            let (host, port) = addr(&args[1]);
            let (mut ranges, mut json) = (Vec::new(), false);
            let mut it = args[3..].iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--json" => json = true,
                    "--range" => {
                        let v = it.next().unwrap_or_else(|| usage());
                        let (s, e) = v.split_once(':').unwrap_or_else(|| usage());
                        ranges.push((s.parse().unwrap_or_else(|_| usage()), e.parse().unwrap_or_else(|_| usage())));
                    }
                    _ => usage(),
                }
            }
            let mut last = Instant::now() - Duration::from_secs(1);
            let mut progress = |done: u64, total: u64, stage: Stage| {
                let edge = !matches!(stage, Stage::Copying) || done >= total;
                if !edge && last.elapsed() < Duration::from_millis(250) {
                    return;
                }
                last = Instant::now();
                if json {
                    println!("{{\"stage\":\"{}\",\"done\":{done},\"total\":{total}}}", stage.as_str());
                } else if total > 0 {
                    eprint!("\r  network copy: {:5.1}%", 100.0 * done as f64 / total as f64);
                    if matches!(stage, Stage::Done) {
                        eprintln!();
                    }
                }
            };
            let r = fetch(
                &host,
                port,
                Path::new(&args[2]),
                if ranges.is_empty() { None } else { Some(&ranges) },
                &FetchOptions::default(),
                &mut progress,
            );
            if let Err(e) = r {
                if json {
                    println!("{{\"stage\":\"error\",\"kind\":\"{}\",\"message\":{}}}", kind(&e), json_str(&e.to_string()));
                } else {
                    eprintln!("\npysacd-remote: {e}");
                }
                std::process::exit(1);
            }
        }
        _ => usage(),
    }
}
