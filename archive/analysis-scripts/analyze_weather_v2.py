#!/usr/bin/env python3
"""
Comprehensive Weather Shadow Trade Analysis v2
================================================
Uses pre-computed exit_crossings data properly.
Each crossing has: exit_name, crossed_at, price_at_crossing, simulated_pnl, simulated_pnl_pct, position_age_secs
"""
import json
import statistics
from collections import Counter, defaultdict
from datetime import datetime

DATA_FILE = "data/weather_shadow_all.json"

with open(DATA_FILE) as f:
    all_trades = json.load(f)

resolved = [p for p in all_trades if p.get("status") == "resolved" or p.get("_source_status") == "resolved"]
open_trades = [p for p in all_trades if p not in resolved]

def get_entry_price(p):
    ep = p.get("entry_price_cents") or p.get("entry_price")
    if ep is None: return None
    if isinstance(ep, (int, float)):
        return ep * 100 if ep < 1 else ep
    return None

def get_settlement_pnl(p):
    return p.get("settlement_pnl")

def get_first_crossing(p, exit_name):
    """Get the first crossing of a named exit type."""
    for cx in p.get("exit_crossings", []):
        if cx.get("exit_name") == exit_name:
            return cx
    return None

def simulate_exit(p, exit_name):
    """Use a specific named exit if it triggers, otherwise settle."""
    cx = get_first_crossing(p, exit_name)
    if cx:
        return cx.get("simulated_pnl"), exit_name
    return get_settlement_pnl(p), "settle"

def simulate_first_of(p, exit_names):
    """Use the earliest-triggering exit from a list of named exits."""
    earliest = None
    earliest_time = None
    for exit_name in exit_names:
        cx = get_first_crossing(p, exit_name)
        if cx:
            crossed_at = cx.get("crossed_at", "")
            if earliest_time is None or crossed_at < earliest_time:
                earliest = cx
                earliest_time = crossed_at
    if earliest:
        return earliest.get("simulated_pnl"), earliest.get("exit_name")
    return get_settlement_pnl(p), "settle"

def simulate_cent_exit(p, tp_cents=None, sl_cents=None):
    """Simulate cent-based exits by scanning crossings chronologically."""
    crossings = p.get("exit_crossings", [])
    # Sort by time
    sorted_cx = sorted(crossings, key=lambda c: c.get("crossed_at", ""))
    
    for cx in sorted_cx:
        pnl = cx.get("simulated_pnl")
        if pnl is None:
            continue
        pnl_cents = pnl * 100  # convert to cents
        
        if tp_cents is not None and pnl_cents >= tp_cents:
            return pnl, "tp"
        if sl_cents is not None and pnl_cents <= -sl_cents:
            return pnl, "sl"
    
    return get_settlement_pnl(p), "settle"

def stats_line(pnls, label, n_trades=None):
    """Format a stats line."""
    if not pnls:
        return f"{label}: no data"
    total = sum(pnls)
    wins = [x for x in pnls if x > 0]
    losses = [x for x in pnls if x <= 0]
    wr = 100 * len(wins) / len(pnls) if pnls else 0
    pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
    avg_w = statistics.mean(wins) if wins else 0
    avg_l = statistics.mean(losses) if losses else 0
    n = n_trades or len(pnls)
    return f"{n:4d} {total:+8.2f} {wr:5.1f}% {avg_w:+7.3f} {avg_l:+7.3f} {pf:6.2f}"

usable = [p for p in resolved if get_entry_price(p) is not None and get_settlement_pnl(p) is not None]

# ================================================================================
print("=" * 80)
print("SECTION 1: METADATA & DATA QUALITY")
print("=" * 80)
print(f"\nTotal trades: {len(all_trades)}")
print(f"Resolved: {len(resolved)} (usable: {len(usable)}), Open: {len(open_trades)}")

# Field completeness
critical_fields = ["entry_edge", "entry_confidence", "entry_score", "entry_kelly",
    "exit_crossings", "weather_ensemble_std", "weather_forecast_f",
    "weather_forecast_nws_disagree", "weather_inside_bracket", "weather_nearest_gap",
    "weather_settlement_temp_f", "settlement_pnl", "entry_hour_utc", "mins_to_expiry"]
print("\nField completeness (resolved):")
for field in sorted(critical_fields):
    present = sum(1 for p in resolved if p.get(field) is not None)
    pct = 100 * present / len(resolved)
    marker = "" if pct >= 80 else " ← LOW"
    print(f"  {field:40s}: {present}/{len(resolved)} ({pct:.0f}%){marker}")

# Date breakdown
print("\nDate breakdown:")
for d in sorted(set((p.get("opened_at") or "")[:10] for p in all_trades)):
    total = sum(1 for p in all_trades if (p.get("opened_at") or "")[:10] == d)
    res = sum(1 for p in resolved if (p.get("opened_at") or "")[:10] == d)
    print(f"  {d}: {total:3d} total, {res:3d} resolved")

# City and side
print("\nCity breakdown:")
for city in sorted(set(p.get("ticker","")[6:].split("-")[0] for p in all_trades)):
    n = sum(1 for p in all_trades if p.get("ticker","")[6:].split("-")[0] == city)
    r = sum(1 for p in resolved if p.get("ticker","")[6:].split("-")[0] == city)
    print(f"  {city}: {n} total, {r} resolved")

