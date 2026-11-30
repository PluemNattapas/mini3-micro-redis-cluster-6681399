use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use clap::Parser;
use common::connection::Connection;
use common::{proto, ring::Ring, Client, Frame};
use tokio::net::{TcpListener, TcpStream};

#[derive(Parser)]
#[command(about = "Micro-Redis Cluster coordinator")]
struct Args {
    #[arg(long, default_value_t = 7000)]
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
    let state = Arc::new(State { ring: Mutex::new(ring) });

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
        let reply = handle(request, &state);
        conn.write_frame(&reply).await?;
    }
    Ok(())
}

fn handle(request: Frame, state: &State) -> Frame {
    let Frame::Array(args) = request else {
        return Frame::error("ERR expected an array of bulk strings");
    };
    let name = match args.first() {
        Some(Frame::Bulk(b)) => String::from_utf8_lossy(b).to_ascii_uppercase(),
        _ => return Frame::error("ERR empty command"),
    };
    match (name.as_str(), args.len()) {
        ("PING", 1) => Frame::Simple("PONG".into()),
        ("CLUSTER.RING", 1) => proto::ring_to_frame(&state.ring.lock().unwrap()),
        _ => Frame::error(format!("ERR unknown coordinator command '{name}'")),
    }
}

async fn node_command(addr: &str, args: Vec<Bytes>) -> Result<Frame> {
    let mut c = Client::connect(addr)
        .await
        .with_context(|| format!("connect to node {addr}"))?;
    Ok(c.command(args).await?)
}

fn setring_args(addr: &str, ring: &Ring) -> Vec<Bytes> {
    let mut args = vec![Bytes::from_static(b"CLUSTER.SETRING"), Bytes::from(addr.to_string())];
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