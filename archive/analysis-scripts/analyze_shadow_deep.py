#!/usr/bin/env python3
"""Shadow tracker deep analysis with correct field names."""
import json
from collections import defaultdict, Counter

SHADOW_FILE = "data/shadow_positions.json"
POSITIONS_FILE = "data/positions.json"

def main():
    with open(SHADOW_FILE) as f:
        sd = json.load(f)
    with open(POSITIONS_FILE) as f:
        pd = json.load(f)

    resolved = sd["resolved"]

    # Filter to valid settlement_pnl
    valid = [r for r in resolved if r.get("settlement_pnl") is not None]
    print(f"Shadow resolved: {len(resolved)}, with valid PnL: {len(valid)}")
    total_pnl = sum(r["settlement_pnl"] for r in valid)
    print(f"Shadow total PnL: ${total_pnl:.2f}")

    # === DAILY BREAKDOWN ===
    daily = defaultdict(lambda: {"trades": 0, "wins": 0, "losses": 0, "pnl": 0.0,
                                  "also_live": 0, "blocked": defaultdict(int)})
    for r in valid:
        ca = (r.get("closed_at") or "")[:10]
        if not ca:
            continue
        sp = r["settlement_pnl"]
        dd = daily[ca]
        dd["trades"] += 1
        dd["pnl"] += sp
        if sp >= 0:
            dd["wins"] += 1
        else:
            dd["losses"] += 1
        if r.get("also_live_trade", False):
            dd["also_live"] += 1

    print("\n" + "=" * 80)
    print("SHADOW DAILY PnL")
    print("=" * 80)
    shadow_total = 0
    beta1_days = 0  # days from Mar 9 onward (when beta1 live started)
    beta1_total = 0
    for date in sorted(daily.keys()):
        dd = daily[date]
        wr = dd["wins"] / dd["trades"] * 100 if dd["trades"] else 0
        shadow_total += dd["pnl"]
        is_beta1 = date >= "2026-03-09"
        marker = " <-- beta1" if is_beta1 else ""
        if is_beta1:
            beta1_days += 1
            beta1_total += dd["pnl"]
        t = dd["trades"]
        w = dd["wins"]
        l = dd["losses"]
        al = dd["also_live"]
        p = dd["pnl"]
        print(f"  {date}: {t:5d} trades, {w}W/{l}L ({wr:.0f}% WR), "
              f"PnL ${p:+.2f}  [{al} also live]{marker}")

    sdays = len(daily)
    print(f"\n  Shadow total: ${shadow_total:.2f}, avg daily: ${shadow_total/sdays:.2f} (all {sdays} days)")
    if beta1_days > 0:
        print(f"  Beta1 period: ${beta1_total:.2f}, avg daily: ${beta1_total/beta1_days:.2f} ({beta1_days} days)")

    # === BLOCKED REASONS ===
    print("\n" + "=" * 80)
    print("SHADOW-ONLY TRADES BY BLOCK REASON")
    print("=" * 80)
    blocks = Counter()
    block_pnl = defaultdict(float)
    for r in valid:
        if r.get("also_live_trade", False):
            continue
        sp = r["settlement_pnl"]
        b = r.get("live_blocked_by", "") or "no_reason"
        # Simplify
        if "price_filter" in b:
            key = "price_filter"
        elif "force_side" in b:
            key = "force_side"
        elif "max_positions" in b:
            key = "max_positions"
        elif "math_decision" in b:
            key = "math_decision_skip"
        elif "cooldown" in b:
            key = "cooldown"
        elif "circuit_breaker" in b:
            key = "circuit_breaker"
        else:
            key = b[:50]
        blocks[key] += 1
        block_pnl[key] += sp

    for k, v in blocks.most_common(15):
        avg = block_pnl[k] / v if v else 0
        print(f"  {k:45s} {v:5d} trades  PnL ${block_pnl[k]:+8.2f}  avg ${avg:+.4f}")

    # === ALSO-LIVE TRADES ===
    also_live = [r for r in valid if r.get("also_live_trade", False)]
    also_live_pnl = sum(r["settlement_pnl"] for r in also_live)
    print(f"\n  Also-live trades: {len(also_live)}, PnL ${also_live_pnl:.2f}")

    # === YES-ONLY SHADOW ANALYSIS ===
    print("\n" + "=" * 80)
    print("SHADOW: YES-ONLY vs ALL SIDES (matching current FORCE_SIDE=YES)")
    print("=" * 80)
    yes_only = [r for r in valid if r.get("side", "").upper() == "YES"]
    no_only = [r for r in valid if r.get("side", "").upper() == "NO"]
    yes_pnl = sum(r["settlement_pnl"] for r in yes_only)
    no_pnl = sum(r["settlement_pnl"] for r in no_only)
    yes_wins = sum(1 for r in yes_only if r["settlement_pnl"] >= 0)
    no_wins = sum(1 for r in no_only if r["settlement_pnl"] >= 0)
    print(f"  YES trades: {len(yes_only)}, PnL ${yes_pnl:.2f}, WR {yes_wins/len(yes_only)*100:.0f}%")
    print(f"  NO trades:  {len(no_only)}, PnL ${no_pnl:.2f}, WR {no_wins/len(no_only)*100:.0f}%")

    # YES-only in price filter range
    yes_in_range = [r for r in yes_only 
                    if 0.50 <= r.get("entry_price", 0) <= 0.97]
    yes_range_pnl = sum(r["settlement_pnl"] for r in yes_in_range)
    print(f"\n  YES in 50-97c range: {len(yes_in_range)}, PnL ${yes_range_pnl:.2f}")
    if yes_in_range:
        # Daily for YES in range
        yes_daily = defaultdict(float)
        for r in yes_in_range:
            ca = (r.get("closed_at") or "")[:10]
            yes_daily[ca] += r["settlement_pnl"]
        beta1_yes = sum(v for k, v in yes_daily.items() if k >= "2026-03-09")
        beta1_yes_days = sum(1 for k in yes_daily if k >= "2026-03-09")
        if beta1_yes_days > 0:
            print(f"  YES 50-97c beta1 period: ${beta1_yes:.2f}, avg daily ${beta1_yes/beta1_yes_days:.2f}")

    # === ENTRY PRICE ANALYSIS IN SHADOW ===
    print("\n" + "=" * 80)
    print("SHADOW: PROFITABILITY BY ENTRY PRICE BUCKET (YES side only)")
    print("=" * 80)
    buckets = defaultdict(lambda: {"count": 0, "wins": 0, "pnl": 0.0})
    for r in yes_only:
        ep = r.get("entry_price", 0) or 0
        if ep < 0.50:
            b = "<50c"
        elif ep < 0.60:
            b = "50-59c"
        elif ep < 0.70:
            b = "60-69c"
        elif ep < 0.80:
            b = "70-79c"
        elif ep < 0.90:
            b = "80-89c"
        elif ep <= 0.97:
            b = "90-97c"
        else:
            b = ">97c"
        buckets[b]["count"] += 1
        buckets[b]["pnl"] += r["settlement_pnl"]
        if r["settlement_pnl"] >= 0:
            buckets[b]["wins"] += 1

    for b in ["<50c", "50-59c", "60-69c", "70-79c", "80-89c", "90-97c", ">97c"]:
        if b in buckets:
            bd = buckets[b]
            wr = bd["wins"]/bd["count"]*100 if bd["count"] else 0
            avg = bd["pnl"]/bd["count"] if bd["count"] else 0
            print(f"  {b:8s}  {bd['count']:5d} trades  {wr:.0f}% WR  "
                  f"PnL ${bd['pnl']:+8.2f}  avg ${avg:+.4f}")

    # === LIVE DAILY comparison ===
    print("\n" + "=" * 80)
    print("LIVE vs SHADOW DAILY COMPARISON (beta1 period)")
    print("=" * 80)
    live_closed = pd.get("closed_positions", [])
    live_daily = defaultdict(float)
    live_daily_trades = defaultdict(int)
    for p in live_closed:
        ca = (p.get("closed_at") or "")[:10]
        pnl = p.get("realized_pnl", 0) or 0
        live_daily[ca] += pnl
        live_daily_trades[ca] += 1

    print(f"  {'Date':<12s} {'Live PnL':>10s} {'Live#':>6s} {'Shadow PnL':>11s} {'Shadow#':>8s} {'Capture':>8s}")
    print(f"  {'-'*12} {'-'*10} {'-'*6} {'-'*11} {'-'*8} {'-'*8}")
    for date in sorted(set(list(live_daily.keys()) + list(daily.keys()))):
        if date < "2026-03-09":
            continue
        lp = live_daily.get(date, 0)
        lt = live_daily_trades.get(date, 0)
        sp = daily.get(date, {}).get("pnl", 0)
        st = daily.get(date, {}).get("trades", 0)
        cap = f"{lp/sp*100:.0f}%" if sp != 0 else "n/a"
        print(f"  {date:<12s} ${lp:>+8.2f}  {lt:>5d}  ${sp:>+9.2f}  {st:>7d}  {cap:>7s}")

    # === PROJECTION ===
    print("\n" + "=" * 80)
    print("PROJECTION TO $7/DAY")
    print("=" * 80)
    live_total = pd.get("all_time_pnl", 0)
    live_days = len([d for d in live_daily if d >= "2026-03-09"])
    live_avg = live_total / live_days if live_days else 0
    shadow_avg_beta1 = beta1_total / beta1_days if beta1_days else 0

    print(f"  Live avg daily:    ${live_avg:.2f} ({live_days} days)")
    print(f"  Shadow avg daily:  ${shadow_avg_beta1:.2f} ({beta1_days} days)")
    print(f"  Current contracts: 1")
    print(f"\n  Scenarios to reach $7/day:")
    print(f"    A) Scale contracts: need {7.0/live_avg:.1f}x contracts ({int(7.0/live_avg)} per trade)")
    if shadow_avg_beta1 > 0:
        print(f"    B) Capture all shadow: ${shadow_avg_beta1:.2f}/day = "
              f"need {7.0/shadow_avg_beta1:.1f}x contracts")
    print(f"    C) Mixed: 2 contracts + improve filters = ~${live_avg*2:.2f}/day")


if __name__ == "__main__":
    main()
