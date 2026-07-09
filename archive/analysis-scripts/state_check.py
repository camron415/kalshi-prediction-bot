#!/usr/bin/env python3
"""Comprehensive state check for beta4 analysis."""
import json
from collections import defaultdict

# Current ledger
trades = []
with open("data/trade_ledger.jsonl") as f:
    for line in f:
        if line.strip():
            trades.append(json.loads(line))

print("=== CURRENT LEDGER: %d trades ===" % len(trades))

# Daily PnL from ledger
daily = defaultdict(lambda: {"wins": 0, "losses": 0, "pnl": 0.0, "total": 0, "settled": 0})
for t in trades:
    dt = (t.get("closed_at","") or t.get("opened_at","") or "")[:10]
    if not dt:
        continue
    d = daily[dt]
    d["total"] += 1
    if t.get("settlement_result"):
        d["settled"] += 1
        pnl = t.get("realized_pnl", 0) or 0
        d["pnl"] += pnl
        if t.get("is_win"):
            d["wins"] += 1
        else:
            d["losses"] += 1

for dt in sorted(daily.keys()):
    d = daily[dt]
    total_wl = d["wins"] + d["losses"]
    wr = d["wins"] / total_wl * 100 if total_wl > 0 else 0
    print("  %s: %dW/%dL (%.0f%%) PnL=$%.2f (settled=%d/%d)" % (dt, d["wins"], d["losses"], wr, d["pnl"], d["settled"], d["total"]))

# Current positions
pos = json.load(open("data/positions.json"))
all_pos = pos.get("positions", [])
statuses = defaultdict(int)
for p in all_pos:
    statuses[p.get("status", "?")] += 1
print("\n=== POSITIONS: %s ===" % dict(statuses))

# Show open positions with unrealized
open_pos = [p for p in all_pos if p.get("status") in ("open", "parked")]
total_cost = 0
for p in open_pos[:20]:
    side = p.get("side", "?")
    ep = p.get("entry_price", 0) or 0
    ticker = p.get("ticker", "?")
    status = p.get("status", "?")
    total_cost += ep
    print("  %s %s @%.0fc [%s]" % (side, ticker[:40], ep*100, status))
print("  Total deployed: $%.2f across %d positions" % (total_cost, len(open_pos)))

# Shadow state
shadow = json.load(open("data/shadow_positions.json"))
sopen = shadow.get("open", [])
sresolved = shadow.get("resolved", [])
print("\n=== SHADOW: %d open, %d resolved ===" % (len(sopen), len(sresolved)))

# Shadow daily PnL
sdaily = defaultdict(lambda: {"wins": 0, "losses": 0, "pnl": 0.0})
for r in sresolved:
    dt = (r.get("closed_at","") or "")[:10]
    if not dt:
        continue
    pnl = r.get("settlement_pnl", 0) or 0
    sdaily[dt]["pnl"] += pnl
    if pnl >= 0:
        sdaily[dt]["wins"] += 1
    else:
        sdaily[dt]["losses"] += 1

print("\nShadow daily:")
for dt in sorted(sdaily.keys()):
    d = sdaily[dt]
    total_wl = d["wins"] + d["losses"]
    wr = d["wins"] / total_wl * 100 if total_wl > 0 else 0
    print("  %s: %dW/%dL (%.0f%%) PnL=$%.2f" % (dt, d["wins"], d["losses"], wr, d["pnl"]))

# Alpha run consistency
runs = defaultdict(int)
for t in trades:
    runs[t.get("alpha_run", "?")] += 1
print("\nAlpha runs in ledger: %s" % dict(runs))

# Check for IOC unfilled in recent logs
import subprocess
result = subprocess.run(["grep", "-c", "IOC FALLBACK UNFILLED", "data/logs/kalshi-bot-vps.log"], capture_output=True, text=True)
print("\nIOC UNFILLED count in logs: %s" % result.stdout.strip())

# Check filled vs attempted
result2 = subprocess.run(["grep", "-c", "FILL.*POSITION", "data/logs/kalshi-bot-vps.log"], capture_output=True, text=True)
print("FILL->POSITION count in logs: %s" % result2.stdout.strip())

# Today's settlement results from logs
result3 = subprocess.run(["grep", "SETTLED", "data/logs/kalshi-bot-vps.log"], capture_output=True, text=True)
settled_lines = result3.stdout.strip().split("\n") if result3.stdout.strip() else []
print("\nSETTLED entries in logs: %d" % len(settled_lines))
for l in settled_lines[-10:]:
    print("  " + l[:120])
