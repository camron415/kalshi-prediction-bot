#!/usr/bin/env python3
"""
Deep strategy analysis answering:
1. ESL removal + per-underlying cap interaction
2. YES-only vs BOTH sides vs NO-only, price range variants
3. Downtrend/momentum detector effectiveness
4. False positive analysis for early exits during momentum
"""
import json, re
from datetime import datetime, timezone
from collections import defaultdict

def parse_iso(s):
    """Parse ISO timestamp with nanosecond precision (truncate to microseconds)"""
    if not s:
        return None
    s = s.replace("Z", "+00:00")
    # Truncate nanoseconds to microseconds: .123456789 -> .123456
    s = re.sub(r'(\.\d{6})\d+', r'\1', s)
    return datetime.fromisoformat(s)

with open("/root/kalshi-bot/data/shadow_positions.json") as f:
    data = json.load(f)

resolved = data["resolved"]
print(f"Total resolved: {len(resolved)}")

# Helper: extract underlying from ticker
def get_underlying(ticker):
    t = ticker.upper()
    if "BTC" in t or "BITCOIN" in t: return "BTC"
    if "ETH" in t or "ETHER" in t: return "ETH"
    if "SOL" in t or "SOLANA" in t: return "SOL"
    if "SPX" in t or "SPY" in t or "SP500" in t or "INX" in t or "INXD" in t: return "S&P"
    if "NDX" in t or "NASDAQ" in t or "COMP" in t or "KXNASDAQD" in t: return "NASDAQ"
    if "TEMP" in t or "WEATHER" in t or "HIGH" in t or "LOW" in t: return "Weather"
    if "KXBTC" in t: return "BTC"
    if "KXETH" in t: return "ETH"
    if "KXSOL" in t: return "SOL"
    if "KXINX" in t or "KXSPX" in t: return "S&P"
    if "KXNDX" in t or "KXCOMP" in t: return "NASDAQ"
    # Try category
    return "Other"

def get_underlying_v2(trade):
    """Use both ticker and category"""
    ticker = trade.get("ticker", "").upper()
    cat = trade.get("category", "").lower()
    
    if "BTC" in ticker or "bitcoin" in cat: return "BTC"
    if "ETH" in ticker or "ether" in cat: return "ETH"  
    if "SOL" in ticker or "solana" in cat: return "SOL"
    if "SPX" in ticker or "INX" in ticker or "sp500" in cat or "s&p" in cat or "INXD" in ticker: return "S&P"
    if "NDX" in ticker or "COMP" in ticker or "nasdaq" in cat: return "NASDAQ"
    if "TEMP" in ticker or "weather" in cat: return "Weather"
    return "Other"

# Enrich trades
for t in resolved:
    t["underlying"] = get_underlying_v2(t)
    t["pnl"] = t.get("settlement_pnl") or 0
    t["entry_cents"] = t.get("entry_price_cents") or int((t.get("entry_price") or 0) * 100)
    t["win"] = 1 if t["pnl"] > 0 else 0
    t["momentum_4h"] = t.get("entry_momentum_4h") or 0
    t["momentum_penalty"] = t.get("entry_momentum_penalty") or 0
    # Parse date
    opened = t.get("opened_at") or t.get("settlement_time_utc") or ""
    if opened:
        try:
            dt = parse_iso(opened)
            t["date"] = dt.strftime("%Y-%m-%d")
            t["hour"] = dt.hour
        except:
            t["date"] = "unknown"
            t["hour"] = -1
    else:
        t["date"] = "unknown"
        t["hour"] = -1

