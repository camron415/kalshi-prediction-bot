#!/usr/bin/env python3
"""
Targeted analysis:
1. 25c price floor SL vs current 99% ESL vs various ESL levels
2. Entry-price bucketed strategy impact (how much does per-bucket tuning gain?)
3. Maker SL placement simulation (what if SL is a resting maker sell?)
"""
import json, os, re, sys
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

from datetime import datetime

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
    date_str = dt.strftime("%Y-%m-%d") if dt else "unknown"
    
    # Classify market type
    parts = ticker.split('-')
    mtype = "other"
    if len(parts) >= 3:
        last = parts[-1]
        if last.startswith('B') and len(last) > 1 and last[1:2].isdigit():
            mtype = "bucket"
        elif last.startswith('T') and len(last) > 1 and last[1:2].isdigit():
            mtype = "threshold"
    
    trades.append({
        "ticker": ticker,
        "entry": ep,
        "entry_cents": int(ep * 100),
        "hwm": hwm,
        "lwm": lwm,
        "settlement_pnl": spnl,
        "won": spnl > 0,
        "date": date_str,
        "mtype": mtype,
    })

all_trades = trades
live_trades = [t for t in trades if t["date"] >= live_start]

# ══════════════════════════════════════════════════════════════════
print("=" * 90)
print("SECTION 1: 25c FLOOR SL vs ESL LEVELS vs HOLD")
print("  Current config: ESL=99% (effectively hold to settlement)")
print("  Question: Is a 25c floor better than just wide ESL?")
print("=" * 90)

