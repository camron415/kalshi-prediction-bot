#!/usr/bin/env python3
"""Comprehensive performance analysis: real PnL vs shadow, daily trends, what changed."""
import json
from collections import defaultdict

POSITIONS_FILE = "data/positions.json"
SHADOW_FILE = "data/shadow_positions.json"

def main():
    with open(POSITIONS_FILE) as f:
        d = json.load(f)
    with open(SHADOW_FILE) as f:
        sd = json.load(f)

    closed = d.get("closed_positions", [])
    positions = d.get("positions", {})

    # === 1. DAILY PnL BREAKDOWN ===
    daily = defaultdict(lambda: {"trades": 0, "wins": 0, "losses": 0, "pnl": 0.0,
                                  "fees": 0.0, "entries": [], "categories": defaultdict(int),
                                  "win_amounts": [], "loss_amounts": []})
    for p in closed:
        closed_at = (p.get("closed_at") or "")[:10]
        if not closed_at:
            continue
        pnl = p.get("realized_pnl", 0) or 0
        fees = p.get("total_fees", 0) or 0
        dd = daily[closed_at]
        dd["trades"] += 1
        dd["pnl"] += pnl
        dd["fees"] += fees
        yes = p.get("kalshi_yes", {})
        entry = yes.get("avg_price", 0) or 0
        if entry > 0:
            dd["entries"].append(entry)
        cat = p.get("category", "Unknown")
        dd["categories"][cat] += 1
        if pnl >= 0:
            dd["wins"] += 1
            dd["win_amounts"].append(pnl)
        else:
            dd["losses"] += 1
            dd["loss_amounts"].append(pnl)

    print("=" * 90)
    print("DAILY PnL BREAKDOWN (corrected entry prices)")
    print("=" * 90)
    total_pnl = 0
    total_trades = 0
    for date in sorted(daily.keys()):
        dd = daily[date]
        avg_e = sum(dd["entries"]) / len(dd["entries"]) if dd["entries"] else 0
        wr = dd["wins"] / dd["trades"] * 100 if dd["trades"] else 0
        cats = dict(dd["categories"])
        total_pnl += dd["pnl"]
        total_trades += dd["trades"]
        avg_win = sum(dd["win_amounts"]) / len(dd["win_amounts"]) if dd["win_amounts"] else 0
        avg_loss = sum(dd["loss_amounts"]) / len(dd["loss_amounts"]) if dd["loss_amounts"] else 0
        print(f"  {date}: {dd['trades']:3d} trades, {dd['wins']}W/{dd['losses']}L "
              f"({wr:.0f}% WR), PnL ${dd['pnl']:+.2f}, fees ${dd['fees']:.3f}, "
              f"avg_entry ${avg_e:.2f}, avg_win ${avg_win:.3f}, avg_loss ${avg_loss:.3f}  {cats}")

    days = len(daily)
    print(f"\n  Totals: {total_trades} trades over {days} days")
    print(f"  Total PnL: ${total_pnl:.2f}")
    if days > 0:
        print(f"  Avg daily PnL: ${total_pnl/days:.2f}")
        print(f"  Avg trades/day: {total_trades/days:.1f}")

    # === 2. SHADOW TRACKER DAILY PnL ===
    print("\n" + "=" * 90)
    print("SHADOW TRACKER DAILY PnL (what the bot WOULD have made with all signals)")
    print("=" * 90)
    shadow_daily = defaultdict(lambda: {"trades": 0, "wins": 0, "losses": 0, "pnl": 0.0,
                                         "also_live": 0, "not_live": 0})
    for sp in sd.get("resolved", []):
        closed_at = (sp.get("closed_at") or "")[:10]
        if not closed_at:
            continue
        pnl = sp.get("pnl", 0) or 0
        sdd = shadow_daily[closed_at]
        sdd["trades"] += 1
        sdd["pnl"] += pnl
        if pnl >= 0:
            sdd["wins"] += 1
        else:
            sdd["losses"] += 1
        if sp.get("was_also_live", False):
            sdd["also_live"] += 1
        else:
            sdd["not_live"] += 1

    shadow_total = 0
    for date in sorted(shadow_daily.keys()):
        sdd = shadow_daily[date]
        wr = sdd["wins"] / sdd["trades"] * 100 if sdd["trades"] else 0
        shadow_total += sdd["pnl"]
        print(f"  {date}: {sdd['trades']:4d} shadow trades, {sdd['wins']}W/{sdd['losses']}L "
              f"({wr:.0f}% WR), PnL ${sdd['pnl']:+.2f}  "
              f"[{sdd['also_live']} also live, {sdd['not_live']} shadow-only]")

    shadow_days = len(shadow_daily)
    if shadow_days > 0:
        print(f"\n  Shadow total PnL: ${shadow_total:.2f}")
        print(f"  Shadow avg daily: ${shadow_total/shadow_days:.2f}")

    # === 3. LIVE vs SHADOW OVERLAP ===
    print("\n" + "=" * 90)
    print("LIVE vs SHADOW: Where is the gap?")
    print("=" * 90)

    # Shadow trades that were also live
    shadow_live_pnl = 0
    shadow_only_pnl = 0
    shadow_live_count = 0
    shadow_only_count = 0
    blocked_reasons = defaultdict(lambda: {"count": 0, "pnl": 0.0})

    for sp in sd.get("resolved", []):
        pnl = sp.get("pnl", 0) or 0
        if sp.get("was_also_live", False):
            shadow_live_pnl += pnl
            shadow_live_count += 1
        else:
            shadow_only_pnl += pnl
            shadow_only_count += 1
            reason = sp.get("blocked_by", "unknown")
            # Simplify reason
            if "price_filter" in reason:
                reason = "price_filter"
            elif "force_side" in reason:
                reason = "force_side"
            elif "max_positions" in reason:
                reason = "max_positions"
            elif "math_decision" in reason:
                reason = "math_decision_skip"
            elif "cooldown" in reason:
                reason = "cooldown"
            blocked_reasons[reason]["count"] += 1
            blocked_reasons[reason]["pnl"] += pnl

    print(f"  Shadow trades that were also live: {shadow_live_count}, PnL ${shadow_live_pnl:.2f}")
    print(f"  Shadow-only trades (blocked):      {shadow_only_count}, PnL ${shadow_only_pnl:.2f}")
    print(f"\n  Blocked trade breakdown:")
    for reason, data in sorted(blocked_reasons.items(), key=lambda x: -x[1]["pnl"]):
        avg = data["pnl"] / data["count"] if data["count"] else 0
        print(f"    {reason:40s}  {data['count']:5d} trades  PnL ${data['pnl']:+8.2f}  avg ${avg:+.3f}")

    # === 4. ENTRY PRICE ANALYSIS ===
    print("\n" + "=" * 90)
    print("ENTRY PRICE vs PROFITABILITY")
    print("=" * 90)
    price_buckets = defaultdict(lambda: {"count": 0, "wins": 0, "pnl": 0.0})
    for p in closed:
        yes = p.get("kalshi_yes", {})
        entry = yes.get("avg_price", 0) or 0
        pnl = p.get("realized_pnl", 0) or 0
        if entry <= 0:
            continue
        bucket = f"${int(entry*100):02d}¢-{int(entry*100)+9:02d}¢"
        if entry < 0.60:
            bucket = "$50¢-59¢"
        elif entry < 0.70:
            bucket = "$60¢-69¢"
        elif entry < 0.80:
            bucket = "$70¢-79¢"
        elif entry < 0.90:
            bucket = "$80¢-89¢"
        else:
            bucket = "$90¢-97¢"
        price_buckets[bucket]["count"] += 1
        price_buckets[bucket]["pnl"] += pnl
        if pnl >= 0:
            price_buckets[bucket]["wins"] += 1

    for bucket in sorted(price_buckets.keys()):
        bd = price_buckets[bucket]
        wr = bd["wins"] / bd["count"] * 100 if bd["count"] else 0
        avg = bd["pnl"] / bd["count"] if bd["count"] else 0
        print(f"  {bucket:12s}  {bd['count']:4d} trades  {wr:.0f}% WR  total ${bd['pnl']:+.2f}  avg ${avg:+.3f}")

    # === 5. WIN/LOSS SIZE ANALYSIS ===
    print("\n" + "=" * 90)
    print("WIN/LOSS SIZE DISTRIBUTION")
    print("=" * 90)
    all_wins = []
    all_losses = []
    for p in closed:
        pnl = p.get("realized_pnl", 0) or 0
        if pnl >= 0:
            all_wins.append(pnl)
        else:
            all_losses.append(pnl)
    
    if all_wins:
        all_wins.sort()
        print(f"  Wins:   {len(all_wins)} trades, total ${sum(all_wins):.2f}")
        print(f"          avg ${sum(all_wins)/len(all_wins):.3f}, median ${all_wins[len(all_wins)//2]:.3f}")
        print(f"          min ${min(all_wins):.3f}, max ${max(all_wins):.3f}")
    if all_losses:
        all_losses.sort()
        print(f"  Losses: {len(all_losses)} trades, total ${sum(all_losses):.2f}")
        print(f"          avg ${sum(all_losses)/len(all_losses):.3f}, median ${all_losses[len(all_losses)//2]:.3f}")
        print(f"          min ${min(all_losses):.3f}, max ${max(all_losses):.3f}")

    # === 6. WHAT SHADOW SAYS ABOUT CONTRACT SCALING ===
    print("\n" + "=" * 90)
    print("PROJECTION: What if we could capture more shadow PnL?")
    print("=" * 90)
    
    # Shadow only trades that are profitable
    profitable_blocked = defaultdict(lambda: {"count": 0, "pnl": 0.0})
    for sp in sd.get("resolved", []):
        if sp.get("was_also_live", False):
            continue
        pnl = sp.get("pnl", 0) or 0
        reason = sp.get("blocked_by", "unknown")
        if "price_filter" in reason:
            reason = "price_filter"
        elif "force_side" in reason:
            reason = "force_side"  
        elif "max_positions" in reason:
            reason = "max_positions"
        elif "math_decision" in reason:
            reason = "math_decision_skip"
        profitable_blocked[reason]["count"] += 1
        profitable_blocked[reason]["pnl"] += pnl

    if days > 0:
        live_daily = total_pnl / days
        shadow_daily_avg = shadow_total / shadow_days if shadow_days else 0
        capture_rate = total_pnl / shadow_total * 100 if shadow_total else 0
        
        print(f"  Current live daily avg:   ${live_daily:.2f}")
        print(f"  Shadow daily avg:         ${shadow_daily_avg:.2f}")
        print(f"  PnL capture rate:         {capture_rate:.1f}%")
        print(f"\n  To hit $7/day target:")
        needed_rate = 7.0 / shadow_daily_avg * 100 if shadow_daily_avg else 0
        print(f"    Need {needed_rate:.0f}% shadow capture (currently {capture_rate:.1f}%)")
        print(f"    OR {7.0/live_daily:.1f}x current contracts (currently 1)")

    # === 7. FILL RATE CHECK ===
    print("\n" + "=" * 90)
    print("FILL RATE & EFFICIENCY")
    print("=" * 90)
    try:
        with open("data/fill_stats.json") as f:
            fs = json.load(f)
        placed = fs.get("entry_placed", 0)
        filled = fs.get("entry_filled", 0)
        fill_rate = filled / placed * 100 if placed else 0
        contracts_req = fs.get("entry_contracts_requested", 0)
        contracts_filled = fs.get("entry_contracts_filled", 0)
        contract_fill_rate = contracts_filled / contracts_req * 100 if contracts_req else 0
        print(f"  Orders placed: {placed}, filled: {filled} ({fill_rate:.1f}%)")
        print(f"  Contracts requested: {contracts_req}, filled: {contracts_filled} ({contract_fill_rate:.1f}%)")
        print(f"  IOC fallbacks: {fs.get('ioc_fallbacks', 0)}")
        print(f"  Total fees: ${fs.get('total_fees', 0):.2f}")
    except:
        print("  Could not load fill stats")

    # === 8. ACTIVE POSITIONS STATUS ===
    print("\n" + "=" * 90)
    print("CURRENT ACTIVE POSITIONS")
    print("=" * 90)
    active_count = 0
    active_cost = 0
    for mid, p in positions.items():
        status = p.get("status", "")
        if status in ("resolved", "closed"):
            continue
        yes = p.get("kalshi_yes", {})
        cost = yes.get("cost_basis", 0) or 0
        entry = yes.get("avg_price", 0) or 0
        active_count += 1
        active_cost += cost
        print(f"  {mid[:55]:55s} entry=${entry:.2f} cost=${cost:.2f} ({status})")
    print(f"\n  Total active: {active_count}, total cost: ${active_cost:.2f}")


if __name__ == "__main__":
    main()