print("=" * 80)
print("SECTION 1: ESL REMOVAL IMPACT — TRADES THAT RECOVERED FROM DEEP LOSS")
print("=" * 80)
# Trades where low_water_mark was very low (near 0) but still won at settlement
# These are the trades ESL removal saves
esl_thresholds = [0.03, 0.05, 0.10]  # LWM thresholds (prices that would have triggered old ESL)
for thresh in esl_thresholds:
    # Trades where LWM dropped below threshold (would have been stopped out)
    would_esl = [t for t in resolved if t.get("low_water_mark") is not None 
                 and t["low_water_mark"] <= thresh and t["entry_cents"] > 0]
    would_esl_wins = [t for t in would_esl if t["win"]]
    would_esl_losses = [t for t in would_esl if not t["win"]]
    
    saved_pnl = sum(t["pnl"] for t in would_esl_wins)
    lost_pnl = sum(t["pnl"] for t in would_esl_losses)
    total_pnl = sum(t["pnl"] for t in would_esl)
    
    print(f"\n  LWM <= {thresh} (would trigger ESL at {thresh*100:.0f}% of entry):")
    print(f"    Total trades: {len(would_esl)}")
    print(f"    Recovered to WIN: {len(would_esl_wins)} ({100*len(would_esl_wins)/max(1,len(would_esl)):.1f}%)")
    print(f"    Settled LOSS: {len(would_esl_losses)}")
    print(f"    Saved PnL (from wins): ${saved_pnl:.2f}")
    print(f"    Unavoidable losses: ${lost_pnl:.2f}")  
    print(f"    Net impact of NO ESL: ${total_pnl:.2f}")
    if would_esl_wins:
        print(f"    Avg recovery win: ${saved_pnl/len(would_esl_wins):.4f}")
    
# Now cross with per-underlying cap
print("\n  --- ESL + Per-Underlying Cap Interaction ---")
print("  With per-underlying cap, fewer correlated positions open simultaneously,")
print("  so the damage from deep losses is naturally limited.")
# Simulate: trades that had LWM <= 0.05 grouped by underlying
deep_loss_by_underlying = defaultdict(list)
for t in resolved:
    if t.get("low_water_mark") is not None and t["low_water_mark"] <= 0.05:
        deep_loss_by_underlying[t["underlying"]].append(t)

for ul, trades in sorted(deep_loss_by_underlying.items(), key=lambda x: -len(x[1])):
    wins = sum(1 for t in trades if t["win"])
    total_pnl = sum(t["pnl"] for t in trades)
    print(f"    {ul}: {len(trades)} deep-loss trades, {wins} recovered to win, net ${total_pnl:.2f}")


print("\n" + "=" * 80)
print("SECTION 2: STRATEGY COMPARISON — YES vs NO vs BOTH, PRICE RANGES")
print("=" * 80)

def eval_strategy(trades, label):
    if not trades:
        return
    total_pnl = sum(t["pnl"] for t in trades)
    wins = sum(1 for t in trades if t["win"])
    wr = 100 * wins / len(trades) if trades else 0
    days = len(set(t["date"] for t in trades if t["date"] != "unknown"))
    daily = total_pnl / max(1, days)
    avg_pnl = total_pnl / len(trades)
    print(f"  {label}:")
    print(f"    Trades: {len(trades)}, WR: {wr:.1f}%, Total: ${total_pnl:.2f}, Daily: ${daily:.2f}/day, Avg: ${avg_pnl:.4f}/trade")
    return {"trades": len(trades), "wr": wr, "total": total_pnl, "daily": daily, "label": label}

# Current strategy: YES only, 50-97c
yes_trades = [t for t in resolved if t.get("side") == "YES"]
no_trades = [t for t in resolved if t.get("side") == "NO"]

print(f"\n  Total YES: {len(yes_trades)}, Total NO: {len(no_trades)}")

# Price range variants
ranges = [
    ("40-97c", 40, 97),
    ("45-97c", 45, 97),
    ("50-97c (CURRENT)", 50, 97),
    ("55-97c", 55, 97),
    ("60-97c", 60, 97),
    ("65-97c", 65, 97),
    ("50-95c", 50, 95),
    ("50-93c", 50, 93),
    ("50-90c", 50, 90),
    ("55-95c", 55, 95),
    ("60-95c", 60, 95),
]

print("\n  --- YES-Only Variants ---")
results = []
for label, lo, hi in ranges:
    filtered = [t for t in yes_trades if lo <= t["entry_cents"] <= hi]
    r = eval_strategy(filtered, f"YES {label}")
    if r: results.append(r)

