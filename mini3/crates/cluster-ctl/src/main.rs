use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use common::{Client, Frame, proto};

#[derive(Parser)]
#[command(about = "Operator CLI for the Micro-Redis Cluster")]
struct Cli {
    #[arg(long, global = true, default_value = "127.0.0.1:7100")]
    coordinator: String,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    Status,
    AddNode { addr: String },
    RemoveNode { addr: String },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli).await {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    let mut coord = Client::connect(cli.coordinator.as_str())
        .await
        .with_context(|| format!("connect to coordinator at {}", cli.coordinator))?;
    match cli.cmd {
        Cmd::Status => status(&mut coord).await,
        Cmd::AddNode { addr } => change(&mut coord, "CLUSTER.ADDNODE", &addr).await,
        Cmd::RemoveNode { addr } => change(&mut coord, "CLUSTER.REMOVENODE", &addr).await,
    }
}

async fn change(coord: &mut Client, cmd: &str, addr: &str) -> Result<()> {
    match coord.command([cmd.to_string(), addr.to_string()]).await? {
        Frame::Simple(s) if s == "OK" => {
            println!("{cmd} {addr}: done");
            Ok(())
        }
        Frame::Error(e) => bail!("{e}"),
        other => bail!("unexpected reply {other:?}"),
    }
}

async fn status(coord: &mut Client) -> Result<()> {
    let reply = coord.command(["CLUSTER.RING"]).await?;
    let ring = proto::ring_from_frame(&reply).map_err(anyhow::Error::msg)?;

    match coord.command(["CLUSTER.PROGRESS"]).await? {
        Frame::Bulk(b) => println!("change:  {}", String::from_utf8_lossy(&b)),
        other => println!("change:  (unexpected reply {other:?})"),
    }
    println!("epoch:   {}", ring.epoch());
    println!("vnodes:  {} per node", ring.vnodes());
    println!("nodes:   {}", ring.nodes().count());
    let mut total = 0;
    for addr in ring.nodes() {
        let keys = match dbsize(addr).await {
            Ok(n) => {
                total += n;
                n.to_string()
            }
            Err(e) => format!("unreachable ({e:#})"),
        };
        println!("  {addr:<22} {keys:>8} keys");
    }
    println!("total:   {total} keys");
    Ok(())
}

async fn dbsize(addr: &str) -> Result<i64> {
    let mut c = Client::connect(addr).await?;
    match c.command(["DBSIZE"]).await? {
        Frame::Integer(n) => Ok(n),
        other => bail!("unexpected reply {other:?}"),
    }
}
