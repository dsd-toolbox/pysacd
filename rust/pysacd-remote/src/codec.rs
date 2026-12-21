//! The protobuf subset of the protocol, plus the zero-byte message terminator.

use crate::error::RemoteError;
use crate::{MAX_FIELD, MAX_FIELDS};
use std::collections::BTreeMap;

/// A decoded field value. Fixed-width fields are returned as integers, as in `remote.py`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Int(u64),
    Bytes(Vec<u8>),
}

/// A field to encode: ints go out as varints (negative int64 as 10-byte two's complement).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Field<'a> {
    Int(i64),
    Bytes(&'a [u8]),
}

pub fn varint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    loop {
        let b = (n & 0x7F) as u8;
        n >>= 7;
        if n != 0 {
            out.push(b | 0x80);
        } else {
            out.push(b);
            return out;
        }
    }
}

/// Encode (field number, value) pairs plus the 0 terminator.
pub fn encode_message(fields: &[(u64, Field)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (num, val) in fields {
        match val {
            Field::Bytes(b) => {
                out.extend(varint(num << 3 | 2));
                out.extend(varint(b.len() as u64));
                out.extend_from_slice(b);
            }
            Field::Int(i) => {
                out.extend(varint(num << 3));
                out.extend(varint(*i as u64));
            }
        }
    }
    out.push(0);
    out
}

/// The bytes of a request: type, sector offset, sector count.
pub fn encode_request(req_type: u64, offset: u64, count: u64) -> Vec<u8> {
    encode_message(&[
        (1, Field::Int(req_type as i64)),
        (2, Field::Int(offset as i64)),
        (3, Field::Int(count as i64)),
    ])
}

/// Where the decoder gets its bytes: exactly `n`, or an error (end, timeout, cancel).
pub trait Source {
    fn take(&mut self, n: usize) -> Result<Vec<u8>, RemoteError>;
}

fn read_varint(src: &mut dyn Source) -> Result<u64, RemoteError> {
    let (mut shift, mut val) = (0u32, 0u128);
    loop {
        let b = src.take(1)?[0];
        val |= u128::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            if val >> 64 != 0 {
                return Err(RemoteError::Protocol("malformed varint".into()));
            }
            return Ok(val as u64);
        }
        shift += 7;
        if shift > 63 {
            return Err(RemoteError::Protocol("malformed varint".into()));
        }
    }
}

/// Decode one message (up to its zero terminator). Every length is bounded before allocating.
pub fn decode_message(src: &mut dyn Source) -> Result<BTreeMap<u64, Value>, RemoteError> {
    let mut fields = BTreeMap::new();
    for _ in 0..=MAX_FIELDS {
        let key = read_varint(src)?;
        if key == 0 {
            return Ok(fields);
        }
        let (num, wt) = (key >> 3, key & 7);
        match wt {
            0 => {
                fields.insert(num, Value::Int(read_varint(src)?));
            }
            2 => {
                let n = read_varint(src)?;
                if n > MAX_FIELD {
                    return Err(RemoteError::Protocol(format!("field {num} is {n} bytes (limit {MAX_FIELD})")));
                }
                fields.insert(num, Value::Bytes(src.take(n as usize)?));
            }
            1 | 5 => {
                let raw = src.take(if wt == 1 { 8 } else { 4 })?;
                let mut v = 0u64;
                for (i, b) in raw.iter().enumerate() {
                    v |= u64::from(*b) << (8 * i);
                }
                fields.insert(num, Value::Int(v));
            }
            _ => return Err(RemoteError::Protocol(format!("unsupported wire type {wt}"))),
        }
    }
    Err(RemoteError::Protocol(format!("more than {MAX_FIELDS} fields in one message")))
}

/// The int64 a varint carries.
pub fn signed64(v: u64) -> i64 {
    v as i64
}

/// A [`Source`] over a byte slice, for tests and for replaying recorded transcripts.
pub struct SliceSource<'a>(pub &'a [u8]);

impl Source for SliceSource<'_> {
    fn take(&mut self, n: usize) -> Result<Vec<u8>, RemoteError> {
        if self.0.len() < n {
            return Err(RemoteError::Io("connection closed".into()));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a.to_vec())
    }
}
