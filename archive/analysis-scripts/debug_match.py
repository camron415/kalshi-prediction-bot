#!/usr/bin/env python3
"""Debug matching between live and shadow data."""
import json

trades = []
with open("data/trade_ledger_beta2_backup.jsonl") as f:
    for line in f:
        if line.strip():
            t = json.loads(line)
            if (t.get("opened_at","") or "")[:10] >= "2026-03-30":
                trades.append(t)

with open("data/shadow_positions_beta2_backup.json") as f:
    d = json.load(f)
also_live = [r for r in d["resolved"] if r.get("also_live_trade")]

print("Live sample tickers (Mar 30-31):")
for t in trades[:5]:
    print("  ticker=%s side=%s" % (t.get("ticker"), t.get("side")))

print("\nShadow also_live sample tickers:")
for r in also_live[:5]:
    print("  ticker=%s side=%s" % (r.get("ticker"), r.get("side")))

live_keys = set(t["ticker"] + "|" + t["side"] for t in trades)
shadow_keys = set(r["ticker"] + "|" + r["side"] for r in also_live)
print("\nLive unique keys: %d" % len(live_keys))
print("Shadow unique keys: %d" % len(shadow_keys))
print("Intersection: %d" % len(live_keys & shadow_keys))

# Show a few from each side that DON'T match
only_live = live_keys - shadow_keys
only_shadow = shadow_keys - live_keys
print("\nOnly in live (sample):")
for k in sorted(only_live)[:5]:
    print("  " + k)
print("\nOnly in shadow (sample):")
for k in sorted(only_shadow)[:5]:
    print("  " + k)

# Side case check
print("\nLive side values:", set(t["side"] for t in trades))
print("Shadow side values:", set(r["side"] for r in also_live))

# Also check: shadow side is stored differently?
print("\nShadow side field examples:")
for r in also_live[:3]:
    print("  side='%s' (type=%s)" % (r.get("side"), type(r.get("side")).__name__))
