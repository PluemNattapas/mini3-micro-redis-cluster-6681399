#!/usr/bin/env bash
# Experiment 4: router overhead. redis-benchmark against one standalone node
# (direct) and against a router in front of the 3-node cluster.
# Usage: ./scripts/bench-router.sh
#        C=1 N=20000 OUT=experiments/router_overhead_c1.csv ./scripts/bench-router.sh
set -euo pipefail
cd "$(dirname "$0")/.."

N=${N:-100000}
C=${C:-50}
OUT=${OUT:-experiments/router_overhead.csv}

./scripts/start-cluster.sh > /dev/null
./target/release/node --port 7020 --standalone > run/node-7020.log 2>&1 &
echo $! > run/node-7020.pid
sleep 0.3

bench() {
  redis-benchmark -p "$2" -t set,get -n "$N" -c "$C" -r 100000 -q 2> /dev/null \
    | tr '\r' '\n' | grep 'requests per second' \
    | sed -E "s/^([A-Z]+): ([0-9.]+) requests per second(, p50=([0-9.]+) msec)?.*/$1,\1,\2,\4/"
}

mkdir -p experiments
{
  echo "target,command,requests_per_sec,p50_ms"
  bench direct 7020
  bench router 6379
} | tee "$OUT"

./scripts/stop-cluster.sh > /dev/null