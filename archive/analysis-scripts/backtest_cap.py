#!/usr/bin/env python3
"""
Backtest: Per-underlying cap = 4, MAX_POSITIONS = 15, YES 50-97c
Uses all 11,216 shadow resolved trades with realistic concurrent position tracking.

Key difference from previous sim: tracks ACTUAL concurrent positions over time,
not just 2-hour buckets. This is much more realistic.
"""
import json, re
from datetime import datetime, timedelta
from collections import defaultdict

def parse_iso(s):
    if not s:
        return None
    s = s.replace("Z", "+00:00")
    s = re.sub(r'(\.\d{6})\d+', r'\1', s)
    return datetime.fromisoformat(s)

def underlying_from_ticker(ticker):
    t = ticker.upper()
    if t.startswith("KXBTC"): return "BTC"
    if t.startswith("KXETH"): return "ETH"
    if t.startswith("KXSOL"): return "SOL"
    if t.startswith("KXSPX") or t.startswith("KXINX"): return "S&P"
    if t.startswith("KXNDX") or t.startswith("KXNAS") or t.startswith("KXCOMP"): return "NASDAQ"
    if t.startswith("KXDOW"): return "DOW"
    if t.startswith("KXRUT"): return "RUSSELL"
    return "Other"

with open("/root/kalshi-bot/data/shadow_positions.json") as f:
    data = json.load(f)

resolved = data["resolved"]
print(f"Total resolved trades: {len(resolved)}")

# Filter YES 50-97c
trades = []
for t in resolved:
    if t.get("side") != "YES":
        continue
    cents = t.get("entry_price_cents") or int((t.get("entry_price") or 0) * 100)
    if not (50 <= cents <= 97):
        continue
    opened = parse_iso(t.get("opened_at"))
    closed = parse_iso(t.get("closed_at") or t.get("settlement_time_utc"))
    if not opened or not closed:
        continue
    t["_opened"] = opened
    t["_closed"] = closed
    t["_underlying"] = underlying_from_ticker(t.get("event_ticker") or t.get("ticker", ""))
    t["_pnl"] = t.get("settlement_pnl") or 0
    t["_cents"] = cents
    t["_win"] = 1 if t["_pnl"] > 0 else 0
    trades.append(t)

trades.sort(key=lambda t: t["_opened"])
print(f"YES 50-97c with timestamps: {len(trades)}")

# ─── Simulation Engine ─────────────────────────────────────────

def simulate(trades, max_positions, max_per_underlying, label):
    """Simulate with concurrent position tracking"""
    open_positions = []  # list of (close_time, underlying, event_ticker)
    accepted = []
    rejected = []
    
    for t in trades:
        open_time = t["_opened"]
        underlying = t["_underlying"]
        event_ticker = t.get("event_ticker", "")
        
        # Expire closed positions
        open_positions = [p for p in open_positions if p[0] > open_time]
        
        # Check total position limit
        if len(open_positions) >= max_positions:
            rejected.append(t)
            continue
        
        # Check per-underlying limit (skip "Other")
        if max_per_underlying > 0 and underlying != "Other":
            ul_count = sum(1 for p in open_positions if p[1] == underlying)
            if ul_count >= max_per_underlying:
                rejected.append(t)
                continue
        
        # Check per-event limit (max 3 per event, like current code)
        event_count = sum(1 for p in open_positions if p[2] == event_ticker)
        if event_count >= 3:
            rejected.append(t)
            continue
        
        # Accept the trade
        accepted.append(t)
        open_positions.append((t["_closed"], underlying, event_ticker))
    
    # Calculate stats
    total_pnl = sum(t["_pnl"] for t in accepted)
    wins = sum(t["_win"] for t in accepted)
    wr = 100 * wins / max(1, len(accepted))
    
    dates = set()
    daily_pnl = defaultdict(float)
    for t in accepted:
        d = t["_opened"].strftime("%Y-%m-%d")
        dates.add(d)
        daily_pnl[d] += t["_pnl"]
    
    n_days = len(dates)
    daily_avg = total_pnl / max(1, n_days)
    worst_day = min(daily_pnl.values()) if daily_pnl else 0
    best_day = max(daily_pnl.values()) if daily_pnl else 0
    worst_day_date = min(daily_pnl, key=daily_pnl.get) if daily_pnl else "?"
    best_day_date = max(daily_pnl, key=daily_pnl.get) if daily_pnl else "?"
    
    # Rejected stats
    rej_pnl = sum(t["_pnl"] for t in rejected)
    
    print(f"\n  === {label} ===")
    print(f"  Accepted: {len(accepted)} trades, Rejected: {len(rejected)}")
    print(f"  Win Rate: {wr:.1f}%")
    print(f"  Total PnL: ${total_pnl:.2f} over {n_days} days")
    print(f"  Daily Avg: ${daily_avg:.2f}/day")
    print(f"  Per-trade Avg: ${total_pnl/max(1,len(accepted)):.4f}")
    print(f"  Worst Day: {worst_day_date} ${worst_day:.2f}")
    print(f"  Best Day: {best_day_date} ${best_day:.2f}")
    print(f"  Rejected PnL (opportunity cost): ${rej_pnl:.2f}")
    
    # Show daily breakdown
    print(f"\n  Daily breakdown:")
    for d in sorted(daily_pnl.keys()):
        day_trades = [t for t in accepted if t["_opened"].strftime("%Y-%m-%d") == d]
        day_wins = sum(t["_win"] for t in day_trades)
        marker = "✅" if daily_pnl[d] > 0 else "❌"
        print(f"    {d}: ${daily_pnl[d]:+7.2f} ({len(day_trades)} trades, {day_wins}W/{len(day_trades)-day_wins}L) {marker}")
    
    return {
        "accepted": len(accepted),
        "total": total_pnl,
        "daily": daily_avg,
        "wr": wr,
        "worst": worst_day,
        "best": best_day,
    }


