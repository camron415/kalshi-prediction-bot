#!/usr/bin/env python3
"""
Comprehensive Weather Shadow Trade Analysis
============================================
Covers:
1. Metadata verification
2. Grid exit analysis (percentage-based AND cent-based)
3. Filter analysis (price ranges, entry conditions)
4. Weather trend identification (time-of-day patterns, afternoon convergence)
5. API field value analysis (which fields predict winners?)
6. Synthesized best strategy recommendation (both sides)
"""
import json
import sys
from collections import Counter, defaultdict
from datetime import datetime, timedelta
import statistics

DATA_FILE = "data/weather_shadow_all.json"

# Load data
with open(DATA_FILE) as f:
    all_trades = json.load(f)

resolved = [p for p in all_trades if p.get("status") == "resolved" or p.get("_source_status") == "resolved"]
open_trades = [p for p in all_trades if p not in resolved]

def get_entry_price(p):
    """Get entry price in cents (0-100)."""
    ep = p.get("entry_price_cents") or p.get("entry_price")
    if ep is None:
        return None
    if isinstance(ep, (int, float)):
        if ep < 1:  # Decimal format
            return ep * 100
        return ep
    return None

def get_settlement_pnl(p):
    """Get settlement P&L in dollars."""
    spnl = p.get("settlement_pnl")
    if spnl is not None:
        return spnl
    # Calculate from entry price and result
    ep = get_entry_price(p)
    result = p.get("settlement_result", "")
    if ep is None or not result:
        return None
    side = p.get("side", "")
    if side == "YES":
        if result in ("yes", "YES", "win", "won"):
            return (100 - ep) / 100
        else:
            return -ep / 100
    else:  # NO
        if result in ("no", "NO", "win", "won"):
            return (100 - (100 - ep)) / 100  # entry_price is NO cost = 100 - yes_price
        else:
            return -(100 - ep) / 100
    return None

def simulate_pct_exit(p, tp_pct=None, sl_pct=None):
    """Simulate percentage-based TP/SL exit using exit_crossings."""
    ep = get_entry_price(p)
    if ep is None:
        return None, "no_entry"
    
    crossings = p.get("exit_crossings", [])
    if not crossings and not isinstance(crossings, list):
        crossings = []
    
    for cx in crossings:
        if not isinstance(cx, dict):
            continue
        price = cx.get("price") or cx.get("price_cents")
        if price is None:
            continue
        if isinstance(price, (int, float)) and price < 1:
            price = price * 100
        
        # For YES side: profit = current - entry, loss = entry - current
        # For NO side: profit = entry - current (since NO entry cost = 100 - yes_price)
        side = p.get("side", "YES")
        
        if side == "YES":
            move_pct = (price - ep) / ep * 100 if ep > 0 else 0
        else:
            # NO side: we paid (100-ep) cents, profit when price drops
            no_cost = 100 - ep  # This is what we paid for NO
            move_pct = ((100 - price) - no_cost) / no_cost * 100 if no_cost > 0 else 0
        
        # Check TP
        if tp_pct is not None and move_pct >= tp_pct:
            if side == "YES":
                pnl = (price - ep) / 100
            else:
                pnl = ((100 - price) - (100 - ep)) / 100
            return pnl, "tp"
        
        # Check SL
        if sl_pct is not None and move_pct <= -sl_pct:
            if side == "YES":
                pnl = (price - ep) / 100
            else:
                pnl = ((100 - price) - (100 - ep)) / 100
            return pnl, "sl"
    
    # Fell through - settle
    spnl = get_settlement_pnl(p)
    return spnl, "settle"

def simulate_cent_exit(p, tp_cents=None, sl_cents=None):
    """Simulate cent-based TP/SL exit."""
    ep = get_entry_price(p)
    if ep is None:
        return None, "no_entry"
    
    crossings = p.get("exit_crossings", [])
    if not crossings or not isinstance(crossings, list):
        crossings = []
    
    side = p.get("side", "YES")
    
    for cx in crossings:
        if not isinstance(cx, dict):
            continue
        price = cx.get("price") or cx.get("price_cents")
        if price is None:
            continue
        if isinstance(price, (int, float)) and price < 1:
            price = price * 100
        
        if side == "YES":
            profit_cents = price - ep
        else:
            profit_cents = (100 - price) - (100 - ep)  # = ep - price
        
        if tp_cents is not None and profit_cents >= tp_cents:
            return profit_cents / 100, "tp"
        if sl_cents is not None and profit_cents <= -sl_cents:
            return -sl_cents / 100, "sl"
    
    spnl = get_settlement_pnl(p)
    return spnl, "settle"

def get_hwm_pnl(p):
    """Get the best unrealized P&L (high water mark)."""
    ep = get_entry_price(p)
    hwm = p.get("high_water_mark")
    if ep is None or hwm is None:
        return None
    side = p.get("side", "YES")
    if isinstance(hwm, (int, float)) and hwm < 1:
        hwm = hwm * 100
    if side == "YES":
        return (hwm - ep) / 100
    else:
        return (ep - hwm) / 100  # NO profits when price drops... but HWM is highest price
    return None

def get_lwm_pnl(p):
    """Get worst unrealized P&L (low water mark)."""
    ep = get_entry_price(p)
    lwm = p.get("low_water_mark")
    if ep is None or lwm is None:
        return None
    side = p.get("side", "YES")
    if isinstance(lwm, (int, float)) and lwm < 1:
        lwm = lwm * 100
    if side == "YES":
        return (lwm - ep) / 100
    else:
        return (ep - lwm) / 100
    return None

# ================================================================================
# SECTION 1: METADATA VERIFICATION
# ================================================================================
print("=" * 80)
print("SECTION 1: METADATA VERIFICATION")
print("=" * 80)

print(f"\nTotal trades: {len(all_trades)}")
print(f"Resolved: {len(resolved)}, Open: {len(open_trades)}")

