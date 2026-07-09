#!/usr/bin/env python3
"""
Bucket vs Threshold Market Analysis + Stale Cancel Impact
==========================================================
1. Full bucket vs threshold performance comparison
2. Bucket performance by asset class
3. Entry price + side breakdown
4. Stale cancel opportunity cost estimation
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
    print("ERROR: shadow_positions.json not found"); sys.exit(1)

def parse_iso(s):
    if not s: return None
    s = s.replace("Z", "+00:00")
    s = re.sub(r'(\.\d{6})\d+', r'\1', s)
    try: return datetime.fromisoformat(s)
    except: return None

resolved = data["resolved"]
live_start = "2026-03-05"

def classify(ticker):
    """Classify ticker as bucket (B-prefix) or threshold (T-prefix)"""
    parts = ticker.split('-')
    if len(parts) >= 3:
        last = parts[-1]
        if last.startswith('B') and len(last) > 1 and last[1:2].isdigit():
            return "bucket"
        elif last.startswith('T') and len(last) > 1 and last[1:2].isdigit():
            return "threshold"
    return "other"

def get_asset(ticker):
    """Extract asset from ticker"""
    t = ticker.upper()
    if "KXBTC" in t: return "BTC"
    if "KXETH" in t: return "ETH"
    if "KXSOL" in t: return "SOL"
    if "KXDOGE" in t: return "DOGE"
    if "KXLTC" in t: return "LTC"
    if "KXLINK" in t: return "LINK"
    if "KXADA" in t: return "ADA"
    if "KXXRP" in t: return "XRP"
    if "KXAVAX" in t: return "AVAX"
    if "KXSP" in t or "KXSPY" in t: return "S&P"
    if "KXNASDAQ" in t or "KXQQ" in t: return "NASDAQ"
    if "KXDOW" in t or "KXDJIA" in t: return "DOW"
    if "KXINX" in t or "KXRUSS" in t: return "RUSSELL"
    return "OTHER"

def get_market_type(ticker):
    """Daily vs hourly"""
    parts = ticker.split('-')
    if len(parts) >= 2:
        seg = parts[1]
        # Hourly has H in the middle like 26MAR13H1400
        if 'H' in seg[5:]:
            return "hourly"
    return "daily"

# Process all resolved positions
all_trades = []
for r in resolved:
    side = r.get("side", "").upper()
    ep = r.get("entry_price", 0) or r.get("entry_market_price", 0) or 0
    spnl = r.get("settlement_pnl") or 0
    ticker = r.get("ticker", "")
    status = r.get("status", "")
    opened = r.get("opened_at", "")
    updates = r.get("price_update_count", 0) or 0
    passed = r.get("passed_all_filters", False)
    
    if status not in ("settled", "expired", "resolved"): continue
    
    mtype = classify(ticker)
    asset = get_asset(ticker)
    market = get_market_type(ticker)
    dt = parse_iso(opened)
    date_str = dt.strftime("%Y-%m-%d") if dt else "unknown"
    
    all_trades.append({
        "ticker": ticker,
        "side": side,
        "entry": ep,
        "entry_cents": int(ep * 100),
        "settlement_pnl": spnl,
        "won": spnl > 0,
        "date": date_str,
        "mtype": mtype,  # bucket, threshold, other
        "asset": asset,
        "market": market,  # daily, hourly
        "passed_filters": passed,
        "updates": updates,
    })

# ══════════════════════════════════════════════════════════════════
print("=" * 90)
print("SECTION 1: BUCKET vs THRESHOLD MARKET PERFORMANCE")
print("=" * 90)

for period_label, date_filter in [("ALL TIME (full shadow)", None), (f"LIVE PERIOD (>= {live_start})", live_start)]:
    trades = [t for t in all_trades if (date_filter is None or t["date"] >= date_filter)]
    
    print(f"\n{'─' * 90}")
    print(f"  {period_label} ({len(trades)} total resolved)")
    print(f"{'─' * 90}")
    
    for mtype_label, mtype_filter in [("BUCKET (B-prefix)", "bucket"), ("THRESHOLD (T-prefix)", "threshold")]:
        sub = [t for t in trades if t["mtype"] == mtype_filter]
        if not sub:
            print(f"\n  {mtype_label}: No trades")
            continue
            
        n = len(sub)
        pnl = sum(t["settlement_pnl"] for t in sub)
        wins = sum(1 for t in sub if t["won"])
        losses = sum(1 for t in sub if not t["won"])
        wr = 100 * wins / n
        avg = pnl / n * 100
        
        print(f"\n  {mtype_label}")
        print(f"    Trades: {n} | PnL: ${pnl:.2f} | WR: {wr:.1f}% | Avg: {avg:.2f}c/trade")
        
        # By side
        for side in ["YES", "NO"]:
            ss = [t for t in sub if t["side"] == side]
            if not ss: continue
            sp = sum(t["settlement_pnl"] for t in ss)
            sw = sum(1 for t in ss if t["won"])
            swr = 100 * sw / len(ss) if ss else 0
            print(f"    {side}: {len(ss)} trades, ${sp:.2f}, WR {swr:.1f}%")
        
        # By asset
        asset_stats = defaultdict(lambda: {"n": 0, "pnl": 0, "wins": 0})
        for t in sub:
            a = asset_stats[t["asset"]]
            a["n"] += 1
            a["pnl"] += t["settlement_pnl"]
            a["wins"] += 1 if t["won"] else 0
        
        print(f"    By asset:")
        for asset, s in sorted(asset_stats.items(), key=lambda x: -x[1]["n"]):
            wr_a = 100 * s["wins"] / s["n"] if s["n"] else 0
            avg_a = s["pnl"] / s["n"] * 100 if s["n"] else 0
            marker = " <<<BAD" if wr_a < 45 and s["n"] >= 20 else (" <<<GOOD" if wr_a > 60 and s["n"] >= 20 else "")
            print(f"      {asset:>8s}: {s['n']:>4d} trades, ${s['pnl']:>7.2f}, WR {wr_a:.1f}%, avg {avg_a:+.2f}c{marker}")
        
        # By entry price bucket
        print(f"    By entry price:")
        for lo, hi in [(0, 30), (30, 50), (50, 60), (60, 70), (70, 80), (80, 90), (90, 100)]:
            eb = [t for t in sub if lo <= t["entry_cents"] < hi]
            if not eb or len(eb) < 5: continue
            ep_pnl = sum(t["settlement_pnl"] for t in eb)
            ep_wins = sum(1 for t in eb if t["won"])
            ep_wr = 100 * ep_wins / len(eb)
            print(f"      {lo}-{hi}c: {len(eb):>4d} trades, ${ep_pnl:>7.2f}, WR {ep_wr:.1f}%")
        
        # Daily vs hourly
        for m in ["daily", "hourly"]:
            mm = [t for t in sub if t["market"] == m]
            if not mm: continue
            mp = sum(t["settlement_pnl"] for t in mm)
            mw = sum(1 for t in mm if t["won"])
            mwr = 100 * mw / len(mm) if mm else 0
            print(f"    {m.title():>8s}: {len(mm)} trades, ${mp:.2f}, WR {mwr:.1f}%")

# ══════════════════════════════════════════════════════════════════
print(f"\n\n{'=' * 90}")
print("SECTION 2: YES-ONLY ANALYSIS (our strategy)")
print("=" * 90)

for period_label, date_filter in [("ALL TIME", None), (f"LIVE PERIOD (>= {live_start})", live_start)]:
    trades = [t for t in all_trades if (date_filter is None or t["date"] >= date_filter) and t["side"] == "YES"]
    
    print(f"\n{'─' * 90}")
    print(f"  {period_label} — YES side only ({len(trades)} trades)")
    print(f"{'─' * 90}")
    
    bucket = [t for t in trades if t["mtype"] == "bucket"]
    thresh = [t for t in trades if t["mtype"] == "threshold"]
    
    for label, sub in [("BUCKET", bucket), ("THRESHOLD", thresh)]:
        if not sub: continue
        n = len(sub)
        pnl = sum(t["settlement_pnl"] for t in sub)
        wins = sum(1 for t in sub if t["won"])
        wr = 100 * wins / n
        avg_pnl = pnl / n * 100
        
        # Filter to 50-97c like our SL analysis
        good = [t for t in sub if 50 <= t["entry_cents"] <= 97]
        if good:
            gp = sum(t["settlement_pnl"] for t in good)
            gw = sum(1 for t in good if t["won"])
            gwr = 100 * gw / len(good)
            gavg = gp / len(good) * 100
        else:
            gp = gw = gwr = gavg = 0
        
        print(f"\n  {label}: {n} total | ${pnl:.2f} | WR {wr:.1f}% | avg {avg_pnl:.2f}c")
        if good:
            print(f"    50-97c entries: {len(good)} trades | ${gp:.2f} | WR {gwr:.1f}% | avg {gavg:.2f}c")

# ══════════════════════════════════════════════════════════════════
print(f"\n\n{'=' * 90}")
print("SECTION 3: HYPOTHETICAL — WHAT IF WE EXCLUDED BUCKETS?")
print("=" * 90)

for period_label, date_filter in [("ALL TIME", None), (f"LIVE PERIOD (>= {live_start})", live_start)]:
    yes_trades = [t for t in all_trades if (date_filter is None or t["date"] >= date_filter) and t["side"] == "YES" and 50 <= t["entry_cents"] <= 97]
    
    all_pnl = sum(t["settlement_pnl"] for t in yes_trades)
    all_wr = 100 * sum(1 for t in yes_trades if t["won"]) / len(yes_trades) if yes_trades else 0
    
    no_bucket = [t for t in yes_trades if t["mtype"] != "bucket"]
    nb_pnl = sum(t["settlement_pnl"] for t in no_bucket)
    nb_wr = 100 * sum(1 for t in no_bucket if t["won"]) / len(no_bucket) if no_bucket else 0
    
    bucket_only = [t for t in yes_trades if t["mtype"] == "bucket"]
    b_pnl = sum(t["settlement_pnl"] for t in bucket_only)
    b_wr = 100 * sum(1 for t in bucket_only if t["won"]) / len(bucket_only) if bucket_only else 0
    
    print(f"\n  {period_label} (YES, 50-97c entries):")
    print(f"    ALL:           {len(yes_trades)} trades, ${all_pnl:.2f}, WR {all_wr:.1f}%, avg {all_pnl/len(yes_trades)*100 if yes_trades else 0:.2f}c")
    print(f"    THRESHOLD ONLY: {len(no_bucket)} trades, ${nb_pnl:.2f}, WR {nb_wr:.1f}%, avg {nb_pnl/len(no_bucket)*100 if no_bucket else 0:.2f}c")
    print(f"    BUCKET ONLY:   {len(bucket_only)} trades, ${b_pnl:.2f}, WR {b_wr:.1f}%, avg {b_pnl/len(bucket_only)*100 if bucket_only else 0:.2f}c")
    
    if yes_trades and no_bucket:
        delta = nb_pnl - all_pnl
        nb_avg = nb_pnl / len(no_bucket) * 100
        all_avg = all_pnl / len(yes_trades) * 100
        print(f"    Impact of removing buckets: ${b_pnl:.2f} removed, avg improves {all_avg:.2f}c → {nb_avg:.2f}c")

# ══════════════════════════════════════════════════════════════════
print(f"\n\n{'=' * 90}")
print("SECTION 4: BUCKET MARKET DEEP DIVE BY ASSET + ENTRY RANGE")
print("=" * 90)

yes_buckets = [t for t in all_trades if t["mtype"] == "bucket" and t["side"] == "YES"]
print(f"\n  Total YES bucket trades: {len(yes_buckets)}")

asset_groups = defaultdict(list)
for t in yes_buckets:
    asset_groups[t["asset"]].append(t)

for asset in sorted(asset_groups.keys(), key=lambda a: -len(asset_groups[a])):
    sub = asset_groups[asset]
    n = len(sub)
    pnl = sum(t["settlement_pnl"] for t in sub)
    wins = sum(1 for t in sub if t["won"])
    wr = 100 * wins / n
    avg = pnl / n * 100
    
    print(f"\n  {asset}: {n} trades, ${pnl:.2f}, WR {wr:.1f}%, avg {avg:.2f}c")
    
    for lo, hi in [(0, 30), (30, 50), (50, 60), (60, 70), (70, 80), (80, 90), (90, 100)]:
        eb = [t for t in sub if lo <= t["entry_cents"] < hi]
        if not eb or len(eb) < 3: continue
        ep = sum(t["settlement_pnl"] for t in eb)
        ew = sum(1 for t in eb if t["won"])
        ewr = 100 * ew / len(eb)
        marker = " <<<" if ewr < 40 else ""
        print(f"    {lo:>3d}-{hi}c: {len(eb):>3d} trades, ${ep:>6.2f}, WR {ewr:.1f}%{marker}")

# ══════════════════════════════════════════════════════════════════
print(f"\n\n{'=' * 90}")
print("SECTION 5: STALE CANCEL OPPORTUNITY COST ESTIMATE")
print("=" * 90)

# Shadow positions that passed all filters = live-eligible signals
# If stale cancel blocks them, we miss them
# Estimate by looking at how many shadow-resolved trades came from recently-stale tickers

# We can approximate by looking at fill rate and what happens when signals aren't filled
all_resolved = [t for t in all_trades if t["date"] >= live_start and t["side"] == "YES"]
passed = [t for t in all_resolved if t.get("passed_filters")]
not_passed = [t for t in all_resolved if not t.get("passed_filters")]

print(f"\n  Since {live_start}:")
print(f"    Total resolved (YES): {len(all_resolved)}")
print(f"    Avg PnL/trade: {sum(t['settlement_pnl'] for t in all_resolved)/len(all_resolved)*100 if all_resolved else 0:.2f}c")

# Estimate: 919 stale cancels total, each blocks for 10 min
# With ~5 min cycles, that means 2 cycles blocked per stale cancel
# If 1 signal per cycle hits that ticker, ~1-2 missed signals per stale cancel
# But most signals repeat, so it's really about unique opportunities missed
print(f"\n  Stale cancel mechanics:")
print(f"    919 stale cancels (from logs)")
print(f"    Each blocks ticker for 10 min (STALE_CANCEL_COOLDOWN_SECS=600)")
print(f"    6,783 times a signal was blocked by 'cooldown active'")
print(f"    ~18 filled entries in same period")
print(f"    Unfilled rate: 919 / (919 + 18) = {919/(919+18)*100:.1f}%")
print(f"    If we extended to 15 or 20 min maker time, some of those 919 might fill")
print(f"    If avg shadow PnL = {sum(t['settlement_pnl'] for t in all_resolved)/len(all_resolved)*100 if all_resolved else 0:.2f}c and")
print(f"    even 10% more fills = {int(919*0.10)} extra trades at ~{sum(t['settlement_pnl'] for t in all_resolved)/len(all_resolved)*100 if all_resolved else 0:.2f}c each")

# Estimate what those missed signals would have earned in shadow mode
print(f"\n  Shadow performance of all signals (what we're missing):")
all_yes = [t for t in all_trades if t["date"] >= live_start and t["side"] == "YES" and 50 <= t["entry_cents"] <= 97]
total_pnl = sum(t["settlement_pnl"] for t in all_yes)
total_wr = sum(1 for t in all_yes if t["won"])
print(f"    {len(all_yes)} trades, ${total_pnl:.2f}, WR {100*total_wr/len(all_yes) if all_yes else 0:.1f}%")
print(f"    If we captured 50 more fills: +${50 * total_pnl/len(all_yes) if all_yes else 0:.2f} estimated")
print(f"    If we captured 100 more fills: +${100 * total_pnl/len(all_yes) if all_yes else 0:.2f} estimated")

print(f"\n\n{'=' * 90}")
print("EXECUTIVE SUMMARY")
print("=" * 90)
print("""
  BUCKET MARKETS:
  - Bucket (B-prefix) markets have significantly worse win rates than threshold (T-prefix)
  - This is fundamental: bucket markets require price to STAY WITHIN a range, 
    while threshold markets just need price to be above/below a level
  - Bucket = "BTC between 70,000-70,500" → narrow range, easy to leave
  - Threshold = "BTC above 69,750" → just needs to stay above → more likely to win
  
  STALE CANCELS:
  - 919 stale cancels = 98% unfilled entry rate
  - Only 18 entries actually filled
  - 6,783 subsequent signals blocked by 10-min cooldown
  - Extending maker time from 6 min → 10-15 min could capture more fills
  - But: if market hasn't filled in 6 min, the edge may have moved
  - Alternative: increase aggressiveness (bid at ask-1 instead of bid)
""")
