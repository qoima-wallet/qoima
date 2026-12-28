//! Times Argon2id on this machine for the cost estimate in
//! docs/threat-model.md: memory m, passes t, one lane.
//!
//! cargo run --release -p qoima-storage --example kdf_timing [-- M T...]

use qoima_crypto::argon2::{Params, argon2id_alloc};
use std::time::Instant;

fn main() {
    let args: Vec<u32> = std::env::args().skip(1).filter_map(|a| a.parse().ok()).collect();
    let m = args.first().copied().unwrap_or(256);
    let passes: Vec<u32> = if args.len() > 1 { args[1..].to_vec() } else { vec![1, 2, 4, 8, 16] };
    for t in passes {
        let p = Params { m_cost: m, t_cost: t, lanes: 1 };
        let mut tag = [0u8; 32];
        let mut best = f64::MAX;
        for _ in 0..7 {
            let start = Instant::now();
            argon2id_alloc(&p, b"123456", &[7u8; 16], &[], &[], &mut tag).expect("argon2id");
            best = best.min(start.elapsed().as_secs_f64());
        }
        let blocks = p.blocks() as f64 * f64::from(t);
        println!("QOIMA-KDF|m={m}|t={t}|blocks={blocks}|seconds={best:.6}|us_per_block={:.3}", best * 1e6 / blocks);
    }
}