print("\n  --- NO-Only Variants ---")
for label, lo, hi in ranges:
    filtered = [t for t in no_trades if lo <= t["entry_cents"] <= hi]
    r = eval_strategy(filtered, f"NO {label}")
    if r: results.append(r)

print("\n  --- BOTH Sides Variants ---")
for label, lo, hi in ranges:
    filtered = [t for t in resolved if lo <= t["entry_cents"] <= hi]
    r = eval_strategy(filtered, f"BOTH {label}")
    if r: results.append(r)

# Sort by daily PnL
print("\n  --- TOP 10 by Daily PnL ---")
results.sort(key=lambda x: -x["daily"])
for i, r in enumerate(results[:10]):
    print(f"    #{i+1}: {r['label']} — ${r['daily']:.2f}/day, {r['wr']:.1f}% WR, {r['trades']} trades, ${r['total']:.2f} total")

# Sort by win rate
print("\n  --- TOP 10 by Win Rate ---")
results.sort(key=lambda x: -x["wr"])
for i, r in enumerate(results[:10]):
    print(f"    #{i+1}: {r['label']} — {r['wr']:.1f}% WR, ${r['daily']:.2f}/day, {r['trades']} trades")


print("\n" + "=" * 80)
print("SECTION 3: DOWNTREND/MOMENTUM ANALYSIS — WHEN MOMENTUM IS NEGATIVE")
print("=" * 80)

# Group trades by momentum bucket
crypto_trades = [t for t in resolved if t["underlying"] in ("BTC", "ETH", "SOL")]
index_trades = [t for t in resolved if t["underlying"] in ("S&P", "NASDAQ")]

def analyze_momentum_bucket(trades, label):
    if not trades:
        print(f"  {label}: no trades")
        return
        
    buckets = {
        "Strong up (>3%)": [t for t in trades if t["momentum_4h"] > 0.03],
        "Up (1-3%)": [t for t in trades if 0.01 < t["momentum_4h"] <= 0.03],
        "Slightly up (0-1%)": [t for t in trades if 0 < t["momentum_4h"] <= 0.01],
        "Flat (0%)": [t for t in trades if t["momentum_4h"] == 0],
        "Slightly down (-1-0%)": [t for t in trades if -0.01 <= t["momentum_4h"] < 0],
        "Down (-3 to -1%)": [t for t in trades if -0.03 <= t["momentum_4h"] < -0.01],
        "Strong down (<-3%)": [t for t in trades if t["momentum_4h"] < -0.03],
    }
    
    print(f"\n  {label}:")
    for bucket_name, bucket_trades in buckets.items():
        if not bucket_trades:
            continue
        wins = sum(1 for t in bucket_trades if t["win"])
        wr = 100 * wins / len(bucket_trades)
        pnl = sum(t["pnl"] for t in bucket_trades)
        avg = pnl / len(bucket_trades)
        print(f"    {bucket_name}: {len(bucket_trades)} trades, {wr:.1f}% WR, ${pnl:.2f} total, ${avg:.4f}/trade")

analyze_momentum_bucket(crypto_trades, "Crypto (BTC/ETH/SOL)")
analyze_momentum_bucket(index_trades, "Index (S&P/NASDAQ)")
analyze_momentum_bucket(resolved, "All trades")

# Key question: If we BLOCKED trades when momentum_4h < -2%, what would we save?
print("\n  --- BLOCKING TRADES at Momentum Thresholds ---")
thresh_list = [-0.01, -0.015, -0.02, -0.025, -0.03]
yes_50_97 = [t for t in yes_trades if 50 <= t["entry_cents"] <= 97]
baseline_pnl = sum(t["pnl"] for t in yes_50_97)
baseline_count = len(yes_50_97)
baseline_days = len(set(t["date"] for t in yes_50_97 if t["date"] != "unknown"))
print(f"  Baseline (YES 50-97c, no blocking): {baseline_count} trades, ${baseline_pnl:.2f} total, ${baseline_pnl/max(1,baseline_days):.2f}/day")