# ================================================================================
print("\n" + "=" * 80)
print("SECTION 2: EXIT STRATEGY GRID (101 resolved trades)")
print("=" * 80)

# 2A: Named exits (pre-computed: SL_X, TP_X, time_Xm, trail, weather, ESL)
print("\n--- 2A: Pre-computed Named Exits ---")
print(f"{'Exit':20s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'AvgW':>7s} {'AvgL':>7s} {'PF':>6s} {'Triggers':>8s}")
print("-" * 75)

named_exit_types = [
    "TP_3", "TP_5", "TP_8", "TP_10", "TP_15", "TP_18", "TP_20", "TP_25", "TP_30", "TP_40", "TP_50",
    "SL_3", "SL_5", "SL_8", "SL_10", "SL_12", "SL_15", "SL_20", "SL_25", "SL_30", "SL_35",
    "ESL_20", "ESL_25", "ESL_30", "ESL_35",
    "time_15m", "time_30m", "time_60m", "time_120m", "time_240m", "time_360m", "time_480m", "time_720m",
    "trail_3_3", "trail_5_5", "trail_5_6", "trail_8_10", "trail_10_8", "trail_12_10", "trail_15_12", "trail_20_15",
    "weather_90c", "weather_93c", "weather_95c",
]

# Pre-compute: SETTLEMENT baseline  
settle_pnls = [get_settlement_pnl(p) for p in usable]
settle_total = sum(settle_pnls)
settle_wins = sum(1 for x in settle_pnls if x > 0)
print(f"{'SETTLEMENT':20s} {stats_line(settle_pnls, 'baseline')} {len(usable):7d}/{len(usable)}")

exit_results = []
for exit_name in named_exit_types:
    pnls = []
    triggers = 0
    for p in usable:
        pnl, exit_type = simulate_exit(p, exit_name)
        if pnl is not None:
            pnls.append(pnl)
            if exit_type == exit_name:
                triggers += 1
    if not pnls:
        continue
    total = sum(pnls)
    wins = [x for x in pnls if x > 0]
    losses = [x for x in pnls if x <= 0]
    wr = 100 * len(wins) / len(pnls)
    pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
    avg_w = statistics.mean(wins) if wins else 0
    avg_l = statistics.mean(losses) if losses else 0
    print(f"{exit_name:20s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {avg_w:+7.3f} {avg_l:+7.3f} {pf:6.2f} {triggers:7d}/{len(pnls)}")
    exit_results.append({"name": exit_name, "n": len(pnls), "pnl": total, "wr": wr, "pf": pf, "triggers": triggers})

# 2B: TP+SL combo grid (use first-to-trigger of TP and SL)
print("\n--- 2B: TP+SL Combo Grid (first trigger wins) ---")
print(f"{'Strategy':25s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'PF':>6s} {'TP_hits':>7s} {'SL_hits':>7s} {'Settle':>7s}")
print("-" * 80)

combo_exit_results = []
for tp in ["TP_3", "TP_5", "TP_8", "TP_10", "TP_15", "TP_20", "TP_25", "TP_30", "TP_50"]:
    for sl in ["SL_5", "SL_8", "SL_10", "SL_15", "SL_20", "SL_25", "SL_30"]:
        pnls = []
        exit_types = Counter()
        for p in usable:
            pnl, etype = simulate_first_of(p, [tp, sl])
            if pnl is not None:
                pnls.append(pnl)
                exit_types[etype] += 1
        if not pnls:
            continue
        total = sum(pnls)
        wins = [x for x in pnls if x > 0]
        losses = [x for x in pnls if x <= 0]
        wr = 100 * len(wins) / len(pnls)
        pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
        name = f"{tp}+{sl}"
        tp_hits = exit_types.get(tp, 0)
        sl_hits = exit_types.get(sl, 0)
        settle_hits = exit_types.get("settle", 0)
        combo_exit_results.append({"name": name, "n": len(pnls), "pnl": total, "wr": wr, "pf": pf})
        # Only print interesting ones
        if total > 0 or pf > 0.9:
            print(f"{name:25s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f} {tp_hits:7d} {sl_hits:7d} {settle_hits:7d}")

# 2C: Cent-based TP/SL
print("\n--- 2C: Cent-Based TP/SL (using crossing simulated_pnl) ---")
print(f"{'Strategy':25s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'PF':>6s} {'Triggers':>8s}")
print("-" * 65)

cent_exit_results = []
for tp_c in [None, 3, 5, 7, 10, 15, 20, 25, 30]:
    for sl_c in [None, 3, 5, 7, 10, 15, 20, 25, 30]:
        if tp_c is None and sl_c is None:
            continue
        pnls = []
        triggers = 0
        for p in usable:
            pnl, etype = simulate_cent_exit(p, tp_cents=tp_c, sl_cents=sl_c)
            if pnl is not None:
                pnls.append(pnl)
                if etype != "settle":
                    triggers += 1
        if not pnls:
            continue
        total = sum(pnls)
        wins = [x for x in pnls if x > 0]
        losses = [x for x in pnls if x <= 0]
        wr = 100 * len(wins) / len(pnls)
        pf = sum(wins) / abs(sum(losses)) if losses and sum(losses) != 0 else 999
        
        tp_label = f"TP{tp_c}c" if tp_c else ""
        sl_label = f"SL{sl_c}c" if sl_c else ""
        name = f"{tp_label}{'+'if tp_c and sl_c else ''}{sl_label}"
        
        cent_exit_results.append({"name": name, "n": len(pnls), "pnl": total, "wr": wr, "pf": pf, "triggers": triggers})
        # Print interesting rows
        if total > 1.5 or (total > 0 and triggers > 5):
            print(f"{name:25s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f} {triggers:7d}/{len(pnls)}")

