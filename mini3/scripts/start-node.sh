#!/usr/bin/env bash
# Start one fresh, empty storage node in the background.
# Usage: start-node.sh [PORT]    (default: 7003 + $MRC_NODE_SEQ, for mrc-check)
# Prints HOST:PORT as the last line of stdout.
set -euo pipefail
cd "$(dirname "$0")/.."

HOST=127.0.0.1
PORT="${1:-$((7003 + ${MRC_NODE_SEQ:-1}))}"
BIN=target/release/node

[ -x "$BIN" ] || { echo "build first: cargo build --release" >&2; exit 1; }
if nc -z "$HOST" "$PORT" 2>/dev/null; then
  echo "port $PORT is already in use" >&2; exit 1
fi

mkdir -p run
nohup "$BIN" --bind "$HOST" --port "$PORT" > "run/node-$PORT.log" 2>&1 < /dev/null &
echo $! > "run/node-$PORT.pid"

for _ in $(seq 50); do
  if nc -z "$HOST" "$PORT" 2>/dev/null; then echo "$HOST:$PORT"; exit 0; fi
  sleep 0.1
done
echo "node on port $PORT did not start; see run/node-$PORT.log" >&2
exit 1