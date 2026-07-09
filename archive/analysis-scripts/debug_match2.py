#!/usr/bin/env python3
"""Debug matching v2 — case-insensitive side, check ticker overlap."""
import json
from collections import Counter

trades = []
with open("data/trade_ledger_beta2_backup.jsonl") as f:
    for line in f:
        if line.strip():
            t = json.loads(line)
            trades.append(t)

with open("data/shadow_positions_beta2_backup.json") as f:
    d = json.load(f)
also_live = [r for r in d["resolved"] if r.get("also_live_trade")]

# Case-insensitive side
live_keys = set(t["ticker"] + "|" + t["side"].lower() for t in trades)
shadow_keys = set(r["ticker"] + "|" + r["side"].lower() for r in also_live)
print("Case-insensitive intersection: %d" % len(live_keys & shadow_keys))

# Just ticker (no side)
live_tickers = set(t["ticker"] for t in trades)
shadow_tickers = set(r["ticker"] for r in also_live)
print("Ticker-only intersection: %d" % len(live_tickers & shadow_tickers))

# Check event_ticker overlap
live_events = set(t["event_ticker"] for t in trades)
shadow_events = set(r["event_ticker"] for r in also_live)
print("Event ticker intersection: %d" % len(live_events & shadow_events))

# For overlapping date range only (Mar 30-31)
live_mar30 = [t for t in trades if (t.get("opened_at","") or "")[:10] >= "2026-03-30"]
shadow_mar30 = also_live  # already Mar 30-31

live_tickers_30 = set(t["ticker"] for t in live_mar30)
shadow_tickers_30 = set(r["ticker"] for r in shadow_mar30)
print("\nMar 30-31 only:")
print("  Live tickers: %d, Shadow tickers: %d" % (len(live_tickers_30), len(shadow_tickers_30)))
print("  Ticker intersection: %d" % len(live_tickers_30 & shadow_tickers_30))

# Sample overlapping tickers
overlap = live_tickers_30 & shadow_tickers_30
if overlap:
    for tk in sorted(overlap)[:5]:
        print("  Overlap: %s" % tk)
        # Find sides
        l_sides = [t["side"] for t in live_mar30 if t["ticker"] == tk]
        s_sides = [r["side"] for r in shadow_mar30 if r["ticker"] == tk]
        print("    Live sides: %s, Shadow sides: %s" % (l_sides, s_sides))

# Show live Mar 30 sample event_tickers
print("\nLive Mar30 event_tickers sample:")
ev_counts = Counter(t["event_ticker"] for t in live_mar30)
for ev, c in ev_counts.most_common(10):
    print("  %s: %d" % (ev, c))

print("\nShadow event_tickers sample:")
sev_counts = Counter(r["event_ticker"] for r in shadow_mar30)
for ev, c in sev_counts.most_common(10):
    print("  %s: %d" % (ev, c))