# Field completeness
critical_fields = [
    "ticker", "side", "opened_at", "entry_price", "entry_price_cents",
    "entry_edge", "entry_confidence", "entry_score", "entry_kelly",
    "high_water_mark", "low_water_mark", "exit_crossings",
    "weather_forecast_f", "weather_ensemble_std", "weather_nearest_gap",
    "weather_forecast_nws_disagree", "weather_inside_bracket",
    "weather_settlement_temp_f", "settlement_pnl", "settlement_result",
    "entry_hour_utc", "mins_to_expiry", "current_price"
]

print("\nField completeness (resolved trades):")
for field in sorted(critical_fields):
    present = sum(1 for p in resolved if p.get(field) is not None)
    print(f"  {field:40s}: {present}/{len(resolved)} ({100*present/len(resolved):.0f}%)")

# Date breakdown
print("\nDate breakdown:")
date_counts = Counter()
date_resolved = Counter()
for p in all_trades:
    d = (p.get("opened_at") or "")[:10]
    date_counts[d] += 1
    if p in resolved:
        date_resolved[d] += 1
for d in sorted(date_counts):
    print(f"  {d}: {date_counts[d]:3d} total, {date_resolved[d]:3d} resolved")

# City breakdown
print("\nCity breakdown:")
city_counter = Counter()
for p in all_trades:
    ticker = p.get("ticker", "")
    # Extract city from ticker like KXHIGHCHI-26MAR31-B74.5
    if ticker.startswith("KXHIGH"):
        city = ticker[6:].split("-")[0]
    elif ticker.startswith("KXLOWT"):
        city = ticker[6:].split("-")[0]
    else:
        city = "?"
    city_counter[city] += 1
for city, count in city_counter.most_common():
    print(f"  {city}: {count}")

# ================================================================================
# SECTION 2: GRID EXIT ANALYSIS
# ================================================================================
print("\n" + "=" * 80)
print("SECTION 2: GRID EXIT ANALYSIS (Resolved Trades Only)")
print("=" * 80)

# Filter to resolved trades with settlement data and exit crossings
usable = [p for p in resolved if get_entry_price(p) is not None and get_settlement_pnl(p) is not None]
print(f"\nUsable resolved trades with entry price + settlement: {len(usable)}")

# Baseline: settlement
settle_pnls = [get_settlement_pnl(p) for p in usable]
settle_total = sum(settle_pnls)
settle_wins = sum(1 for x in settle_pnls if x > 0)
settle_losses = sum(1 for x in settle_pnls if x <= 0)
print(f"\nBaseline (Hold to Settlement):")
print(f"  P&L: ${settle_total:.2f}, Win Rate: {100*settle_wins/len(usable):.1f}% ({settle_wins}W/{settle_losses}L)")
if settle_pnls:
    print(f"  Avg Win: ${statistics.mean([x for x in settle_pnls if x > 0]):.3f}" if settle_wins else "  No wins")
    print(f"  Avg Loss: ${statistics.mean([x for x in settle_pnls if x <= 0]):.3f}" if settle_losses else "  No losses")

# Settlement by side
for side in ["YES", "NO"]:
    side_trades = [p for p in usable if p.get("side") == side]
    if not side_trades:
        continue
    pnls = [get_settlement_pnl(p) for p in side_trades]
    wins = sum(1 for x in pnls if x > 0)
    print(f"  {side}: {len(side_trades)} trades, ${sum(pnls):.2f} P&L, {100*wins/len(side_trades):.1f}% WR")

# 2A: Percentage-based exits grid
print("\n--- 2A: Percentage-Based Exit Grid ---")
print(f"{'Strategy':25s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'AvgW':>7s} {'AvgL':>7s} {'PF':>6s} {'TP%':>4s} {'SL%':>4s} {'Settle%':>7s}")
print("-" * 90)

pct_results = []
# TP only
for tp in [5, 10, 15, 20, 25, 30, 40, 50, 75, 100]:
    pnls = []
    exits = Counter()
    for p in usable:
        pnl, exit_type = simulate_pct_exit(p, tp_pct=tp, sl_pct=None)
        if pnl is not None:
            pnls.append(pnl)
            exits[exit_type] += 1
    if pnls:
        total = sum(pnls)
        wins = [x for x in pnls if x > 0]
        losses = [x for x in pnls if x <= 0]
        wr = 100 * len(wins) / len(pnls) if pnls else 0
        avg_w = statistics.mean(wins) if wins else 0
        avg_l = statistics.mean(losses) if losses else 0
        pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
        tp_rate = 100 * exits.get("tp", 0) / len(pnls)
        settle_rate = 100 * exits.get("settle", 0) / len(pnls)
        name = f"TP_{tp}%"
        print(f"{name:25s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {avg_w:+7.3f} {avg_l:+7.3f} {pf:6.2f} {tp_rate:4.0f}% {0:4.0f}% {settle_rate:6.0f}%")
        pct_results.append({"name": name, "n": len(pnls), "pnl": total, "wr": wr, "pf": pf})

# SL only
for sl in [5, 10, 15, 20, 25, 30, 35, 50]:
    pnls = []
    exits = Counter()
    for p in usable:
        pnl, exit_type = simulate_pct_exit(p, tp_pct=None, sl_pct=sl)
        if pnl is not None:
            pnls.append(pnl)
            exits[exit_type] += 1
    if pnls:
        total = sum(pnls)
        wins = [x for x in pnls if x > 0]
        losses = [x for x in pnls if x <= 0]
        wr = 100 * len(wins) / len(pnls) if pnls else 0
        avg_w = statistics.mean(wins) if wins else 0
        avg_l = statistics.mean(losses) if losses else 0
        pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
        sl_rate = 100 * exits.get("sl", 0) / len(pnls)
        settle_rate = 100 * exits.get("settle", 0) / len(pnls)
        name = f"SL_{sl}%"
        print(f"{name:25s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {avg_w:+7.3f} {avg_l:+7.3f} {pf:6.2f} {0:4.0f}% {sl_rate:4.0f}% {settle_rate:6.0f}%")
        pct_results.append({"name": name, "n": len(pnls), "pnl": total, "wr": wr, "pf": pf})