for label, dataset in [("ALL TIME", all_trades), ("LIVE PERIOD", live_trades)]:
    n = len(dataset)
    hold_pnl = sum(t["settlement_pnl"] for t in dataset)
    hold_wins = sum(1 for t in dataset if t["won"])
    
    print(f"\n{'─' * 80}")
    print(f"  {label}: {n} trades | Hold PnL: ${hold_pnl:.2f} | WR: {100*hold_wins/n:.1f}%")
    print(f"{'─' * 80}")
    
    strategies = []
    
    # Strategy: HOLD (current - 99% ESL is basically hold)
    strategies.append(("HOLD (current 99% ESL)", hold_pnl, hold_wins, n, 0))
    
    # Strategy: Various ESL levels (percentage)
    for esl_pct in [0.25, 0.30, 0.35, 0.40, 0.50, 0.60, 0.70, 0.80, 0.90, 0.95]:
        pnl = 0
        wins = 0
        triggered = 0
        for t in dataset:
            esl_price = t["entry"] * (1 - esl_pct)
            if t["lwm"] <= esl_price:
                triggered += 1
                pnl += esl_price - t["entry"]  # loss capped at ESL
            else:
                pnl += t["settlement_pnl"]
                if t["won"]: wins += 1
        strategies.append((f"ESL {esl_pct*100:.0f}%", pnl, wins, n, triggered))
    
    # Strategy: Absolute price floors
    for floor in [0.10, 0.15, 0.20, 0.25, 0.30]:
        pnl = 0
        wins = 0
        triggered = 0
        for t in dataset:
            if t["lwm"] <= floor and t["entry"] > floor:
                triggered += 1
                pnl += floor - t["entry"]
            else:
                pnl += t["settlement_pnl"]
                if t["won"]: wins += 1
        strategies.append((f"FLOOR {floor*100:.0f}c", pnl, wins, n, triggered))
    
    # Strategy: 25c floor + exempt 90c+ entries
    pnl = 0
    wins = 0
    triggered = 0
    for t in dataset:
        if t["entry_cents"] >= 90:
            # No SL for 90c+ entries
            pnl += t["settlement_pnl"]
            if t["won"]: wins += 1
        elif t["lwm"] <= 0.25 and t["entry"] > 0.25:
            triggered += 1
            pnl += 0.25 - t["entry"]
        else:
            pnl += t["settlement_pnl"]
            if t["won"]: wins += 1
    strategies.append(("FLOOR 25c + NO SL ≥90c", pnl, wins, n, triggered))
    
    # Strategy: 28c maker sell (slightly higher floor for maker)
    for mk_floor in [0.28, 0.30]:
        pnl = 0
        wins = 0
        triggered = 0
        for t in dataset:
            if t["entry_cents"] >= 90:
                pnl += t["settlement_pnl"]
                if t["won"]: wins += 1
            elif t["lwm"] <= mk_floor and t["entry"] > mk_floor:
                triggered += 1
                pnl += mk_floor - t["entry"]  # maker = exact price, no fee
            else:
                pnl += t["settlement_pnl"]
                if t["won"]: wins += 1
        strategies.append((f"MAKER {mk_floor*100:.0f}c + NO SL ≥90c", pnl, wins, n, triggered))
    
    # Strategy: Tiered - 45c maker for 50-60c entries, 25c floor for rest, no SL 90c+
    pnl = 0
    wins = 0
    triggered = 0
    for t in dataset:
        if t["entry_cents"] >= 90:
            pnl += t["settlement_pnl"]
            if t["won"]: wins += 1
        elif 50 <= t["entry_cents"] <= 60:
            # Tighter SL for cheap entries
            sl_price = t["entry"] - 0.10  # 10c max loss
            if t["lwm"] <= sl_price:
                triggered += 1
                pnl += sl_price - t["entry"]
            else:
                pnl += t["settlement_pnl"]
                if t["won"]: wins += 1
        elif t["lwm"] <= 0.25 and t["entry"] > 0.25:
            triggered += 1
            pnl += 0.25 - t["entry"]
        else:
            pnl += t["settlement_pnl"]
            if t["won"]: wins += 1
    strategies.append(("TIERED: 10c@50-60 + 25c@rest + noSL@90+", pnl, wins, n, triggered))
    
    print(f"\n  {'Strategy':<42s} | {'PnL':>9s} | {'Delta':>9s} | {'Trig':>5s} | {'c/trade':>8s}")
    print(f"  " + "-" * 85)
    for name, pnl, w, total, trig in strategies:
        delta = pnl - hold_pnl
        avg = pnl / total * 100
        marker = " <<<" if delta > 2 else (" !!!" if delta < -5 else "")
        print(f"  {name:<42s} | ${pnl:>7.2f} | ${delta:>+7.2f} | {trig:>5d} | {avg:>+6.2f}c{marker}")

# ══════════════════════════════════════════════════════════════════
print(f"\n\n{'=' * 90}")
print("SECTION 2: ENTRY-PRICE BUCKETED STRATEGY — HOW MUCH DOES TUNING GAIN?")
print("  If we use different SL/TP per entry bucket, what's the total uplift?")
print("=" * 90)

