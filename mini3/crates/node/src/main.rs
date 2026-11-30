use clap::Parser;
use node::{Node, server, view::View};
use tokio::net::TcpListener;

/// A small Redis-compatible server.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Port to listen on.
    #[arg(short, long, default_value_t = 6379)]
    port: u16,

    /// Address to bind to. Use 0.0.0.0 to accept connections from other machines.
    #[arg(short, long, default_value = "127.0.0.1")]
    bind: String,

    #[arg(long)]
    standalone: bool,
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args = Args::parse();
    let listener = TcpListener::bind((args.bind.as_str(), args.port)).await?;
    eprintln!("micro-redis listening on {}", listener.local_addr()?);
    let node = if args.standalone {
        Node::standalone()
    } else {
        Node::new(View::Unconfigured)
    };
    tokio::select! {
        result = server::run(listener, node) => result,
        _ = tokio::signal::ctrl_c() => {
            eprintln!("shutting down");
            Ok(())
        }
    }
}
