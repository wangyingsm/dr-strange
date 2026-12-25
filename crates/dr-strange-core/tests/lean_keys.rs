//! Differential test of `storage::keys` and `prefix_successor` against the Lean
//! model in `verify/`, whose properties are proved there.
//!
//! Every request goes to both the Rust code and the model's oracle
//! (`DRSG_LEAN_ORACLE`, built by `lake build` in `verify/`), and their answers
//! must agree byte for byte. Without the variable the test says so and passes,
//! so a plain `cargo test` needs no Lean; `just verify` and CI set it.
//! `DRSG_LEAN_CASES` sets the number of random cases and `DRSG_LEAN_SEED`
//! replays a run.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use dr_strange_core::storage::engine::prefix_successor;
use dr_strange_core::storage::keys;
use dr_strange_core::types::{EdgeId, NodeId, PlaneId};

/// SplitMix64: a dependency-free generator whose runs replay from a seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn u64(&mut self) -> u64 {
        const EDGES: [u64; 10] = [
            0,
            1,
            255,
            256,
            65_535,
            65_536,
            0xFFFF_FFFF,
            1 << 32,
            1 << 63,
            u64::MAX,
        ];
        match self.below(4) {
            0 => EDGES[self.below(EDGES.len() as u64) as usize],
            1 => self.below(1024),
            _ => self.next(),
        }
    }

    fn u32(&mut self) -> u32 {
        (self.u64() >> (32 * self.below(2))) as u32
    }

    fn bytes(&mut self, max: u64) -> Vec<u8> {
        let len = self.below(max + 1);
        (0..len)
            .map(|_| match self.below(4) {
                0 => 0,
                1 => 0xFF,
                _ => self.next() as u8,
            })
            .collect()
    }

    fn text(&mut self) -> String {
        const PARTS: [&str; 8] = ["a", "Node", "_", "\0", "é", "名前", "🦀", ":"];
        let len = self.below(6);
        (0..len)
            .map(|_| PARTS[self.below(PARTS.len() as u64) as usize])
            .collect()
    }

    /// A parser's input: a valid key, one bent out of shape, or noise.
    fn mangle(&mut self, valid: Vec<u8>) -> Vec<u8> {
        let mut k = valid;
        match self.below(5) {
            0 | 1 => {}
            2 if !k.is_empty() => {
                let i = self.below(k.len() as u64) as usize;
                k[i] ^= 1 << self.below(8);
            }
            3 => {
                let cut = self.below(k.len() as u64 + 1) as usize;
                k.truncate(cut);
            }
            _ => k.extend(self.bytes(3)),
        }
        if self.below(10) == 0 {
            return self.bytes(40);
        }
        k
    }
}

fn hex(bs: &[u8]) -> String {
    if bs.is_empty() {
        return "-".into();
    }
    bs.iter().map(|b| format!("{b:02x}")).collect()
}

fn decl(parsed: dr_strange_core::error::Result<(PlaneId, String, String)>) -> String {
    match parsed {
        Ok((p, l, pr)) => format!("{} {} {}", p.0, hex(l.as_bytes()), hex(pr.as_bytes())),
        Err(_) => "err".into(),
    }
}

/// One request and the Rust code's answer to it.
fn case(rng: &mut Rng) -> (String, String) {
    if rng.below(26) < 20 {
        encode(rng)
    } else {
        parse(rng)
    }
}

/// An encoder request: a key built from random fields.
fn encode(rng: &mut Rng) -> (String, String) {
    let (p, q) = (rng.u32(), rng.u32());
    let (n, m, e) = (rng.u64(), rng.u64(), rng.u64());
    match rng.below(20) {
        0 => (
            format!("node {p} {n}"),
            hex(&keys::node_key(PlaneId(p), NodeId(n))),
        ),
        1 => (
            format!("edge {p} {n}"),
            hex(&keys::edge_key(PlaneId(p), EdgeId(n))),
        ),
        2 => (format!("plane {p}"), hex(&keys::plane_key(PlaneId(p)))),
        3 => (
            format!("nodeplane {n}"),
            hex(&keys::node_plane_key(NodeId(n))),
        ),
        4 => {
            let s = rng.text();
            (
                format!("ext {p} {}", hex(s.as_bytes())),
                hex(&keys::ext_key_key(PlaneId(p), &s)),
            )
        }
        5 => (
            format!("labelidx {p} {q} {n}"),
            hex(&keys::label_idx_key(PlaneId(p), q, NodeId(n))),
        ),
        6 => (
            format!("labelidxprefix {p} {q}"),
            hex(&keys::label_idx_prefix(PlaneId(p), q)),
        ),
        7 => (
            format!("adj {p} {n} {q} {m} {e}"),
            hex(&keys::adj_key(
                PlaneId(p),
                NodeId(n),
                q,
                NodeId(m),
                EdgeId(e),
            )),
        ),
        8 => (
            format!("adjprefix {p} {n}"),
            hex(&keys::adj_prefix(PlaneId(p), NodeId(n))),
        ),
        9 => (
            format!("adjprefixtyped {p} {n} {q}"),
            hex(&keys::adj_prefix_typed(PlaneId(p), NodeId(n), q)),
        ),
        10 => (
            format!("counters {p}"),
            hex(&keys::counters_key(PlaneId(p))),
        ),
        11 => (format!("expiry {p}"), hex(&keys::expiry_key(PlaneId(p)))),
        12 => (format!("hist {n}"), hex(&keys::history_key(n))),
        13 | 14 => {
            let (l, pr) = (rng.text(), rng.text());
            let (verb, key) = if rng.below(2) == 0 {
                ("vidx", keys::vindex_decl_key(PlaneId(p), &l, &pr))
            } else {
                ("kidx", keys::kindex_decl_key(PlaneId(p), &l, &pr))
            };
            (
                format!("{verb} {p} {} {}", hex(l.as_bytes()), hex(pr.as_bytes())),
                hex(&key),
            )
        }
        15 => {
            let s = rng.text();
            (
                format!("dl {}", hex(s.as_bytes())),
                hex(&keys::dict_label_key(&s)),
            )
        }
        16 => (format!("dlr {p}"), hex(&keys::dict_label_rev_key(p))),
        17 => {
            let s = rng.text();
            (
                format!("dt {}", hex(s.as_bytes())),
                hex(&keys::dict_edge_type_key(&s)),
            )
        }
        18 => (format!("dtr {p}"), hex(&keys::dict_edge_type_rev_key(p))),
        19 => {
            let s = rng.bytes(6);
            let got = prefix_successor(&s).map_or_else(|| "none".into(), |e| hex(&e));
            (format!("succ {}", hex(&s)), got)
        }
        _ => unreachable!(),
    }
}