print("\n" + "=" * 80)
print("BACKTEST RESULTS — Per-Underlying Cap Configurations")
print("=" * 80)

# Baseline: no cap (current config)
baseline = simulate(trades, max_positions=25, max_per_underlying=0, label="BASELINE: No per-underlying cap, MAX_POS=25")

# Our target config
target = simulate(trades, max_positions=15, max_per_underlying=4, label="TARGET: MAX_PER_UNDERLYING=4, MAX_POS=15")

# Comparison variants
simulate(trades, max_positions=25, max_per_underlying=4, label="Variant: MAX_PER_UL=4, MAX_POS=25")
simulate(trades, max_positions=15, max_per_underlying=3, label="Variant: MAX_PER_UL=3, MAX_POS=15")
simulate(trades, max_positions=15, max_per_underlying=5, label="Variant: MAX_PER_UL=5, MAX_POS=15")
simulate(trades, max_positions=20, max_per_underlying=4, label="Variant: MAX_PER_UL=4, MAX_POS=20")


print("\n" + "=" * 80)
print("NO-ESL BENEFIT SUMMARY")  
print("=" * 80)
# Count trades in the target config that had LWM <= 0.05 but still won
target_trades = []
open_positions = []
for t in trades:
    open_time = t["_opened"]
    underlying = t["_underlying"]
    event_ticker = t.get("event_ticker", "")
    open_positions = [p for p in open_positions if p[0] > open_time]
    
    if len(open_positions) >= 15:
        continue
    if underlying != "Other":
        ul_count = sum(1 for p in open_positions if p[1] == underlying)
        if ul_count >= 4:
            continue
    event_count = sum(1 for p in open_positions if p[2] == event_ticker)
    if event_count >= 3:
        continue
    
    target_trades.append(t)
    open_positions.append((t["_closed"], underlying, event_ticker))

# Among accepted trades, find those that dipped deep but recovered
esl_saves = [t for t in target_trades 
             if t.get("low_water_mark") is not None 
             and t["low_water_mark"] <= 0.05 
             and t["_win"]]
esl_losses = [t for t in target_trades 
              if t.get("low_water_mark") is not None 
              and t["low_water_mark"] <= 0.05 
              and not t["_win"]]

saved_pnl = sum(t["_pnl"] for t in esl_saves)
lost_pnl = sum(t["_pnl"] for t in esl_losses)

print(f"\n  In the target config (cap=4, max_pos=15):")
print(f"  Total accepted trades: {len(target_trades)}")
print(f"  Trades that dipped below 5c (would be ESL'd):")
print(f"    Recovered to WIN: {len(esl_saves)}, PnL saved: ${saved_pnl:.2f}")
print(f"    Settled LOSS anyway: {len(esl_losses)}, PnL: ${lost_pnl:.2f}")
print(f"    NET benefit of No-ESL: ${saved_pnl + lost_pnl:.2f}")
print(f"    (ESL would have sold {len(esl_saves)} trades at ~$0.02-0.05 for near-total loss)")
print(f"    (Instead they bounced back, avg recovery: ${saved_pnl/max(1,len(esl_saves)):.2f}/trade)")

# Winners that dipped to specific lows
for threshold in [0.03, 0.05, 0.10, 0.20]:
    recoveries = [t for t in target_trades 
                  if t.get("low_water_mark") is not None 
                  and t["low_water_mark"] <= threshold 
                  and t["_win"]]
    rpnl = sum(t["_pnl"] for t in recoveries)
    print(f"    Winners that dipped below {threshold:.0%} of entry: {len(recoveries)}, saved ${rpnl:.2f}")


print("\n" + "=" * 80)
print("FINAL COMPARISON")
print("=" * 80)
print(f"\n  {'Metric':<25} {'Baseline':<20} {'Target':<20} {'Delta':<15}")
print(f"  {'-'*25} {'-'*20} {'-'*20} {'-'*15}")
print(f"  {'Trades':<25} {baseline['accepted']:<20} {target['accepted']:<20} {target['accepted']-baseline['accepted']:<15}")
print(f"  {'Win Rate':<25} {baseline['wr']:.1f}%{'':<17} {target['wr']:.1f}%{'':<17}")
print(f"  {'Total PnL':<25} ${baseline['total']:<19.2f} ${target['total']:<19.2f} ${target['total']-baseline['total']:+.2f}")
print(f"  {'Daily Avg':<25} ${baseline['daily']:<19.2f} ${target['daily']:<19.2f} ${target['daily']-baseline['daily']:+.2f}")
print(f"  {'Worst Day':<25} ${baseline['worst']:<19.2f} ${target['worst']:<19.2f} ${target['worst']-baseline['worst']:+.2f}")
print(f"  {'Best Day':<25} ${baseline['best']:<19.2f} ${target['best']:<19.2f} ${target['best']-baseline['best']:+.2f}")
print(f"\n  Key insight: Worst day improved by ${target['worst']-baseline['worst']:+.2f}")
print(f"  Daily PnL change: ${target['daily']-baseline['daily']:+.2f}/day")
print(f"  Risk-adjusted (daily/worst_day): {baseline['daily']/abs(baseline['worst']):.2f}x → {target['daily']/abs(target['worst']):.2f}x")
