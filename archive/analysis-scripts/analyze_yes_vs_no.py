#!/usr/bin/env python3
"""Deep YES vs NO analysis from shadow data (11k+ trades)."""
import json
from collections import defaultdict

sd = json.load(open("data/shadow_positions.json"))
resolved = sd.get("resolved", [])
print(f"Total resolved shadow trades: {len(resolved)}")

# Filter to our trading universe: entry 50-97c on YES side price
def in_universe(p):
    ep = p.get("entry_price_cents", 0)
    return 50 <= ep <= 97

universe = [p for p in resolved if in_universe(p)]
print(f"In 50-97c universe: {len(universe)}")

# YES vs NO overall
stats = defaultdict(lambda: {"w": 0, "l": 0, "pnl": 0.0, "pnl_list": []})

for p in universe:
    side = p.get("side", "yes").lower()
    spnl = p.get("settlement_pnl", 0) or 0
    ticker = p.get("ticker", "")
    is_bucket = "-B" in ticker
    cat = p.get("category", "?")
    entry_cents = p.get("entry_price_cents", 0)
    hour = p.get("entry_hour_utc", -1)
    dow = p.get("entry_day_of_week", -1)

    win = spnl > 0
    pnl_dollars = spnl / 100.0

    # By side
    s = stats[f"side_{side}"]
    s["pnl"] += pnl_dollars
    s["pnl_list"].append(pnl_dollars)
    if win: s["w"] += 1
    else: s["l"] += 1

    # By side + bucket
    key = f"{'bucket' if is_bucket else 'thresh'}_{side}"
    s2 = stats[key]
    s2["pnl"] += pnl_dollars
    if win: s2["w"] += 1
    else: s2["l"] += 1

    # By entry bucket
    tier = (entry_cents // 10) * 10
    key3 = f"tier_{tier}_{side}"
    s3 = stats[key3]
    s3["pnl"] += pnl_dollars
    if win: s3["w"] += 1
    else: s3["l"] += 1

    # Weekend vs weekday
    is_weekend = dow in (5, 6)  # Sat, Sun
    wkey = f"{'weekend' if is_weekend else 'weekday'}_{side}"
    s4 = stats[wkey]
    s4["pnl"] += pnl_dollars
    if win: s4["w"] += 1
    else: s4["l"] += 1

    # Quiet hours (UTC 00-08 = ~8PM-4AM ET)
    is_quiet = hour < 8 or hour >= 22
    qkey = f"{'quiet' if is_quiet else 'active'}_{side}"
    s5 = stats[qkey]
    s5["pnl"] += pnl_dollars
    if win: s5["w"] += 1
    else: s5["l"] += 1

def pr(label, s):
    n = s["w"] + s["l"]
    if n == 0:
        print(f"  {label}: 0 trades")
        return
    wr = s["w"]/n*100
    avg = s["pnl"]/n
    # Avg win and avg loss
    print(f"  {label}: {n} trades, {s['w']}W/{s['l']}L ({wr:.1f}%), ${s['pnl']:+.2f}, avg ${avg*100:+.1f}c/trade")

print("\n=== YES vs NO (50-97c universe, hold to settlement) ===")
pr("YES", stats["side_yes"])
pr("NO ", stats["side_no"])

# Combined (both sides)
yes = stats["side_yes"]
no = stats["side_no"]
yn = yes["w"] + yes["l"]
nn = no["w"] + no["l"]
both_n = yn + nn
both_pnl = yes["pnl"] + no["pnl"]
both_w = yes["w"] + no["w"]
both_l = yes["l"] + no["l"]
print(f"  BOTH: {both_n} trades, {both_w}W/{both_l}L ({both_w/both_n*100:.1f}%), ${both_pnl:+.2f}, avg ${both_pnl/both_n*100:+.1f}c/trade")

# PnL per day estimate
# Total days in shadow data
dates = set()
for p in universe:
    oa = p.get("opened_at", "")
    if oa:
        dates.add(oa[:10])
days = len(dates)
print(f"\n  Trading days: {days}")
if days > 0:
    print(f"  YES only: ${yes['pnl']/days:+.2f}/day ({yn/days:.0f} trades/day)")
    if nn > 0:
        print(f"  NO only:  ${no['pnl']/days:+.2f}/day ({nn/days:.0f} trades/day)")
        print(f"  BOTH:     ${both_pnl/days:+.2f}/day ({both_n/days:.0f} trades/day)")

print("\n=== By Market Type + Side ===")
for label in ["bucket_yes", "bucket_no", "thresh_yes", "thresh_no"]:
    pr(label, stats[label])

print("\n=== By Entry Price Tier + Side ===")
for tier in [50, 60, 70, 80, 90]:
    for side in ["yes", "no"]:
        key = f"tier_{tier}_{side}"
        pr(f"{tier}-{tier+9}c {side.upper()}", stats[key])
    print()

print("\n=== Weekend vs Weekday + Side ===")
for when in ["weekend", "weekday"]:
    for side in ["yes", "no"]:
        pr(f"{when} {side.upper()}", stats[f"{when}_{side}"])

print("\n=== Quiet Hours vs Active + Side ===")
for when in ["quiet", "active"]:
    for side in ["yes", "no"]:
        pr(f"{when} {side.upper()}", stats[f"{when}_{side}"])

# Simulate hedging: what if we bet YES and NO on same event?
print("\n=== Hedging Analysis: Correlated YES/NO on same event ===")
# Group by event_ticker
events = defaultdict(lambda: {"yes": [], "no": []})
for p in universe:
    et = p.get("event_ticker", "")
    side = p.get("side", "yes").lower()
    spnl = (p.get("settlement_pnl", 0) or 0) / 100.0
    events[et][side].append(spnl)

# For events where we have both YES and NO trades
hedged_events = 0
hedged_pnl = 0.0
yes_only_pnl = 0.0
big_loss_events_yes = 0
big_loss_events_hedged = 0
for et, sides in events.items():
    if sides["yes"] and sides["no"]:
        hedged_events += 1
        ev_yes = sum(sides["yes"])
        ev_no = sum(sides["no"])
        hedged_pnl += ev_yes + ev_no
        yes_only_pnl += ev_yes
        if ev_yes < -0.50:
            big_loss_events_yes += 1
        if ev_yes + ev_no < -0.50:
            big_loss_events_hedged += 1

if hedged_events > 0:
    print(f"  Events with BOTH sides: {hedged_events}")
    print(f"  YES-only PnL on those events: ${yes_only_pnl:+.2f}")
    print(f"  Hedged (YES+NO) PnL on those events: ${hedged_pnl:+.2f}")
    print(f"  Big loss events (>50c): YES-only={big_loss_events_yes}, hedged={big_loss_events_hedged}")
else:
    print("  No events with both YES and NO trades in universe")

# Max drawdown comparison
print("\n=== Drawdown Analysis ===")
yes_cum = []
both_cum = []
cum_yes = 0.0
cum_both = 0.0

# Sort all trades by opened_at
all_sorted = sorted(universe, key=lambda p: p.get("opened_at", ""))
for p in all_sorted:
    side = p.get("side", "yes").lower()
    spnl = (p.get("settlement_pnl", 0) or 0) / 100.0
    cum_both += spnl
    both_cum.append(cum_both)
    if side == "yes":
        cum_yes += spnl
        yes_cum.append(cum_yes)

def max_drawdown(cumlist):
    if not cumlist:
        return 0.0
    peak = cumlist[0]
    max_dd = 0.0
    for v in cumlist:
        if v > peak:
            peak = v
        dd = peak - v
        if dd > max_dd:
            max_dd = dd
    return max_dd

print(f"  YES-only max drawdown: ${max_drawdown(yes_cum):.2f}")
print(f"  BOTH sides max drawdown: ${max_drawdown(both_cum):.2f}")