# TP+SL combos
print("\n--- 2A (cont): TP+SL Percentage Combo Grid ---")
print(f"{'Strategy':25s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'AvgW':>7s} {'AvgL':>7s} {'PF':>6s}")
print("-" * 70)
for tp in [10, 15, 20, 25, 30, 40, 50]:
    for sl in [10, 15, 20, 25, 30]:
        pnls = []
        for p in usable:
            pnl, _ = simulate_pct_exit(p, tp_pct=tp, sl_pct=sl)
            if pnl is not None:
                pnls.append(pnl)
        if pnls:
            total = sum(pnls)
            wins = [x for x in pnls if x > 0]
            losses = [x for x in pnls if x <= 0]
            wr = 100 * len(wins) / len(pnls)
            pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
            avg_w = statistics.mean(wins) if wins else 0
            avg_l = statistics.mean(losses) if losses else 0
            name = f"TP{tp}%+SL{sl}%"
            print(f"{name:25s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {avg_w:+7.3f} {avg_l:+7.3f} {pf:6.2f}")
            pct_results.append({"name": name, "n": len(pnls), "pnl": total, "wr": wr, "pf": pf})

# 2B: Cent-based exits grid
print("\n--- 2B: Cent-Based Exit Grid ---")
print(f"{'Strategy':25s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'AvgW':>7s} {'AvgL':>7s} {'PF':>6s} {'TP%':>4s} {'SL%':>4s} {'Settle%':>7s}")
print("-" * 90)

cent_results = []
# TP cents
for tp_c in [3, 5, 7, 10, 15, 20, 25, 30]:
    pnls = []
    exits = Counter()
    for p in usable:
        pnl, exit_type = simulate_cent_exit(p, tp_cents=tp_c, sl_cents=None)
        if pnl is not None:
            pnls.append(pnl)
            exits[exit_type] += 1
    if pnls:
        total = sum(pnls)
        wins = [x for x in pnls if x > 0]
        losses = [x for x in pnls if x <= 0]
        wr = 100 * len(wins) / len(pnls)
        pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
        avg_w = statistics.mean(wins) if wins else 0
        avg_l = statistics.mean(losses) if losses else 0
        tp_rate = 100 * exits.get("tp", 0) / len(pnls)
        settle_rate = 100 * exits.get("settle", 0) / len(pnls)
        name = f"TP_{tp_c}c"
        print(f"{name:25s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {avg_w:+7.3f} {avg_l:+7.3f} {pf:6.2f} {tp_rate:4.0f}% {0:4.0f}% {settle_rate:6.0f}%")
        cent_results.append({"name": name, "n": len(pnls), "pnl": total, "wr": wr, "pf": pf})

# SL cents
for sl_c in [3, 5, 7, 10, 15, 20, 25, 30]:
    pnls = []
    exits = Counter()
    for p in usable:
        pnl, exit_type = simulate_cent_exit(p, tp_cents=None, sl_cents=sl_c)
        if pnl is not None:
            pnls.append(pnl)
            exits[exit_type] += 1
    if pnls:
        total = sum(pnls)
        wins = [x for x in pnls if x > 0]
        losses = [x for x in pnls if x <= 0]
        wr = 100 * len(wins) / len(pnls)
        pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
        avg_w = statistics.mean(wins) if wins else 0
        avg_l = statistics.mean(losses) if losses else 0
        sl_rate = 100 * exits.get("sl", 0) / len(pnls)
        settle_rate = 100 * exits.get("settle", 0) / len(pnls)
        name = f"SL_{sl_c}c"
        print(f"{name:25s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {avg_w:+7.3f} {avg_l:+7.3f} {pf:6.2f} {0:4.0f}% {sl_rate:4.0f}% {settle_rate:6.0f}%")
        cent_results.append({"name": name, "n": len(pnls), "pnl": total, "wr": wr, "pf": pf})

# Cent TP+SL combos
print("\n--- 2B (cont): Cent TP+SL Combo Grid ---")
print(f"{'Strategy':25s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'PF':>6s}")
print("-" * 55)
for tp_c in [5, 7, 10, 15, 20, 25]:
    for sl_c in [5, 7, 10, 15, 20]:
        pnls = []
        for p in usable:
            pnl, _ = simulate_cent_exit(p, tp_cents=tp_c, sl_cents=sl_c)
            if pnl is not None:
                pnls.append(pnl)
        if pnls:
            total = sum(pnls)
            wins = [x for x in pnls if x > 0]
            losses = [x for x in pnls if x <= 0]
            wr = 100 * len(wins) / len(pnls)
            pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
            name = f"TP{tp_c}c+SL{sl_c}c"
            print(f"{name:25s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f}")
            cent_results.append({"name": name, "n": len(pnls), "pnl": total, "wr": wr, "pf": pf})

# Best exits summary
print("\n--- TOP 10 BEST EXITS (by P&L) ---")
all_exits = pct_results + cent_results
all_exits.sort(key=lambda x: x["pnl"], reverse=True)
for i, r in enumerate(all_exits[:10]):
    print(f"  {i+1}. {r['name']:25s} ${r['pnl']:+.2f} WR={r['wr']:.1f}% PF={r['pf']:.2f} N={r['n']}")

print("\n--- TOP 10 BEST EXITS (by Profit Factor, min 5 trades) ---")
pf_sorted = [r for r in all_exits if r["n"] >= 5 and r["pf"] < 100]
pf_sorted.sort(key=lambda x: x["pf"], reverse=True)
for i, r in enumerate(pf_sorted[:10]):
    print(f"  {i+1}. {r['name']:25s} PF={r['pf']:.2f} ${r['pnl']:+.2f} WR={r['wr']:.1f}% N={r['n']}")

# ================================================================================
# SECTION 3: FILTER ANALYSIS - BEST PRICE RANGES
# ================================================================================
print("\n" + "=" * 80)
print("SECTION 3: FILTER ANALYSIS - BEST PRICE RANGES & ENTRY CONDITIONS")
print("=" * 80)

