#!/usr/bin/env python3
"""Full analysis of Mar 12-13 damage, shadow comparison, downtrend detection, and correlation risk."""
import json
from collections import defaultdict

# Load shadow data
shadow = json.load(open("/root/kalshi-bot/data/shadow_positions.json"))
resolved = shadow.get("resolved", [])
print(f"Total shadow resolved: {len(resolved)}")

# Load positions
positions = json.load(open("/root/kalshi-bot/data/positions.json"))
closed = positions.get("closed_positions", [])
print(f"Live closed in memory: {len(closed)}")
print(f"all_time_pnl: ${positions.get('all_time_pnl', 0):.2f}")
print(f"daily_realized_pnl: ${positions.get('daily_realized_pnl', 0):.2f}")

# === SECTION 1: Shadow daily PnL (YES side, 50-97c) ===
print("\n" + "="*70)
print("SECTION 1: SHADOW DAILY P&L (YES, 50-97c filter)")
print("="*70)
daily_shadow = defaultdict(lambda: {"w": 0, "l": 0, "pnl": 0.0, "trades": 0})
for r in resolved:
    side = r.get("side", "")
    entry = r.get("entry_price", 0)
    if isinstance(entry, str):
        try: entry = float(entry)
        except: entry = 0
    entry_cents = r.get("entry_price_cents", int(entry * 100))
    if side != "YES" or entry_cents < 50 or entry_cents > 97:
        continue
    pnl = r.get("settlement_pnl", 0) or 0 or 0
    day = r.get("settled_at", r.get("closed_at", ""))[:10]
    if not day:
        continue
    daily_shadow[day]["trades"] += 1
    daily_shadow[day]["pnl"] += pnl
    if pnl >= 0:
        daily_shadow[day]["w"] += 1
    else:
        daily_shadow[day]["l"] += 1

cum = 0
for day in sorted(daily_shadow.keys()):
    d = daily_shadow[day]
    total = d["w"] + d["l"]
    wr = d["w"]/total*100 if total else 0
    cum += d["pnl"]
    print(f"  {day}  {total:3d} trades  {wr:5.0f}% WR  PnL ${d['pnl']:+.2f}  cum=${cum:.2f}")

# === SECTION 2: What happened specifically Mar 12-13 in shadow ===
print("\n" + "="*70)
print("SECTION 2: SHADOW MAR 12-13 DEEP DIVE (YES 50-97c)")
print("="*70)
for target_day in ["2026-03-12", "2026-03-13"]:
    day_trades = []
    for r in resolved:
        side = r.get("side", "")
        entry = r.get("entry_price", 0)
        if isinstance(entry, str):
            try: entry = float(entry)
            except: entry = 0
        entry_cents = r.get("entry_price_cents", int(entry * 100))
        if side != "YES" or entry_cents < 50 or entry_cents > 97:
            continue
        day = r.get("settled_at", r.get("closed_at", ""))[:10]
        if day != target_day:
            continue
        pnl = r.get("settlement_pnl", 0) or 0
        ticker = r.get("ticker", "?")
        also_live = r.get("also_live_trade", False)
        day_trades.append((ticker, entry_cents, pnl, also_live))
    
    wins = sum(1 for _,_,p,_ in day_trades if p >= 0)
    losses = len(day_trades) - wins
    total_pnl = sum(p for _,_,p,_ in day_trades)
    live_count = sum(1 for _,_,_,al in day_trades if al)
    print(f"\n  {target_day}: {len(day_trades)} trades, {wins}W/{losses}L ({wins/(wins+losses)*100:.0f}% WR), PnL ${total_pnl:.2f}")
    print(f"    Also live: {live_count}")
    
    # By category (extract from ticker)
    cat_buckets = defaultdict(lambda: {"w": 0, "l": 0, "pnl": 0.0})
    for ticker, ec, pnl, _ in day_trades:
        if "BTC" in ticker:
            cat = "BTC"
        elif "ETH" in ticker:
            cat = "ETH"
        elif "SOL" in ticker:
            cat = "SOL"
        elif "INX" in ticker or "NASDAQ" in ticker:
            cat = "Index"
        elif "HIGH" in ticker or "LOW" in ticker or "TEMP" in ticker:
            cat = "Weather"
        else:
            cat = "Other"
        cat_buckets[cat]["pnl"] += pnl
        if pnl >= 0:
            cat_buckets[cat]["w"] += 1
        else:
            cat_buckets[cat]["l"] += 1
    
    print(f"    By category:")
    for cat in sorted(cat_buckets.keys()):
        cb = cat_buckets[cat]
        t = cb["w"] + cb["l"]
        wr = cb["w"]/t*100 if t else 0
        print(f"      {cat:10s} {t:3d} trades  {wr:5.0f}% WR  PnL ${cb['pnl']:+.2f}")
    
    # Biggest losses
    sorted_trades = sorted(day_trades, key=lambda x: x[2])
    print(f"    Biggest losses:")
    for ticker, ec, pnl, al in sorted_trades[:8]:
        live_tag = " [LIVE]" if al else ""
        print(f"      ${pnl:+.3f}  {ec}c  {ticker[:50]}{live_tag}")

