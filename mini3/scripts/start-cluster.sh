#!/usr/bin/env bash
# Start a local cluster: 1 coordinator (7100), 3 storage nodes (7001-7003),
# 2 routers (6379, 6380). Logs and pid files go to run/.
# Usage: start-cluster.sh [VNODES]    (default 100)
set -euo pipefail
cd "$(dirname "$0")/.."

HOST=127.0.0.1
VNODES="${1:-100}"

./scripts/stop-cluster.sh > /dev/null
cargo build --release --quiet
mkdir -p run

wait_port() {
  for _ in $(seq 100); do
    nc -z "$HOST" "$1" 2>/dev/null && return 0
    sleep 0.1
  done
  echo "nothing listening on port $1; see run/*.log" >&2
  exit 1
}

start() {
  local name=$1 port=$2
  shift 2
  if nc -z "$HOST" "$port" 2>/dev/null; then
    echo "port $port is already in use (an old $name still running?)" >&2
    exit 1
  fi
  nohup "$@" > "run/$name-$port.log" 2>&1 < /dev/null &
  echo $! > "run/$name-$port.pid"
  wait_port "$port"
  echo "started $name on $HOST:$port"
}

for p in 7001 7002 7003; do
  ./scripts/start-node.sh "$p" > /dev/null
  echo "started node on $HOST:$p"
done
start coordinator 7100 target/release/coordinator --port 7100 --vnodes "$VNODES" \
  --node "$HOST:7001" --node "$HOST:7002" --node "$HOST:7003"
start router 6379 target/release/router --port 6379 --coordinator "$HOST:7100"
start router 6380 target/release/router --port 6380 --coordinator "$HOST:7100"

echo
target/release/cluster-ctl --coordinator "$HOST:7100" status