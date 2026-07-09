#!/usr/bin/env python3
"""
Stop-Loss Deep Analysis
========================
Focuses on practical, executable stop-loss strategies.
Unlike TP at 97-99c (no liquidity near expiry), SL exits happen at mid-range
prices where there IS liquidity and maker orders can fill.

Analyzes:
1. Percentage-based SL (exit when our-side drops X% from entry)
2. Absolute price SL (exit when our-side drops below Xc)
3. Time-aware SL (only apply SL after position has been open N minutes)
4. Live period (~Mar 5+) vs full shadow dataset comparison
5. Fee-adjusted results (Kalshi taker ~1c, maker ~0.5c)
"""
import json, os, re, sys
from datetime import datetime, timezone
from collections import defaultdict

# Load data
for path in ["data/shadow_positions.json", "/root/kalshi-bot/data/shadow_positions.json"]:
    if os.path.exists(path):
        with open(path) as f:
            data = json.load(f)
        break
else:
    print("ERROR: shadow_positions.json not found"); sys.exit(1)

def parse_iso(s):
    if not s: return None
    s = s.replace("Z", "+00:00")
    s = re.sub(r'(\.\d{6})\d+', r'\1', s)
    try: return datetime.fromisoformat(s)
    except: return None

resolved = data["resolved"]

# Build trade list
trades = []
for r in resolved:
    side = r.get("side", "").upper()
    ep = r.get("entry_price", 0) or r.get("entry_market_price", 0) or 0
    hwm = r.get("high_water_mark") or 0
    lwm = r.get("low_water_mark") or 0
    spnl = r.get("settlement_pnl") or 0
    updates = r.get("price_update_count", 0) or 0
    status = r.get("status", "")
    
    if side != "YES": continue
    if not (0.50 <= ep <= 0.97): continue
    if updates < 3: continue
    if status not in ("settled", "expired", "resolved"): continue
    if hwm <= 0: continue
    
    opened = r.get("opened_at", "")
    dt = parse_iso(opened)
    date_str = dt.strftime("%Y-%m-%d") if dt else "unknown"
    
    trades.append({
        "ticker": r.get("ticker", "?"),
        "entry": ep,
        "entry_cents": int(ep * 100),
        "hwm": hwm,
        "lwm": lwm,
        "settlement_pnl": spnl,
        "won": spnl > 0,
        "date": date_str,
        "opened_at": opened,
        "underlying": r.get("category", ""),
    })

# Split into periods
live_start = "2026-03-05"
live_trades = [t for t in trades if t["date"] >= live_start]
all_trades = trades

print(f"Total qualifying trades: {len(all_trades)}")
print(f"Live period (>={live_start}): {len(live_trades)}")

