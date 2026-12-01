#!/usr/bin/env python3
import csv

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt


def rows(path):
    with open(path) as f:
        return list(csv.DictReader(f))


data = rows("experiments/balance.csv")
fig, ax = plt.subplots(figsize=(6, 4))
for n in sorted({r["nodes"] for r in data}, key=int):
    rs = [r for r in data if r["nodes"] == n]
    v = [int(r["vnodes"]) for r in rs]
    ax.plot(v, [float(r["max_over_avg"]) for r in rs], "o-", label=f"{n} nodes: fullest")
    ax.plot(v, [float(r["min_over_avg"]) for r in rs], "o--", label=f"{n} nodes: emptiest")
ax.axhline(1.0, color="gray", lw=0.8)
ax.set_xscale("log")
ax.set_xlabel("virtual nodes per storage node")
ax.set_ylabel("keys on node / average")
ax.set_title("Key balance vs. virtual nodes (100,000 keys)")
ax.legend()
fig.tight_layout()
fig.savefig("experiments/balance.png", dpi=150)

data = rows("experiments/latency_samples.csv")
add_end = max(float(r["t_ms"]) for r in data) - 200
fig, ax = plt.subplots(figsize=(7, 4))
for moving, color, label in [("0", "tab:blue", "staying keys"), ("1", "tab:red", "moving keys")]:
    rs = [r for r in data if r["moving"] == moving]
    ax.scatter([float(r["t_ms"]) for r in rs], [int(r["latency_us"]) / 1000 for r in rs],
               s=3, alpha=0.4, color=color, label=label)
ax.axvspan(0, add_end, color="gray", alpha=0.15, label="add-node running")
ax.set_yscale("log")
ax.set_xlabel("time since add-node started (ms)")
ax.set_ylabel("request latency (ms)")
ax.set_title("Request latency during add-node")
ax.legend(markerscale=4)
fig.tight_layout()
fig.savefig("experiments/latency.png", dpi=150)

print("wrote experiments/balance.png and experiments/latency.png")