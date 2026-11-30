use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use clap::Parser;
use common::connection::Connection;
use common::{Client, Frame, proto, ring::Ring};
use tokio::net::{TcpListener, TcpStream};

#[derive(Parser)]
#[command(about = "Micro-Redis Cluster coordinator")]
struct Args {
    #[arg(long, default_value_t = 7100)]
    port: u16,

    #[arg(long, default_value = "127.0.0.1")]
    bind: String,

    #[arg(long, default_value_t = 100)]
    vnodes: u32,

    #[arg(long = "node")]
    nodes: Vec<String>,
}

struct State {
    ring: Mutex<Ring>,
    change: tokio::sync::Mutex<()>,
    progress: Mutex<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let ring = Ring::with_nodes(1, args.vnodes, args.nodes);
    eprintln!(
        "coordinator: epoch {}, {} nodes, {} vnodes each",
        ring.epoch(),
        ring.nodes().count(),
        ring.vnodes()
    );
    for addr in ring.nodes() {
        install_ring(addr, &ring).await?;
        eprintln!("coordinator: configured {addr}");
    }
    let state = Arc::new(State {
        ring: Mutex::new(ring),
        change: tokio::sync::Mutex::new(()),
        progress: Mutex::new("idle".into()),
    });

    let listener = TcpListener::bind((args.bind.as_str(), args.port)).await?;
    eprintln!("coordinator listening on {}", listener.local_addr()?);

    loop {
        let (socket, _) = listener.accept().await?;
        let _ = socket.set_nodelay(true);
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(e) = serve(socket, state).await {
                eprintln!("connection error: {e}");
            }
        });
    }
}

async fn serve(socket: TcpStream, state: Arc<State>) -> std::io::Result<()> {
    let mut conn = Connection::new(socket);
    while let Some(request) = conn.read_request().await? {
        let reply = handle(request, &state).await;
        conn.write_frame(&reply).await?;
    }
    Ok(())
}

async fn handle(request: Frame, state: &State) -> Frame {
    let Frame::Array(args) = request else {
        return Frame::error("ERR expected an array of bulk strings");
    };
    let name = match args.first() {
        Some(Frame::Bulk(b)) => String::from_utf8_lossy(b).to_ascii_uppercase(),
        _ => return Frame::error("ERR empty command"),
    };
    match (name.as_str(), args.len()) {
        ("PING", 1) => Frame::Simple("PONG".into()),
        ("CLUSTER.RING", 1) => {
            let ring = state.ring.lock().unwrap().clone();
            proto::ring_to_frame(&ring)
        }
        ("CLUSTER.PROGRESS", 1) => {
            let p = state.progress.lock().unwrap().clone();
            Frame::bulk(p)
        }
        ("CLUSTER.ADDNODE", 2) | ("CLUSTER.REMOVENODE", 2) => {
            let Frame::Bulk(addr) = &args[1] else {
                return Frame::error("ERR address must be a bulk string");
            };
            let addr = String::from_utf8_lossy(addr).into_owned();
            let shown = addr.clone();
            let result = if name == "CLUSTER.ADDNODE" {
                add_node(state, addr).await
            } else {
                remove_node(state, addr).await
            };
            match result {
                Ok(()) => Frame::ok(),
                Err(e) => {
                    set_progress(state, format!("FAILED: {name} {shown}: {e:#}"));
                    Frame::error(format!("ERR {e:#}"))
                }
            }
        }
        _ => Frame::error(format!("ERR unknown coordinator command '{name}'")),
    }
}

async fn add_node(state: &State, addr: String) -> Result<()> {
    let _change = state.change.lock().await;
    let old = state.ring.lock().unwrap().clone();
    if old.contains(&addr) {
        bail!("{addr} is already a member");
    }
    let new = Ring::with_nodes(
        old.epoch() + 1,
        old.vnodes(),
        old.nodes().chain([addr.as_str()]),
    );
    match node_command(&addr, setring_args(&addr, &old)).await? {
        Frame::Simple(s) if s == "OK" => {}
        other => bail!("{addr} refused SETRING: {other:?}"),
    }
    run_change(state, &old, &new, &format!("add {addr}")).await
}