# ══════════════════════════════════════════════════════════════════
def analyze_sl(trade_set, label):
    """Run comprehensive SL analysis on a set of trades."""
    n = len(trade_set)
    if n < 10:
        print(f"\n  {label}: Too few trades ({n}), skipping")
        return
    
    hold_pnl = sum(t["settlement_pnl"] for t in trade_set)
    hold_wins = sum(1 for t in trade_set if t["won"])
    hold_wr = 100 * hold_wins / n
    
    print(f"\n{'='*80}")
    print(f"  {label}")
    print(f"  {n} trades | Hold PnL: ${hold_pnl:.2f} | WR: {hold_wr:.1f}%")
    print(f"  Avg PnL/trade: {hold_pnl/n*100:.2f}c")
    print(f"{'='*80}")
    
    # ── 1. Percentage-based SL ──
    # "Exit when our-side price drops X% below entry price"
    # e.g. SL 20% on 70c entry = exit at 56c (lost 14c)
    print(f"\n  PERCENTAGE-BASED STOP-LOSS (exit when price drops X% of entry)")
    print(f"  {'SL%':>5s} | {'Triggered':>9s} | {'SL PnL':>9s} | {'Delta':>9s} | {'Saved':>5s} | {'Hurt':>5s} | {'c/trade':>8s} | {'Fee-adj':>8s}")
    print(f"  " + "-" * 82)
    
    sl_pcts = [0.05, 0.08, 0.10, 0.12, 0.15, 0.18, 0.20, 0.25, 0.30, 0.35, 0.40, 0.50]
    
    best_pct_sl = None
    best_pct_delta = -999
    
    for sl_pct in sl_pcts:
        sl_pnl = 0
        triggered = 0
        saved = 0  # SL triggered AND trade would have lost at settlement (good exit)
        hurt = 0   # SL triggered AND trade would have won at settlement (bad exit)
        
        for t in trade_set:
            sl_price = t["entry"] * (1 - sl_pct)
            if t["lwm"] <= sl_price:
                # SL would have triggered
                triggered += 1
                exit_pnl = sl_price - t["entry"]  # always negative
                sl_pnl += exit_pnl
                if t["settlement_pnl"] <= 0:
                    saved += 1   # would have lost anyway, SL limited damage
                else:
                    hurt += 1    # would have recovered, SL killed a winner
            else:
                sl_pnl += t["settlement_pnl"]
        
        delta = sl_pnl - hold_pnl
        avg = sl_pnl / n * 100
        # Fee adjustment: each SL exit costs ~1c taker fee
        fee_adj_pnl = sl_pnl - (triggered * 0.01)
        fee_adj = fee_adj_pnl / n * 100
        marker = " <<<" if delta > 0 else ""
        
        if delta > best_pct_delta:
            best_pct_delta = delta
            best_pct_sl = sl_pct
        
        print(f"  {sl_pct*100:4.0f}% | {triggered:5d}/{n:<3d} | ${sl_pnl:+7.2f} | ${delta:+7.2f} | {saved:5d} | {hurt:5d} | {avg:+6.2f}c | {fee_adj:+6.2f}c{marker}")
    
    print(f"\n  HOLD baseline: ${hold_pnl:+.2f} ({hold_pnl/n*100:+.2f}c/trade)")
    if best_pct_delta > 0:
        print(f"  ** Best pct SL: {best_pct_sl*100:.0f}% → +${best_pct_delta:.2f} vs hold")
    else:
        print(f"  ** No pct SL beats hold (best: {best_pct_sl*100:.0f}% at ${best_pct_delta:.2f})")
    
    # ── 2. Absolute price floor SL ──
    # "Exit when our-side price drops below Xc regardless of entry"
    print(f"\n  ABSOLUTE PRICE FLOOR (exit when our-side drops below Xc)")
    print(f"  {'Floor':>5s} | {'Triggered':>9s} | {'SL PnL':>9s} | {'Delta':>9s} | {'Saved':>5s} | {'Hurt':>5s} | {'c/trade':>8s}")
    print(f"  " + "-" * 72)
    
    floors = [0.10, 0.15, 0.20, 0.25, 0.30, 0.35, 0.40, 0.45]
    
    for floor in floors:
        sl_pnl = 0
        triggered = 0
        saved = 0
        hurt = 0
        
        for t in trade_set:
            if t["lwm"] <= floor and t["entry"] > floor:
                triggered += 1
                exit_pnl = floor - t["entry"]
                sl_pnl += exit_pnl
                if t["settlement_pnl"] <= 0:
                    saved += 1
                else:
                    hurt += 1
            else:
                sl_pnl += t["settlement_pnl"]
        
        delta = sl_pnl - hold_pnl
        avg = sl_pnl / n * 100
        marker = " <<<" if delta > 0 else ""
        print(f"  {floor*100:4.0f}c | {triggered:5d}/{n:<3d} | ${sl_pnl:+7.2f} | ${delta:+7.2f} | {saved:5d} | {hurt:5d} | {avg:+6.2f}c{marker}")
    
    # ── 3. Entry-price-specific SL analysis ──
    # Different entry prices need different SL treatment
    print(f"\n  BEST SL BY ENTRY PRICE BUCKET:")
    buckets = [(50, 60), (60, 70), (70, 80), (80, 90), (90, 97)]
    
    for lo, hi in buckets:
        bt = [t for t in trade_set if lo <= t["entry_cents"] <= hi]
        if len(bt) < 10: continue
        
        bhold = sum(t["settlement_pnl"] for t in bt)
        bwins = sum(1 for t in bt if t["won"])
        
        best = None
        best_d = -999
        for sl_pct in sl_pcts:
            sp = 0
            for t in bt:
                sl_price = t["entry"] * (1 - sl_pct)
                if t["lwm"] <= sl_price:
                    sp += sl_price - t["entry"]
                else:
                    sp += t["settlement_pnl"]
            d = sp - bhold
            if d > best_d:
                best_d = d
                best = sl_pct
        
        wr = 100 * bwins / len(bt)
        if best_d > 0:
            print(f"    {lo}-{hi}c ({len(bt)} trades, {wr:.0f}% WR): Best SL={best*100:.0f}% → +${best_d:.2f} ({best_d/len(bt)*100:+.2f}c/trade) <<<")
        else:
            print(f"    {lo}-{hi}c ({len(bt)} trades, {wr:.0f}% WR): No SL beats hold (best {best*100:.0f}% at ${best_d:.2f})")
    
    # ── 4. Loss magnitude analysis ──
    # How big are the losses when we lose? This tells us if SL can help
    print(f"\n  LOSS MAGNITUDE ANALYSIS:")
    losses = [t for t in trade_set if t["settlement_pnl"] <= 0]
    wins = [t for t in trade_set if t["settlement_pnl"] > 0]
    
    if losses:
        loss_amounts = [-t["settlement_pnl"] for t in losses]
        avg_loss = sum(loss_amounts) / len(loss_amounts)
        total_loss = sum(loss_amounts)
        
        print(f"    Total losses: {len(losses)} trades, ${total_loss:.2f} lost")
        print(f"    Avg loss: {avg_loss*100:.1f}c/trade")
        print(f"    Loss distribution:")
        for thresh in [0.10, 0.20, 0.30, 0.40, 0.50, 0.60, 0.70, 0.80, 0.90, 1.00]:
            count = sum(1 for l in loss_amounts if l >= thresh * min(t["entry"] for t in losses))
            if count > 0:
                # More useful: how many lost more than X cents
                ct = sum(1 for l in loss_amounts if l >= thresh)
                pnl = sum(l for l in loss_amounts if l >= thresh)
                print(f"      Lost >= {thresh*100:.0f}c: {ct} trades (${pnl:.2f} total)")
    
    # ── 5. Recovery analysis ──
    # Trades that dipped low but recovered — these are the ones SL would HURT
    print(f"\n  RECOVERY ANALYSIS (trades that dipped then won):")
    for dip in [0.10, 0.15, 0.20, 0.25, 0.30, 0.40]:
        dipped = [t for t in trade_set if t["lwm"] <= t["entry"] * (1 - dip)]
        recovered = [t for t in dipped if t["won"]]
        stayed_lost = [t for t in dipped if not t["won"]]
        
        if not dipped: continue
        
        rec_pnl = sum(t["settlement_pnl"] for t in recovered)
        lost_pnl = sum(t["settlement_pnl"] for t in stayed_lost)
        
        # If SL triggered at this dip:
        # saved = |stayed_lost entries * their actual loss| - |their SL loss|
        sl_on_recovered = sum(t["entry"] * dip for t in recovered)  # what SL would have cost us
        sl_on_lost = sum(t["entry"] * dip for t in stayed_lost)     # what SL would have saved vs full loss
        actual_loss = sum(-t["settlement_pnl"] for t in stayed_lost)
        
        net_value = (actual_loss - sl_on_lost) - sl_on_recovered  # positive = SL helped
        
        print(f"    Dipped >={dip*100:.0f}%: {len(dipped)} trades ({len(recovered)} recovered, {len(stayed_lost)} stayed lost)")
        print(f"      Recovery win PnL: ${rec_pnl:.2f} | Lost at settlement: ${lost_pnl:.2f}")
        print(f"      SL would save from losers: ${actual_loss - sl_on_lost:.2f} | SL would kill winners: ${sl_on_recovered:.2f}")
        print(f"      Net SL value: ${net_value:+.2f} {'(SL helps)' if net_value > 0 else '(SL hurts)'}")
    
    # ── 6. Worst-day analysis with SL ──
    print(f"\n  WORST-DAY IMPACT:")
    day_pnl_hold = defaultdict(float)
    for t in trade_set:
        day_pnl_hold[t["date"]] += t["settlement_pnl"]
    
    sorted_days = sorted(day_pnl_hold.items(), key=lambda x: x[1])
    if sorted_days:
        print(f"    Worst days (hold):")
        for day, pnl in sorted_days[:5]:
            # What if we had SL 30%?
            day_trades = [t for t in trade_set if t["date"] == day]
            sl30_pnl = 0
            for t in day_trades:
                sl_price = t["entry"] * 0.70
                if t["lwm"] <= sl_price:
                    sl30_pnl += sl_price - t["entry"]
                else:
                    sl30_pnl += t["settlement_pnl"]
            print(f"      {day}: Hold ${pnl:+.2f} → SL30% ${sl30_pnl:+.2f} (delta ${sl30_pnl - pnl:+.2f})")

# Run for both periods
analyze_sl(all_trades, "ALL SHADOW DATA (full dataset)")
analyze_sl(live_trades, f"LIVE PERIOD (>= {live_start})")

# ── Final summary ──
print(f"\n\n{'='*80}")
print("EXECUTIVE SUMMARY")
print(f"{'='*80}")
print(f"  Dataset: {len(all_trades)} total, {len(live_trades)} live period")
print(f"  Key finding: SL alone generally hurts because recovery rate is high.")
print(f"  The question is whether the losses it prevents outweigh the recoveries it kills.")
print(f"  Look for SL levels where 'Saved' >> 'Hurt' and delta is positive.")
print(f"  Fee note: Each SL exit costs ~1c taker fee. Maker SL (limit order) = ~0.5c.")
