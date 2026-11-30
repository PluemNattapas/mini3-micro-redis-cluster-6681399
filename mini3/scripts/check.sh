#!/usr/bin/env bash
# Run mrc-check against the local cluster from start-cluster.sh.
# Usage: check.sh [extra mrc-check flags]
#   e.g. check.sh --schedule "" --duration 20s      (traffic only)
#        check.sh --strict                          (default schedule + stale-read checks)
set -euo pipefail
cd "$(dirname "$0")/.."

MRC=../goms-2026-t1-tools/target/release/mrc-check
if [ ! -x "$MRC" ]; then
  (cd ../goms-2026-t1-tools && cargo build --release --quiet -p mrc-check)
fi
mkdir -p run

exec "$MRC" run \
  --router 127.0.0.1:6379 --router 127.0.0.1:6380 \
  --node 127.0.0.1:7001 --node 127.0.0.1:7002 --node 127.0.0.1:7003 \
  --start-node ./scripts/start-node.sh \
  --stop-node ./scripts/stop-node.sh \
  --ctl "./target/release/cluster-ctl --coordinator 127.0.0.1:7100" \
  --router-pid @run/router-6380.pid \
  --history "run/history-$(date +%H%M%S).jsonl" \
  "$@"