for thresh in thresh_list:
    # Only block crypto/index trades with negative momentum
    blocked = []
    passed = []
    for t in yes_50_97:
        if t["underlying"] in ("BTC", "ETH", "SOL", "S&P", "NASDAQ") and t["momentum_4h"] < thresh:
            blocked.append(t)
        else:
            passed.append(t)
    
    blocked_pnl = sum(t["pnl"] for t in blocked)
    blocked_wins = sum(1 for t in blocked if t["win"])
    passed_pnl = sum(t["pnl"] for t in passed)
    passed_days = len(set(t["date"] for t in passed if t["date"] != "unknown"))
    
    false_pos = blocked_wins  # Wins we would have missed
    true_pos = len(blocked) - blocked_wins  # Losses we avoided
    
    print(f"\n  Block when 4h momentum < {thresh*100:.1f}%:")
    print(f"    Blocked: {len(blocked)} trades ({blocked_wins} would-be wins, {true_pos} losses avoided)")
    print(f"    False positive rate: {100*false_pos/max(1,len(blocked)):.1f}% (wins we miss)")
    print(f"    PnL of blocked trades: ${blocked_pnl:.2f} ({'saved' if blocked_pnl < 0 else 'LOST opportunity'})")
    print(f"    Remaining: {len(passed)} trades, ${passed_pnl:.2f} total, ${passed_pnl/max(1,passed_days):.2f}/day")
    print(f"    Net improvement: ${passed_pnl - baseline_pnl:+.2f}/day vs baseline")


print("\n" + "=" * 80)
print("SECTION 4: MOMENTUM-BASED EARLY EXIT SIMULATION")
print("=" * 80)
# For trades that LOST, what was the momentum at entry?
# Could monitoring momentum DURING the trade have helped exit early?

print("\n  --- Losing trades by entry momentum ---")
losers = [t for t in yes_50_97 if not t["win"]]
winners = [t for t in yes_50_97 if t["win"]]
print(f"  Total losers: {len(losers)}, Total winners: {len(winners)}")

# Losing trades with negative 4h momentum at entry
neg_mom_losers = [t for t in losers if t["momentum_4h"] < 0]
neg_mom_winners = [t for t in winners if t["momentum_4h"] < 0]
print(f"\n  Trades entered during negative 4h momentum:")
print(f"    Losers: {len(neg_mom_losers)} (avg mom: {sum(t['momentum_4h'] for t in neg_mom_losers)/max(1,len(neg_mom_losers)):.2f}%)")
print(f"    Winners: {len(neg_mom_winners)} (avg mom: {sum(t['momentum_4h'] for t in neg_mom_winners)/max(1,len(neg_mom_winners)):.2f}%)")
print(f"    If we exited/blocked all neg momentum: miss ${sum(t['pnl'] for t in neg_mom_winners):.2f} in wins, avoid ${sum(t['pnl'] for t in neg_mom_losers):.2f} in losses")

# LWM analysis: How low do winning trades typically go?
print("\n  --- How low do WINNING trades dip before recovering? ---")
win_lwms = [t["low_water_mark"] for t in winners if t.get("low_water_mark") is not None and t["low_water_mark"] > 0]
if win_lwms:
    import statistics
    win_lwms.sort()
    print(f"    Count: {len(win_lwms)}")
    print(f"    Mean LWM: {statistics.mean(win_lwms):.4f}")
    print(f"    Median LWM: {statistics.median(win_lwms):.4f}")
    print(f"    10th percentile: {win_lwms[len(win_lwms)//10]:.4f}")
    print(f"    5th percentile: {win_lwms[len(win_lwms)//20]:.4f}")
    print(f"    Winners that dipped below 0.10: {sum(1 for l in win_lwms if l < 0.10)}")
    print(f"    Winners that dipped below 0.05: {sum(1 for l in win_lwms if l < 0.05)}")
    print(f"    Winners that dipped below 0.03: {sum(1 for l in win_lwms if l < 0.03)}")

loss_lwms = [t["low_water_mark"] for t in losers if t.get("low_water_mark") is not None]
if loss_lwms:
    print(f"\n  --- How low do LOSING trades go? ---")
    print(f"    Count: {len(loss_lwms)}")
    print(f"    Mean LWM: {statistics.mean(loss_lwms):.4f}")
    print(f"    Median LWM: {statistics.median(loss_lwms):.4f}")
    print(f"    Losers at LWM=0 (total loss): {sum(1 for l in loss_lwms if l == 0)}")


