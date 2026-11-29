#!/usr/bin/env bash
# Stop every process started by start-cluster.sh / start-node.sh
# (anything with a pid file in run/), including nodes mrc-check added.
set -euo pipefail
cd "$(dirname "$0")/.."
shopt -s nullglob

for f in run/*.pid; do
  pid=$(cat "$f")
  kill -CONT "$pid" 2>/dev/null || true
  if kill "$pid" 2>/dev/null; then
    echo "stopped $(basename "$f" .pid)"
  fi
  rm -f "$f"
done