/// A parser request: a valid key, mangled or not, read back.
fn parse(rng: &mut Rng) -> (String, String) {
    let (p, q) = (rng.u32(), rng.u32());
    let (n, m, e) = (rng.u64(), rng.u64(), rng.u64());
    match rng.below(6) {
        0 => {
            let k = rng.mangle(keys::node_key(PlaneId(p), NodeId(n)).to_vec());
            let got = keys::parse_node_key(&k)
                .map_or_else(|_| "err".into(), |(p, n)| format!("{} {}", p.0, n.0));
            (format!("pnode {}", hex(&k)), got)
        }
        1 => {
            let k =
                rng.mangle(keys::adj_key(PlaneId(p), NodeId(n), q, NodeId(m), EdgeId(e)).to_vec());
            let got = keys::parse_adj_key(&k).map_or_else(
                |_| "err".into(),
                |a| {
                    format!(
                        "{} {} {} {} {}",
                        a.plane.0, a.from.0, a.ty, a.to.0, a.edge.0
                    )
                },
            );
            (format!("padj {}", hex(&k)), got)
        }
        2 => {
            let k = rng.mangle(keys::label_idx_key(PlaneId(p), q, NodeId(n)).to_vec());
            let got = keys::label_idx_node(&k).map_or_else(|_| "err".into(), |n| n.0.to_string());
            (format!("plabelidx {}", hex(&k)), got)
        }
        3 => {
            let k = rng.mangle(keys::history_key(n));
            let got = keys::parse_history_key(&k).map_or_else(|| "none".into(), |i| i.to_string());
            (format!("phist {}", hex(&k)), got)
        }
        4 => {
            let mut k = keys::vindex_decl_key(PlaneId(p), &rng.text(), &rng.text());
            if rng.below(4) == 0 {
                k.extend(rng.bytes(4));
            }
            let k = rng.mangle(k);
            (
                format!("pvidx {}", hex(&k)),
                decl(keys::parse_vindex_decl_key(&k)),
            )
        }
        _ => {
            let (l, pr) = (rng.text(), rng.text());
            let k = rng.mangle(keys::kindex_decl_key(PlaneId(p), &l, &pr));
            (
                format!("pkidx {}", hex(&k)),
                decl(keys::parse_kindex_decl_key(&k)),
            )
        }
    }
}

#[test]
fn keys_agree_with_the_lean_model() {
    let Ok(oracle) = std::env::var("DRSG_LEAN_ORACLE") else {
        eprintln!("DRSG_LEAN_ORACLE is not set: skipped (`just verify` runs it)");
        return;
    };
    let cases: usize =
        std::env::var("DRSG_LEAN_CASES").map_or(50_000, |v| v.parse().expect("DRSG_LEAN_CASES"));
    let seed: u64 =
        std::env::var("DRSG_LEAN_SEED").map_or(0x0D25_7A11, |v| v.parse().expect("DRSG_LEAN_SEED"));

    let mut rng = Rng(seed);
    let (requests, expected): (Vec<String>, Vec<String>) =
        (0..cases).map(|_| case(&mut rng)).unzip();

    let mut child = Command::new(&oracle)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("cannot start the oracle {oracle}: {e}"));
    let mut stdin = child.stdin.take().expect("oracle stdin");
    let input = requests.join("\n") + "\n";
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let answers: Vec<String> = BufReader::new(child.stdout.take().expect("oracle stdout"))
        .lines()
        .collect::<std::io::Result<_>>()
        .expect("oracle output");
    writer
        .join()
        .expect("writer thread")
        .expect("write to the oracle");
    assert!(
        child.wait().expect("oracle exit").success(),
        "the oracle failed"
    );
    assert_eq!(
        answers.len(),
        cases,
        "the oracle answered {} of {cases} requests",
        answers.len()
    );

    let mismatches: Vec<String> = requests
        .iter()
        .zip(&expected)
        .zip(&answers)
        .filter(|((_, rust), lean)| rust != lean)
        .map(|((req, rust), lean)| format!("{req}\n  rust: {rust}\n  lean: {lean}"))
        .collect();
    assert!(
        mismatches.is_empty(),
        "{} of {cases} requests disagree (seed {seed}); first ones:\n{}",
        mismatches.len(),
        mismatches
            .iter()
            .take(20)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
