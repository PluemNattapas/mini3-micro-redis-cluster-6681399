use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::Parser;
use common::{proto, ring::Ring, Client, Frame};
use hdrhistogram::Histogram;

#[derive(Parser)]
struct Args {
    #[arg(long, default_value = "127.0.0.1:6379")]
    router: String,
    #[arg(long, default_value = "127.0.0.1:7100")]
    coordinator: String,
    #[arg(long)]
    add: String,
    #[arg(long, default_value_t = 20_000)]
    keys: usize,
    #[arg(long, default_value_t = 16)]
    clients: usize,
    #[arg(long, default_value_t = 3.0)]
    before: f64,
    #[arg(long, default_value_t = 3.0)]
    after: f64,
    #[arg(long, default_value = "./target/release/cluster-ctl")]
    ctl: String,
}

struct Sample {
    at: f64,
    micros: u64,
    moving: bool,
}

fn key(i: usize) -> String {
    format!("lat:{i}")
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let mut coord = Client::connect(args.coordinator.as_str())
        .await
        .context("connect to coordinator")?;
    let reply = coord.command(["CLUSTER.RING"]).await?;
    let old = proto::ring_from_frame(&reply).map_err(anyhow::Error::msg)?;
    let new = Ring::with_nodes(old.epoch() + 1, old.vnodes(), old.nodes().chain([args.add.as_str()]));
    let moving: Arc<Vec<bool>> = Arc::new(
        (0..args.keys)
            .map(|i| old.owner(key(i).as_bytes()) != new.owner(key(i).as_bytes()))
            .collect(),
    );
    let n_moving = moving.iter().filter(|m| **m).count();
    println!("{} keys, {n_moving} will move to {}", args.keys, args.add);

    let value = "x".repeat(100);
    let mut c = Client::connect(args.router.as_str()).await?;
    for i in 0..args.keys {
        c.command(["SET".to_string(), key(i), value.clone()]).await?;
    }

    let start = Instant::now();
    let stop = Arc::new(AtomicBool::new(false));
    let mut tasks = Vec::new();
    for id in 0..args.clients {
        let (router, moving, stop, value) =
            (args.router.clone(), moving.clone(), stop.clone(), value.clone());
        tasks.push(tokio::spawn(client(id, router, moving, stop, value, start)));
    }

    tokio::time::sleep(Duration::from_secs_f64(args.before)).await;
    let add_start = start.elapsed().as_secs_f64();
    let status = tokio::process::Command::new(&args.ctl)
        .args(["--coordinator", &args.coordinator, "add-node", &args.add])
        .status()
        .await?;
    let add_end = start.elapsed().as_secs_f64();
    if !status.success() {
        bail!("add-node failed");
    }
    println!("add-node took {:.1} ms", (add_end - add_start) * 1000.0);
    tokio::time::sleep(Duration::from_secs_f64(args.after)).await;
    stop.store(true, Ordering::Relaxed);

    let mut samples = Vec::new();
    for t in tasks {
        samples.extend(t.await??);
    }
    report(&samples, add_start, add_end)
}

async fn client(
    id: usize,
    router: String,
    moving: Arc<Vec<bool>>,
    stop: Arc<AtomicBool>,
    value: String,
    start: Instant,
) -> Result<Vec<Sample>> {
    let mut c = Client::connect(router.as_str()).await?;
    let mut rng = 0x9E37_79B9_7F4A_7C15u64 ^ (id as u64 + 1);
    let mut out = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let i = (rng % moving.len() as u64) as usize;
        let t0 = Instant::now();
        let reply = if (rng >> 32) & 1 == 0 {
            c.command(["GET".to_string(), key(i)]).await?
        } else {
            c.command(["SET".to_string(), key(i), value.clone()]).await?
        };
        if let Frame::Error(e) = reply {
            bail!("{}: {e}", key(i));
        }
        out.push(Sample {
            at: t0.duration_since(start).as_secs_f64(),
            micros: t0.elapsed().as_micros() as u64,
            moving: moving[i],
        });
    }
    Ok(out)
}

fn report(samples: &[Sample], add_start: f64, add_end: f64) -> Result<()> {
    fs::create_dir_all("experiments")?;
    let mut csv = File::create("experiments/latency.csv")?;
    writeln!(csv, "keys,period,count,p50_us,p99_us,max_us")?;
    println!(
        "\n{:<8} {:<7} {:>8} {:>10} {:>10} {:>10}",
        "keys", "period", "ops", "p50 (us)", "p99 (us)", "max (us)"
    );
    for moving in [false, true] {
        for (period, during) in [("whole", false), ("during", true)] {
            let mut h = Histogram::<u64>::new_with_bounds(1, 60_000_000, 3)?;
            let selected = samples.iter().filter(|s| {
                s.moving == moving && (!during || (s.at >= add_start && s.at <= add_end))
            });
            for s in selected {
                h.record(s.micros.max(1))?;
            }
            let label = if moving { "moving" } else { "staying" };
            if h.len() == 0 {
                println!("{label:<8} {period:<7} {:>8}", 0);
                continue;
            }
            let (p50, p99, max) = (h.value_at_quantile(0.5), h.value_at_quantile(0.99), h.max());
            println!("{label:<8} {period:<7} {:>8} {p50:>10} {p99:>10} {max:>10}", h.len());
            writeln!(csv, "{label},{period},{},{p50},{p99},{max}", h.len())?;
        }
    }

    let mut raw = BufWriter::new(File::create("experiments/latency_samples.csv")?);
    writeln!(raw, "t_ms,latency_us,moving")?;
    for s in samples.iter().filter(|s| s.at >= add_start - 0.2 && s.at <= add_end + 0.2) {
        writeln!(raw, "{:.3},{},{}", (s.at - add_start) * 1000.0, s.micros, s.moving as u8)?;
    }
    Ok(())
}