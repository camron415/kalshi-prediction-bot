#!/usr/bin/env python3
"""
Multi-question analysis:
1. Time-of-day bucketed performance — do different hours need different strategies?
2. SL tier granularity — 10c tiers vs 5c tiers vs 2c tiers, what's optimal?
3. Combined impact of all proposed changes together
"""
import json, os, re, sys
from datetime import datetime, timezone
from collections import defaultdict

for path in ["data/shadow_positions.json", "/root/kalshi-bot/data/shadow_positions.json"]:
    if os.path.exists(path):
        with open(path) as f:
            data = json.load(f)
        break
else:
    print("ERROR: not found"); sys.exit(1)

resolved = data["resolved"]
live_start = "2026-03-05"

def parse_iso(s):
    if not s: return None
    s = s.replace("Z", "+00:00")
    s = re.sub(r'(\.\d{6})\d+', r'\1', s)
    try: return datetime.fromisoformat(s)
    except: return None

trades = []
for r in resolved:
    side = r.get("side", "").upper()
    ep = r.get("entry_price", 0) or r.get("entry_market_price", 0) or 0
    hwm = r.get("high_water_mark") or 0
    lwm = r.get("low_water_mark") or 0
    spnl = r.get("settlement_pnl") or 0
    updates = r.get("price_update_count", 0) or 0
    status = r.get("status", "")
    ticker = r.get("ticker", "")
    opened = r.get("opened_at", "")
    
    if side != "YES": continue
    if not (0.50 <= ep <= 0.97): continue
    if updates < 3: continue
    if status not in ("settled", "expired", "resolved"): continue
    if hwm <= 0: continue
    
    dt = parse_iso(opened)
    if not dt: continue
    date_str = dt.strftime("%Y-%m-%d")
    hour = dt.hour  # UTC hour
    
    # Determine market type from ticker
    parts = ticker.split('-')
    market_time = "daily"
    if len(parts) >= 2:
        seg = parts[1]
        if 'H' in seg[5:]:
            market_time = "hourly"
    
    trades.append({
        "ticker": ticker,
        "entry": ep,
        "entry_cents": int(ep * 100),
        "hwm": hwm,
        "lwm": lwm,
        "settlement_pnl": spnl,
        "won": spnl > 0,
        "date": date_str,
        "hour": hour,
        "market_time": market_time,
    })

all_trades = trades
live_trades = [t for t in trades if t["date"] >= live_start]

# ══════════════════════════════════════════════════════════════════
print("=" * 90)
print("SECTION 1: TIME-OF-DAY PERFORMANCE ANALYSIS")
print("  Do different hours need different strategies?")
print("=" * 90)

