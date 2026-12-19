//! `ps3sim`: serve a decrypted SACD ISO the way the PS3 SACD Ripper does.
//!
//! ps3sim ISO [--listen ADDR:PORT] [--area START:END]... [--rate BYTES_PER_S] [--latency SECONDS]
//!            [--drop-after N] [--fail-lsn LSN] [--no-disc] [--over-return N] [--disc-size N]
//!            [--idle-timeout SECONDS]
//!
//! Prints `listening ADDR:PORT` on standard output once it accepts connections. Listens on
//! 127.0.0.1:2002 by default; use `--listen 127.0.0.1:0` for a free port.

use pysacd_remote::sim::{SimOptions, Simulator};
use pysacd_remote::CancelToken;
use std::time::Duration;

fn usage() -> ! {
    eprintln!("usage: ps3sim ISO [--listen ADDR:PORT] [--area START:END]... [--rate B/S] [--latency S] [--drop-after N] [--fail-lsn LSN] [--no-disc] [--over-return N] [--disc-size N] [--idle-timeout S]");
    std::process::exit(2)
}

fn num<T: std::str::FromStr>(s: Option<String>) -> T {
    s.and_then(|v| v.parse().ok()).unwrap_or_else(|| usage())
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(iso) = args.next() else { usage() };
    let mut o = SimOptions::new(iso);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--listen" => o.bind = num(args.next()),
            "--area" => {
                let v = args.next().unwrap_or_else(|| usage());
                let (s, e) = v.split_once(':').unwrap_or_else(|| usage());
                o.areas.push((s.parse().unwrap_or_else(|_| usage()), e.parse().unwrap_or_else(|_| usage())));
            }
            "--rate" => o.rate = num(args.next()),
            "--latency" => o.latency = Duration::from_secs_f64(num(args.next())),
            "--drop-after" => o.drop_after = num(args.next()),
            "--fail-lsn" => o.fail_lsn = Some(num(args.next())),
            "--no-disc" => o.no_disc = true,
            "--over-return" => o.over_return = num(args.next()),
            "--disc-size" => o.disc_size = Some(num(args.next())),
            "--idle-timeout" => o.idle_timeout = Duration::from_secs_f64(num(args.next())),
            _ => usage(),
        }
    }
    let sim = match Simulator::start(o) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ps3sim: cannot listen: {e}");
            std::process::exit(1)
        }
    };
    println!("listening {}", sim.address);
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let never = CancelToken::new();
    while !never.is_cancelled() {
        std::thread::sleep(Duration::from_secs(1));
    }
}
