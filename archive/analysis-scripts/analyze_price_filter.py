#!/usr/bin/env python3
"""
Thorough price filter analysis: 50-97c vs 60-97c vs other ranges.
Uses ALL 10k+ shadow trades for statistical significance.
Also cross-references with live beta1 data.
"""
import json
from collections import defaultdict

SHADOW_FILE = "data/shadow_positions.json"
POSITIONS_FILE = "data/positions.json"

def analyze_range(trades, low, high, label):
    """Analyze a specific price range."""
    filtered = [r for r in trades if low <= r.get("entry_price", 0) <= high]
    if not filtered:
        return None
    
    wins = [r for r in filtered if (r.get("settlement_pnl") or 0) >= 0]
    losses = [r for r in filtered if (r.get("settlement_pnl") or 0) < 0]
    total_pnl = sum(r.get("settlement_pnl") or 0 for r in filtered)
    
    # Daily breakdown
    daily_pnl = defaultdict(float)
    daily_count = defaultdict(int)
    for r in filtered:
        ca = (r.get("closed_at") or "")[:10]
        if ca:
            daily_pnl[ca] += (r.get("settlement_pnl") or 0)
            daily_count[ca] += 1
    
    days = len(daily_pnl)
    daily_avg = total_pnl / days if days else 0
    
    # Losing days
    losing_days = sum(1 for v in daily_pnl.values() if v < 0)
    worst_day = min(daily_pnl.values()) if daily_pnl else 0
    best_day = max(daily_pnl.values()) if daily_pnl else 0
    
    # Win amounts
    win_amts = [r.get("settlement_pnl") or 0 for r in wins]
    loss_amts = [r.get("settlement_pnl") or 0 for r in losses]
    avg_win = sum(win_amts) / len(win_amts) if win_amts else 0
    avg_loss = sum(loss_amts) / len(loss_amts) if loss_amts else 0
    
    wr = len(wins) / len(filtered) * 100
    
    return {
        "label": label,
        "count": len(filtered),
        "wins": len(wins),
        "losses": len(losses),
        "wr": wr,
        "total_pnl": total_pnl,
        "avg_pnl": total_pnl / len(filtered),
        "avg_win": avg_win,
        "avg_loss": avg_loss,
        "days": days,
        "daily_avg": daily_avg,
        "losing_days": losing_days,
        "worst_day": worst_day,
        "best_day": best_day,
        "daily_pnl": daily_pnl,
        "daily_count": daily_count,
    }