# Best exits summary
print("\n--- TOP 15 EXITS BY P&L ---")
all_exit_options = exit_results + combo_exit_results + cent_exit_results
all_exit_options.append({"name": "SETTLEMENT", "n": len(usable), "pnl": settle_total, "wr": 100*settle_wins/len(usable), "pf": sum(x for x in settle_pnls if x > 0)/abs(sum(x for x in settle_pnls if x <= 0))})
all_exit_options.sort(key=lambda x: x["pnl"], reverse=True)
print(f"{'Rank':>4s} {'Exit':25s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'PF':>6s}")
print("-" * 60)
for i, r in enumerate(all_exit_options[:15]):
    print(f"{i+1:4d} {r['name']:25s} {r['n']:4d} {r['pnl']:+8.2f} {r['wr']:5.1f}% {r['pf']:6.2f}")

# ================================================================================
print("\n" + "=" * 80)
print("SECTION 3: FILTER ANALYSIS - BEST PRICE RANGES & CONDITIONS")
print("=" * 80)

# 3A: Entry price buckets  
print("\n--- 3A: Entry Price Buckets (Settlement) ---")
buckets = [(1,10),(10,20),(20,30),(30,40),(40,50),(50,60),(60,70),(70,80),(80,90),(90,100)]
print(f"{'Bucket':12s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'PF':>6s} {'Y':>3s} {'N':>3s}")
print("-" * 50)
for lo, hi in buckets:
    trades = [p for p in usable if get_entry_price(p) is not None and lo <= get_entry_price(p) < hi]
    if not trades: continue
    pnls = [get_settlement_pnl(p) for p in trades if get_settlement_pnl(p) is not None]
    if not pnls: continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    yes_c = sum(1 for p in trades if p.get("side") == "YES")
    no_c = sum(1 for p in trades if p.get("side") == "NO")
    print(f"{lo:2d}-{hi:2d}¢       {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f} {yes_c:3d} {no_c:3d}")

# 3B: Entry price by SIDE
print("\n--- 3B: Entry Price by Side ---")
for side in ["YES", "NO"]:
    print(f"\n  {side} side:")
    side_trades = [p for p in usable if p.get("side") == side]
    for lo, hi in buckets:
        trades = [p for p in side_trades if get_entry_price(p) is not None and lo <= get_entry_price(p) < hi]
        if not trades: continue
        pnls = [get_settlement_pnl(p) for p in trades if get_settlement_pnl(p) is not None]
        if not pnls: continue
        total = sum(pnls)
        wins = sum(1 for x in pnls if x > 0)
        wr = 100 * wins / len(pnls)
        pf_num = sum(x for x in pnls if x > 0)
        pf_den = abs(sum(x for x in pnls if x <= 0))
        pf = pf_num / pf_den if pf_den > 0 else 999
        print(f"    {lo:2d}-{hi:2d}¢: {len(pnls):3d} trades, ${total:+.2f}, WR={wr:.0f}%, PF={pf:.2f}")

