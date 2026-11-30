use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bytes::Bytes;
use clap::Parser;
use common::connection::Connection;
use common::{Client, Frame, proto, ring::Ring};
use tokio::net::{TcpListener, TcpStream};

const RETRY_DEADLINE: Duration = Duration::from_secs(25);
const MAX_BACKOFF: Duration = Duration::from_millis(50);

enum Outcome {
    Done(Frame),
    Retry { refresh: bool },
}

#[derive(Parser)]
#[command(about = "Micro-Redis Cluster router")]
struct Args {
    #[arg(long, default_value_t = 6379)]
    port: u16,

    #[arg(long, default_value = "127.0.0.1")]
    bind: String,

    #[arg(long, default_value = "127.0.0.1:7100")]
    coordinator: String,
}

struct Shared {
    coordinator: String,
    ring: Mutex<Arc<Ring>>,
}

impl Shared {
    fn ring(&self) -> Arc<Ring> {
        self.ring.lock().unwrap().clone()
    }

    async fn refresh_ring(&self) -> Result<Arc<Ring>> {
        let mut c = Client::connect(self.coordinator.as_str())
            .await
            .context("connect to coordinator")?;
        let reply = c.command(["CLUSTER.RING"]).await?;
        let fresh = proto::ring_from_frame(&reply).map_err(anyhow::Error::msg)?;
        let mut cur = self.ring.lock().unwrap();
        if fresh.epoch() > cur.epoch() {
            *cur = Arc::new(fresh);
        }
        Ok(cur.clone())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let shared = Arc::new(Shared {
        coordinator: args.coordinator,
        ring: Mutex::new(Arc::new(Ring::new(0, 0))),
    });

    loop {
        match shared.refresh_ring().await {
            Ok(r) => {
                eprintln!(
                    "router: ring epoch {} with {} nodes",
                    r.epoch(),
                    r.nodes().count()
                );
                break;
            }
            Err(e) => {
                eprintln!("router: waiting for coordinator: {e:#}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }

    let listener = TcpListener::bind((args.bind.as_str(), args.port)).await?;
    eprintln!("router listening on {}", listener.local_addr()?);
    loop {
        let (socket, _) = match listener.accept().await {
            Ok(a) => a,
            Err(e) => {
                eprintln!("accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let _ = socket.set_nodelay(true);
        let shared = shared.clone();
        tokio::spawn(async move {
            if let Err(e) = serve(socket, shared).await {
                eprintln!("connection error: {e}");
            }
        });
    }
}

struct Session {
    shared: Arc<Shared>,
    nodes: HashMap<String, Client>,
}

async fn serve(socket: TcpStream, shared: Arc<Shared>) -> std::io::Result<()> {
    let mut conn = Connection::new(socket);
    let mut session = Session {
        shared,
        nodes: HashMap::new(),
    };
    loop {
        let request = match conn.read_request().await {
            Ok(Some(r)) => r,
            Ok(None) => return Ok(()), // client hung up
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                conn.write_frame(&Frame::error(format!("ERR Protocol error: {e}")))
                    .await?;
                conn.flush().await?;
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if request == Frame::Array(vec![]) {
            continue; // empty inline line, ignored like Redis
        }
        let reply = match into_args(request) {
            Ok(args) => session.handle(args).await,
            Err(err) => err,
        };
        conn.write_frame(&reply).await?;
    }
}

impl Session {
    async fn handle(&mut self, args: Vec<Bytes>) -> Frame {
        let Some(first) = args.first() else {
            return Frame::error("ERR empty command");
        };
        let name = String::from_utf8_lossy(first).to_ascii_lowercase();
        match name.as_str() {
            "ping" => match args.len() {
                1 => Frame::Simple("PONG".into()),
                2 => Frame::Bulk(args[1].clone()),
                _ => arity(&name),
            },
            "select" if args.len() == 2 => match int(&args[1]) {
                Some(0) => Frame::ok(),
                Some(_) => Frame::error("ERR DB index is out of range"),
                None => Frame::error("ERR value is not an integer or out of range"),
            },
            "select" => arity(&name),
            "get" | "set" | "rpush" | "lpush" | "lrange" | "llen" => {
                if args.len() < 2 {
                    return arity(&name);
                }
                let key = args[1].clone();
                self.forward(&key, args).await
            }
            "exists" => {
                if args.len() < 2 {
                    return arity(&name);
                }
                let mut total = 0;
                for key in &args[1..] {
                    let cmd = vec![Bytes::from_static(b"EXISTS"), key.clone()];
                    match self.forward(key, cmd).await {
                        Frame::Integer(n) => total += n,
                        other => return other,
                    }
                }
                Frame::Integer(total)
            }
            _ => Frame::error(format!("ERR unknown command '{name}'")),
        }
    }

    async fn forward(&mut self, key: &[u8], args: Vec<Bytes>) -> Frame {
        let deadline = Instant::now() + RETRY_DEADLINE;
        let mut backoff = Duration::from_millis(1);
        loop {
            let refresh = match self.try_once(key, &args).await {
                Outcome::Done(reply) => return reply,
                Outcome::Retry { refresh } => refresh,
            };
            if Instant::now() >= deadline {
                return Frame::error("CLUSTERDOWN gave up after retrying for 25s");
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
            if refresh {
                if let Err(e) = self.shared.refresh_ring().await {
                    eprintln!("router: ring refresh failed: {e:#}");
                }
            }
        }
    }

    async fn try_once(&mut self, key: &[u8], args: &[Bytes]) -> Outcome {
        let ring = self.shared.ring();
        let Some(owner) = ring.owner(key) else {
            return Outcome::Retry { refresh: true };
        };
        match self.send(owner, args.to_vec()).await {
            Ok(Frame::Error(e)) if e.starts_with("WRONGNODE") => Outcome::Retry { refresh: true },
            Ok(Frame::Error(e)) if e.starts_with("TRYAGAIN") => Outcome::Retry { refresh: false },
            Ok(reply) => Outcome::Done(reply),
            Err(_) => Outcome::Retry { refresh: true },
        }
    }

    async fn send(&mut self, addr: &str, args: Vec<Bytes>) -> std::io::Result<Frame> {
        if !self.nodes.contains_key(addr) {
            let client = Client::connect(addr).await?;
            self.nodes.insert(addr.to_string(), client);
        }
        let client = self.nodes.get_mut(addr).unwrap();
        match client.command(args).await {
            Ok(reply) => Ok(reply),
            Err(e) => {
                self.nodes.remove(addr);
                Err(e)
            }
        }
    }
}

fn arity(name: &str) -> Frame {
    Frame::error(format!(
        "ERR wrong number of arguments for '{name}' command"
    ))
}

fn int(arg: &[u8]) -> Option<i64> {
    std::str::from_utf8(arg).ok()?.parse().ok()
}

fn into_args(frame: Frame) -> Result<Vec<Bytes>, Frame> {
    let Frame::Array(items) = frame else {
        return Err(Frame::error(
            "ERR Protocol error: expected an array of bulk strings",
        ));
    };
    items
        .into_iter()
        .map(|item| match item {
            Frame::Bulk(b) => Ok(b),
            _ => Err(Frame::error(
                "ERR Protocol error: expected an array of bulk strings",
            )),
        })
        .collect()
}