# 3A: Entry price buckets
print("\n--- 3A: Entry Price Buckets ---")
buckets = [(1, 10), (10, 20), (20, 30), (30, 40), (40, 50), (50, 60), (60, 70), (70, 80), (80, 90), (90, 100)]
print(f"{'Bucket':15s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'AvgW':>7s} {'AvgL':>7s} {'PF':>6s} {'YES':>4s} {'NO':>4s}")
print("-" * 70)
for lo, hi in buckets:
    bucket_trades = [p for p in usable if get_entry_price(p) is not None and lo <= get_entry_price(p) < hi]
    if not bucket_trades:
        continue
    pnls = [get_settlement_pnl(p) for p in bucket_trades]
    pnls = [x for x in pnls if x is not None]
    if not pnls:
        continue
    total = sum(pnls)
    wins = [x for x in pnls if x > 0]
    losses = [x for x in pnls if x <= 0]
    wr = 100 * len(wins) / len(pnls)
    pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
    avg_w = statistics.mean(wins) if wins else 0
    avg_l = statistics.mean(losses) if losses else 0
    yes_c = sum(1 for p in bucket_trades if p.get("side") == "YES")
    no_c = sum(1 for p in bucket_trades if p.get("side") == "NO")
    print(f"{lo:2d}-{hi:2d}¢         {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {avg_w:+7.3f} {avg_l:+7.3f} {pf:6.2f} {yes_c:4d} {no_c:4d}")

# 3B: Entry price by SIDE
print("\n--- 3B: Entry Price by Side ---")
for side in ["YES", "NO"]:
    print(f"\n  {side} side:")
    side_trades = [p for p in usable if p.get("side") == side]
    for lo, hi in buckets:
        bucket_trades = [p for p in side_trades if get_entry_price(p) is not None and lo <= get_entry_price(p) < hi]
        if not bucket_trades:
            continue
        pnls = [get_settlement_pnl(p) for p in bucket_trades]
        pnls = [x for x in pnls if x is not None]
        if not pnls:
            continue
        total = sum(pnls)
        wins = sum(1 for x in pnls if x > 0)
        wr = 100 * wins / len(pnls)
        pf_num = sum(x for x in pnls if x > 0)
        pf_den = abs(sum(x for x in pnls if x <= 0))
        pf = pf_num / pf_den if pf_den > 0 else 999
        print(f"    {lo:2d}-{hi:2d}¢: {len(pnls):3d} trades, ${total:+.2f}, WR={wr:.0f}%, PF={pf:.2f}")

# 3C: Edge filter
print("\n--- 3C: Edge Filter ---")
print(f"{'Filter':25s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'PF':>6s}")
print("-" * 55)
for min_edge in [0.0, 0.05, 0.08, 0.10, 0.12, 0.15, 0.20, 0.25, 0.30]:
    filtered = [p for p in usable if (p.get("entry_edge") or 0) >= min_edge]
    if not filtered:
        continue
    pnls = [get_settlement_pnl(p) for p in filtered]
    pnls = [x for x in pnls if x is not None]
    if not pnls:
        continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    print(f"Edge >= {min_edge:<18.2f} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f}")

# 3D: Confidence filter
print("\n--- 3D: Confidence Filter ---")
for min_conf in [0.0, 0.50, 0.55, 0.60, 0.65, 0.70, 0.75, 0.80]:
    filtered = [p for p in usable if (p.get("entry_confidence") or 0) >= min_conf]
    if not filtered:
        continue
    pnls = [get_settlement_pnl(p) for p in filtered]
    pnls = [x for x in pnls if x is not None]
    if not pnls:
        continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    print(f"Conf >= {min_conf:<18.2f} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f}")

# 3E: Entry score filter
print("\n--- 3E: Entry Score Filter ---")
for min_score in [0, 2, 3, 4, 5, 6, 7]:
    filtered = [p for p in usable if (p.get("entry_score") or 0) >= min_score]
    if not filtered:
        continue
    pnls = [get_settlement_pnl(p) for p in filtered]
    pnls = [x for x in pnls if x is not None]
    if not pnls:
        continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    print(f"Score >= {min_score:<17d} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f}")

# 3F: Inside vs outside bracket
print("\n--- 3F: Inside vs Outside Bracket ---")
for bracket_val in [True, False]:
    label = "Inside bracket" if bracket_val else "Outside bracket"
    filtered = [p for p in usable if p.get("weather_inside_bracket") == bracket_val]
    if not filtered:
        continue
    pnls = [get_settlement_pnl(p) for p in filtered]
    pnls = [x for x in pnls if x is not None]
    if not pnls:
        continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    print(f"{label:25s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f}")

# 3G: Ensemble std filter
print("\n--- 3G: Ensemble Std Filter ---")
for max_std in [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0]:
    filtered = [p for p in usable if p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= max_std]
    if not filtered:
        continue
    pnls = [get_settlement_pnl(p) for p in filtered]
    pnls = [x for x in pnls if x is not None]
    if not pnls:
        continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    print(f"Ensemble Std <= {max_std:<9.1f} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f}")

# 3H: NWS disagreement filter
print("\n--- 3H: NWS Disagreement Filter ---")
for max_disagree in [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0]:
    filtered = [p for p in usable if p.get("weather_forecast_nws_disagree") is not None and p.get("weather_forecast_nws_disagree") <= max_disagree]
    if not filtered:
        continue
    pnls = [get_settlement_pnl(p) for p in filtered]
    pnls = [x for x in pnls if x is not None]
    if not pnls:
        continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    print(f"NWS Disagree <= {max_disagree:<9.1f} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f}")

# 3I: Gap (nearest bracket gap) filter
print("\n--- 3I: Nearest Bracket Gap Filter ---")
for min_gap in [0, 1.0, 2.0, 3.0, 4.0, 5.0]:
    filtered = [p for p in usable if (p.get("weather_nearest_gap") or 0) >= min_gap]
    if not filtered:
        continue
    pnls = [get_settlement_pnl(p) for p in filtered]
    pnls = [x for x in pnls if x is not None]
    if not pnls:
        continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    print(f"Gap >= {min_gap:<19.1f}{len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f}")

# ================================================================================
# SECTION 4: WEATHER TREND IDENTIFICATION
# ================================================================================
print("\n" + "=" * 80)
print("SECTION 4: WEATHER TREND IDENTIFICATION")
print("=" * 80)