for label, dataset in [("ALL TIME", all_trades), ("LIVE PERIOD", live_trades)]:
    n = len(dataset)
    if n < 50: continue
    hold_pnl = sum(t["settlement_pnl"] for t in dataset)
    
    print(f"\n{'─' * 80}")
    print(f"  {label}: {n} trades | Hold: ${hold_pnl:.2f}")
    print(f"{'─' * 80}")
    
    # Group by UTC hour
    hour_stats = defaultdict(lambda: {"n": 0, "pnl": 0.0, "wins": 0})
    for t in dataset:
        h = hour_stats[t["hour"]]
        h["n"] += 1
        h["pnl"] += t["settlement_pnl"]
        h["wins"] += 1 if t["won"] else 0
    
    print(f"\n  {'Hour(UTC)':>9s} | {'Trades':>6s} | {'PnL':>9s} | {'WR':>6s} | {'Avg':>8s} | Note")
    print(f"  " + "-" * 70)
    
    for h in range(24):
        s = hour_stats[h]
        if s["n"] == 0: continue
        wr = 100 * s["wins"] / s["n"]
        avg = s["pnl"] / s["n"] * 100
        note = ""
        if wr < 70 and s["n"] >= 20: note = "LOW WR"
        elif wr > 88 and s["n"] >= 20: note = "HIGH WR"
        if avg < 0 and s["n"] >= 20: note += " NEGATIVE"
        if avg > 10 and s["n"] >= 20: note += " STRONG"
        # Convert to ET (UTC-4 for EDT, UTC-5 for EST, approximate -4)
        et_hour = (h - 4) % 24
        print(f"  {h:02d}:00 UTC ({et_hour:02d} ET) | {s['n']:>6d} | ${s['pnl']:>7.2f} | {wr:>5.1f}% | {avg:>+6.2f}c | {note}")
    
    # Group by time blocks (more actionable than individual hours)
    blocks = [
        ("Asia session (00-08 UTC / 20-04 ET)", range(0, 8)),
        ("Europe open (08-13 UTC / 04-09 ET)", range(8, 13)),
        ("US market hours (13-21 UTC / 09-17 ET)", range(13, 21)),
        ("US evening (21-00 UTC / 17-20 ET)", range(21, 24)),
    ]
    
    print(f"\n  Time blocks:")
    for block_name, hours in blocks:
        bt = [t for t in dataset if t["hour"] in hours]
        if not bt: continue
        bp = sum(t["settlement_pnl"] for t in bt)
        bw = sum(1 for t in bt if t["won"])
        bwr = 100 * bw / len(bt)
        bavg = bp / len(bt) * 100
        print(f"    {block_name:<50s}: {len(bt):>4d} trades, ${bp:>7.2f}, WR {bwr:.1f}%, avg {bavg:+.2f}c")
    
    # Test: what if we used different SL per time block?
    print(f"\n  Best SL floor per time block:")
    for block_name, hours in blocks:
        bt = [t for t in dataset if t["hour"] in hours]
        if len(bt) < 30: continue
        bhold = sum(t["settlement_pnl"] for t in bt)
        
        best_floor = None
        best_delta = 0
        for floor in [0.10, 0.15, 0.20, 0.25, 0.30, 0.35]:
            fp = 0
            for t in bt:
                if t["lwm"] <= floor and t["entry"] > floor:
                    fp += floor - t["entry"]
                else:
                    fp += t["settlement_pnl"]
            d = fp - bhold
            if d > best_delta:
                best_delta = d
                best_floor = floor
        
        if best_floor:
            print(f"    {block_name:<50s}: Floor {best_floor*100:.0f}c → +${best_delta:.2f}")
        else:
            print(f"    {block_name:<50s}: Hold (no SL helps)")

    # Daily vs hourly by time
    print(f"\n  Daily vs Hourly markets:")
    for mt in ["daily", "hourly"]:
        sub = [t for t in dataset if t["market_time"] == mt]
        if not sub: continue
        sp = sum(t["settlement_pnl"] for t in sub)
        sw = sum(1 for t in sub if t["won"])
        swr = 100 * sw / len(sub)
        savg = sp / len(sub) * 100
        print(f"    {mt.title():>8s}: {len(sub)} trades, ${sp:.2f}, WR {swr:.1f}%, avg {savg:+.2f}c")

# ══════════════════════════════════════════════════════════════════
print(f"\n\n{'=' * 90}")
print("SECTION 2: SL TIER GRANULARITY — 10c vs 5c vs 2c TIERS")
print("  Testing what bucket width maximizes PnL")
print("=" * 90)

def run_tiered_sl(dataset, tiers, label):
    """Run tiered SL where tiers is a list of (lo_cents, hi_cents, best_sl_type, best_sl_val)"""
    n = len(dataset)
    hold_pnl = sum(t["settlement_pnl"] for t in dataset)
    
    # For each tier, find the optimal SL from a wide sweep
    sl_options = [
        ("hold", None, None),
    ]
    for f in [0.05, 0.10, 0.12, 0.15, 0.18, 0.20, 0.22, 0.25, 0.28, 0.30, 0.35, 0.40]:
        sl_options.append((f"floor_{f*100:.0f}c", "floor", f))
    for p in [0.05, 0.08, 0.10, 0.15, 0.20, 0.25, 0.30, 0.40, 0.50]:
        sl_options.append((f"sl_{p*100:.0f}%", "pct", p))
    for a in [0.03, 0.05, 0.07, 0.10, 0.15, 0.20]:
        sl_options.append((f"maxloss_{a*100:.0f}c", "abs_loss", a))
    
    tier_results = []
    total_optimized = 0
    total_hold = 0
    
    for lo, hi in tiers:
        bt = [t for t in dataset if lo <= t["entry_cents"] <= hi]
        if len(bt) < 5:
            total_hold += sum(t["settlement_pnl"] for t in bt)
            total_optimized += sum(t["settlement_pnl"] for t in bt)
            continue
        
        bhold = sum(t["settlement_pnl"] for t in bt)
        bwins = sum(1 for t in bt if t["won"])
        total_hold += bhold
        
        best_name = "hold"
        best_pnl = bhold
        
        for name, typ, val in sl_options:
            pnl = 0
            for t in bt:
                if typ == "floor":
                    if t["lwm"] <= val and t["entry"] > val:
                        pnl += val - t["entry"]
                    else:
                        pnl += t["settlement_pnl"]
                elif typ == "pct":
                    sp = t["entry"] * (1 - val)
                    if t["lwm"] <= sp:
                        pnl += sp - t["entry"]
                    else:
                        pnl += t["settlement_pnl"]
                elif typ == "abs_loss":
                    sp = t["entry"] - val
                    if sp > 0 and t["lwm"] <= sp:
                        pnl += sp - t["entry"]
                    else:
                        pnl += t["settlement_pnl"]
                else:
                    pnl += t["settlement_pnl"]
            
            if pnl > best_pnl:
                best_pnl = pnl
                best_name = name
        
        total_optimized += best_pnl
        tier_results.append((lo, hi, len(bt), bhold, best_pnl, best_name))
    
    delta = total_optimized - total_hold
    return total_hold, total_optimized, delta, tier_results