for label, dataset in [("ALL TIME", all_trades), ("LIVE PERIOD", live_trades)]:
    n = len(dataset)
    hold_pnl = sum(t["settlement_pnl"] for t in dataset)
    
    print(f"\n{'─' * 80}")
    print(f"  {label}: {n} trades | Hold: ${hold_pnl:.2f}")
    print(f"{'─' * 80}")
    
    buckets = [(50, 60), (60, 70), (70, 80), (80, 90), (90, 97)]
    
    # For each bucket, find the best single strategy
    sl_options = [
        ("hold", None, None),
        ("floor_15c", "floor", 0.15),
        ("floor_20c", "floor", 0.20),
        ("floor_25c", "floor", 0.25),
        ("floor_30c", "floor", 0.30),
        ("sl_10%", "pct", 0.10),
        ("sl_15%", "pct", 0.15),
        ("sl_20%", "pct", 0.20),
        ("sl_25%", "pct", 0.25),
        ("sl_30%", "pct", 0.30),
        ("sl_40%", "pct", 0.40),
        ("sl_50%", "pct", 0.50),
        ("max_loss_5c", "abs_loss", 0.05),
        ("max_loss_10c", "abs_loss", 0.10),
        ("max_loss_15c", "abs_loss", 0.15),
        ("max_loss_20c", "abs_loss", 0.20),
    ]
    
    total_optimized_pnl = 0
    total_hold_pnl = 0
    
    for lo, hi in buckets:
        bt = [t for t in dataset if lo <= t["entry_cents"] <= hi]
        if len(bt) < 10: continue
        
        bhold = sum(t["settlement_pnl"] for t in bt)
        bwins = sum(1 for t in bt if t["won"])
        bwr = 100 * bwins / len(bt)
        total_hold_pnl += bhold
        
        best_name = "hold"
        best_pnl = bhold
        best_trig = 0
        
        for name, typ, val in sl_options:
            pnl = 0
            trig = 0
            for t in bt:
                if typ == "floor":
                    if t["lwm"] <= val and t["entry"] > val:
                        trig += 1
                        pnl += val - t["entry"]
                    else:
                        pnl += t["settlement_pnl"]
                elif typ == "pct":
                    sl_price = t["entry"] * (1 - val)
                    if t["lwm"] <= sl_price:
                        trig += 1
                        pnl += sl_price - t["entry"]
                    else:
                        pnl += t["settlement_pnl"]
                elif typ == "abs_loss":
                    sl_price = t["entry"] - val
                    if sl_price > 0 and t["lwm"] <= sl_price:
                        trig += 1
                        pnl += sl_price - t["entry"]
                    else:
                        pnl += t["settlement_pnl"]
                else:
                    pnl += t["settlement_pnl"]
            
            if pnl > best_pnl:
                best_pnl = pnl
                best_name = name
                best_trig = trig
        
        total_optimized_pnl += best_pnl
        delta = best_pnl - bhold
        print(f"    {lo}-{hi}c: {len(bt)} trades, WR {bwr:.0f}% | Hold ${bhold:.2f} | Best: {best_name} → ${best_pnl:.2f} (${delta:+.2f}, {best_trig} triggered)")
    
    total_delta = total_optimized_pnl - total_hold_pnl
    print(f"\n    TOTAL: Hold ${total_hold_pnl:.2f} → Optimized ${total_optimized_pnl:.2f} = ${total_delta:+.2f} uplift")
    print(f"    That's {total_delta/n*100:.2f}c/trade improvement")
    
    # Compare to simple strategies
    simple_25c_pnl = 0
    for t in dataset:
        if t["lwm"] <= 0.25 and t["entry"] > 0.25:
            simple_25c_pnl += 0.25 - t["entry"]
        else:
            simple_25c_pnl += t["settlement_pnl"]
    
    print(f"\n    For comparison:")
    print(f"      Simple 25c floor (all buckets): ${simple_25c_pnl:.2f} (${simple_25c_pnl - hold_pnl:+.2f})")
    print(f"      Per-bucket optimized:           ${total_optimized_pnl:.2f} (${total_delta:+.2f})")
    print(f"      Marginal gain from bucketing:   ${total_optimized_pnl - simple_25c_pnl:+.2f}")

# ══════════════════════════════════════════════════════════════════
print(f"\n\n{'=' * 90}")
print("SECTION 3: MAKER SL EXIT SIMULATION (exact fill, zero fees)")
print("  When SL triggers via maker sell, we get exact price. No slippage, no taker fee.")
print("  vs IOC exit: pay taker fee (~0.5-1c) + possible 1c slippage")
print("=" * 90)