# 4A: Time of day analysis (entry hour UTC)
print("\n--- 4A: Entry Hour (UTC) Performance ---")
hour_data = defaultdict(list)
for p in usable:
    hour = p.get("entry_hour_utc")
    if hour is None:
        # Extract from opened_at
        opened = p.get("opened_at", "")
        if "T" in opened:
            try:
                hour = int(opened.split("T")[1][:2])
            except:
                continue
        else:
            continue
    pnl = get_settlement_pnl(p)
    if pnl is not None:
        hour_data[hour].append(pnl)

print(f"{'Hour':>6s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'AvgPnL':>8s}")
print("-" * 40)
for hour in sorted(hour_data.keys()):
    pnls = hour_data[hour]
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls) if pnls else 0
    avg = statistics.mean(pnls) if pnls else 0
    print(f"{hour:6d} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {avg:+8.3f}")

# 4B: Afternoon convergence analysis
print("\n--- 4B: Price Convergence Analysis (do prices drift to 0 or 100?) ---")
# Check how many resolved trades have HWM near 99 or LWM near 1
hwm_near_100 = 0
lwm_near_0 = 0
converged = 0
for p in usable:
    hwm = p.get("high_water_mark")
    lwm = p.get("low_water_mark")
    if hwm is not None:
        if isinstance(hwm, float) and hwm < 1:
            hwm = hwm * 100
        if hwm >= 95:
            hwm_near_100 += 1
    if lwm is not None:
        if isinstance(lwm, float) and lwm < 1:
            lwm = lwm * 100
        if lwm <= 5:
            lwm_near_0 += 1
    if (hwm is not None and (hwm >= 95 if isinstance(hwm, (int,float)) else False)) or \
       (lwm is not None and (lwm <= 5 if isinstance(lwm, (int,float)) else False)):
        converged += 1
print(f"Trades where HWM >= 95¢: {hwm_near_100}/{len(usable)} ({100*hwm_near_100/len(usable):.0f}%)")
print(f"Trades where LWM <= 5¢: {lwm_near_0}/{len(usable)} ({100*lwm_near_0/len(usable):.0f}%)")
print(f"Trades where price hit extreme (converged): {converged}/{len(usable)} ({100*converged/len(usable):.0f}%)")

# 4C: Settlement result distribution
print("\n--- 4C: Settlement Result Distribution ---")
result_counts = Counter()
for p in usable:
    result = p.get("settlement_result", "unknown")
    result_counts[result] += 1
for result, count in result_counts.most_common():
    print(f"  {result}: {count}")

# 4D: Time to expiry analysis
print("\n--- 4D: Performance by Minutes to Expiry at Entry ---")
expiry_buckets = [(0, 120), (120, 240), (240, 480), (480, 720), (720, 1440), (1440, 9999)]
bucket_names = ["0-2h", "2-4h", "4-8h", "8-12h", "12-24h", "24h+"]
for (lo, hi), name in zip(expiry_buckets, bucket_names):
    filtered = [p for p in usable if p.get("mins_to_expiry") is not None and lo <= p.get("mins_to_expiry", 0) < hi]
    if not filtered:
        continue
    pnls = [get_settlement_pnl(p) for p in filtered]
    pnls = [x for x in pnls if x is not None]
    if not pnls:
        continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    print(f"  {name:10s}: {len(pnls):3d} trades, ${total:+.2f}, WR={wr:.0f}%, PF={pf:.2f}")

# 4E: Market type analysis (bucket vs threshold)
print("\n--- 4E: Bucket vs Threshold Markets ---")
for mtype, pattern in [("Bucket (-B)", "-B"), ("Threshold (-T)", "-T")]:
    filtered = [p for p in usable if pattern in p.get("ticker", "")]
    if not filtered:
        continue
    pnls = [get_settlement_pnl(p) for p in filtered]
    pnls = [x for x in pnls if x is not None]
    if not pnls:
        continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    yes_c = sum(1 for p in filtered if p.get("side") == "YES")
    no_c = sum(1 for p in filtered if p.get("side") == "NO")
    print(f"  {mtype:20s}: {len(pnls):3d} trades (Y:{yes_c} N:{no_c}), ${total:+.2f}, WR={wr:.0f}%, PF={pf:.2f}")

# 4F: City performance
print("\n--- 4F: City Performance ---")
city_data = defaultdict(list)
for p in usable:
    ticker = p.get("ticker", "")
    if ticker.startswith("KXHIGH"):
        city = ticker[6:].split("-")[0]
    elif ticker.startswith("KXLOWT"):
        city = ticker[6:].split("-")[0]
    else:
        city = "?"
    pnl = get_settlement_pnl(p)
    if pnl is not None:
        city_data[city].append(pnl)

print(f"{'City':>8s} {'N':>4s} {'P&L':>8s} {'WR':>6s}")
print("-" * 30)
for city in sorted(city_data, key=lambda c: sum(city_data[c]), reverse=True):
    pnls = city_data[city]
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    print(f"{city:>8s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}%")

# 4G: Day of week
print("\n--- 4G: Day of Week Performance ---")
dow_data = defaultdict(list)
dow_names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
for p in usable:
    opened = p.get("opened_at", "")
    if not opened:
        continue
    try:
        dt = datetime.fromisoformat(opened.replace("Z", "+00:00"))
        dow = dt.weekday()
    except:
        continue
    pnl = get_settlement_pnl(p)
    if pnl is not None:
        dow_data[dow].append(pnl)

for dow in range(7):
    pnls = dow_data.get(dow, [])
    if not pnls:
        continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    print(f"  {dow_names[dow]}: {len(pnls):3d} trades, ${total:+.2f}, WR={wr:.0f}%")

# 4H: Forecast accuracy vs outcome
print("\n--- 4H: Forecast Accuracy Trends ---")
winners = [p for p in usable if get_settlement_pnl(p) is not None and get_settlement_pnl(p) > 0]
losers = [p for p in usable if get_settlement_pnl(p) is not None and get_settlement_pnl(p) <= 0]

# Forecast error = |forecast - settlement|
w_errors = []
l_errors = []
for p in winners:
    fcst = p.get("weather_forecast_f")
    settle = p.get("weather_settlement_temp_f")
    if fcst is not None and settle is not None:
        w_errors.append(abs(fcst - settle))
