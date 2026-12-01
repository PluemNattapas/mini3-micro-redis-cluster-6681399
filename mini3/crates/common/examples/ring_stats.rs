use std::collections::HashMap;
use std::fs;
use std::io::Write;

use common::ring::{key_hash, Ring};

const KEYS: usize = 100_000;

fn nodes(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("127.0.0.1:{}", 7001 + i)).collect()
}

fn keys() -> Vec<Vec<u8>> {
    (0..KEYS).map(|i| format!("key:{i}").into_bytes()).collect()
}

fn spread(ring: &Ring, keys: &[Vec<u8>]) -> (f64, f64) {
    let mut counts: HashMap<&str, usize> = ring.nodes().map(|n| (n, 0)).collect();
    for k in keys {
        *counts.get_mut(ring.owner(k).unwrap()).unwrap() += 1;
    }
    let avg = keys.len() as f64 / counts.len() as f64;
    let max = *counts.values().max().unwrap() as f64;
    let min = *counts.values().min().unwrap() as f64;
    (max / avg, min / avg)
}

fn moved(a: &Ring, b: &Ring, keys: &[Vec<u8>]) -> f64 {
    keys.iter().filter(|k| a.owner(k) != b.owner(k)).count() as f64 / keys.len() as f64
}

fn moved_mod(from: u64, to: u64, keys: &[Vec<u8>]) -> f64 {
    let n = keys
        .iter()
        .filter(|k| {
            let h = key_hash(k);
            h % from != h % to
        })
        .count();
    n as f64 / keys.len() as f64
}

fn main() -> std::io::Result<()> {
    let keys = keys();
    fs::create_dir_all("experiments")?;

    println!("Balance: {KEYS} keys; fullest and emptiest node relative to the average");
    println!("{:>6} {:>8} {:>10} {:>10}", "nodes", "vnodes", "max/avg", "min/avg");
    let mut csv = fs::File::create("experiments/balance.csv")?;
    writeln!(csv, "nodes,vnodes,max_over_avg,min_over_avg")?;
    for n in [3, 10] {
        for v in [1, 10, 100, 1000] {
            let ring = Ring::with_nodes(1, v, nodes(n));
            let (max, min) = spread(&ring, &keys);
            println!("{n:>6} {v:>8} {max:>10.3} {min:>10.3}");
            writeln!(csv, "{n},{v},{max:.4},{min:.4}")?;
        }
    }

    println!("\nMovement: fraction of {KEYS} keys that change owner (100 vnodes)");
    println!("{:>12} {:>11} {:>8} {:>8}", "change", "consistent", "ideal", "mod N");
    let mut csv = fs::File::create("experiments/movement.csv")?;
    writeln!(csv, "change,from,to,consistent,ideal,mod_n")?;
    for n in [3usize, 5, 10] {
        let base = Ring::with_nodes(1, 100, nodes(n));
        let mut added = base.clone();
        added.add_node(&nodes(n + 1)[n]);
        let mut removed = base.clone();
        removed.remove_node(&nodes(n)[0]);
        let cases = [
            ("add", n + 1, &added, 1.0 / (n + 1) as f64),
            ("remove", n - 1, &removed, 1.0 / n as f64),
        ];
        for (what, to, ring, ideal) in cases {
            let c = moved(&base, ring, &keys);
            let m = moved_mod(n as u64, to as u64, &keys);
            let label = format!("{what} {n}->{to}");
            println!("{label:>12} {c:>11.3} {ideal:>8.3} {m:>8.3}");
            writeln!(csv, "{what},{n},{to},{c:.4},{ideal:.4},{m:.4}")?;
        }
    }
    Ok(())
}