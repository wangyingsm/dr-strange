//! `first_fork` and `Walk::split` against the Lean model of them
//! (`verify/Drsg/Diverge.lean`): runs that share the start of one another, the
//! same runs in the same branches at the same steps, and the same lines of it.

use dr_strange_core::Database;
use dr_strange_lean::{Rng, agree, cases};

use super::*;

/// Up to seven runs of a few steps, most taking up where another leaves off.
fn runs(rng: &mut Rng) -> Vec<Path> {
    let mut paths: Vec<Path> = Vec::new();
    for run in 0..=rng.below(7) {
        let mut nodes = vec![NodeId(0)];
        if run > 0 && rng.below(4) > 0 {
            let other = &paths[rng.below(run) as usize].nodes;
            nodes = other[..=rng.below(other.len() as u64) as usize].to_vec();
        }
        for _ in 0..rng.below(4) {
            nodes.push(NodeId(1 + rng.below(3)));
        }
        paths.push(Path {
            run: run.to_string(),
            nodes,
            hops: Vec::new(),
        });
    }
    paths
}

/// A line with what a branch says left as `…`, unless it says the runs end.
fn unsaid(line: &str) -> String {
    match line.split_once("]: ") {
        Some((_, "ends here")) | None => line.to_string(),
        Some((runs, _)) => format!("{runs}]: …"),
    }
}

#[test]
fn where_runs_part_agrees_with_the_lean_model() {
    let mut rng = Rng::seeded(0xD1FE);
    let db = Database::in_memory().unwrap();
    let plane = db.plane("startup").unwrap();
    let (mut requests, mut rust) = (Vec::new(), Vec::new());
    for _ in 0..cases(20_000) {
        let paths = runs(&mut rng);
        let word = |p: &Path| {
            let steps: Vec<String> = p.nodes[1..].iter().map(|n| n.0.to_string()).collect();
            format!(" {}:{}", p.run, steps.join(","))
        };
        requests.push(format!(
            "diverge{}",
            paths.iter().map(word).collect::<String>()
        ));
        let paths: Vec<&Path> = paths.iter().collect();
        let branch = |(runs, said): &(Vec<usize>, String)| {
            let runs: Vec<String> = runs.iter().map(usize::to_string).collect();
            runs.join(",") + if said == "ends here" { "!" } else { "" }
        };
        let mut lines = vec![
            match first_fork(&plane, &paths, Quote::default()).unwrap() {
                None => "-".to_string(),
                Some(fork) => {
                    let branches: Vec<String> = fork.branches.iter().map(branch).collect();
                    format!("{} {} {}", fork.shared, fork.at, branches.join(";"))
                }
            },
        ];
        let mut walk = Walk {
            plane: &plane,
            out: String::new(),
            nodes: AHashMap::new(),
            quote: Quote::default(),
        };
        walk.split(&paths, 0, 0).unwrap();
        lines.extend(walk.out.lines().map(unsaid));
        rust.push(lines.join("/"));
    }
    agree(&requests, &rust);
}