for p in losers:
    fcst = p.get("weather_forecast_f")
    settle = p.get("weather_settlement_temp_f")
    if fcst is not None and settle is not None:
        l_errors.append(abs(fcst - settle))

if w_errors:
    print(f"  Winner avg forecast error: {statistics.mean(w_errors):.1f}°F (n={len(w_errors)})")
if l_errors:
    print(f"  Loser avg forecast error:  {statistics.mean(l_errors):.1f}°F (n={len(l_errors)})")

# Gap analysis for winners/losers
w_gaps = [p.get("weather_nearest_gap", 0) or 0 for p in winners]
l_gaps = [p.get("weather_nearest_gap", 0) or 0 for p in losers]
if w_gaps:
    print(f"  Winner avg bracket gap:    {statistics.mean(w_gaps):.1f}°F")
if l_gaps:
    print(f"  Loser avg bracket gap:     {statistics.mean(l_gaps):.1f}°F")

# Ensemble std for winners/losers
w_stds = [p.get("weather_ensemble_std", 0) or 0 for p in winners if p.get("weather_ensemble_std") is not None]
l_stds = [p.get("weather_ensemble_std", 0) or 0 for p in losers if p.get("weather_ensemble_std") is not None]
if w_stds:
    print(f"  Winner avg ensemble std:   {statistics.mean(w_stds):.1f}°F")
if l_stds:
    print(f"  Loser avg ensemble std:    {statistics.mean(l_stds):.1f}°F")

# ================================================================================
# SECTION 5: API FIELD VALUE ANALYSIS
# ================================================================================
print("\n" + "=" * 80)
print("SECTION 5: API FIELD VALUE ANALYSIS - WHICH DATA PREDICTS WINNERS?")
print("=" * 80)

# For each numeric weather field, compare winners vs losers
weather_fields = [
    ("weather_ensemble_std", "Ensemble Std (°F)"),
    ("weather_forecast_nws_disagree", "NWS Disagreement (°F)"),
    ("weather_nearest_gap", "Bracket Gap (°F)"),
    ("weather_inside_bracket", "Inside Bracket"),
    ("entry_edge", "Entry Edge"),
    ("entry_confidence", "Entry Confidence"),
    ("entry_score", "Entry Score"),
    ("entry_kelly", "Kelly Fraction"),
    ("entry_strike_distance", "Strike Distance"),
    ("entry_r_score", "R-Score"),
    ("entry_z_score", "Z-Score"),
    ("entry_momentum_4h", "Momentum 4h"),
    ("entry_volume_24h", "Volume 24h"),
    ("mins_to_expiry", "Mins to Expiry"),
    ("entry_dvol", "DVol"),
]

print(f"\n{'Field':30s} {'Win Avg':>10s} {'Loss Avg':>10s} {'Delta':>10s} {'Predictive?':>12s}")
print("-" * 80)

for field, label in weather_fields:
    w_vals = [p.get(field) for p in winners if p.get(field) is not None]
    l_vals = [p.get(field) for p in losers if p.get(field) is not None]
    
    if not w_vals or not l_vals:
        continue
    
    # Convert bools
    if isinstance(w_vals[0], bool):
        w_vals = [1 if x else 0 for x in w_vals]
        l_vals = [1 if x else 0 for x in l_vals]
    
    w_mean = statistics.mean(w_vals)
    l_mean = statistics.mean(l_vals)
    delta = w_mean - l_mean
    
    # Simple significance: if abs(delta) > 0.2 * average of both, it's "notable"
    avg = (abs(w_mean) + abs(l_mean)) / 2
    if avg > 0:
        ratio = abs(delta) / avg
        if ratio > 0.3:
            pred = "STRONG ***"
        elif ratio > 0.15:
            pred = "Moderate **"
        elif ratio > 0.05:
            pred = "Weak *"
        else:
            pred = "None"
    else:
        pred = "N/A"
    
    print(f"{label:30s} {w_mean:10.3f} {l_mean:10.3f} {delta:+10.3f} {pred:>12s}")

# 5B: Correlation of each field with P&L
print("\n--- 5B: Field Correlation with P&L ---")
for field, label in weather_fields:
    vals = []
    pnls = []
    for p in usable:
        v = p.get(field)
        pnl = get_settlement_pnl(p)
        if v is not None and pnl is not None:
            if isinstance(v, bool):
                v = 1 if v else 0
            vals.append(v)
            pnls.append(pnl)
    
    if len(vals) < 5:
        continue
    
    # Simple Pearson correlation
    n = len(vals)
    mean_x = sum(vals) / n
    mean_y = sum(pnls) / n
    cov = sum((vals[i] - mean_x) * (pnls[i] - mean_y) for i in range(n)) / n
    std_x = (sum((x - mean_x)**2 for x in vals) / n) ** 0.5
    std_y = (sum((y - mean_y)**2 for y in pnls) / n) ** 0.5
    
    if std_x > 0 and std_y > 0:
        corr = cov / (std_x * std_y)
        strength = "STRONG" if abs(corr) > 0.3 else "moderate" if abs(corr) > 0.15 else "weak"
        print(f"  {label:30s}: r = {corr:+.3f} ({strength})")

# 5C: Weather source comparison
print("\n--- 5C: Weather Source ---")
source_data = defaultdict(list)
for p in usable:
    src = p.get("weather_source", "unknown")
    pnl = get_settlement_pnl(p)
    if pnl is not None:
        source_data[src].append(pnl)
for src, pnls in source_data.items():
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    print(f"  {src}: {len(pnls)} trades, ${total:+.2f}, WR={wr:.0f}%")

# ================================================================================
# SECTION 6: BEST STRATEGY SYNTHESIS
# ================================================================================
print("\n" + "=" * 80)
print("SECTION 6: BEST WEATHER STRATEGY SYNTHESIS")
print("=" * 80)

# Test combined filter + exit strategies
print("\n--- 6A: Combined Filter + Exit Strategy Grid ---")