for data_label, dataset in [("ALL TIME", all_trades), ("LIVE PERIOD", live_trades)]:
    n = len(dataset)
    hold_pnl = sum(t["settlement_pnl"] for t in dataset)
    
    print(f"\n{'─' * 80}")
    print(f"  {data_label}: {n} trades | Hold: ${hold_pnl:.2f}")
    print(f"{'─' * 80}")
    
    # Define tier configurations
    configs = [
        ("Single (no tiers)", [(50, 97)]),
        ("10c tiers", [(50, 59), (60, 69), (70, 79), (80, 89), (90, 97)]),
        ("5c tiers", [(50, 54), (55, 59), (60, 64), (65, 69), (70, 74), (75, 79), (80, 84), (85, 89), (90, 94), (95, 97)]),
        ("3c tiers", [(50, 52), (53, 55), (56, 58), (59, 61), (62, 64), (65, 67), (68, 70), (71, 73), (74, 76), (77, 79), (80, 82), (83, 85), (86, 88), (89, 91), (92, 94), (95, 97)]),
    ]
    
    print(f"\n  {'Config':<20s} | {'Hold':>9s} | {'Optimized':>10s} | {'Delta':>9s} | {'c/trade':>8s} | Overfitting?")
    print(f"  " + "-" * 85)
    
    for config_name, tiers in configs:
        th, to, delta, results = run_tiered_sl(dataset, tiers, config_name)
        avg_delta = delta / n * 100
        # Overfitting risk: more tiers on same data = higher risk
        n_tiers = len(tiers)
        min_per_tier = min(len([t for t in dataset if lo <= t["entry_cents"] <= hi]) for lo, hi in tiers)
        overfit = "LOW" if min_per_tier > 100 else ("MEDIUM" if min_per_tier > 30 else "HIGH")
        print(f"  {config_name:<20s} | ${th:>7.2f} | ${to:>8.2f} | ${delta:>+7.2f} | {avg_delta:>+6.2f}c | {overfit} (min {min_per_tier}/tier)")
    
    # Show detailed results for best config
    print(f"\n  Detailed 10c tier results:")
    _, _, _, results = run_tiered_sl(dataset, [(50, 59), (60, 69), (70, 79), (80, 89), (90, 97)], "10c")
    for lo, hi, cnt, bh, bp, bn in results:
        delta = bp - bh
        bwr = sum(1 for t in dataset if lo <= t["entry_cents"] <= hi and t["won"]) / cnt * 100 if cnt else 0
        print(f"    {lo}-{hi}c: {cnt:>4d} trades, WR {bwr:.0f}% | Hold ${bh:.2f} → {bn} ${bp:.2f} (${delta:+.2f})")
    
    print(f"\n  Detailed 5c tier results:")
    _, _, _, results = run_tiered_sl(dataset, [(50, 54), (55, 59), (60, 64), (65, 69), (70, 74), (75, 79), (80, 84), (85, 89), (90, 94), (95, 97)], "5c")
    for lo, hi, cnt, bh, bp, bn in results:
        delta = bp - bh
        bwr = sum(1 for t in dataset if lo <= t["entry_cents"] <= hi and t["won"]) / cnt * 100 if cnt else 0
        print(f"    {lo}-{hi}c: {cnt:>4d} trades, WR {bwr:.0f}% | Hold ${bh:.2f} → {bn} ${bp:.2f} (${delta:+.2f})")

# ══════════════════════════════════════════════════════════════════
print(f"\n\n{'=' * 90}")
print("SECTION 3: CROSS-VALIDATION — DO OPTIMIZED TIERS HOLD UP?")
print("  Split data in half: optimize on first half, test on second half")
print("=" * 90)