print("\n" + "=" * 80)
print("SECTION 5: PER-UNDERLYING CAP SIMULATION")
print("=" * 80)
# Simulate MAX_POSITIONS_PER_UNDERLYING = 2 and 3
# For each date+expiry_hour, limit to N per underlying

from collections import Counter

def simulate_per_underlying_cap(trades, max_per_ul):
    """Simulate limiting positions per underlying per expiry window"""
    # Sort by opened_at
    sorted_trades = sorted(trades, key=lambda t: t.get("opened_at") or "")
    
    # Track open positions per underlying at any given time
    accepted = []
    rejected = []
    
    # Group by date + rough expiry window (2-hour buckets)
    for t in sorted_trades:
        date = t.get("date", "unknown")
        hour = t.get("hour", 0)
        bucket = f"{date}-{hour//2}"
        underlying = t["underlying"]
        
        # Count how many of this underlying already in this bucket
        same_ul_count = sum(1 for a in accepted 
                          if a["underlying"] == underlying 
                          and f"{a.get('date','')}-{a.get('hour',0)//2}" == bucket)
        
        if same_ul_count < max_per_ul:
            accepted.append(t)
        else:
            rejected.append(t)
    
    return accepted, rejected

for cap in [1, 2, 3, 4]:
    accepted, rejected = simulate_per_underlying_cap(yes_50_97, cap)
    acc_pnl = sum(t["pnl"] for t in accepted)
    rej_pnl = sum(t["pnl"] for t in rejected)
    acc_wins = sum(1 for t in accepted if t["win"])
    acc_days = len(set(t["date"] for t in accepted if t["date"] != "unknown"))
    
    print(f"\n  MAX_PER_UNDERLYING = {cap}:")
    print(f"    Accepted: {len(accepted)} trades, {100*acc_wins/max(1,len(accepted)):.1f}% WR, ${acc_pnl:.2f} total, ${acc_pnl/max(1,acc_days):.2f}/day")
    print(f"    Rejected: {len(rejected)} trades, ${rej_pnl:.2f} PnL missed")

    # Show impact on worst days
    worst_days = defaultdict(float)
    for t in accepted:
        worst_days[t["date"]] += t["pnl"]
    sorted_days = sorted(worst_days.items(), key=lambda x: x[1])
    print(f"    Worst day: {sorted_days[0][0]} ${sorted_days[0][1]:.2f}" if sorted_days else "")
    print(f"    Best day: {sorted_days[-1][0]} ${sorted_days[-1][1]:.2f}" if sorted_days else "")


print("\n" + "=" * 80)
print("SECTION 6: COMBINED — PER-UNDERLYING CAP + MOMENTUM BLOCK")
print("=" * 80)
# Best combination: cap per underlying AND block heavy downtrends

combos = [
    (3, -0.02), (3, -0.015), (3, -0.03),
    (2, -0.02), (2, -0.015), (2, -0.03),
    (4, -0.02), (4, -0.015),
]

print(f"  Baseline: {baseline_count} trades, ${baseline_pnl:.2f} total, ${baseline_pnl/max(1,baseline_days):.2f}/day")

for cap, mom_thresh in combos:
    # First apply momentum block
    mom_filtered = []
    for t in yes_50_97:
        if t["underlying"] in ("BTC", "ETH", "SOL", "S&P", "NASDAQ") and t["momentum_4h"] != 0 and t["momentum_4h"] < mom_thresh:
            continue
        mom_filtered.append(t)
    
    # Then apply per-underlying cap
    accepted, rejected = simulate_per_underlying_cap(mom_filtered, cap)
    
    acc_pnl = sum(t["pnl"] for t in accepted)
    acc_wins = sum(1 for t in accepted if t["win"])
    acc_days = len(set(t["date"] for t in accepted if t["date"] != "unknown"))
    
    # Worst day
    day_pnl = defaultdict(float)
    for t in accepted:
        day_pnl[t["date"]] += t["pnl"]
    worst = min(day_pnl.values()) if day_pnl else 0
    
    print(f"\n  Cap={cap}, Block momentum<{mom_thresh*100:.1f}%:")
    print(f"    Trades: {len(accepted)}, WR: {100*acc_wins/max(1,len(accepted)):.1f}%, Total: ${acc_pnl:.2f}, Daily: ${acc_pnl/max(1,acc_days):.2f}/day")
    print(f"    Worst day: ${worst:.2f}, Improvement: ${acc_pnl - baseline_pnl:+.2f} total")