# Define filters
filters = {
    "unfiltered": lambda p: True,
    "edge>=0.10": lambda p: (p.get("entry_edge") or 0) >= 0.10,
    "edge>=0.15": lambda p: (p.get("entry_edge") or 0) >= 0.15,
    "edge>=0.20": lambda p: (p.get("entry_edge") or 0) >= 0.20,
    "conf>=0.60": lambda p: (p.get("entry_confidence") or 0) >= 0.60,
    "conf>=0.70": lambda p: (p.get("entry_confidence") or 0) >= 0.70,
    "score>=4": lambda p: (p.get("entry_score") or 0) >= 4,
    "score>=5": lambda p: (p.get("entry_score") or 0) >= 5,
    "std<=3.0": lambda p: p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 3.0,
    "std<=5.0": lambda p: p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 5.0,
    "gap>=2.0": lambda p: (p.get("weather_nearest_gap") or 0) >= 2.0,
    "gap>=3.0": lambda p: (p.get("weather_nearest_gap") or 0) >= 3.0,
    "outside_brk": lambda p: p.get("weather_inside_bracket") == False,
    "40-60c_entry": lambda p: get_entry_price(p) is not None and 40 <= get_entry_price(p) <= 60,
    "60-90c_entry": lambda p: get_entry_price(p) is not None and 60 <= get_entry_price(p) <= 90,
    "premium_entry": lambda p: (p.get("entry_edge") or 0) >= 0.10 and (p.get("entry_confidence") or 0) >= 0.60 and p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 6.0,
    "conservative": lambda p: (p.get("entry_edge") or 0) >= 0.15 and (p.get("entry_confidence") or 0) >= 0.70 and (p.get("weather_nearest_gap") or 0) >= 2.0,
    "both_sides_opt": lambda p: (p.get("entry_edge") or 0) >= 0.10 and (p.get("entry_confidence") or 0) >= 0.55 and p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 5.0,
    "edge+gap": lambda p: (p.get("entry_edge") or 0) >= 0.10 and (p.get("weather_nearest_gap") or 0) >= 2.0,
    "edge+std": lambda p: (p.get("entry_edge") or 0) >= 0.10 and p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 4.0,
    "nws_agree+conf": lambda p: p.get("weather_forecast_nws_disagree") is not None and p.get("weather_forecast_nws_disagree") <= 3.0 and (p.get("entry_confidence") or 0) >= 0.60,
}

# Define exits
exits = {
    "SETTLE": lambda p: (get_settlement_pnl(p), "settle"),
    "SL_10c": lambda p: simulate_cent_exit(p, sl_cents=10),
    "SL_15c": lambda p: simulate_cent_exit(p, sl_cents=15),
    "SL_20c": lambda p: simulate_cent_exit(p, sl_cents=20),
    "SL_15%": lambda p: simulate_pct_exit(p, sl_pct=15),
    "SL_20%": lambda p: simulate_pct_exit(p, sl_pct=20),
    "SL_25%": lambda p: simulate_pct_exit(p, sl_pct=25),
    "TP10c+SL10c": lambda p: simulate_cent_exit(p, tp_cents=10, sl_cents=10),
    "TP15c+SL10c": lambda p: simulate_cent_exit(p, tp_cents=15, sl_cents=10),
    "TP20c+SL15c": lambda p: simulate_cent_exit(p, tp_cents=20, sl_cents=15),
    "TP25c+SL15c": lambda p: simulate_cent_exit(p, tp_cents=25, sl_cents=15),
    "TP30c+SL20c": lambda p: simulate_cent_exit(p, tp_cents=30, sl_cents=20),
    "TP20%+SL15%": lambda p: simulate_pct_exit(p, tp_pct=20, sl_pct=15),
    "TP25%+SL15%": lambda p: simulate_pct_exit(p, tp_pct=25, sl_pct=15),
    "TP30%+SL20%": lambda p: simulate_pct_exit(p, tp_pct=30, sl_pct=20),
    "TP50%+SL20%": lambda p: simulate_pct_exit(p, tp_pct=50, sl_pct=20),
}

combo_results = []
for fname, filt in filters.items():
    filtered = [p for p in usable if filt(p)]
    if len(filtered) < 3:
        continue
    for ename, exit_fn in exits.items():
        pnls = []
        for p in filtered:
            pnl, _ = exit_fn(p)
            if pnl is not None:
                pnls.append(pnl)
        if not pnls:
            continue
        total = sum(pnls)
        wins = [x for x in pnls if x > 0]
        losses = [x for x in pnls if x <= 0]
        wr = 100 * len(wins) / len(pnls)
        pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
        
        # Track YES/NO breakdown
        yes_trades = [p for p in filtered if p.get("side") == "YES"]
        no_trades = [p for p in filtered if p.get("side") == "NO"]
        
        combo_results.append({
            "filter": fname, "exit": ename,
            "n": len(pnls), "pnl": total, "wr": wr, "pf": pf,
            "yes_n": len(yes_trades), "no_n": len(no_trades)
        })

# Sort by P&L and show top 40
combo_results.sort(key=lambda x: x["pnl"], reverse=True)
print(f"\n{'Rank':>4s} {'Filter':25s} {'Exit':20s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'PF':>6s} {'Y/N':>7s}")
print("-" * 90)
for i, r in enumerate(combo_results[:40]):
    print(f"{i+1:4d} {r['filter']:25s} {r['exit']:20s} {r['n']:4d} {r['pnl']:+8.2f} {r['wr']:5.1f}% {r['pf']:6.2f} {r['yes_n']}/{r['no_n']}")

# 6B: Best strategies with good profit factor (min 5 trades, PF > 1.0)
print("\n--- 6B: Top 20 by Profit Factor (N>=5, PF>1.0) ---")
pf_combos = [r for r in combo_results if r["n"] >= 5 and r["pf"] > 1.0 and r["pf"] < 100]
pf_combos.sort(key=lambda x: x["pf"], reverse=True)
print(f"{'Rank':>4s} {'Filter':25s} {'Exit':20s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'PF':>6s}")
print("-" * 80)
for i, r in enumerate(pf_combos[:20]):
    print(f"{i+1:4d} {r['filter']:25s} {r['exit']:20s} {r['n']:4d} {r['pnl']:+8.2f} {r['wr']:5.1f}% {r['pf']:6.2f}")