async fn remove_node(state: &State, addr: String) -> Result<()> {
    let _change = state.change.lock().await;
    let old = state.ring.lock().unwrap().clone();
    if !old.contains(&addr) {
        bail!("{addr} is not a member");
    }
    if old.nodes().count() == 1 {
        bail!("can't remove the last node");
    }
    let new = Ring::with_nodes(
        old.epoch() + 1,
        old.vnodes(),
        old.nodes().filter(|n| *n != addr),
    );
    run_change(state, &old, &new, &format!("remove {addr}")).await
}

async fn run_change(state: &State, old: &Ring, new: &Ring, what: &str) -> Result<()> {
    let started = Instant::now();
    let epoch = new.epoch();
    let members: BTreeSet<String> = old.nodes().chain(new.nodes()).map(String::from).collect();
    let n = members.len();

    *state.ring.lock().unwrap() = new.clone();

    let mut by_owner: HashMap<String, Vec<Bytes>> = HashMap::new();
    let mut moved = 0;
    for (i, m) in members.iter().enumerate() {
        set_progress(state, format!("epoch {epoch}: {what}: BEGIN {}/{n}", i + 1));
        let mut args = vec![Bytes::from_static(b"CLUSTER.BEGIN")];
        args.extend(proto::ring_to_args(new));
        let entries = match node_command(m, args).await? {
            Frame::Array(entries) => entries,
            other => bail!("BEGIN on {m} failed: {other:?}"),
        };
        for entry in entries {
            let parts = bulks(entry)?;
            let owner = new.owner(&parts[0]).context("new ring has no nodes")?;
            by_owner.entry(owner.to_string()).or_default().extend(parts);
            moved += 1;
        }
    }

    set_progress(
        state,
        format!(
            "epoch {epoch}: {what}: IMPORT {moved} keys into {} nodes",
            by_owner.len()
        ),
    );
    for (owner, entries) in by_owner {
        let mut args = vec![Bytes::from_static(b"CLUSTER.IMPORT")];
        args.extend(entries);
        match node_command(&owner, args).await? {
            Frame::Integer(_) => {}
            other => bail!("IMPORT on {owner} failed: {other:?}"),
        }
    }

    for (i, m) in members.iter().enumerate() {
        set_progress(
            state,
            format!("epoch {epoch}: {what}: FINISH {}/{n}", i + 1),
        );
        let args = vec![
            Bytes::from_static(b"CLUSTER.FINISH"),
            Bytes::from(epoch.to_string()),
        ];
        match node_command(m, args).await? {
            Frame::Simple(s) if s == "OK" => {}
            other => bail!("FINISH on {m} failed: {other:?}"),
        }
    }
    set_progress(
        state,
        format!(
            "idle (last: epoch {epoch} {what}, moved {moved} keys in {:?})",
            started.elapsed()
        ),
    );
    Ok(())
}

fn set_progress(state: &State, msg: String) {
    eprintln!("coordinator: {msg}");
    *state.progress.lock().unwrap() = msg;
}

fn bulks(entry: Frame) -> Result<Vec<Bytes>> {
    let parts = match entry {
        Frame::Array(parts) => parts,
        other => bail!("bad dump entry {other:?}"),
    };
    parts
        .into_iter()
        .map(|p| match p {
            Frame::Bulk(b) => Ok(b),
            other => bail!("bad dump part {other:?}"),
        })
        .collect()
}

async fn node_command(addr: &str, args: Vec<Bytes>) -> Result<Frame> {
    let mut c = Client::connect(addr)
        .await
        .with_context(|| format!("connect to node {addr}"))?;
    Ok(c.command(args).await?)
}

fn setring_args(addr: &str, ring: &Ring) -> Vec<Bytes> {
    let mut args = vec![
        Bytes::from_static(b"CLUSTER.SETRING"),
        Bytes::from(addr.to_string()),
    ];
    args.extend(proto::ring_to_args(ring));
    args
}

async fn install_ring(addr: &str, ring: &Ring) -> Result<()> {
    loop {
        match node_command(addr, setring_args(addr, ring)).await {
            Ok(Frame::Simple(s)) if s == "OK" => return Ok(()),
            Ok(other) => bail!("node {addr} refused SETRING: {other:?}"),
            Err(e) => {
                eprintln!("coordinator: waiting for node {addr}: {e:#}");
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
}