# 3C-3I: Filter sweeps
print("\n--- 3C: Single-Filter Performance Grid ---")
filter_defs = [
    ("Edge >= 0.05", lambda p: (p.get("entry_edge") or 0) >= 0.05),
    ("Edge >= 0.08", lambda p: (p.get("entry_edge") or 0) >= 0.08),
    ("Edge >= 0.10", lambda p: (p.get("entry_edge") or 0) >= 0.10),
    ("Edge >= 0.15", lambda p: (p.get("entry_edge") or 0) >= 0.15),
    ("Edge >= 0.20", lambda p: (p.get("entry_edge") or 0) >= 0.20),
    ("Edge >= 0.25", lambda p: (p.get("entry_edge") or 0) >= 0.25),
    ("Edge >= 0.30", lambda p: (p.get("entry_edge") or 0) >= 0.30),
    ("Conf >= 0.50", lambda p: (p.get("entry_confidence") or 0) >= 0.50),
    ("Conf >= 0.55", lambda p: (p.get("entry_confidence") or 0) >= 0.55),
    ("Conf >= 0.60", lambda p: (p.get("entry_confidence") or 0) >= 0.60),
    ("Conf >= 0.65", lambda p: (p.get("entry_confidence") or 0) >= 0.65),
    ("Conf >= 0.70", lambda p: (p.get("entry_confidence") or 0) >= 0.70),
    ("Conf >= 0.75", lambda p: (p.get("entry_confidence") or 0) >= 0.75),
    ("Conf >= 0.80", lambda p: (p.get("entry_confidence") or 0) >= 0.80),
    ("Score >= 2", lambda p: (p.get("entry_score") or 0) >= 2),
    ("Score >= 3", lambda p: (p.get("entry_score") or 0) >= 3),
    ("Score >= 4", lambda p: (p.get("entry_score") or 0) >= 4),
    ("Score >= 5", lambda p: (p.get("entry_score") or 0) >= 5),
    ("Score >= 6", lambda p: (p.get("entry_score") or 0) >= 6),
    ("Ens Std <= 1.0", lambda p: p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 1.0),
    ("Ens Std <= 2.0", lambda p: p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 2.0),
    ("Ens Std <= 3.0", lambda p: p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 3.0),
    ("Ens Std <= 4.0", lambda p: p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 4.0),
    ("Ens Std <= 5.0", lambda p: p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 5.0),
    ("NWS Disag <= 1", lambda p: p.get("weather_forecast_nws_disagree") is not None and p.get("weather_forecast_nws_disagree") <= 1.0),
    ("NWS Disag <= 2", lambda p: p.get("weather_forecast_nws_disagree") is not None and p.get("weather_forecast_nws_disagree") <= 2.0),
    ("NWS Disag <= 3", lambda p: p.get("weather_forecast_nws_disagree") is not None and p.get("weather_forecast_nws_disagree") <= 3.0),
    ("NWS Disag <= 5", lambda p: p.get("weather_forecast_nws_disagree") is not None and p.get("weather_forecast_nws_disagree") <= 5.0),
    ("Gap >= 1.0", lambda p: (p.get("weather_nearest_gap") or 0) >= 1.0),
    ("Gap >= 2.0", lambda p: (p.get("weather_nearest_gap") or 0) >= 2.0),
    ("Gap >= 3.0", lambda p: (p.get("weather_nearest_gap") or 0) >= 3.0),
    ("Gap >= 4.0", lambda p: (p.get("weather_nearest_gap") or 0) >= 4.0),
    ("Gap >= 5.0", lambda p: (p.get("weather_nearest_gap") or 0) >= 5.0),
    ("Inside brk", lambda p: p.get("weather_inside_bracket") == True),
    ("Outside brk", lambda p: p.get("weather_inside_bracket") == False),
    ("Kelly >= 0.05", lambda p: (p.get("entry_kelly") or 0) >= 0.05),
    ("Kelly >= 0.10", lambda p: (p.get("entry_kelly") or 0) >= 0.10),
    ("Kelly >= 0.15", lambda p: (p.get("entry_kelly") or 0) >= 0.15),
]

print(f"{'Filter':22s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'PF':>6s} {'Y/N':>7s}")
print("-" * 60)
for fname, filt in filter_defs:
    filtered = [p for p in usable if filt(p)]
    if len(filtered) < 3: continue
    pnls = [get_settlement_pnl(p) for p in filtered if get_settlement_pnl(p) is not None]
    if not pnls: continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    yes_c = sum(1 for p in filtered if p.get("side") == "YES")
    no_c = sum(1 for p in filtered if p.get("side") == "NO")
    print(f"{fname:22s} {len(pnls):4d} {total:+8.2f} {wr:5.1f}% {pf:6.2f} {yes_c}/{no_c}")

# ================================================================================
print("\n" + "=" * 80)
print("SECTION 4: WEATHER TREND IDENTIFICATION")
print("=" * 80)

# 4A: Entry hour
print("\n--- 4A: Entry Hour (UTC) ---")
hour_data = defaultdict(list)
for p in usable:
    hour = p.get("entry_hour_utc")
    if hour is None:
        opened = p.get("opened_at", "")
        if "T" in opened:
            try: hour = int(opened.split("T")[1][:2])
            except: continue
    pnl = get_settlement_pnl(p)
    if pnl is not None and hour is not None:
        hour_data[hour].append(pnl)

print(f"{'Hour':>6s} {'N':>4s} {'P&L':>8s} {'WR':>6s}")
for hour in sorted(hour_data):
    pnls = hour_data[hour]
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    print(f"{hour:6d} {len(pnls):4d} {total:+8.2f} {wr:5.1f}%")

# 4B: Price convergence to 0/100
print("\n--- 4B: Price Convergence (How often do weather prices reach extremes?) ---")
converge_stats = {"hwm>=95": 0, "hwm>=99": 0, "lwm<=5": 0, "lwm<=1": 0, "hit_extreme": 0}
for p in usable:
    hwm = p.get("high_water_mark")
    lwm = p.get("low_water_mark")
    if hwm is not None:
        hwm_c = hwm * 100 if hwm < 1 else hwm
        if hwm_c >= 95: converge_stats["hwm>=95"] += 1
        if hwm_c >= 99: converge_stats["hwm>=99"] += 1
    if lwm is not None:
        lwm_c = lwm * 100 if lwm < 1 else lwm
        if lwm_c <= 5: converge_stats["lwm<=5"] += 1
        if lwm_c <= 1: converge_stats["lwm<=1"] += 1
    if (hwm is not None and (hwm * 100 if hwm < 1 else hwm) >= 95) or \
       (lwm is not None and (lwm * 100 if lwm < 1 else lwm) <= 5):
        converge_stats["hit_extreme"] += 1