# === SECTION 3: Was Mar 12-13 actually abnormal? ===
print("\n" + "="*70)
print("SECTION 3: WAS MAR 12-13 ABNORMAL? (daily comparison)")
print("="*70)
all_days = sorted(daily_shadow.keys())
pnls = [daily_shadow[d]["pnl"] for d in all_days]
avg_pnl = sum(pnls) / len(pnls) if pnls else 0
print(f"  Average daily shadow PnL: ${avg_pnl:.2f}")
print(f"  Best day:  ${max(pnls):.2f}")
print(f"  Worst day: ${min(pnls):.2f}")
print(f"  Std dev: ${(sum((p-avg_pnl)**2 for p in pnls)/len(pnls))**0.5:.2f}")
print(f"  Mar 12 shadow: ${daily_shadow.get('2026-03-12', {}).get('pnl', 0):.2f}")
print(f"  Mar 13 shadow: ${daily_shadow.get('2026-03-13', {}).get('pnl', 0):.2f}")
# Was Mar 12 the worst?
ranked = sorted(all_days, key=lambda d: daily_shadow[d]["pnl"])
for i, d in enumerate(ranked):
    if "2026-03-12" in d or "2026-03-13" in d:
        print(f"  {d} ranks #{i+1} worst out of {len(ranked)} days")

# === SECTION 4: Shadow hourly breakdown for bad days ===
print("\n" + "="*70)
print("SECTION 4: MAR 12-13 SHADOW — HOURLY BREAKDOWN (YES 50-97c)")
print("="*70)
for target_day in ["2026-03-12", "2026-03-13"]:
    hourly = defaultdict(lambda: {"w": 0, "l": 0, "pnl": 0.0})
    for r in resolved:
        side = r.get("side", "")
        entry = r.get("entry_price", 0)
        if isinstance(entry, str):
            try: entry = float(entry)
            except: entry = 0
        entry_cents = r.get("entry_price_cents", int(entry * 100))
        if side != "YES" or entry_cents < 50 or entry_cents > 97:
            continue
        entered = r.get("entered_at", "")
        if not entered.startswith(target_day):
            continue
        hour = entered[11:13] if len(entered) > 13 else "??"
        pnl = r.get("settlement_pnl", 0) or 0
        hourly[hour]["pnl"] += pnl
        if pnl >= 0:
            hourly[hour]["w"] += 1
        else:
            hourly[hour]["l"] += 1
    
    print(f"\n  {target_day} entries by hour (UTC):")
    for h in sorted(hourly.keys()):
        hd = hourly[h]
        t = hd["w"] + hd["l"]
        wr = hd["w"]/t*100 if t else 0
        print(f"    {h}:00  {t:3d} trades  {wr:5.0f}% WR  PnL ${hd['pnl']:+.2f}")

# === SECTION 5: Also-live vs shadow-only ===
print("\n" + "="*70)
print("SECTION 5: ALSO-LIVE vs SHADOW-ONLY (all days)")
print("="*70)
live_stats = {"w": 0, "l": 0, "pnl": 0.0}
shadow_only_stats = {"w": 0, "l": 0, "pnl": 0.0}
for r in resolved:
    side = r.get("side", "")
    entry = r.get("entry_price", 0)
    if isinstance(entry, str):
        try: entry = float(entry)
        except: entry = 0
    entry_cents = r.get("entry_price_cents", int(entry * 100))
    if side != "YES" or entry_cents < 50 or entry_cents > 97:
        continue
    pnl = r.get("settlement_pnl", 0) or 0
    also_live = r.get("also_live_trade", False)
    bucket = live_stats if also_live else shadow_only_stats
    if pnl >= 0:
        bucket["w"] += 1
    else:
        bucket["l"] += 1
    bucket["pnl"] += pnl

for label, stats in [("Also-live", live_stats), ("Shadow-only", shadow_only_stats)]:
    t = stats["w"] + stats["l"]
    wr = stats["w"]/t*100 if t else 0
    avg = stats["pnl"]/t if t else 0
    print(f"  {label:15s} {t:4d} trades  {wr:5.0f}% WR  PnL ${stats['pnl']:+.2f}  avg ${avg:.4f}")

# === SECTION 6: Concentration risk ===
print("\n" + "="*70)
print("SECTION 6: CONCENTRATION RISK — Worst expiry hours")
print("="*70)
expiry_groups = defaultdict(list)
for r in resolved:
    side = r.get("side", "")
    entry = r.get("entry_price", 0)
    if isinstance(entry, str):
        try: entry = float(entry)
        except: entry = 0
    entry_cents = r.get("entry_price_cents", int(entry * 100))
    if side != "YES" or entry_cents < 50 or entry_cents > 97:
        continue
    settled = r.get("settled_at", r.get("closed_at", ""))[:13]
    if settled:
        expiry_groups[settled].append(r)

