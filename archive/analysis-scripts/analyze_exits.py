#!/usr/bin/env python3
"""Exit strategy analysis from shadow data."""
import json
from collections import defaultdict

with open("data/shadow_positions.json") as f:
    sd = json.load(f)

resolved = sd["resolved"]

# Filter YES-only, 50-97c, beta1
beta1_yes = []
for r in resolved:
    side = r.get("side", "").upper()
    ep = r.get("entry_price", 0) or 0
    ca = (r.get("closed_at") or "")[:10]
    if side == "YES" and 0.50 <= ep <= 0.97 and ca >= "2026-03-09":
        beta1_yes.append(r)

print(f"Beta1 YES 50-97c trades: {len(beta1_yes)}")

# Parse exit crossings
exit_strategies = defaultdict(lambda: {"count": 0, "pnl": 0.0})
for r in beta1_yes:
    crossings = r.get("exit_crossings", [])
    for c in crossings:
        if "@" in c and "=" in c:
            name = c.split("@")[0]
            try:
                pnl_str = c.split("=")[1].replace("$", "")
                pnl_val = float(pnl_str)
                exit_strategies[name]["count"] += 1
                exit_strategies[name]["pnl"] += pnl_val
            except:
                pass

print("\nBest exit strategies (YES 50-97c, beta1 period):")
for name, data in sorted(exit_strategies.items(), key=lambda x: -x[1]["pnl"])[:20]:
    avg = data["pnl"] / data["count"] if data["count"] else 0
    print(f"  {name:20s} crossed {data['count']:4d}x  PnL ${data['pnl']:+8.2f}  avg ${avg:+.4f}")

# What about settlement hold - how many trades are settling within different time windows?
print("\n\nTime-to-expiry distribution at entry:")
time_buckets = defaultdict(lambda: {"count": 0, "pnl": 0.0})
for r in beta1_yes:
    mins = r.get("mins_to_expiry", 0) or 0
    sp = r.get("settlement_pnl", 0) or 0
    if mins < 60:
        b = "<1h"
    elif mins < 120:
        b = "1-2h"
    elif mins < 240:
        b = "2-4h"
    elif mins < 480:
        b = "4-8h"
    else:
        b = "8h+"
    time_buckets[b]["count"] += 1
    time_buckets[b]["pnl"] += sp

for b in ["<1h", "1-2h", "2-4h", "4-8h", "8h+"]:
    if b in time_buckets:
        tb = time_buckets[b]
        avg = tb["pnl"] / tb["count"] if tb["count"] else 0
        print(f"  {b:8s} {tb['count']:4d} trades  PnL ${tb['pnl']:+.2f}  avg ${avg:+.4f}")

# How many max_positions blocked trades were profitable?
print("\n\nMax-positions blocked trades (shadow-only):")
max_pos_blocked = []
for r in resolved:
    ca = (r.get("closed_at") or "")[:10]
    if ca < "2026-03-09":
        continue
    bb = r.get("live_blocked_by", "") or ""
    if "max_positions" in bb:
        max_pos_blocked.append(r)

mp_pnl = sum(r.get("settlement_pnl", 0) or 0 for r in max_pos_blocked)
print(f"  Count: {len(max_pos_blocked)}, PnL: ${mp_pnl:.2f}")

# How many trades had entry between 50-70c vs 70-97c?
print("\n\nLive trades: low entry vs high entry profitability:")
with open("data/positions.json") as f:
    pd = json.load(f)
closed = pd.get("closed_positions", [])
low = [p for p in closed if 0.50 <= (p.get("kalshi_yes", {}).get("avg_price", 0) or 0) < 0.70]
high = [p for p in closed if 0.70 <= (p.get("kalshi_yes", {}).get("avg_price", 0) or 0) <= 0.97]

for label, group in [("50-69c", low), ("70-97c", high)]:
    pnl = sum(p.get("realized_pnl", 0) or 0 for p in group)
    wins = sum(1 for p in group if (p.get("realized_pnl", 0) or 0) >= 0)
    wr = wins / len(group) * 100 if group else 0
    avg = pnl / len(group) if group else 0
    print(f"  {label}: {len(group)} trades, {wins}W ({wr:.0f}% WR), PnL ${pnl:+.2f}, avg ${avg:+.3f}")
