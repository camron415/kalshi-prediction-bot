#!/usr/bin/env python3
"""Check daily PnL history and loss streaks."""
import json
from collections import defaultdict

with open('data/positions.json') as f:
    data = json.load(f)

daily = defaultdict(float)
daily_count = defaultdict(lambda: [0, 0])  # [wins, losses]

# Resolved/closed positions are in closed_positions list
for pos in data.get('closed_positions', []):
    if pos.get('realized_pnl') is not None:
        closed_at = pos.get('closed_at', pos.get('opened_at', ''))
        if closed_at:
            day = closed_at[:10]
            pnl = pos['realized_pnl']
            daily[day] += pnl
            if pnl >= 0:
                daily_count[day][0] += 1
            else:
                daily_count[day][1] += 1

print("=== Daily P&L History ===")
for day in sorted(daily.keys()):
    pnl = daily[day]
    w, l = daily_count[day]
    marker = 'RED' if pnl < 0 else 'GRN'
    print(f"  [{marker}] {day}: ${pnl:+.2f}  ({w}W/{l}L)")

total = sum(daily.values())
print(f"\nAll-time total: ${total:+.2f}")
print(f"Current tracker says: daily=${data.get('daily_realized_pnl', 0):.2f}, all_time=${data.get('all_time_pnl', 0):.2f}")

days = sorted(daily.keys())
print(f"\n=== Last 7 Days ===")
recent = days[-7:] if len(days) >= 7 else days
streak = 0
for d in recent:
    p = daily[d]
    print(f"  {d}: ${p:+.2f}")
    if p < 0:
        streak += 1
    else:
        streak = 0

print(f"\nCurrent consecutive losing days: {streak}")
print(f"\n=== $3 Max Daily Loss Circuit Breaker Check ===")
for d in recent:
    p = daily[d]
    if p <= -3.0:
        print(f"  WARNING: {d} hit ${p:.2f} (would trigger CB)")
    elif p <= -2.0:
        print(f"  CLOSE: {d} at ${p:.2f} (approaching CB)")
    else:
        print(f"  OK: {d} at ${p:+.2f}")