print("\n" + "=" * 80)
print("SECTION 7: CATEGORY/ASSET BREAKDOWN")
print("=" * 80)
# Show per-underlying performance
ul_stats = defaultdict(lambda: {"trades": 0, "wins": 0, "pnl": 0})
for t in yes_50_97:
    ul = t["underlying"]
    ul_stats[ul]["trades"] += 1
    ul_stats[ul]["wins"] += t["win"]
    ul_stats[ul]["pnl"] += t["pnl"]

for ul, s in sorted(ul_stats.items(), key=lambda x: -x[1]["pnl"]):
    wr = 100 * s["wins"] / max(1, s["trades"])
    print(f"  {ul}: {s['trades']} trades, {wr:.1f}% WR, ${s['pnl']:.2f} total, ${s['pnl']/max(1,s['trades']):.4f}/trade")


print("\n" + "=" * 80)
print("SUMMARY & RECOMMENDATIONS")
print("=" * 80)
print("  See above data for detailed analysis.")
print("  Key questions answered:")
print("  1. ESL removal impact — Section 1")
print("  2. Strategy variants — Section 2")
print("  3. Momentum blocking — Section 3")
print("  4. Early exit analysis — Section 4")
print("  5. Per-underlying cap — Section 5")
print("  6. Best combo — Section 6")
print("  7. Asset breakdown — Section 7")
print("  8. High take-profit analysis — Section 8")


# ══════════════════════════════════════════════════════════════════════════════
print("\n\n" + "=" * 80)
print("SECTION 8: HIGH TAKE-PROFIT THRESHOLD ANALYSIS")
print("  Would exiting at 95c, 97c, 98c, 99c beat hold-to-settlement?")
print("=" * 80)

# Use the already-filtered yes_50_97 set enriched earlier
tp_trades = []
for t in yes_50_97:
    hwm = t.get("high_water_mark") or 0
    lwm = t.get("low_water_mark") or 0
    if hwm <= 0:
        continue  # skip trades without price tracking data
    tp_trades.append(t)

hold_pnl = sum(t["pnl"] for t in tp_trades)
hold_wins = sum(1 for t in tp_trades if t["win"])
print(f"\n  Trades with HWM data: {len(tp_trades)} (hold PnL: ${hold_pnl:.2f}, WR: {100*hold_wins/max(1,len(tp_trades)):.1f}%)")

# ── 8a: Absolute price TP sweep ──
print(f"\n  {'TP':>4s} | {'Hit':>5s} | {'TP PnL':>9s} | {'Hold PnL':>9s} | {'Delta':>9s} | {'Saved':>5s} | {'Missed':>6s} | {'c/trade':>8s}")
print("  " + "-" * 78)

tp_thresholds = [0.90, 0.92, 0.93, 0.94, 0.95, 0.96, 0.97, 0.98, 0.99]
for tp in tp_thresholds:
    tp_total = 0
    saved = 0
    missed = 0
    reached = 0
    for t in tp_trades:
        hwm = t.get("high_water_mark", 0)
        ep = t.get("entry_price", 0) or t.get("entry_market_price", 0) or 0
        if hwm >= tp:
            reached += 1
            tp_total += tp - ep
            if t["pnl"] <= 0:
                saved += 1
            else:
                missed += 1
        else:
            tp_total += t["pnl"]
    delta = tp_total - hold_pnl
    avg = tp_total / max(1, len(tp_trades)) * 100
    marker = " <<<" if delta > 0 else ""
    print(f"  {tp*100:4.0f} | {reached:5d} | ${tp_total:+7.2f} | ${hold_pnl:+7.2f} | ${delta:+7.2f} | {saved:5d} | {missed:6d} | {avg:+6.2f}c{marker}")