for k, v in converge_stats.items():
    print(f"  {k}: {v}/{len(usable)} ({100*v/len(usable):.0f}%)")

# 4C: Afternoon convergence - check if trades entered in morning vs afternoon
print("\n--- 4C: Morning vs Afternoon Entry ---")
time_slots = [
    ("Night 0-6 UTC", range(0, 6)),
    ("Early AM 6-10 UTC", range(6, 10)),
    ("Midday 10-14 UTC", range(10, 14)),
    ("Afternoon 14-18 UTC", range(14, 18)),
    ("Evening 18-24 UTC", range(18, 24)),
]
for slot_name, hours in time_slots:
    trades = [p for p in usable if p.get("entry_hour_utc") in hours or 
              (p.get("entry_hour_utc") is None and "T" in (p.get("opened_at","")) and
               int((p.get("opened_at","").split("T")[1][:2])) in hours)]
    if not trades: continue
    pnls = [get_settlement_pnl(p) for p in trades if get_settlement_pnl(p) is not None]
    if not pnls: continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    # Also check how many converge to extremes
    extreme_count = sum(1 for p in trades if 
        ((p.get("high_water_mark") or 0) >= 0.95 if (p.get("high_water_mark") or 0) < 1 else (p.get("high_water_mark") or 0) >= 95) or
        ((p.get("low_water_mark") or 1) <= 0.05 if (p.get("low_water_mark") or 1) < 1 else (p.get("low_water_mark") or 1) <= 5))
    print(f"  {slot_name:25s}: {len(pnls):3d} trades, ${total:+.2f}, WR={wr:.0f}%, extreme_converge={extreme_count}/{len(trades)}")

# 4D: Market type (bucket vs threshold)
print("\n--- 4D: Bucket vs Threshold ---")
for mtype, pat in [("Bucket (-B)", "-B"), ("Threshold (-T)", "-T")]:
    trades = [p for p in usable if pat in p.get("ticker", "")]
    if not trades: continue
    pnls = [get_settlement_pnl(p) for p in trades if get_settlement_pnl(p) is not None]
    if not pnls: continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    pf_num = sum(x for x in pnls if x > 0)
    pf_den = abs(sum(x for x in pnls if x <= 0))
    pf = pf_num / pf_den if pf_den > 0 else 999
    yes_c = sum(1 for p in trades if p.get("side") == "YES")
    no_c = sum(1 for p in trades if p.get("side") == "NO")
    print(f"  {mtype:20s}: {len(pnls):3d} trades (Y:{yes_c} N:{no_c}), ${total:+.2f}, WR={wr:.0f}%, PF={pf:.2f}")

# 4E: City performance
print("\n--- 4E: City Performance ---")
city_data = defaultdict(lambda: {"pnls": [], "yes": 0, "no": 0})
for p in usable:
    city = p.get("ticker","")[6:].split("-")[0]
    pnl = get_settlement_pnl(p)
    if pnl is not None:
        city_data[city]["pnls"].append(pnl)
        if p.get("side") == "YES": city_data[city]["yes"] += 1
        else: city_data[city]["no"] += 1

for city in sorted(city_data, key=lambda c: sum(city_data[c]["pnls"]), reverse=True):
    d = city_data[city]
    pnls = d["pnls"]
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    print(f"  {city:5s}: {len(pnls):3d} trades (Y:{d['yes']} N:{d['no']}), ${total:+.2f}, WR={wr:.0f}%")

# 4F: Settlement result analysis
print("\n--- 4F: Settlement Result ---")
for res in sorted(set(p.get("settlement_result","?") for p in usable)):
    trades = [p for p in usable if p.get("settlement_result") == res]
    print(f"  {res}: {len(trades)} trades")

# 4G: Day of week
print("\n--- 4G: Day of Week ---")
dow_names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
dow_data = defaultdict(list)
for p in usable:
    opened = p.get("opened_at", "")
    if not opened: continue
    try:
        dt = datetime.fromisoformat(opened.replace("Z", "+00:00"))
        dow_data[dt.weekday()].append(get_settlement_pnl(p))
    except: pass
for dow in range(7):
    pnls = [x for x in dow_data.get(dow, []) if x is not None]
    if not pnls: continue
    total = sum(pnls)
    wins = sum(1 for x in pnls if x > 0)
    wr = 100 * wins / len(pnls)
    print(f"  {dow_names[dow]}: {len(pnls):3d} trades, ${total:+.2f}, WR={wr:.0f}%")

# 4H: Forecast accuracy analysis
print("\n--- 4H: Forecast Accuracy vs Outcome ---")
winners = [p for p in usable if (get_settlement_pnl(p) or 0) > 0]
losers = [p for p in usable if (get_settlement_pnl(p) or 0) <= 0]