def main():
    with open(SHADOW_FILE) as f:
        sd = json.load(f)
    with open(POSITIONS_FILE) as f:
        pd = json.load(f)

    resolved = sd["resolved"]
    valid = [r for r in resolved if r.get("settlement_pnl") is not None]
    
    # ALL shadow trades (both sides)
    all_yes = [r for r in valid if r.get("side", "").upper() == "YES"]
    all_no = [r for r in valid if r.get("side", "").upper() == "NO"]
    
    print(f"Total shadow resolved: {len(valid)}")
    print(f"  YES: {len(all_yes)}, NO: {len(all_no)}")
    
    # ============================================================
    # SECTION 1: YES-side granular price bucket analysis (ALL days)
    # ============================================================
    print("\n" + "=" * 95)
    print("SECTION 1: YES-SIDE SHADOW — GRANULAR 5-CENT BUCKETS (all 12 days)")
    print("=" * 95)
    
    buckets_5c = []
    for lo in range(3, 98, 5):
        hi = lo + 4
        lo_f = lo / 100.0
        hi_f = hi / 100.0
        label = f"{lo:02d}-{hi:02d}c"
        result = analyze_range(all_yes, lo_f, hi_f, label)
        if result and result["count"] >= 5:
            buckets_5c.append(result)
    
    print(f"  {'Bucket':<10s} {'Trades':>7s} {'WR':>6s} {'Total PnL':>10s} {'Avg PnL':>9s} "
          f"{'Avg Win':>9s} {'Avg Loss':>9s} {'Daily':>8s} {'LossDays':>9s}")
    print(f"  {'-'*10} {'-'*7} {'-'*6} {'-'*10} {'-'*9} {'-'*9} {'-'*9} {'-'*8} {'-'*9}")
    for b in buckets_5c:
        print(f"  {b['label']:<10s} {b['count']:>7d} {b['wr']:>5.0f}% ${b['total_pnl']:>+8.2f} "
              f"${b['avg_pnl']:>+7.4f} ${b['avg_win']:>+7.4f} ${b['avg_loss']:>+7.4f} "
              f"${b['daily_avg']:>+6.2f} {b['losing_days']:>4d}/{b['days']}")

    # ============================================================
    # SECTION 2: Compare candidate filter ranges (ALL days)
    # ============================================================
    print("\n" + "=" * 95)
    print("SECTION 2: YES-SIDE SHADOW — CANDIDATE FILTER RANGES (all 12 days)")
    print("=" * 95)
    
    ranges = [
        (0.50, 0.97, "50-97c (current)"),
        (0.55, 0.97, "55-97c"),
        (0.60, 0.97, "60-97c"),
        (0.65, 0.97, "65-97c"),
        (0.50, 0.95, "50-95c"),
        (0.50, 0.90, "50-90c"),
        (0.55, 0.95, "55-95c"),
        (0.60, 0.95, "60-95c"),
        (0.50, 0.85, "50-85c"),
        (0.60, 0.85, "60-85c"),
        (0.70, 0.97, "70-97c"),
        (0.70, 0.90, "70-90c"),
    ]
    
    results = []
    for lo, hi, label in ranges:
        result = analyze_range(all_yes, lo, hi, label)
        if result:
            results.append(result)
    
    print(f"  {'Range':<18s} {'Trades':>7s} {'WR':>6s} {'Total PnL':>10s} {'$/Trade':>9s} "
          f"{'$/Day':>8s} {'Worst':>8s} {'Best':>8s} {'LossDays':>9s}")
    print(f"  {'-'*18} {'-'*7} {'-'*6} {'-'*10} {'-'*9} {'-'*8} {'-'*8} {'-'*9}")
    for r in sorted(results, key=lambda x: -x["total_pnl"]):
        print(f"  {r['label']:<18s} {r['count']:>7d} {r['wr']:>5.0f}% ${r['total_pnl']:>+8.2f} "
              f"${r['avg_pnl']:>+7.4f} ${r['daily_avg']:>+6.2f} ${r['worst_day']:>+6.2f} "
              f"${r['best_day']:>+6.2f} {r['losing_days']:>4d}/{r['days']}")

    # ============================================================
    # SECTION 3: Same analysis but BETA1 ONLY (Mar 9-13)
    # ============================================================
    print("\n" + "=" * 95)
    print("SECTION 3: YES-SIDE SHADOW — BETA1 PERIOD ONLY (Mar 9-13)")
    print("=" * 95)
    
    beta1_yes = [r for r in all_yes if (r.get("closed_at") or "")[:10] >= "2026-03-09"]
    print(f"  Beta1 YES trades: {len(beta1_yes)}")
    
    b1_results = []
    for lo, hi, label in ranges:
        result = analyze_range(beta1_yes, lo, hi, label)
        if result:
            b1_results.append(result)
    
    print(f"\n  {'Range':<18s} {'Trades':>7s} {'WR':>6s} {'Total PnL':>10s} {'$/Trade':>9s} "
          f"{'$/Day':>8s} {'Worst':>8s} {'Best':>8s} {'LossDays':>9s}")
    print(f"  {'-'*18} {'-'*7} {'-'*6} {'-'*10} {'-'*9} {'-'*8} {'-'*8} {'-'*9}")
    for r in sorted(b1_results, key=lambda x: -x["total_pnl"]):
        print(f"  {r['label']:<18s} {r['count']:>7d} {r['wr']:>5.0f}% ${r['total_pnl']:>+8.2f} "
              f"${r['avg_pnl']:>+7.4f} ${r['daily_avg']:>+6.2f} ${r['worst_day']:>+6.2f} "
              f"${r['best_day']:>+6.2f} {r['losing_days']:>4d}/{r['days']}")

    # ============================================================
    # SECTION 4: The 50-59c bucket deep dive
    # ============================================================
    print("\n" + "=" * 95)
    print("SECTION 4: 50-59c DEEP DIVE — Is this bucket actually profitable?")
    print("=" * 95)
    
    bucket_5059 = [r for r in all_yes if 0.50 <= r.get("entry_price", 0) <= 0.59]
    print(f"  Total 50-59c YES trades: {len(bucket_5059)}")
    
    # Daily PnL for 50-59c
    daily_5059 = defaultdict(lambda: {"pnl": 0.0, "count": 0, "wins": 0, "losses": 0})
    for r in bucket_5059:
        ca = (r.get("closed_at") or "")[:10]
        sp = r.get("settlement_pnl") or 0
        daily_5059[ca]["pnl"] += sp
        daily_5059[ca]["count"] += 1
        if sp >= 0:
            daily_5059[ca]["wins"] += 1
        else:
            daily_5059[ca]["losses"] += 1
    
    print(f"\n  50-59c daily breakdown:")
    for date in sorted(daily_5059.keys()):
        dd = daily_5059[date]
        wr = dd["wins"] / dd["count"] * 100 if dd["count"] else 0
        print(f"    {date}: {dd['count']:3d} trades, {dd['wins']}W/{dd['losses']}L "
              f"({wr:.0f}% WR), PnL ${dd['pnl']:+.2f}")
    
    total_5059 = sum(d["pnl"] for d in daily_5059.values())
    neg_days = sum(1 for d in daily_5059.values() if d["pnl"] < 0)
    print(f"\n  50-59c summary: ${total_5059:.2f} total, {neg_days}/{len(daily_5059)} losing days")

    # What about 50-59c in beta1 only?
    b1_5059 = [r for r in bucket_5059 if (r.get("closed_at") or "")[:10] >= "2026-03-09"]
    b1_pnl = sum(r.get("settlement_pnl") or 0 for r in b1_5059)
    b1_wins = sum(1 for r in b1_5059 if (r.get("settlement_pnl") or 0) >= 0)
    b1_wr = b1_wins / len(b1_5059) * 100 if b1_5059 else 0
    print(f"  50-59c beta1 only: {len(b1_5059)} trades, {b1_wr:.0f}% WR, PnL ${b1_pnl:.2f}")

    # ============================================================
    # SECTION 5: LIVE data cross-reference
    # ============================================================
    print("\n" + "=" * 95)
    print("SECTION 5: LIVE TRADES — Cross-reference with actual fills")
    print("=" * 95)
    
    closed = pd.get("closed_positions", [])
    
    # Granular buckets for live trades
    live_buckets = defaultdict(lambda: {"count": 0, "wins": 0, "pnl": 0.0})
    for p in closed:
        entry = p.get("kalshi_yes", {}).get("avg_price", 0) or 0
        pnl = p.get("realized_pnl", 0) or 0
        if entry <= 0:
            continue
        if entry < 0.50:
            b = "<50c"
        elif entry < 0.55:
            b = "50-54c"
        elif entry < 0.60:
            b = "55-59c"
        elif entry < 0.65:
            b = "60-64c"
        elif entry < 0.70:
            b = "65-69c"
        elif entry < 0.75:
            b = "70-74c"
        elif entry < 0.80:
            b = "75-79c"
        elif entry < 0.85:
            b = "80-84c"
        elif entry < 0.90:
            b = "85-89c"
        elif entry <= 0.97:
            b = "90-97c"
        else:
            b = ">97c"
        live_buckets[b]["count"] += 1
        live_buckets[b]["pnl"] += pnl
        if pnl >= 0:
            live_buckets[b]["wins"] += 1
    
    print(f"\n  Live trades by entry price:")
    for b in ["<50c", "50-54c", "55-59c", "60-64c", "65-69c", "70-74c", 
              "75-79c", "80-84c", "85-89c", "90-97c", ">97c"]:
        if b in live_buckets:
            bd = live_buckets[b]
            wr = bd["wins"] / bd["count"] * 100 if bd["count"] else 0
            avg = bd["pnl"] / bd["count"] if bd["count"] else 0
            print(f"    {b:8s}  {bd['count']:4d} trades  {wr:5.0f}% WR  "
                  f"PnL ${bd['pnl']:+7.2f}  avg ${avg:+.4f}")
    
    # What would live PnL be with different filters?
    print(f"\n  Simulated live PnL with different low filters:")
    for low_c in [50, 55, 60, 65, 70]:
        low_f = low_c / 100.0
        filt = [p for p in closed 
                if low_f <= (p.get("kalshi_yes", {}).get("avg_price", 0) or 0) <= 0.97]
        pnl = sum(p.get("realized_pnl", 0) or 0 for p in filt)
        wins = sum(1 for p in filt if (p.get("realized_pnl", 0) or 0) >= 0)
        wr = wins / len(filt) * 100 if filt else 0
        excluded = len(closed) - len(filt)
        # Count how many of the excluded were wins vs losses
        excluded_trades = [p for p in closed 
                          if (p.get("kalshi_yes", {}).get("avg_price", 0) or 0) < low_f
                          and (p.get("kalshi_yes", {}).get("avg_price", 0) or 0) >= 0.50]
        ex_pnl = sum(p.get("realized_pnl", 0) or 0 for p in excluded_trades)
        print(f"    {low_c}-97c: {len(filt):3d} trades, {wr:.0f}% WR, PnL ${pnl:+.2f} "
              f"(dropped {len(excluded_trades)} trades worth ${ex_pnl:+.2f})")

    # ============================================================
    # SECTION 6: Day-by-day comparison of 50-97 vs 60-97
    # ============================================================
    print("\n" + "=" * 95)
    print("SECTION 6: DAY-BY-DAY: 50-97c vs 60-97c (shadow YES)")
    print("=" * 95)
    
    r50 = analyze_range(all_yes, 0.50, 0.97, "50-97c")
    r60 = analyze_range(all_yes, 0.60, 0.97, "60-97c")
    
    all_dates = sorted(set(list(r50["daily_pnl"].keys()) + list(r60["daily_pnl"].keys())))
    
    print(f"  {'Date':<12s} {'50-97c PnL':>11s} {'50-97c #':>9s} {'60-97c PnL':>11s} {'60-97c #':>9s} {'Delta':>8s} {'50-59c PnL':>11s}")
    print(f"  {'-'*12} {'-'*11} {'-'*9} {'-'*11} {'-'*9} {'-'*8} {'-'*11}")
    
    cumul_50 = 0
    cumul_60 = 0
    for date in all_dates:
        p50 = r50["daily_pnl"].get(date, 0)
        c50 = r50["daily_count"].get(date, 0)
        p60 = r60["daily_pnl"].get(date, 0)
        c60 = r60["daily_count"].get(date, 0)
        delta = p50 - p60  # positive = 50-97 is better
        p5059 = daily_5059.get(date, {}).get("pnl", 0)
        cumul_50 += p50
        cumul_60 += p60
        marker = "  << 50-97 better" if delta > 0.50 else ("  << 60-97 better" if delta < -0.50 else "")
        print(f"  {date:<12s} ${p50:>+9.2f}  {c50:>8d}  ${p60:>+9.2f}  {c60:>8d}  ${delta:>+6.2f}  ${p5059:>+9.2f}{marker}")
    
    print(f"\n  Cumulative 50-97c: ${cumul_50:.2f}")
    print(f"  Cumulative 60-97c: ${cumul_60:.2f}")
    print(f"  Difference (50-59c contribution): ${cumul_50 - cumul_60:.2f}")
    
    days_50_better = sum(1 for d in all_dates if r50["daily_pnl"].get(d, 0) > r60["daily_pnl"].get(d, 0) + 0.01)
    days_60_better = sum(1 for d in all_dates if r60["daily_pnl"].get(d, 0) > r50["daily_pnl"].get(d, 0) + 0.01)
    print(f"  Days 50-97 wins: {days_50_better}, Days 60-97 wins: {days_60_better}, Ties: {len(all_dates) - days_50_better - days_60_better}")


if __name__ == "__main__":
    main()
