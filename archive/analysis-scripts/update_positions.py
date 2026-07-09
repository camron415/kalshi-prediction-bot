#!/usr/bin/env python3
"""Update positions.json: close 2 SOL exits, fix T2069 cost."""
import json

with open("data/positions.json") as f:
    d = json.load(f)

# 1) Close KXSOLD-26FEB1717-T83.9999 (sold YES, loss)
sol83 = d["positions"].pop("KXSOLD-26FEB1717-T83.9999")
sol83["status"] = "closed"
sol83["realized_pnl"] = -0.41
sol83["total_fees"] = 0.02
sol83["closed_at"] = "2026-02-17T17:18:15.079717+00:00"
sol83["exit_reason"] = "manual_exit"
sol83["exit_price"] = 0.40
d["closed_positions"].append(sol83)
print("Closed KXSOLD-26FEB1717-T83.9999: loss -41c, fees 2c")

# 2) Close KXSOLD-26FEB2017-T84.9999 (sold NO, profit)
sol84 = d["positions"].pop("KXSOLD-26FEB2017-T84.9999")
sol84["status"] = "closed"
sol84["realized_pnl"] = 0.15
sol84["total_fees"] = 0.02
sol84["closed_at"] = "2026-02-17T17:12:57.020898+00:00"
sol84["exit_reason"] = "manual_exit"
sol84["exit_price"] = 0.53
d["closed_positions"].append(sol84)
print("Closed KXSOLD-26FEB2017-T84.9999: profit +15c, fees 2c")

# 3) Fix T2069 cost (was yes_price 24 instead of no_price 76)
if "KXETHD-26FEB2017-T2069.99" in d["positions"]:
    pos = d["positions"]["KXETHD-26FEB2017-T2069.99"]
    old = pos["kalshi_no"]["avg_price"]
    pos["kalshi_no"]["avg_price"] = 0.76
    pos["kalshi_no"]["cost_basis"] = 0.76
    print(f"Fixed KXETHD-26FEB2017-T2069.99 NO cost: {old} -> 0.76")

# 4) Update P&L totals
net_pnl = -0.41 + 0.15  # -0.26
total_fees = 0.04
d["daily_realized_pnl"] = round(net_pnl - total_fees, 2)
d["all_time_pnl"] = round(net_pnl - total_fees, 2)

print(f"\nRealized P&L: {net_pnl:.2f} (before fees)")
print(f"Total fees: {total_fees:.2f}")
print(f"Net P&L: {d['daily_realized_pnl']:.2f}")
print(f"\nRemaining open: {len(d['positions'])} positions")
for k, p in d["positions"].items():
    side = "YES" if p["kalshi_yes"]["contracts"] > 0 else "NO"
    c = p["kalshi_yes" if side == "YES" else "kalshi_no"]
    print(f"  {k}: {side} {int(c['contracts'])}x @{int(c['avg_price']*100)}c")

print(f"\nClosed: {len(d['closed_positions'])} positions")

with open("data/positions.json", "w") as f:
    json.dump(d, f, indent=2)
print("\npositions.json updated!")