for label, group in [("Winners", winners), ("Losers", losers)]:
    errors = [abs(p.get("weather_forecast_f",0) - p.get("weather_settlement_temp_f",0)) 
              for p in group if p.get("weather_forecast_f") is not None and p.get("weather_settlement_temp_f") is not None]
    gaps = [p.get("weather_nearest_gap", 0) or 0 for p in group]
    stds = [p.get("weather_ensemble_std", 0) or 0 for p in group if p.get("weather_ensemble_std") is not None]
    edges = [p.get("entry_edge", 0) or 0 for p in group]
    confs = [p.get("entry_confidence", 0) or 0 for p in group]
    
    print(f"\n  {label} (n={len(group)}):")
    if errors: print(f"    Forecast error:  {statistics.mean(errors):.1f}°F (median {statistics.median(errors):.1f}°F)")
    if gaps: print(f"    Bracket gap:     {statistics.mean(gaps):.1f}°F")
    if stds: print(f"    Ensemble std:    {statistics.mean(stds):.2f}°F")
    if edges: print(f"    Entry edge:      {statistics.mean(edges):.3f}")
    if confs: print(f"    Entry confidence:{statistics.mean(confs):.3f}")

# ================================================================================
print("\n" + "=" * 80)
print("SECTION 5: API FIELD PREDICTIVE POWER")
print("=" * 80)

weather_fields = [
    ("weather_ensemble_std", "Ensemble Std"),
    ("weather_forecast_nws_disagree", "NWS Disagree"),
    ("weather_nearest_gap", "Bracket Gap"),
    ("weather_inside_bracket", "Inside Bracket"),
    ("entry_edge", "Entry Edge"),
    ("entry_confidence", "Confidence"),
    ("entry_score", "Entry Score"),
    ("entry_kelly", "Kelly"),
    ("entry_strike_distance", "Strike Dist"),
    ("entry_r_score", "R-Score"),
    ("entry_z_score", "Z-Score"),
    ("entry_volume_24h", "Volume 24h"),
    ("entry_dvol", "DVol"),
    ("weather_ensemble_members", "Ens Members"),
]

print(f"\n{'Field':25s} {'WinAvg':>10s} {'LossAvg':>10s} {'Delta':>10s} {'r(PnL)':>8s} {'Signal':>10s}")
print("-" * 80)

for field, label in weather_fields:
    w_vals = [p.get(field) for p in winners if p.get(field) is not None]
    l_vals = [p.get(field) for p in losers if p.get(field) is not None]
    if not w_vals or not l_vals: continue
    
    if isinstance(w_vals[0], bool):
        w_vals = [1 if x else 0 for x in w_vals]
        l_vals = [1 if x else 0 for x in l_vals]
    
    w_mean = statistics.mean(w_vals)
    l_mean = statistics.mean(l_vals)
    delta = w_mean - l_mean
    
    # Pearson correlation with PnL
    vals = []
    pnls = []
    for p in usable:
        v = p.get(field)
        pnl = get_settlement_pnl(p)
        if v is not None and pnl is not None:
            if isinstance(v, bool): v = 1 if v else 0
            vals.append(v)
            pnls.append(pnl)
    
    corr = 0
    if len(vals) >= 5:
        n = len(vals)
        mean_x = sum(vals) / n
        mean_y = sum(pnls) / n
        cov = sum((vals[i] - mean_x) * (pnls[i] - mean_y) for i in range(n)) / n
        std_x = (sum((x - mean_x)**2 for x in vals) / n) ** 0.5
        std_y = (sum((y - mean_y)**2 for y in pnls) / n) ** 0.5
        corr = cov / (std_x * std_y) if std_x > 0 and std_y > 0 else 0
    
    signal = "STRONG" if abs(corr) > 0.25 else "moderate" if abs(corr) > 0.12 else "weak"
    print(f"{label:25s} {w_mean:10.3f} {l_mean:10.3f} {delta:+10.3f} {corr:+8.3f} {signal:>10s}")

# ================================================================================
print("\n" + "=" * 80)
print("SECTION 6: STRATEGY SYNTHESIS")
print("=" * 80)

# Combined filter + exit strategies
print("\n--- 6A: Combined Filter + Exit Grid (Top 50 by P&L) ---")

