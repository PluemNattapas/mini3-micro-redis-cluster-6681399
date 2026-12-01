# Micro-Redis Cluster (GOMS Mini 3)

A sharded, Redis-compatible key-value store in Rust on `tokio`. Keys are spread over
storage nodes with consistent hashing, clients use plain `redis-cli`, and nodes can be
added or removed **while traffic flows**, without losing an acknowledged write and
without any key ever being served by two nodes at once.

- [Quick start](#quick-start)
- [Architecture](#architecture)
- [Hashing scheme](#hashing-scheme)
- [Commands](#commands)
- [Ownership checks, epochs and router catch-up](#ownership-checks-epochs-and-router-catch-up)
- [Migration protocol](#migration-protocol)
- [Why no acknowledged write is lost](#why-no-acknowledged-write-is-lost)
- [Membership changes](#membership-changes)
- [Experiments](#experiments)
- [Testing](#testing)
- [How to run everything](#how-to-run-everything)
- [Where AI got it wrong](#where-ai-got-it-wrong)
- [Limitations](#limitations)
- [Repository layout](#repository-layout)

## Quick start

```bash
cd mini3
./scripts/start-cluster.sh
redis-cli -p 6379 SET greeting hello
redis-cli -p 6380 GET greeting
./scripts/check.sh
./scripts/stop-cluster.sh
```

Requirements: Rust (stable), `redis-cli` and `redis-benchmark` (e.g. `brew install redis`),
`nc`, and Python 3 with matplotlib for the plots only.

## Architecture

```
 redis-cli / mrc-check
        │  RESP2
   ┌────┴─────┐
   │ router   │ ×2  (6379, 6380)    forwards each command to the key's owner
   └────┬─────┘
        │  RESP2 (client commands)
   ┌────┴────────────────────────┐
   │ storage nodes  7001-7003…   │  Micro-Redis + ownership check + CLUSTER.* commands
   └────┬────────────────────────┘
        │  RESP2 (CLUSTER.* commands)
   ┌────┴─────────┐        ┌─────────────┐
   │ coordinator  │ ◄───── │ cluster-ctl │
   │ (7100)       │        └─────────────┘
   └──────────────┘
```

| Component | Crate | Role |
|---|---|---|
| Storage node | `crates/node` | The reference Micro-Redis (one `Mutex` around the key space, linearizable), plus `DBSIZE`, a **view** of the ring that decides which keys it may serve, and the internal `CLUSTER.*` commands used for migration. |
| Router | `crates/router` | Speaks RESP2 to clients, answers `PING`/`SELECT` itself, forwards every keyed command to its owner, and hides refusals by refreshing its ring and retrying. Several can run at once. |
| Coordinator | `crates/coordinator` | Holds the authoritative ring and its epoch, configures nodes at startup, and runs membership changes one at a time. |
| `cluster-ctl` | `crates/cluster-ctl` | Operator CLI: `status`, `add-node <addr>`, `remove-node <addr>`. |
| Shared code | `crates/common` | RESP2 parser/encoder and client (from the reference), the consistent-hash ring, and the wire format for rings. |
| Benchmarks | `crates/bench`, `crates/common/examples` | The experiment programs. |

**Inter-process protocol:** extra RESP commands, not an RPC library. Every process reuses
the same tested parser, and every internal command can be typed into `redis-cli` while
debugging (`redis-cli -p 7001 CLUSTER.VIEW`).

| Internal command | Sent to | Purpose |
|---|---|---|
| `CLUSTER.RING` | coordinator | the current ring: `[epoch, vnodes, [addr…]]` |
| `CLUSTER.ADDNODE <addr>` / `CLUSTER.REMOVENODE <addr>` | coordinator | run a change; replies only when it has finished |
| `CLUSTER.PROGRESS` | coordinator | one line describing the running (or last) change |
| `CLUSTER.SETRING <me> <epoch> <vnodes> <addr>…` | node | adopt a normal member view; moves no data |
| `CLUSTER.BEGIN <epoch> <vnodes> <addr>…` | node | start a change: switch view, hand over leaving keys |
| `CLUSTER.IMPORT <entries…>` | node | insert keys that moved here |
| `CLUSTER.FINISH <epoch>` | node | end the change |
| `CLUSTER.VIEW` | node | debugging: mode, identity, epoch |
| `DBSIZE` | node | key count, for `cluster-ctl status` |

**Ports:** coordinator 7100, nodes 7001–7003 (nodes added by `mrc-check` get
7003 + `MRC_NODE_SEQ`), routers 6379 and 6380. The coordinator is **not** on 7000 because
macOS's AirPlay Receiver listens on that port.

## Hashing scheme

- **Key position:** 64-bit `xxh3` of the raw key bytes, seed 0 (`xxh3_64`).
- **Virtual nodes:** each storage node owns `vnodes` points (default 100, `--vnodes` on the
  coordinator, `start-cluster.sh [VNODES]`). Vnode *i* of node `addr` sits at
  `xxh3_64("addr#i")`. The `#` separator stops `("a:1", 11)` and `("a:11", 1)` colliding.
- **Owner:** the first point clockwise, i.e. the smallest point ≥ the key's position, wrapping
  past 2⁶⁴−1 to the first point. A node owns `(predecessor, itself]`. Lookup is
  `BTreeMap::range(h..)`, O(log points).
- **A ring is fully determined by (epoch, vnodes, set of node addresses)**, so only those travel
  over the wire. Every receiver rebuilds identical positions, whatever order the nodes arrive in.
- **A node's identity is its exact address string.** `localhost:7001` and `127.0.0.1:7001`
  would be different nodes, so the address given to `add-node` is used everywhere.
- Position collisions (two vnodes on the same `u64`) are resolved first-in-wins, and removing a
  node deletes only its own points. Redis Cluster's fixed hash slots are not used.

## Commands

Through a router:

| Command | Behaviour |
|---|---|
| `GET`, `SET`, `RPUSH`, `LPUSH`, `LRANGE`, `LLEN` | Forwarded unchanged to the key's owner; the node's reply is returned as-is, so errors look exactly like Redis. |
| `EXISTS k1 k2 …` | Keys may live on different nodes: `EXISTS k` is sent to each key's owner and the results are summed (a key listed twice counts twice, as in Redis). |
| `PING [msg]` | Answered by the router. |
| `SELECT 0` | `OK`; any other index is an error. Only database 0 exists. |
| anything else (`BLPOP`, `DBSIZE`, `CLUSTER.*`, …) | `ERR unknown command`. Internal commands are never forwarded. |

Blocking commands, multiple databases and pipelining across routers are not supported (spec).

## Ownership checks, epochs and router catch-up

**Every storage node decides by its own view whether to serve a key.** Routers may be stale or
paused; correctness never depends on them. A node's view is one of:

| Mode | When | Serves |
|---|---|---|
| `Unconfigured` | freshly started, no coordinator has talked to it | **nothing** (`-WRONGNODE 0`) |
| `Standalone` | `--standalone` flag, for the reference tests and debugging | everything |
| `Member { me, ring, prev }` | normal operation; `prev` is `Some(old ring)` during a change | see the table below |

An unconfigured node refuses everything so that a stale router can never write to a node no one
will ever read from (for example if a removed node's port were reused).

The serving rule for a key `k` at a member node:

| Situation | Owner under `ring` | Owner under `prev` | Reply |
|---|---|---|---|
| normal | me | – | serve |
| normal | other | – | `-WRONGNODE <epoch>` |
| changing | other | – | `-WRONGNODE <epoch>` (given away, or never mine) |
| changing | me | me | serve (this key is not moving) |
| changing | me | other | `-TRYAGAIN` (coming to me, not arrived yet) |

**Atomicity.** The view sits in an `RwLock`. Every client command holds the **read** lock while it
checks ownership *and* executes; `CLUSTER.BEGIN` takes the **write** lock. So a view change can
never fall between "this key is mine" and "write it". Locks are always taken in the order
view → key space, so there is no deadlock.

**Epochs** only move forward. The coordinator's ring starts at epoch 1 and each membership change
adds 1. A node refuses `SETRING` with an older epoch and `BEGIN` with an epoch that isn't newer.
A router adopts a fetched ring only if its epoch is newer than the one it has.

**Router catch-up.** The router holds its ring as `Mutex<Arc<Ring>>`: each attempt takes a
snapshot (a pointer copy) and uses it with no lock held. On a refusal it retries:

| Node says | Router does |
|---|---|
| `WRONGNODE <epoch>` | wait, refresh the ring from the coordinator, retry |
| `TRYAGAIN` | wait, retry (its ring is fine) |
| connection fails (node removed or down) | drop the connection, wait, refresh, retry |
| anything else (including real errors like `WRONGTYPE`) | return it to the client |

The wait starts at 1 ms and doubles up to 50 ms. After 25 s (below `mrc-check`'s 30 s
`--op-timeout`) the client gets `CLUSTERDOWN`; on a correct cluster this never happens.
Clients never see `WRONGNODE` or `TRYAGAIN`.

Is it safe to retry after a connection error? A retried `RPUSH` that had in fact been applied
would duplicate an item. That cannot happen here: a node is only shut down after `remove-node`
has finished, and from its `BEGIN` onwards it refuses everything, so a node never dies holding a
write it applied but did not answer (and the failure model excludes crashes).

## Migration protocol

We use **freeze → copy → flip** (option 1 in the spec), applied only to the keys that move, with
the storage nodes as gatekeepers.

**Node commands:**
- `CLUSTER.SETRING <me> <ring>`: adopt a normal view. Refuses an older epoch, and refuses if the
  node holds keys it would not own under the new ring (they would be stranded).
- `CLUSTER.BEGIN <new ring>`: in **one step under the view's write lock**: set `prev = ring`,
  `ring = new`, remove every key this node no longer owns, and reply with those keys
  (the dump). Requires a member with no change in progress and a strictly newer epoch.
- `CLUSTER.IMPORT <entries>`: insert moved keys. Only during a change, only keys this node owns
  under the new ring, never over an existing key. If any check fails nothing is inserted.
- `CLUSTER.FINISH <epoch>`: `prev = None`. Checks the epoch; finishing twice is harmless.

Dump format, one self-contained run of bulk strings per key, so the coordinator can regroup
keys by new owner by reading only the first one:
```
string:  <key> S <value>
list:    <key> L <n> <item1> … <itemN>
```

**Coordinator sequence for one change, R (epoch e) → R′ (epoch e+1):**
0. Take the change lock (changes run one at a time; later requests queue). Validate.
   When adding node D: `SETRING D <R>`, so D joins **owning nothing**.
1. Publish R′: `CLUSTER.RING` now returns R′.
2. `BEGIN <R′>` on every node in R ∪ R′; collect the dumps.
3. Regroup the dumped keys by owner under R′ and `IMPORT` them.
4. `FINISH e+1` on every node.
5. Reply `OK` to `cluster-ctl`. A removed node now owns nothing and is safe to shut down.

**One key's move, from L (old owner) to G (new owner):**
```
L:  serves k ───┤BEGIN: k removed into dump│ refuses k (WRONGNODE) ─────────────────
G:  refuses (WRONGNODE) ┤BEGIN│ refuses (TRYAGAIN) ┤IMPORT k│ ┤FINISH│ serves k ──────
                              ▲ between L's BEGIN and G's FINISH nobody serves k:
                                clients wait (the router retries), they never see an error
```
Keys whose owner is the same in R and R′ are served the whole time: there is no stop-the-world.

## Why no acknowledged write is lost

1. **At most one node serves a key at any moment.** L stops serving `k` at its BEGIN; G starts
   only at its FINISH, which comes after every BEGIN and every IMPORT. The two periods cannot
   overlap, so there is no split brain.
2. **Every write L acknowledged is in the dump.** BEGIN holds the view's write lock, and every
   client command holds the read lock across both its ownership check and its execution. So
   each write on L happened entirely before BEGIN (it is in the dump, or the key stays on L) or
   entirely after (checked against the new view, refused, never acknowledged).
3. **G serves `k` only after the import**, so new writes land on top of the moved data, never on
   an empty key that the import then overwrites. IMPORT refuses to overwrite as a safety net.
4. **Stale or paused routers are harmless.** Whatever ring a router holds, the node that receives
   the request decides by its own view; a refusal makes the router refresh and retry. A request
   a paused router was holding is simply a late request.
5. **Assumption:** between steps 2 and 3 the dump exists only in the coordinator's memory. That is
   safe because the failure model excludes coordinator crashes.

**Hard cases:**
- *An old-ring router sends `SET k` to L after L's BEGIN:* L replies WRONGNODE → the router
  refreshes (gets R′) → sends to G → TRYAGAIN until G's FINISH → retries → `OK`.
- *Why remove keys in the same locked step as the view switch:* if L switched first and removed
  later, a write accepted in between would be either dropped (removed but not in the dump) or
  left on L, where nobody reads it.
- *Why a fresh node gets `SETRING <old ring>`:* it must not serve anything until it has its data.
  Under the old ring it owns nothing, so it refuses everything until its FINISH.
- *Why G refuses incoming keys until FINISH:* if G accepted `RPUSH k x` before the import, the
  import would clobber or duplicate the list. `mrc-check` would report a lost write, a duplicate
  list item, or (strict) an RPUSH length that disagrees with the list.
- *Cost:* BEGIN scans the node's keys while holding the write lock, so every request on that node
  stalls for that scan (well under a millisecond here). Moving keys stall until FINISH. The
  latency experiment measures both.

## Membership changes

- `cluster-ctl add-node <addr>` adds an **empty, running** node and returns when all its keys are
  in place. `remove-node <addr>` drains a node and returns when it is safe to shut down.
- **One change at a time:** a `tokio::sync::Mutex<()>` is held for the whole change, so a second
  request waits in line. (Tokio's mutex because it is held across `.await`; the ring itself is in
  a `std` mutex held only for an instant.)
- **Validated before anything is published:** "already a member", "not a member", "can't remove
  the last node", and the new node's `SETRING` (fails if it isn't running or isn't empty). A
  refused request changes nothing.
- **Every node in old ∪ new takes part**: a leaving node hands over its keys through BEGIN, a
  joining node goes through BEGIN/FINISH like the others.
- **Progress:** each phase is logged to `run/coordinator-7100.log` and shown by `cluster-ctl
  status` (`change: epoch 2: add 127.0.0.1:7004: IMPORT 79 keys into 1 nodes`, then
  `idle (last: …, moved N keys in …)`).
- **Startup:** the coordinator sends `SETRING` to every initial node **before** it starts
  listening (waiting for nodes that aren't up yet), so no router can receive a ring naming a node
  that doesn't know its own view.

## Experiments

All experiment code is in the repository and writes CSVs to `mini3/experiments/`
(see [How to run everything](#how-to-run-everything)). Everything ran on one MacBook.

### Balance

100,000 keys (`key:0` … `key:99999`), fullest and emptiest node divided by the average
(1.00 is perfect). Computed directly with the `Ring` type, so the numbers are exact and
repeatable.

| nodes | vnodes | fullest / avg | emptiest / avg |
|---|---|---|---|
| 3 | 1 | 2.12 | 0.33 |
| 3 | 10 | 1.22 | 0.65 |
| 3 | 100 | 1.05 | 0.98 |
| 3 | 1000 | 1.03 | 0.97 |
| 10 | 1 | 3.50 | 0.19 |
| 10 | 10 | 1.85 | 0.46 |
| 10 | 100 | 1.17 | 0.85 |
| 10 | 1000 | 1.04 | 0.97 |

![Key balance vs. virtual nodes](mini3/experiments/balance.png)

With one point per node, arc lengths are random: with 10 nodes the fullest node holds 3.5× its
fair share while another holds a fifth of it. More vnodes give each node many small arcs whose
total evens out. The default of 100 keeps a 3-node cluster within 5%, and the imbalance grows
with the number of nodes at a fixed vnode count, which is why larger clusters need more vnodes.

### Key movement

Fraction of the 100,000 keys whose owner changes (100 vnodes), against the ideal and against
naive `hash mod N`:

| change | consistent hashing | ideal | `hash mod N` |
|---|---|---|---|
| add 3 → 4 | 0.264 | 0.250 | 0.746 |
| remove 3 → 2 | 0.326 | 0.333 | 0.667 |
| add 5 → 6 | 0.152 | 0.167 | 0.834 |
| remove 5 → 4 | 0.165 | 0.200 | 0.799 |
| add 10 → 11 | 0.087 | 0.091 | 0.909 |
| remove 10 → 9 | 0.085 | 0.100 | 0.901 |

Consistent hashing moves about 1/N of the keys, and only to the new node (add) or only from the
removed node (remove); both are checked by unit tests. The exact fraction is the share the node
gains or held, so it differs from 1/N by that node's imbalance (the node removed from 5 held only
16.5%, not 20%). `hash mod N` moves almost everything, and gets *worse* as N grows.

### Latency during an add

`crates/bench` (`latency`): 20,000 keys of 100 bytes; 16 closed-loop clients doing random
GET/SET (50/50) through one router; after 3 s, `cluster-ctl add-node` adds a fourth node; 3 s
more. Which keys will move is computed beforehand from the same ring math the coordinator uses.
The add took about **14 ms**. Latencies in µs (hdrhistogram):

| keys | period | requests | p50 | p99 | max |
|---|---|---|---|---|---|
| staying | whole run | 489,654 | 142 | 239 | 1,080 |
| staying | during the add | 310 | 154 | 748 | 841 |
| moving | whole run | 174,040 | 142 | 239 | 14,767 |
| moving | during the add | 104 | 160 | 14,583 | 14,767 |

![Request latency during add-node](mini3/experiments/latency.png)

As the protocol predicts, requests on **moving** keys that arrive during the add wait for the
new owner's FINISH: their p99 and max (14.6–14.8 ms) equal the duration of the add. Requests on
**staying** keys keep being served; their p99 rises from 0.24 ms to 0.75 ms, which is the
BEGIN scans briefly holding each node's write lock. Over the whole run the two groups are
identical.

The request counts during the add are low because the test is **closed-loop**: each client
waits for its reply before sending the next request, and with about a quarter of the keys
moving, most of the 16 clients soon get stuck on a moving key and send nothing else until FINISH.
An open-loop load would show the same latencies with more requests in the window (this is the
"coordinated omission" effect).

### Router overhead

`redis-benchmark -t set,get -r 100000` against one `--standalone` node directly, and against
router 6379 in front of the 3-node cluster (`scripts/bench-router.sh`):

| connections | target | SET req/s | GET req/s | p50 |
|---|---|---|---|---|
| 50 | direct | 225,734 | 236,407 | 0.111 ms |
| 50 | router | 117,509 | 118,483 | 0.31–0.32 ms |
| 1 | direct | 59,701 | 64,935 | 0.015 ms |
| 1 | router | 30,349 | 30,303 | 0.031 ms |

With one connection the router exactly doubles the median latency and halves throughput: that is
the second network round trip (client → router → node). With 50 connections the router reaches
about half of direct throughput at about 2.8× the median latency. Every request costs the router
two socket reads and two writes, and on a single laptop it competes with the three nodes and
`redis-benchmark` for the same CPU cores. The comparison also isn't perfectly even (one node
directly versus three behind the router), so these numbers are an upper bound on the overhead
you would see with the router on its own machine.

## Testing

- **Unit tests** (`cargo test --workspace`):
  - `common::ring`: xxh3/seed check, point counts, wrap-around, exact hits, order independence,
    smoothness (an add moves keys only *to* the new node, a remove only *from* the removed
    node), and balance.
  - `common::proto`: ring encodings round-trip, including through real RESP bytes.
  - `node::view`: the serving rule, row by row, for a gaining and a losing node.
  - `node::cmd`, `node::cluster`, `node::migrate`: `Command::keys`, SETRING/BEGIN/IMPORT/FINISH
    with their safety checks, the dump format (including values that look like type tags).
  - The reference Micro-Redis tests, run against a `--standalone` node.
- **In-process migration test** (`crates/node/tests/migration.rs`): three nodes, 300 strings and
  100 lists; the test plays the coordinator through an add and then a remove, and checks **after
  every single BEGIN, IMPORT and FINISH** that no key is served by two nodes, and after each
  change that every key is at its owner with exactly its value (list order included).
- **Edge cases** (`scripts/edge-cases.sh`): adding a node that isn't running, an existing member,
  or a node that already holds data; removing a non-member or the last node (all must fail and
  leave the epoch unchanged); two `add-node`s at the same moment (both succeed, one after the
  other); removing down to one node with every value intact and removed nodes empty.
- **`mrc-check`** (`scripts/check.sh`), all passing:
  - default schedule: pause a router, add a node while it is paused, resume, remove a node;
  - the same with `--strict`;
  - `--repeat` for 90 s (about a dozen add/remove pairs, a router paused during each add);
  - heavy load: 64 clients at unlimited rate with repeated changes: about 6.1 million requests
    in 70 s with **0 failed**, each add or remove finishing in 10–30 ms.

  Strict runs use a capped rate (`--rate 5000`): the strict analysis compares operations per key
  pairwise and becomes impractically slow on multi-million-operation histories.

## How to run everything

All commands from `mini3/`.

**Build and start a local cluster** (1 coordinator, 3 nodes, 2 routers):
```bash
./scripts/start-cluster.sh          # optional argument: vnodes per node (default 100)
```
It stops any previous cluster, builds in release mode, starts everything in the background, and
prints `cluster-ctl status`. Logs and PID files go to `run/`. If a port is already taken it
stops with an error instead of silently using the old process.

**Use it with `redis-cli`** (through either router):
```bash
redis-cli -p 6379 SET k v
redis-cli -p 6380 GET k
redis-cli -p 6379 RPUSH l a b c
redis-cli -p 6379 LRANGE l 0 -1
```

**Change membership with `cluster-ctl`:**
```bash
./target/release/cluster-ctl status                       # epoch, change progress, nodes, key counts
./scripts/start-node.sh 7004                              # start a fresh, empty node
./target/release/cluster-ctl add-node 127.0.0.1:7004      # returns when its keys are in place
./target/release/cluster-ctl remove-node 127.0.0.1:7001   # returns when 7001 can be shut down
./scripts/stop-node.sh 127.0.0.1:7001
```
`cluster-ctl` talks to `127.0.0.1:7100` by default; use `--coordinator HOST:PORT` otherwise.

**Run `mrc-check`:**
```bash
./scripts/check.sh                                   # default schedule
./scripts/check.sh --strict                          # plus stale-read and ordering checks
./scripts/check.sh --schedule "" --duration 120s     # demo mode: run cluster-ctl by hand meanwhile
```
`check.sh` builds `mrc-check` from `../goms-2026-t1-tools` if needed and passes the cluster's
routers, initial nodes and router PID file. `mrc-check` starts fresh nodes with
`scripts/start-node.sh`, which uses `MRC_NODE_SEQ` to pick port 7003 + seq, waits until the node
accepts connections, and prints `HOST:PORT` as its last line. Removed nodes are stopped with
`scripts/stop-node.sh` (`MRC_NODE_ADDR`). Run `./scripts/start-cluster.sh` before each check.

**Tests:**
```bash
cargo test --workspace
./scripts/edge-cases.sh             # starts and stops its own cluster
```

**Experiments:**
```bash
cargo run --release -p common --example ring_stats                 # balance + movement CSVs
./scripts/start-cluster.sh && ./scripts/start-node.sh 7004 && \
  ./target/release/latency --add 127.0.0.1:7004                    # latency CSVs
./scripts/bench-router.sh                                          # router overhead, 50 connections
C=1 N=20000 OUT=experiments/router_overhead_c1.csv ./scripts/bench-router.sh
python3 -m venv .venv && .venv/bin/pip install matplotlib
.venv/bin/python scripts/plot.py                                   # PNG plots
```

**Stop everything:** `./scripts/stop-cluster.sh` (it also resumes a router left paused by an
interrupted `mrc-check`).

## Where AI got it wrong

I used an AI assistant to plan the steps and draft code. Each of these was caught by running
things and checking the result rather than trusting the explanation:

1. **A wrong expected value.** For `EXISTS foo l nope foo` the AI said the router should return
   4. It returned 3. Counting by hand (foo = 1, l = 1, nope = 0, foo = 1) and checking the Redis
   semantics (duplicates count each time) showed 3 was right: the code was correct and the
   AI's arithmetic wasn't, even though its own explanation added up to 3.
2. **A port check that broke on macOS.** To catch old processes still holding a port, the AI
   suggested checking each port with `nc -z` in `start-cluster.sh`. On macOS this always reported
   port 7000 as taken, because the AirPlay Receiver listens there. Our coordinator binding
   `127.0.0.1:7000` had worked, so the problem only appeared after the "fix". Confirmed with
   `lsof -iTCP:7000` (the owner was `ControlCenter`), and fixed by moving the coordinator to 7100.
3. **An incomplete design.** The first migration design said a new node simply "starts with no
   view". Implementing it showed two different cases hiding there: a test/debug server that must
   serve everything, and a fresh cluster node that must serve **nothing** until the coordinator
   configures it, otherwise a stale router could write to it and the write would never be read.
   That became the separate `Unconfigured` and `Standalone` modes.
4. **A test that couldn't finish.** The AI proposed `mrc-check --rate 0 --clients 64 --strict
   --repeat --duration 60s` as one stress test. The cluster finished fine (6.1 M requests,
   0 failed), but the strict analysis of that history never completed. Watching where it stopped
   (`checking`) showed the slow part was the checker, so load and strictness are now tested in
   separate runs.

## Limitations

- **No fault tolerance** (as the spec allows): no replication or persistence; the coordinator is a
  single process. If a node or the coordinator crashed mid-change, the moved keys held in the
  coordinator's memory would be lost, and the change is not rolled back.
- **A slow node slows every change**, because the coordinator talks to nodes one at a time.
- **BEGIN stalls every request on its node** for the duration of its key scan (sub-millisecond at
  these sizes, but proportional to the number of keys on the node).
- **No timeouts on internal calls:** a hung node would hang `cluster-ctl` (bounded only by
  `mrc-check`'s `--ctl-timeout`).
- **Linearizability isn't claimed** for the cluster as a whole, although every strict run passed.

## Repository layout

```
README.md
goms-2026-t1-tools/          course tools: reference Micro-Redis, mrc-check
mini3/
  Cargo.toml                 workspace
  crates/
    common/                  resp, connection, client (from the reference), ring, proto
      examples/ring_stats.rs experiments: balance and movement
    node/                    storage node: db, cmd, view, node, cluster, migrate, server
      tests/                 reference server tests, in-process migration test
    router/                  router
    coordinator/             coordinator
    cluster-ctl/             operator CLI
    bench/                   latency experiment
  scripts/                   start/stop cluster and nodes, check.sh, edge-cases.sh,
                             bench-router.sh, plot.py
  experiments/               CSV results and plots
```