# 6C: Both-sides analysis - strategies that work for both YES and NO
print("\n--- 6C: Both-Sides Strategy Analysis ---")
print("Testing which filters produce profitable trades on BOTH sides:")
print(f"\n{'Filter':25s} {'Y_N':>4s} {'Y_PnL':>8s} {'Y_WR':>6s} {'N_N':>4s} {'N_PnL':>8s} {'N_WR':>6s} {'Tot':>8s}")
print("-" * 80)

both_side_results = []
for fname, filt in filters.items():
    filtered = [p for p in usable if filt(p)]
    if len(filtered) < 3:
        continue
    
    yes_trades = [p for p in filtered if p.get("side") == "YES"]
    no_trades = [p for p in filtered if p.get("side") == "NO"]
    
    yes_pnls = [get_settlement_pnl(p) for p in yes_trades]
    yes_pnls = [x for x in yes_pnls if x is not None]
    no_pnls = [get_settlement_pnl(p) for p in no_trades]
    no_pnls = [x for x in no_pnls if x is not None]
    
    if not yes_pnls or not no_pnls:
        continue
    
    yes_total = sum(yes_pnls)
    no_total = sum(no_pnls)
    yes_wins = sum(1 for x in yes_pnls if x > 0)
    no_wins = sum(1 for x in no_pnls if x > 0)
    yes_wr = 100 * yes_wins / len(yes_pnls) if yes_pnls else 0
    no_wr = 100 * no_wins / len(no_pnls) if no_pnls else 0
    
    total = yes_total + no_total
    
    both_profitable = yes_total > 0 and no_total > 0
    marker = " *** BOTH PROFITABLE" if both_profitable else ""
    
    print(f"{fname:25s} {len(yes_pnls):4d} {yes_total:+8.2f} {yes_wr:5.1f}% {len(no_pnls):4d} {no_total:+8.2f} {no_wr:5.1f}% {total:+8.2f}{marker}")
    
    both_side_results.append({
        "filter": fname, 
        "yes_n": len(yes_pnls), "yes_pnl": yes_total, "yes_wr": yes_wr,
        "no_n": len(no_pnls), "no_pnl": no_total, "no_wr": no_wr,
        "total": total, "both_profitable": both_profitable
    })

# 6D: Best combined both-sides strategies
print("\n--- 6D: Best Combined Both-Sides Strategies (with exit optimization) ---")
# For filters where both sides have data, test exits per-side
for fname, filt in filters.items():
    filtered = [p for p in usable if filt(p)]
    yes_trades = [p for p in filtered if p.get("side") == "YES"]
    no_trades = [p for p in filtered if p.get("side") == "NO"]
    
    if len(yes_trades) < 2 or len(no_trades) < 2:
        continue
    
    # Find best exit for each side
    best_yes = {"exit": "SETTLE", "pnl": -999, "wr": 0, "n": 0}
    best_no = {"exit": "SETTLE", "pnl": -999, "wr": 0, "n": 0}
    
    for ename, exit_fn in exits.items():
        # YES side
        y_pnls = []
        for p in yes_trades:
            pnl, _ = exit_fn(p)
            if pnl is not None:
                y_pnls.append(pnl)
        if y_pnls:
            y_total = sum(y_pnls)
            y_wr = 100 * sum(1 for x in y_pnls if x > 0) / len(y_pnls)
            if y_total > best_yes["pnl"]:
                best_yes = {"exit": ename, "pnl": y_total, "wr": y_wr, "n": len(y_pnls)}
        
        # NO side
        n_pnls = []
        for p in no_trades:
            pnl, _ = exit_fn(p)
            if pnl is not None:
                n_pnls.append(pnl)
        if n_pnls:
            n_total = sum(n_pnls)
            n_wr = 100 * sum(1 for x in n_pnls if x > 0) / len(n_pnls)
            if n_total > best_no["pnl"]:
                best_no = {"exit": ename, "pnl": n_total, "wr": n_wr, "n": len(n_pnls)}
    
    combined_pnl = best_yes["pnl"] + best_no["pnl"]
    if combined_pnl > 0 and best_yes["pnl"] > -1 and best_no["pnl"] > -1:
        print(f"\n  Filter: {fname}")
        print(f"    YES ({best_yes['n']} trades): {best_yes['exit']:20s} ${best_yes['pnl']:+.2f} WR={best_yes['wr']:.0f}%")
        print(f"    NO  ({best_no['n']} trades): {best_no['exit']:20s} ${best_no['pnl']:+.2f} WR={best_no['wr']:.0f}%")
        print(f"    COMBINED: ${combined_pnl:+.2f}")

# 6E: Final recommendation
print("\n" + "=" * 80)
print("SECTION 6E: FINAL STRATEGY RECOMMENDATIONS")
print("=" * 80)

# Get top 5 overall
print("\n=== TOP 5 OVERALL STRATEGIES (by P&L) ===")
for i, r in enumerate(combo_results[:5]):
    print(f"  {i+1}. [{r['filter']}] + [{r['exit']}]")
    print(f"     N={r['n']}, P&L=${r['pnl']:+.2f}, WR={r['wr']:.1f}%, PF={r['pf']:.2f}, Y/N={r['yes_n']}/{r['no_n']}")

print("\n=== TOP 5 RISK-ADJUSTED STRATEGIES (by PF, N>=5) ===")
for i, r in enumerate(pf_combos[:5]):
    print(f"  {i+1}. [{r['filter']}] + [{r['exit']}]")
    print(f"     N={r['n']}, P&L=${r['pnl']:+.2f}, WR={r['wr']:.1f}%, PF={r['pf']:.2f}")

print("\n=== BOTH-SIDES PROFITABLE FILTERS ===")
both_prof = [r for r in both_side_results if r["both_profitable"]]
both_prof.sort(key=lambda x: x["total"], reverse=True)
for r in both_prof:
    print(f"  [{r['filter']}]: YES(${r['yes_pnl']:+.2f}, {r['yes_wr']:.0f}% WR) + NO(${r['no_pnl']:+.2f}, {r['no_wr']:.0f}% WR) = ${r['total']:+.2f}")

print("\n" + "=" * 80)
print("END OF ANALYSIS")
print("=" * 80)