compound_filters = {
    "unfiltered": lambda p: True,
    "edge>=0.10": lambda p: (p.get("entry_edge") or 0) >= 0.10,
    "edge>=0.15": lambda p: (p.get("entry_edge") or 0) >= 0.15,
    "edge>=0.20": lambda p: (p.get("entry_edge") or 0) >= 0.20,
    "edge>=0.30": lambda p: (p.get("entry_edge") or 0) >= 0.30,
    "conf>=0.60": lambda p: (p.get("entry_confidence") or 0) >= 0.60,
    "conf>=0.70": lambda p: (p.get("entry_confidence") or 0) >= 0.70,
    "score>=4": lambda p: (p.get("entry_score") or 0) >= 4,
    "score>=5": lambda p: (p.get("entry_score") or 0) >= 5,
    "std<=3": lambda p: p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 3.0,
    "std<=5": lambda p: p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 5.0,
    "gap>=2": lambda p: (p.get("weather_nearest_gap") or 0) >= 2.0,
    "gap>=3": lambda p: (p.get("weather_nearest_gap") or 0) >= 3.0,
    "outside_brk": lambda p: p.get("weather_inside_bracket") == False,
    "edge+conf": lambda p: (p.get("entry_edge") or 0) >= 0.10 and (p.get("entry_confidence") or 0) >= 0.60,
    "edge+std": lambda p: (p.get("entry_edge") or 0) >= 0.10 and p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 4.0,
    "edge+gap": lambda p: (p.get("entry_edge") or 0) >= 0.10 and (p.get("weather_nearest_gap") or 0) >= 2.0,
    "premium": lambda p: (p.get("entry_edge") or 0) >= 0.10 and (p.get("entry_confidence") or 0) >= 0.60 and p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 6.0,
    "conservative": lambda p: (p.get("entry_edge") or 0) >= 0.15 and (p.get("entry_confidence") or 0) >= 0.70 and (p.get("weather_nearest_gap") or 0) >= 2.0,
    "both_sides": lambda p: (p.get("entry_edge") or 0) >= 0.10 and (p.get("entry_confidence") or 0) >= 0.55 and p.get("weather_ensemble_std") is not None and p.get("weather_ensemble_std") <= 5.0,
    "nws_agree+conf": lambda p: p.get("weather_forecast_nws_disagree") is not None and p.get("weather_forecast_nws_disagree") <= 3.0 and (p.get("entry_confidence") or 0) >= 0.60,
    "40-60c_entry": lambda p: get_entry_price(p) is not None and 40 <= get_entry_price(p) <= 60,
    "60-90c_entry": lambda p: get_entry_price(p) is not None and 60 <= get_entry_price(p) <= 90,
    "NO_only": lambda p: p.get("side") == "NO",
    "YES_only": lambda p: p.get("side") == "YES",
    "NO_60-90c": lambda p: p.get("side") == "NO" and get_entry_price(p) is not None and 60 <= get_entry_price(p) <= 90,
    "NO_outside_edge": lambda p: p.get("side") == "NO" and p.get("weather_inside_bracket") == False and (p.get("entry_edge") or 0) >= 0.10,
}

exit_strats = {
    "SETTLE": lambda p: (get_settlement_pnl(p), "settle"),
    "SL_10": lambda p: simulate_exit(p, "SL_10"),
    "SL_15": lambda p: simulate_exit(p, "SL_15"),
    "SL_20": lambda p: simulate_exit(p, "SL_20"),
    "SL_25": lambda p: simulate_exit(p, "SL_25"),
    "TP_10+SL_10": lambda p: simulate_first_of(p, ["TP_10", "SL_10"]),
    "TP_15+SL_10": lambda p: simulate_first_of(p, ["TP_15", "SL_10"]),
    "TP_15+SL_15": lambda p: simulate_first_of(p, ["TP_15", "SL_15"]),
    "TP_20+SL_15": lambda p: simulate_first_of(p, ["TP_20", "SL_15"]),
    "TP_25+SL_15": lambda p: simulate_first_of(p, ["TP_25", "SL_15"]),
    "TP_25+SL_20": lambda p: simulate_first_of(p, ["TP_25", "SL_20"]),
    "TP_30+SL_20": lambda p: simulate_first_of(p, ["TP_30", "SL_20"]),
    "TP_50+SL_25": lambda p: simulate_first_of(p, ["TP_50", "SL_25"]),
    "TP_10+SL_20": lambda p: simulate_first_of(p, ["TP_10", "SL_20"]),
    "time_60m": lambda p: simulate_exit(p, "time_60m"),
    "time_120m": lambda p: simulate_exit(p, "time_120m"),
    "time_240m": lambda p: simulate_exit(p, "time_240m"),
    "trail_10_8": lambda p: simulate_exit(p, "trail_10_8"),
    "trail_5_5": lambda p: simulate_exit(p, "trail_5_5"),
    "weather_93c": lambda p: simulate_exit(p, "weather_93c"),
}

combo_results = []
for fname, filt in compound_filters.items():
    filtered = [p for p in usable if filt(p)]
    if len(filtered) < 3: continue
    for ename, exit_fn in exit_strats.items():
        pnls = []
        for p in filtered:
            pnl, _ = exit_fn(p)
            if pnl is not None:
                pnls.append(pnl)
        if not pnls: continue
        total = sum(pnls)
        wins_list = [x for x in pnls if x > 0]
        losses_list = [x for x in pnls if x <= 0]
        wr = 100 * len(wins_list) / len(pnls)
        pf = sum(wins_list) / abs(sum(losses_list)) if losses_list and sum(losses_list) != 0 else 999
        yes_c = sum(1 for p in filtered if p.get("side") == "YES")
        no_c = sum(1 for p in filtered if p.get("side") == "NO")
        combo_results.append({
            "filter": fname, "exit": ename, "n": len(pnls), "pnl": total,
            "wr": wr, "pf": pf, "yes_n": yes_c, "no_n": no_c
        })

combo_results.sort(key=lambda x: x["pnl"], reverse=True)
print(f"\n{'Rank':>4s} {'Filter':25s} {'Exit':20s} {'N':>4s} {'P&L':>8s} {'WR':>6s} {'PF':>6s} {'Y/N':>7s}")
print("-" * 90)
for i, r in enumerate(combo_results[:50]):
    print(f"{i+1:4d} {r['filter']:25s} {r['exit']:20s} {r['n']:4d} {r['pnl']:+8.2f} {r['wr']:5.1f}% {r['pf']:6.2f} {r['yes_n']}/{r['no_n']}")

