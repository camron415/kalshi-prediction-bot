#!/usr/bin/env python3
"""
High Take-Profit Threshold Analysis
====================================
Answers: Would exiting at 90c, 95c, 97c etc. be more profitable than
holding to settlement? Compares "absolute price TP" vs "hold to settlement"
across 11K+ resolved shadow positions.
"""
import json, sys, os
from collections import defaultdict

# Load data — works both locally and on VPS
for path in ["data/shadow_positions.json", "/root/kalshi-bot/data/shadow_positions.json"]:
    if os.path.exists(path):
        with open(path) as f:
            data = json.load(f)
        break
else:
    print("ERROR: shadow_positions.json not found")
    sys.exit(1)

resolved = data["resolved"]

# ── Build trade list ──
trades = []
for r in resolved:
    side = r.get("side", "").upper()
    ep = r.get("entry_price", 0) or r.get("entry_market_price", 0) or 0
    hwm = r.get("high_water_mark") or 0
    lwm = r.get("low_water_mark") or 0
    spnl = r.get("settlement_pnl") or 0
    updates = r.get("price_update_count", 0) or 0
    status = r.get("status", "")

    if side != "YES":
        continue
    if not (0.50 <= ep <= 0.97):
        continue
    if updates < 3:
        continue
    if status not in ("settled", "expired", "resolved"):
        continue

    trades.append({
        "ticker": r.get("ticker", "?"),
        "entry": ep,
        "hwm": hwm,
        "lwm": lwm,
        "settlement_pnl": spnl,
        "won": spnl > 0,
        "entry_cents": int(ep * 100),
    })

total_hold_pnl = sum(t["settlement_pnl"] for t in trades)
total_wins = sum(1 for t in trades if t["won"])
print(f"Analyzed: {len(trades)} YES 50-97c mature settled trades")
print(f"Hold-to-settlement: ${total_hold_pnl:.2f} total, {100*total_wins/len(trades):.1f}% win rate")

# ══════════════════════════════════════════════════════════════════
# SECTION 1: ABSOLUTE PRICE TAKE-PROFIT SWEEP
# ══════════════════════════════════════════════════════════════════
print("\n" + "=" * 80)
print("ABSOLUTE PRICE TAKE-PROFIT ANALYSIS")
print("Strategy: If our-side price ever hits Xc, sell there. Otherwise hold.")
print("=" * 80)

thresholds = [0.85, 0.88, 0.90, 0.92, 0.93, 0.94, 0.95, 0.96, 0.97, 0.98, 0.99]

results = []
for tp in thresholds:
    reached = [t for t in trades if t["hwm"] >= tp]
    if not reached:
        continue

    tp_total = 0
    hold_total = 0
    saved = 0       # hit TP then reversed to loss at settlement
    missed = 0      # hit TP but would have won full $1 at settlement
    
    for t in trades:
        hold_total += t["settlement_pnl"]
        if t["hwm"] >= tp:
            tp_total += tp - t["entry"]
            if t["settlement_pnl"] <= 0:
                saved += 1
            else:
                missed += 1
        else:
            tp_total += t["settlement_pnl"]

    delta = tp_total - hold_total
    results.append((tp, len(reached), tp_total, hold_total, delta, saved, missed))

    print(f"\n  TP @ {tp*100:.0f}c:")
    print(f"    Reached: {len(reached)}/{len(trades)} ({100*len(reached)/len(trades):.1f}%)")
    print(f"    Hold PnL:   ${hold_total:+.2f} ({hold_total/len(trades)*100:+.2f}c/trade)")
    print(f"    TP PnL:     ${tp_total:+.2f} ({tp_total/len(trades)*100:+.2f}c/trade)")
    print(f"    DELTA:      ${delta:+.2f} ({'BETTER' if delta > 0 else 'WORSE'})")
    print(f"    Saved from reversal: {saved} (hit {tp*100:.0f}c then lost at settlement)")
    print(f"    Missed full win:     {missed} (hit {tp*100:.0f}c, would have won $1)")

# Summary table
print("\n\n  TP¢   | Reached | TP PnL   | Hold PnL | Delta    | Saved | Missed")
print("  " + "-" * 72)
for tp, reached, tp_pnl, hold_pnl, delta, saved, missed in results:
    marker = " <<<" if delta > 0 else ""
    print(f"  {tp*100:4.0f}  | {reached:5d}   | ${tp_pnl:+7.2f} | ${hold_pnl:+7.2f} | ${delta:+7.2f} | {saved:5d} | {missed:5d}{marker}")

# ══════════════════════════════════════════════════════════════════
# SECTION 2: BY ENTRY PRICE BUCKET
# ══════════════════════════════════════════════════════════════════
print("\n\n" + "=" * 80)
print("BEST TP BY ENTRY PRICE BUCKET")
print("=" * 80)

buckets = [(50, 60), (60, 70), (70, 80), (80, 90), (90, 97)]

