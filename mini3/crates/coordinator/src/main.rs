use std::sync::{Arc, Mutex};

use clap::Parser;
use common::{proto, ring::Ring, Frame};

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