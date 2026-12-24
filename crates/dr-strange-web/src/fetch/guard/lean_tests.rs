//! `classify` against the Lean model of the address policy
//! (`verify/Drsg/Guard.lean`): the same addresses, and the same reasons.

use super::*;
use dr_strange_lean::{Rng, agree, cases};

/// The v4 blocks of the model's spec, as base and prefix length.
const BLOCKS4: [(u32, u32); 15] = [
    (0x0000_0000, 8),
    (0x7f00_0000, 8),
    (0x0a00_0000, 8),
    (0xac10_0000, 12),
    (0xc0a8_0000, 16),
    (0xa9fe_0000, 16),
    (0xffff_ffff, 32),
    (0xe000_0000, 4),
    (0xc000_0200, 24),
    (0xc633_6400, 24),
    (0xcb00_7100, 24),
    (0x6440_0000, 10),
    (0xc612_0000, 15),
    (0xc000_0000, 24),
    (0xf000_0000, 4),
];

/// The v6 blocks of the model's spec, as base and prefix length.
const BLOCKS6: [(u128, u32); 8] = [
    (0, 128),
    (1, 128),
    (0xff00 << 112, 8),
    (0xfc00 << 112, 7),
    (0xfe80 << 112, 10),
    (0xfec0 << 112, 10),
    (0x0064_ff9b_0001 << 80, 48),
    (0x2001_0db8 << 96, 32),
];

/// Random bits below `bits` bits wide.
fn low(rng: &mut Rng, bits: u32) -> u128 {
    let r = (u128::from(rng.bits()) << 64) | u128::from(rng.bits());
    if bits >= 128 {
        r
    } else {
        r & ((1 << bits) - 1)
    }
}

/// An address in, at the edge of, or just outside a block, or anywhere.
fn near(rng: &mut Rng, base: u128, len: u32, width: u32) -> u128 {
    let host = width - len;
    let size = if host >= 128 { 0 } else { 1u128 << host };
    let max = if width == 128 {
        u128::MAX
    } else {
        (1 << width) - 1
    };
    match rng.below(4) {
        0 => base | low(rng, host),
        1 => base.wrapping_sub(1) & max,
        2 => base.wrapping_add(size) & max,
        _ => base,
    }
}

/// A v4 address, mostly from or around the special-purpose blocks.
fn v4(rng: &mut Rng) -> u32 {
    if rng.below(4) == 0 {
        return rng.bits() as u32;
    }
    let (base, len) = BLOCKS4[rng.below(15) as usize];
    near(rng, u128::from(base), len, 32) as u32
}

/// A v6 address: a block's, a v4 address in one of the six spellings, or anywhere.
fn v6(rng: &mut Rng) -> u128 {
    let x = u128::from(v4(rng));
    match rng.below(10) {
        0 => low(rng, 128),
        1 | 2 => {
            let (base, len) = BLOCKS6[rng.below(8) as usize];
            near(rng, base, len, 128)
        }
        3 => 0xffff << 32 | x,
        4 => 0xffff << 48 | x,
        5 => 0x0064_ff9b << 96 | x,
        6 => x,
        7 => 0x2002 << 112 | x << 80 | low(rng, 80),
        8 => 0x2001_0000 << 96 | low(rng, 64) << 32 | (!x & 0xffff_ffff),
        _ => rng.below(3).into(),
    }
}

#[test]
fn every_address_is_classified_with_the_lean_model() {
    let mut rng = Rng::seeded(0x9a7d_0001);
    let mut requests = Vec::new();
    let mut rust = Vec::new();
    for _ in 0..cases(20_000) {
        let a = Ipv4Addr::from(v4(&mut rng));
        let [o0, o1, o2, o3] = a.octets();
        requests.push(format!("ip4 {o0} {o1} {o2} {o3}"));
        rust.push(classify(IpAddr::V4(a)).unwrap_or("ok").to_string());
        let b = Ipv6Addr::from(v6(&mut rng));
        let s = b.segments().map(|s| s.to_string()).join(" ");
        requests.push(format!("ip6 {s}"));
        rust.push(classify(IpAddr::V6(b)).unwrap_or("ok").to_string());
    }
    agree(&requests, &rust);
}
