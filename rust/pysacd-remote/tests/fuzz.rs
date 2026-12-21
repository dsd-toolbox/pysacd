//! The fuzz entry points (src/fuzz.rs) over a seed corpus and deterministic mutations: no panic,
//! no hang, no allocation beyond the limits, for every input.

use pysacd_remote::codec::{encode_message, encode_request, varint, Field};
use pysacd_remote::fuzz::{codec, server_reply};
use pysacd_remote::{MAX_FIELD, REQ_READ, RESP_OPENED, RESP_READ, RESP_SIZE};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*: fixed seed, so a failure repeats
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn corpus() -> Vec<Vec<u8>> {
    let reply = |t: u64, r: i64, d: Option<&[u8]>| {
        let mut f = vec![(1, Field::Int(t as i64)), (2, Field::Int(r))];
        if let Some(d) = d {
            f.push((3, Field::Bytes(d)));
        }
        encode_message(&f)
    };
    let mut seeds = vec![
        vec![],
        vec![0],
        encode_request(REQ_READ, 5, 1),
        reply(RESP_OPENED, 0, None),
        reply(RESP_SIZE, 1234, None),
        reply(RESP_READ, 2048, Some(&[7u8; 2048])),
        reply(RESP_READ, -1, None),
        reply(RESP_READ, 2048, Some(&[])),
        // a length far over the limit, then a truncated field, then an unknown wire type
        [varint(3 << 3 | 2), varint(MAX_FIELD + 1)].concat(),
        [varint(3 << 3 | 2), varint(100), vec![1, 2, 3]].concat(),
        [varint(1 << 3 | 7), vec![0]].concat(),
        vec![0xFF; 12],
        [reply(RESP_OPENED, 0, None), reply(RESP_SIZE, 99, None), reply(RESP_READ, 2048, Some(&[1u8; 2048]))].concat(),
    ];
    // sixteen-plus fields in one message
    seeds.push([(0..20).flat_map(|i| [varint(1 << 3), varint(i)].concat()).collect::<Vec<u8>>(), vec![0]].concat());
    seeds
}

fn mutate(rng: &mut Rng, seed: &[u8]) -> Vec<u8> {
    let mut d = seed.to_vec();
    for _ in 0..1 + rng.below(4) {
        match rng.below(5) {
            0 if !d.is_empty() => {
                let i = rng.below(d.len());
                d[i] ^= 1 << rng.below(8);
            }
            1 if !d.is_empty() => {
                let i = rng.below(d.len());
                d[i] = rng.next() as u8;
            }
            2 => d.insert(rng.below(d.len() + 1), rng.next() as u8),
            3 if !d.is_empty() => {
                d.remove(rng.below(d.len()));
            }
            _ => d.truncate(rng.below(d.len() + 1)),
        }
    }
    d
}

#[test]
fn codec_survives_seeds_and_mutations() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for seed in corpus() {
        codec(&seed);
        for _ in 0..3000 {
            codec(&mutate(&mut rng, &seed));
        }
    }
    for _ in 0..20000 {
        let n = rng.below(64);
        let d: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
        codec(&d);
    }
}

#[test]
fn client_survives_hostile_replies() {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    for seed in corpus() {
        server_reply(&seed);
        for _ in 0..4 {
            server_reply(&mutate(&mut rng, &seed));
        }
    }
}
