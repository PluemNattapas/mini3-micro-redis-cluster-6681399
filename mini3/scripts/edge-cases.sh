#!/usr/bin/env bash
# Edge cases for membership changes: invalid requests must fail and change
# nothing; concurrent requests must queue; no value may be lost.
# Usage: ./scripts/edge-cases.sh     (starts and stops its own cluster)
set -uo pipefail
cd "$(dirname "$0")/.."

CTL=./target/release/cluster-ctl
pass=0
fail=0
ok()  { echo "  ok    $1"; pass=$((pass + 1)); }
bad() { echo "  FAIL  $1"; fail=$((fail + 1)); }
epoch() { $CTL status | awk '/^epoch:/ {print $2}'; }

expect_fail() {
  local name=$1; shift
  local before; before=$(epoch)
  if "$@" > /dev/null 2>&1; then
    bad "$name (it succeeded)"
  elif [ "$(epoch)" != "$before" ]; then
    bad "$name (epoch changed)"
  else
    ok "$name"
  fi
}

check_values() {
  local wrong=0
  for i in $(seq 1 200); do
    [ "$(redis-cli -p 6380 GET key:$i)" = "v$i" ] || wrong=$((wrong + 1))
  done
  if [ "$wrong" -eq 0 ]; then ok "all 200 values intact ($1)"; else bad "$wrong values wrong ($1)"; fi
}

./scripts/start-cluster.sh > /dev/null || exit 1
for i in $(seq 1 200); do redis-cli -p 6379 SET key:$i v$i > /dev/null; done

echo "invalid changes are refused and change nothing:"
expect_fail "add a node that isn't running" $CTL add-node 127.0.0.1:7999
expect_fail "add an existing member"        $CTL add-node 127.0.0.1:7001
expect_fail "remove a non-member"           $CTL remove-node 127.0.0.1:7999
./target/release/node --port 7010 --standalone > run/node-7010.log 2>&1 &
echo $! > run/node-7010.pid
sleep 0.3
redis-cli -p 7010 SET stray 1 > /dev/null
expect_fail "add a node that holds data"    $CTL add-node 127.0.0.1:7010

echo "two adds at the same moment queue and both succeed:"
./scripts/start-node.sh 7004 > /dev/null
./scripts/start-node.sh 7005 > /dev/null
before=$(epoch)
$CTL add-node 127.0.0.1:7004 > /dev/null & p1=$!
$CTL add-node 127.0.0.1:7005 > /dev/null & p2=$!
if wait $p1 && wait $p2 && [ "$(epoch)" = "$((before + 2))" ]; then
  ok "concurrent adds (epoch $before -> $(epoch))"
else
  bad "concurrent adds"
fi
check_values "after adds"

echo "remove down to one node:"
for p in 7001 7002 7003 7004; do
  $CTL remove-node 127.0.0.1:$p > /dev/null || bad "remove $p"
  [ "$(redis-cli -p $p DBSIZE)" = "0" ] && ok "removed $p is empty" || bad "removed $p still has keys"
done
check_values "only 7005 left"
expect_fail "remove the last node"          $CTL remove-node 127.0.0.1:7005

./scripts/stop-cluster.sh > /dev/null
echo
echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]