# 6B: Top by profit factor
print("\n--- 6B: Top 20 by Profit Factor (N>=5, PF>1.0) ---")
pf_combos = [r for r in combo_results if r["n"] >= 5 and r["pf"] > 1.0 and r["pf"] < 100]
pf_combos.sort(key=lambda x: x["pf"], reverse=True)
for i, r in enumerate(pf_combos[:20]):
    print(f"  {i+1:2d}. [{r['filter']}]+[{r['exit']}] N={r['n']}, PF={r['pf']:.2f}, ${r['pnl']:+.2f}, WR={r['wr']:.1f}%")

# 6C: Both-sides analysis
print("\n--- 6C: Both-Sides Strategy Viability ---")
print("Testing: which filters produce P&L > 0 on BOTH YES and NO?")
print(f"\n{'Filter':25s} {'Y_N':>4s} {'Y_PnL':>8s} {'Y_WR':>6s} {'N_N':>4s} {'N_PnL':>8s} {'N_WR':>6s} {'Total':>8s}")
print("-" * 80)

for fname, filt in compound_filters.items():
    filtered = [p for p in usable if filt(p)]
    yes_t = [p for p in filtered if p.get("side") == "YES"]
    no_t = [p for p in filtered if p.get("side") == "NO"]
    
    yes_pnls = [get_settlement_pnl(p) for p in yes_t if get_settlement_pnl(p) is not None]
    no_pnls = [get_settlement_pnl(p) for p in no_t if get_settlement_pnl(p) is not None]
    
    if not yes_pnls or not no_pnls: continue
    
    yt = sum(yes_pnls)
    nt = sum(no_pnls)
    ywr = 100 * sum(1 for x in yes_pnls if x > 0) / len(yes_pnls)
    nwr = 100 * sum(1 for x in no_pnls if x > 0) / len(no_pnls)
    total = yt + nt
    marker = " *** BOTH +" if yt > 0 and nt > 0 else ""
    print(f"{fname:25s} {len(yes_pnls):4d} {yt:+8.2f} {ywr:5.1f}% {len(no_pnls):4d} {nt:+8.2f} {nwr:5.1f}% {total:+8.2f}{marker}")

# 6D: Per-side optimized exits
print("\n--- 6D: Per-Side Exit Optimization ---")
print("For promising filters, find the best exit for each side separately:")

for fname in ["edge+conf", "premium", "both_sides", "edge>=0.15", "gap>=2", "std<=3", "score>=4"]:
    filt = compound_filters.get(fname)
    if not filt: continue
    filtered = [p for p in usable if filt(p)]
    yes_t = [p for p in filtered if p.get("side") == "YES"]
    no_t = [p for p in filtered if p.get("side") == "NO"]
    
    if len(yes_t) < 2 or len(no_t) < 2: continue
    
    best_yes = None
    best_no = None
    
    for ename, exit_fn in exit_strats.items():
        for side_trades, side_label in [(yes_t, "YES"), (no_t, "NO")]:
            pnls = []
            for p in side_trades:
                pnl, _ = exit_fn(p)
                if pnl is not None:
                    pnls.append(pnl)
            if not pnls: continue
            total = sum(pnls)
            wins = sum(1 for x in pnls if x > 0)
            wr = 100 * wins / len(pnls)
            
            if side_label == "YES":
                if best_yes is None or total > best_yes["pnl"]:
                    best_yes = {"exit": ename, "pnl": total, "wr": wr, "n": len(pnls)}
            else:
                if best_no is None or total > best_no["pnl"]:
                    best_no = {"exit": ename, "pnl": total, "wr": wr, "n": len(pnls)}
    
    if best_yes and best_no:
        combined = best_yes["pnl"] + best_no["pnl"]
        print(f"\n  Filter: {fname} ({len(filtered)} trades)")
        print(f"    YES best: [{best_yes['exit']}] {best_yes['n']} trades, ${best_yes['pnl']:+.2f}, WR={best_yes['wr']:.0f}%")
        print(f"    NO  best: [{best_no['exit']}] {best_no['n']} trades, ${best_no['pnl']:+.2f}, WR={best_no['wr']:.0f}%")
        print(f"    Combined: ${combined:+.2f}")

# ================================================================================
print("\n" + "=" * 80)
print("FINAL SUMMARY")
print("=" * 80)

print(f"""
DATA: 199 weather shadow trades (101 resolved, 98 open)
      Spanning {sorted(set((p.get("opened_at") or "")[:10] for p in all_trades if p.get("opened_at")))[0]} to {sorted(set((p.get("opened_at") or "")[:10] for p in all_trades if p.get("opened_at")))[-1]}
      Cities: CHI, MIA, NY, AUS
      All high-temp markets (KXHIGH) - no low-temp or snow data yet

BASELINE: Settlement hold = ${settle_total:.2f} total, {100*settle_wins/len(usable):.1f}% WR
  YES side: {sum(1 for p in usable if p.get("side")=="YES")} trades, ${sum(get_settlement_pnl(p) for p in usable if p.get("side")=="YES" and get_settlement_pnl(p) is not None):.2f}
  NO side:  {sum(1 for p in usable if p.get("side")=="NO")} trades, ${sum(get_settlement_pnl(p) for p in usable if p.get("side")=="NO" and get_settlement_pnl(p) is not None):.2f}
""")

print("=" * 80)
print("END OF ANALYSIS")
print("=" * 80)
