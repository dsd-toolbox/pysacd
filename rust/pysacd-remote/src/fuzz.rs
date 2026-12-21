//! Fuzz entry points for bytes a server controls: the port of the hostile-input checks of the
//! Python client. Each function takes arbitrary bytes, must never panic, hang or allocate more than
//! the protocol limits, and returns normally for any input.
//!
//! `tests/fuzz.rs` runs them over a seed corpus and deterministic mutations on every `cargo test`.
//! A coverage-guided run wraps the same functions (`fuzz_target!(|d: &[u8]| pysacd_remote::fuzz::codec(d))`).

use crate::codec::{decode_message, encode_message, Field, SliceSource, Value};
use crate::{Client, Options, MAX_FIELD, SECTOR_SIZE};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

/// Decode `data` as one message, then as a stream of messages. Whatever decodes must re-encode
/// and decode to the same fields, and no field may exceed the limit.
pub fn codec(data: &[u8]) {
    let mut src = SliceSource(data);
    while !src.0.is_empty() {
        let Ok(msg) = decode_message(&mut src) else { return };
        // field number 0 only arrives as a fixed-width or bytes field; as a varint it would
        // encode to the terminator, so such a message is checked for its limits only
        let mut fields: Vec<(u64, Field)> = Vec::new();
        let mut roundtrip = true;
        for (num, v) in &msg {
            match v {
                Value::Int(_) if *num == 0 => roundtrip = false,
                Value::Int(i) => fields.push((*num, Field::Int(*i as i64))),
                Value::Bytes(b) => {
                    assert!(b.len() as u64 <= MAX_FIELD, "field over the limit");
                    fields.push((*num, Field::Bytes(b)));
                }
            }
        }
        if !roundtrip {
            continue;
        }
        let again = decode_message(&mut SliceSource(&encode_message(&fields))).expect("re-encoded message decodes");
        assert_eq!(msg, again, "decode(encode(decode(x))) differs");
    }
}

/// Serve `data` to a client that opens, asks the size and reads, then closes the connection.
/// Every call must return a value or a typed error, and a read must never return more bytes
/// than were asked for.
pub fn server_reply(data: &[u8]) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let reply = data.to_vec();
    let server = std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
            let mut buf = [0u8; 256];
            let _ = s.read(&mut buf);
            let _ = s.write_all(&reply);
            // the connection closes here: a client waiting for more gets an end of stream
        }
    });
    let opts = Options { timeout: Duration::from_millis(300), ..Options::default() };
    if let Ok(mut c) = Client::connect("127.0.0.1", port, opts) {
        let _ = c.open();
        let _ = c.size();
        if let Ok(b) = c.read_some(0, 4) {
            assert!(b.len() <= 4 * SECTOR_SIZE, "server returned more than asked");
        }
        c.close();
    }
    let _ = server.join();
}