# ── 8b: By entry price bucket ──
print(f"\n  BEST TP BY ENTRY PRICE BUCKET:")
tp_buckets = [(50, 60), (60, 70), (70, 80), (80, 90), (90, 97)]
for lo, hi in tp_buckets:
    bt = [t for t in tp_trades if lo <= int((t.get("entry_price",0) or t.get("entry_market_price",0) or 0) * 100) <= hi]
    if len(bt) < 20:
        continue
    bhold = sum(t["pnl"] for t in bt)
    best_tp = None
    best_delta = -999
    for tp in tp_thresholds:
        tp_pnl = 0
        for t in bt:
            hwm = t.get("high_water_mark", 0)
            ep = t.get("entry_price", 0) or t.get("entry_market_price", 0) or 0
            if hwm >= tp:
                tp_pnl += tp - ep
            else:
                tp_pnl += t["pnl"]
        delta = tp_pnl - bhold
        if delta > best_delta:
            best_delta = delta
            best_tp = tp
    print(f"    {lo}-{hi}c ({len(bt)} trades): Best TP={best_tp*100:.0f}c delta=${best_delta:+.2f} ({best_delta/len(bt)*100:+.2f}c/trade)")

# ── 8c: Reversal forensics for 95c ──
hit_95 = [t for t in tp_trades if (t.get("high_water_mark") or 0) >= 0.95]
rev_95 = [t for t in hit_95 if t["pnl"] <= 0]
win_95 = [t for t in hit_95 if t["pnl"] > 0]
print(f"\n  REVERSAL FORENSICS (95c threshold):")
print(f"    Trades hitting 95c+: {len(hit_95)}")
print(f"    Reversed to loss: {len(rev_95)} ({100*len(rev_95)/max(1,len(hit_95)):.1f}%) — these would be SAVED")
print(f"    Held to win: {len(win_95)} — these lose {len(win_95)}x ~5c opp cost")
if rev_95:
    rev_lost = sum(t["pnl"] for t in rev_95)
    rev_saved = sum(0.95 - (t.get("entry_price",0) or t.get("entry_market_price",0) or 0) for t in rev_95)
    print(f"    Reversal losses avoided: ${rev_saved - rev_lost:.2f}")

# ── 8d: Combined TP + SL ──
print(f"\n  COMBINED TP + SL STRATEGIES:")
print(f"  {'Strategy':30s} | {'PnL':>9s} | {'c/trade':>8s} | {'Delta':>9s}")
print("  " + "-" * 65)
print(f"  {'HOLD (baseline)':30s} | ${hold_pnl:+7.2f} | {hold_pnl/max(1,len(tp_trades))*100:+6.2f}c | $  0.00")

for sl in [None, 0.15, 0.25, 0.30]:
    for tp in [None, 0.95, 0.97, 0.99]:
        if sl is None and tp is None:
            continue
        combo = 0
        for t in tp_trades:
            ep = t.get("entry_price", 0) or t.get("entry_market_price", 0) or 0
            hwm = t.get("high_water_mark", 0)
            lwm = t.get("low_water_mark", 0)
            sl_hit = sl is not None and lwm <= ep * (1 - sl)
            tp_hit = tp is not None and hwm >= tp
            if tp_hit and not sl_hit:
                combo += tp - ep
            elif sl_hit and not tp_hit:
                combo += -(ep * sl)
            elif tp_hit and sl_hit:
                combo += tp - ep if (tp - ep) < (ep - lwm) else -(ep * sl)
            else:
                combo += t["pnl"]
        delta = combo - hold_pnl
        sl_s = f"SL{int(sl*100)}%" if sl else "no SL"
        tp_s = f"TP{int(tp*100)}c" if tp else "no TP"
        marker = " <<<" if delta > 0 else ""
        print(f"  {tp_s + ' + ' + sl_s:30s} | ${combo:+7.2f} | {combo/max(1,len(tp_trades))*100:+6.2f}c | ${delta:+7.2f}{marker}")
