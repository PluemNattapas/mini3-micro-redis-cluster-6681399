#!/usr/bin/env bash
# Stop a node started by start-node.sh.
# Usage: stop-node.sh [HOST:PORT]    (default: $MRC_NODE_ADDR, for mrc-check)
set -euo pipefail
cd "$(dirname "$0")/.."

ADDR="${1:-${MRC_NODE_ADDR:?give HOST:PORT}}"
PORT="${ADDR##*:}"                            # "127.0.0.1:7004" -> "7004"
PIDFILE="run/node-$PORT.pid"

[ -f "$PIDFILE" ] || { echo "no $PIDFILE" >&2; exit 1; }
kill "$(cat "$PIDFILE")" 2>/dev/null || true
rm -f "$PIDFILE"
echo "stopped $ADDR"