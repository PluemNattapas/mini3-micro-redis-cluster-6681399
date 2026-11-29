use std::sync::{Arc, Mutex};

use anyhow::Result;
use clap::Parser;
use common::connection::Connection;
use common::{proto, ring::Ring, Frame};
use tokio::net::{TcpListener, TcpStream};

#[derive(Parser)]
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