for lo, hi in buckets:
    bt = [t for t in trades if lo <= t["entry_cents"] <= hi]
    if len(bt) < 20:
        continue

    hold = sum(t["settlement_pnl"] for t in bt)
    wins = sum(1 for t in bt if t["won"])

    print(f"\n  Entry {lo}-{hi}c ({len(bt)} trades, {100*wins/len(bt):.0f}% win)")
    print(f"    Hold: ${hold:+.2f} ({hold/len(bt)*100:+.2f}c/trade)")

    for tp in [0.90, 0.93, 0.95, 0.97, 0.99]:
        tp_pnl = 0
        for t in bt:
            if t["hwm"] >= tp:
                tp_pnl += tp - t["entry"]
            else:
                tp_pnl += t["settlement_pnl"]
        delta = tp_pnl - hold
        marker = " <<<" if delta > 0 else ""
        print(f"    TP {tp*100:2.0f}c: ${tp_pnl:+.2f} ({tp_pnl/len(bt)*100:+.2f}c/trade) delta ${delta:+.2f}{marker}")

# ══════════════════════════════════════════════════════════════════
# SECTION 3: REVERSAL FORENSICS
# ══════════════════════════════════════════════════════════════════
print("\n\n" + "=" * 80)
print("REVERSAL FORENSICS: Trades that hit high prices then lost at settlement")
print("=" * 80)

for thresh in [0.90, 0.95, 0.97]:
    reached = [t for t in trades if t["hwm"] >= thresh]
    reversals = [t for t in reached if t["settlement_pnl"] <= 0]
    winners = [t for t in reached if t["settlement_pnl"] > 0]

    if not reached:
        continue

    rev_lost = sum(t["settlement_pnl"] for t in reversals)
    rev_would_earn = sum(thresh - t["entry"] for t in reversals)
    win_full = sum(t["settlement_pnl"] for t in winners)
    win_at_tp = sum(thresh - t["entry"] for t in winners)

    savings = rev_would_earn - rev_lost
    opp_cost = win_full - win_at_tp
    net = savings - opp_cost

    print(f"\n  Threshold: {thresh*100:.0f}c")
    print(f"    Reached: {len(reached)} trades")
    print(f"    Reversed to loss: {len(reversals)} ({100*len(reversals)/len(reached):.1f}%)")
    print(f"      Settlement loss: ${rev_lost:.2f}")
    print(f"      TP would earn:   ${rev_would_earn:.2f}")
    print(f"      SAVINGS:         ${savings:.2f}")
    print(f"    Held to win: {len(winners)}")
    print(f"      Settlement win: ${win_full:.2f}")
    print(f"      TP would earn:  ${win_at_tp:.2f}")
    print(f"      OPP COST:       ${opp_cost:.2f}")
    print(f"    ═══ NET IMPACT: ${net:+.2f} ({'TP WINS' if net > 0 else 'HOLD WINS'})")

# ══════════════════════════════════════════════════════════════════
# SECTION 4: COMBINED TP + SL STRATEGY
# ══════════════════════════════════════════════════════════════════
print("\n\n" + "=" * 80)
print("COMBINED STRATEGIES: TP + Stop-Loss combos")
print("=" * 80)

stop_losses = [None, 0.15, 0.20, 0.25, 0.30]
take_profits = [None, 0.93, 0.95, 0.97]

print(f"\n  {'Strategy':30s} | {'PnL':>9s} | {'c/trade':>8s} | {'Delta':>8s}")
print("  " + "-" * 65)

hold_pnl = sum(t["settlement_pnl"] for t in trades)
print(f"  {'HOLD (baseline)':30s} | ${hold_pnl:+7.2f} | {hold_pnl/len(trades)*100:+6.2f}c | $  0.00")

for sl in stop_losses:
    for tp in take_profits:
        if sl is None and tp is None:
            continue

        combo_pnl = 0
        for t in trades:
            entry = t["entry"]
            # Check SL first (if price dropped below entry - SL%)
            sl_triggered = False
            tp_triggered = False

            if sl is not None:
                sl_price = entry * (1 - sl)
                if t["lwm"] <= sl_price:
                    sl_triggered = True

            if tp is not None:
                if t["hwm"] >= tp:
                    tp_triggered = True

            # In reality both could trigger - we'd need timestamps to know which first.
            # Approximation: if HWM >= TP and LWM > SL, TP likely hit first (price went up).
            # If LWM <= SL and HWM < TP, SL hit. If both, assume SL hit first if LWM is very low.
            if tp_triggered and not sl_triggered:
                combo_pnl += tp - entry
            elif sl_triggered and not tp_triggered:
                combo_pnl += -(entry * sl)  # lost SL%
            elif tp_triggered and sl_triggered:
                # Both triggered - use exit crossings order if available, else heuristic
                # Heuristic: if entry is close to TP, TP likely triggered first
                if (tp - entry) < (entry - t["lwm"]):
                    combo_pnl += tp - entry  # TP hit first (was close)
                else:
                    combo_pnl += -(entry * sl)  # SL hit first
            else:
                combo_pnl += t["settlement_pnl"]

        delta = combo_pnl - hold_pnl
        sl_str = f"SL{int(sl*100)}%" if sl else "no SL"
        tp_str = f"TP{int(tp*100)}c" if tp else "no TP"
        name = f"{tp_str} + {sl_str}"
        marker = " <<<" if delta > 0 else ""
        print(f"  {name:30s} | ${combo_pnl:+7.2f} | {combo_pnl/len(trades)*100:+6.2f}c | ${delta:+7.2f}{marker}")

print("\n\nDone. '<<<' marks strategies that beat hold-to-settlement.")