for label, dataset in [("ALL TIME", all_trades), ("LIVE PERIOD", live_trades)]:
    n = len(dataset)
    hold_pnl = sum(t["settlement_pnl"] for t in dataset)
    
    print(f"\n  {label} ({n} trades, Hold: ${hold_pnl:.2f}):")
    
    # Compare: maker SL (exact fill, 0 fee) vs IOC SL (1c slippage + 0.5c fee)
    for floor in [0.25, 0.28, 0.30]:
        maker_pnl = 0
        ioc_pnl = 0
        trig = 0
        for t in dataset:
            if t["lwm"] <= floor and t["entry"] > floor:
                trig += 1
                maker_pnl += floor - t["entry"]  # exact fill, 0 fee
                ioc_pnl += (floor - 0.015) - t["entry"]  # ~1c slip + 0.5c fee
            else:
                maker_pnl += t["settlement_pnl"]
                ioc_pnl += t["settlement_pnl"]
        
        print(f"    Floor {floor*100:.0f}c: {trig} triggered")
        print(f"      Maker sell (exact, $0 fee): ${maker_pnl:.2f} (${maker_pnl-hold_pnl:+.2f} vs hold)")
        print(f"      IOC sell (~1.5c cost):      ${ioc_pnl:.2f} (${ioc_pnl-hold_pnl:+.2f} vs hold)")
        print(f"      Maker advantage:            ${maker_pnl - ioc_pnl:+.2f} ({(maker_pnl-ioc_pnl)/trig*100 if trig else 0:.1f}c/exit)")

# ══════════════════════════════════════════════════════════════════
print(f"\n\n{'=' * 90}")
print("SECTION 4: ESL DEEP DIVE — 95% vs 99% vs DISABLED")
print("  95% ESL: only fires if contract drops to 5% of entry (e.g. 55c→2.75c)")
print("  99% ESL: only fires if contract drops to 1% of entry (basically never)")
print("=" * 90)

for label, dataset in [("ALL TIME", all_trades), ("LIVE PERIOD", live_trades)]:
    n = len(dataset)
    hold_pnl = sum(t["settlement_pnl"] for t in dataset)
    losses = [t for t in dataset if not t["won"]]
    
    print(f"\n  {label}: {n} trades, {len(losses)} losses")
    
    # How many losses are "near total wipeout" (lost > 80% of entry)?
    near_total = [t for t in losses if -t["settlement_pnl"] >= t["entry"] * 0.80]
    partial = [t for t in losses if -t["settlement_pnl"] < t["entry"] * 0.80]
    
    print(f"    Near-total losses (lost ≥80% of entry): {len(near_total)}, ${sum(-t['settlement_pnl'] for t in near_total):.2f} lost")
    print(f"    Partial losses (lost <80%):              {len(partial)}, ${sum(-t['settlement_pnl'] for t in partial):.2f} lost")
    
    # The 25c floor catches the ones whose price dropped below 25c at some point
    floor_catches = [t for t in losses if t["lwm"] <= 0.25 and t["entry"] > 0.25]
    floor_misses = [t for t in losses if t["lwm"] > 0.25 or t["entry"] <= 0.25]
    
    floor_savings = 0
    for t in floor_catches:
        actual_loss = -t["settlement_pnl"]
        floor_loss = t["entry"] - 0.25
        floor_savings += actual_loss - floor_loss
    
    print(f"\n    25c floor would catch: {len(floor_catches)}/{len(losses)} losers")
    print(f"    Avg savings per caught loser: {floor_savings/len(floor_catches)*100:.1f}c" if floor_catches else "")
    print(f"    Total savings on losers: ${floor_savings:.2f}")
    
    # But it also catches some winners that dip then recover
    floor_false_kills = [t for t in dataset if t["won"] and t["lwm"] <= 0.25 and t["entry"] > 0.25]
    false_kill_cost = sum(t["settlement_pnl"] - (0.25 - t["entry"]) for t in floor_false_kills)
    
    print(f"    False kills (winners that dipped below 25c): {len(floor_false_kills)}")
    print(f"    Cost of false kills: ${false_kill_cost:.2f}")
    print(f"    Net benefit of 25c floor: ${floor_savings - false_kill_cost:.2f}")