for data_label, dataset in [("ALL TIME", all_trades), ("LIVE PERIOD", live_trades)]:
    if len(dataset) < 100: continue
    
    # Sort by date, split in half
    sorted_trades = sorted(dataset, key=lambda t: t["date"])
    mid = len(sorted_trades) // 2
    train = sorted_trades[:mid]
    test = sorted_trades[mid:]
    
    print(f"\n  {data_label}: Train={len(train)}, Test={len(test)}")
    
    for config_name, tiers in [("10c tiers", [(50, 59), (60, 69), (70, 79), (80, 89), (90, 97)]),
                                ("5c tiers", [(50, 54), (55, 59), (60, 64), (65, 69), (70, 74), (75, 79), (80, 84), (85, 89), (90, 94), (95, 97)])]:
        
        # Optimize on train
        sl_options = [("hold", None, None)]
        for f in [0.10, 0.15, 0.20, 0.25, 0.30, 0.35]:
            sl_options.append((f"floor_{f*100:.0f}c", "floor", f))
        for p in [0.10, 0.20, 0.30, 0.40, 0.50]:
            sl_options.append((f"sl_{p*100:.0f}%", "pct", p))
        for a in [0.05, 0.10, 0.15, 0.20]:
            sl_options.append((f"maxloss_{a*100:.0f}c", "abs_loss", a))
        
        # Find best strategy per tier on TRAIN set
        tier_strategies = {}
        for lo, hi in tiers:
            bt = [t for t in train if lo <= t["entry_cents"] <= hi]
            if len(bt) < 5:
                tier_strategies[(lo, hi)] = ("hold", None, None)
                continue
            
            bhold = sum(t["settlement_pnl"] for t in bt)
            best = ("hold", None, None)
            best_pnl = bhold
            
            for name, typ, val in sl_options:
                pnl = 0
                for t in bt:
                    if typ == "floor":
                        if t["lwm"] <= val and t["entry"] > val:
                            pnl += val - t["entry"]
                        else:
                            pnl += t["settlement_pnl"]
                    elif typ == "pct":
                        sp = t["entry"] * (1 - val)
                        if t["lwm"] <= sp:
                            pnl += sp - t["entry"]
                        else:
                            pnl += t["settlement_pnl"]
                    elif typ == "abs_loss":
                        sp = t["entry"] - val
                        if sp > 0 and t["lwm"] <= sp:
                            pnl += sp - t["entry"]
                        else:
                            pnl += t["settlement_pnl"]
                    else:
                        pnl += t["settlement_pnl"]
                if pnl > best_pnl:
                    best_pnl = pnl
                    best = (name, typ, val)
            
            tier_strategies[(lo, hi)] = best
        
        # Apply train-optimized strategies to TEST set
        test_hold = 0
        test_optimized = 0
        for lo, hi in tiers:
            bt = [t for t in test if lo <= t["entry_cents"] <= hi]
            if not bt: continue
            
            bhold = sum(t["settlement_pnl"] for t in bt)
            test_hold += bhold
            
            name, typ, val = tier_strategies[(lo, hi)]
            pnl = 0
            for t in bt:
                if typ == "floor":
                    if t["lwm"] <= val and t["entry"] > val:
                        pnl += val - t["entry"]
                    else:
                        pnl += t["settlement_pnl"]
                elif typ == "pct":
                    sp = t["entry"] * (1 - val)
                    if t["lwm"] <= sp:
                        pnl += sp - t["entry"]
                    else:
                        pnl += t["settlement_pnl"]
                elif typ == "abs_loss":
                    sp = t["entry"] - val
                    if sp > 0 and t["lwm"] <= sp:
                        pnl += sp - t["entry"]
                    else:
                        pnl += t["settlement_pnl"]
                else:
                    pnl += t["settlement_pnl"]
            test_optimized += pnl
        
        train_hold_total, train_opt_total, train_delta, _ = run_tiered_sl(train, tiers, "train")
        test_delta = test_optimized - test_hold
        
        print(f"    {config_name}: Train ${train_delta:+.2f} → Test ${test_delta:+.2f} {'✓ HOLDS' if test_delta > 0 else '✗ OVERFIT'}")

# ══════════════════════════════════════════════════════════════════
print(f"\n\n{'=' * 90}")
print("SECTION 4: COMBINED IMPACT PROJECTION")
print("  What happens when ALL proposed changes stack together?")
print("=" * 90)