worst_hours = []
for hour, trades in expiry_groups.items():
    pnl = sum(t.get("settlement_pnl", 0) or 0 for t in trades)
    wins = sum(1 for t in trades if t.get("settlement_pnl", 0) or 0 >= 0)
    losses = len(trades) - wins
    underlyings = set()
    for t in trades:
        ticker = t.get("ticker", "")
        if "BTC" in ticker: underlyings.add("BTC")
        elif "ETH" in ticker: underlyings.add("ETH")
        elif "SOL" in ticker: underlyings.add("SOL")
        elif "INX" in ticker: underlyings.add("S&P")
        elif "NASDAQ" in ticker: underlyings.add("NASDAQ")
        elif "HIGH" in ticker or "LOW" in ticker: underlyings.add("Weather")
        else: underlyings.add("Other")
    worst_hours.append((hour, len(trades), wins, losses, pnl, underlyings))

worst_hours.sort(key=lambda x: x[4])
print("  Worst expiry hours (shadow YES 50-97c):")
for hour, n, w, l, pnl, unds in worst_hours[:10]:
    print(f"    {hour}  {n:3d} trades  {w}W/{l}L  PnL ${pnl:+.2f}  underlyings: {','.join(sorted(unds))}")

print("\n  Best expiry hours:")
worst_hours.sort(key=lambda x: -x[4])
for hour, n, w, l, pnl, unds in worst_hours[:5]:
    print(f"    {hour}  {n:3d} trades  {w}W/{l}L  PnL ${pnl:+.2f}  underlyings: {','.join(sorted(unds))}")

# === SECTION 7: Diversification simulation ===
print("\n" + "="*70)
print("SECTION 7: DIVERSIFICATION SIM — Max 1 per underlying per expiry")
print("="*70)
diversified_pnl = 0
diversified_trades = 0
diversified_wins = 0
for hour, trades in expiry_groups.items():
    seen_underlyings = set()
    sorted_trades = sorted(trades, key=lambda t: t.get("entered_at", ""))
    for t in sorted_trades:
        ticker = t.get("ticker", "")
        if "BTC" in ticker: und = "BTC"
        elif "ETH" in ticker: und = "ETH"
        elif "SOL" in ticker: und = "SOL"
        elif "INX" in ticker: und = "S&P"
        elif "NASDAQ" in ticker: und = "NASDAQ"
        elif "HIGH" in ticker or "LOW" in ticker: und = "Weather"
        else: und = ticker[:10]
        if und in seen_underlyings:
            continue
        seen_underlyings.add(und)
        pnl = t.get("settlement_pnl", 0) or 0
        diversified_pnl += pnl
        diversified_trades += 1
        if pnl >= 0:
            diversified_wins += 1

total_undiversified = sum(t.get("settlement_pnl", 0) or 0 for trades in expiry_groups.values() for t in trades)
total_trades_all = sum(len(trades) for trades in expiry_groups.values())
print(f"  Full shadow (YES 50-97c): {total_trades_all} trades, PnL ${total_undiversified:.2f}")
print(f"  Diversified (1/underlying): {diversified_trades} trades, PnL ${diversified_pnl:.2f}")
if diversified_trades > 0:
    print(f"  Diversified WR: {diversified_wins/diversified_trades*100:.1f}%")
print(f"  Trades removed: {total_trades_all - diversified_trades}")
print(f"  PnL difference: ${diversified_pnl - total_undiversified:.2f}")

# Daily diversified
print("\n  Daily comparison:")
daily_div = defaultdict(float)
daily_full = defaultdict(float)
for hour, trades in expiry_groups.items():
    day = hour[:10]
    daily_full[day] += sum(t.get("settlement_pnl", 0) or 0 for t in trades)
    seen = set()
    for t in sorted(trades, key=lambda t: t.get("entered_at", "")):
        ticker = t.get("ticker", "")
        if "BTC" in ticker: und = "BTC"
        elif "ETH" in ticker: und = "ETH"
        elif "SOL" in ticker: und = "SOL"
        elif "INX" in ticker: und = "S&P"
        elif "NASDAQ" in ticker: und = "NASDAQ"
        elif "HIGH" in ticker or "LOW" in ticker: und = "Weather"
        else: und = ticker[:10]
        if und not in seen:
            seen.add(und)
            daily_div[day] += t.get("settlement_pnl", 0) or 0

for day in sorted(daily_full.keys()):
    f = daily_full[day]
    dv = daily_div[day]
    print(f"    {day}  Full: ${f:+.2f}  Diversified: ${dv:+.2f}  Delta: ${dv-f:+.2f}")