for data_label, dataset in [("ALL TIME", all_trades), ("LIVE PERIOD", live_trades)]:
    n = len(dataset)
    hold_pnl = sum(t["settlement_pnl"] for t in dataset)
    
    print(f"\n  {data_label}: {n} trades, Hold: ${hold_pnl:.2f}")
    
    # Apply the combined strategy:
    # - 50-59c entries: max_loss_5c maker SL
    # - 60-69c entries: floor 15c maker SL
    # - 70-79c entries: floor 15c maker SL  
    # - 80-89c entries: floor 30c maker SL
    # - 90-97c entries: NO SL (hold to settlement)
    # All maker = zero fee
    
    combined_pnl = 0
    combined_triggered = 0
    tier_detail = defaultdict(lambda: {"n": 0, "hold": 0, "opt": 0, "trig": 0})
    
    for t in dataset:
        ec = t["entry_cents"]
        td = None
        
        if 90 <= ec <= 97:
            td = tier_detail["90-97"]
            td["n"] += 1
            td["hold"] += t["settlement_pnl"]
            combined_pnl += t["settlement_pnl"]
            td["opt"] += t["settlement_pnl"]
        elif 80 <= ec <= 89:
            td = tier_detail["80-89"]
            td["n"] += 1
            td["hold"] += t["settlement_pnl"]
            if t["lwm"] <= 0.30 and t["entry"] > 0.30:
                combined_triggered += 1
                td["trig"] += 1
                combined_pnl += 0.30 - t["entry"]
                td["opt"] += 0.30 - t["entry"]
            else:
                combined_pnl += t["settlement_pnl"]
                td["opt"] += t["settlement_pnl"]
        elif 70 <= ec <= 79:
            td = tier_detail["70-79"]
            td["n"] += 1
            td["hold"] += t["settlement_pnl"]
            if t["lwm"] <= 0.15 and t["entry"] > 0.15:
                combined_triggered += 1
                td["trig"] += 1
                combined_pnl += 0.15 - t["entry"]
                td["opt"] += 0.15 - t["entry"]
            else:
                combined_pnl += t["settlement_pnl"]
                td["opt"] += t["settlement_pnl"]
        elif 60 <= ec <= 69:
            td = tier_detail["60-69"]
            td["n"] += 1
            td["hold"] += t["settlement_pnl"]
            if t["lwm"] <= 0.15 and t["entry"] > 0.15:
                combined_triggered += 1
                td["trig"] += 1
                combined_pnl += 0.15 - t["entry"]
                td["opt"] += 0.15 - t["entry"]
            else:
                combined_pnl += t["settlement_pnl"]
                td["opt"] += t["settlement_pnl"]
        elif 50 <= ec <= 59:
            td = tier_detail["50-59"]
            td["n"] += 1
            td["hold"] += t["settlement_pnl"]
            max_loss = 0.05
            sl_price = t["entry"] - max_loss
            if sl_price > 0 and t["lwm"] <= sl_price:
                combined_triggered += 1
                td["trig"] += 1
                combined_pnl += sl_price - t["entry"]
                td["opt"] += sl_price - t["entry"]
            else:
                combined_pnl += t["settlement_pnl"]
                td["opt"] += t["settlement_pnl"]
    
    delta = combined_pnl - hold_pnl
    print(f"    Combined tiered maker SL: ${combined_pnl:.2f} (${delta:+.2f} vs hold, {combined_triggered} SL triggered)")
    print(f"    Per-trade improvement: {delta/n*100:.2f}c")
    print(f"\n    Tier breakdown:")
    for tier in ["50-59", "60-69", "70-79", "80-89", "90-97"]:
        td = tier_detail[tier]
        if td["n"] == 0: continue
        d = td["opt"] - td["hold"]
        print(f"      {tier}c: {td['n']} trades, Hold ${td['hold']:.2f} → ${td['opt']:.2f} (${d:+.2f}, {td['trig']} SL)")
    
    # Add estimated stale cancel improvement (conservative: 50 more fills at avg pnl)
    avg_pnl_per_trade = hold_pnl / n
    extra_fills_conservative = 50
    extra_fills_moderate = 100
    stale_gain_c = extra_fills_conservative * avg_pnl_per_trade
    stale_gain_m = extra_fills_moderate * avg_pnl_per_trade
    
    print(f"\n    + Stale cancel fix (conservative, +50 fills): ${stale_gain_c:+.2f}")
    print(f"    + Stale cancel fix (moderate, +100 fills):     ${stale_gain_m:+.2f}")
    print(f"    TOTAL PROJECTED (SL + stale conservative):     ${delta + stale_gain_c:+.2f}")
    print(f"    TOTAL PROJECTED (SL + stale moderate):         ${delta + stale_gain_m:+.2f}")
