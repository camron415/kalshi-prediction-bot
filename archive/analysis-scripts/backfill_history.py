#!/usr/bin/env python3
"""
Backfill daily history from existing positions.json and shadow_positions.json.
Generates daily_history.json with one entry per trading day.
Run once to establish historical baselines.
"""

import json
import subprocess
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path

DATA_DIR = Path("/root/kalshi-bot/data")
POSITIONS_FILE = DATA_DIR / "positions.json"
SHADOW_FILE = DATA_DIR / "shadow_positions.json"
SHADOW_SNAP = Path("/tmp/shadow_snap_backfill.json")
HISTORY_FILE = DATA_DIR / "daily_history.json"

def safe_div(a, b, default=0.0):
    return a / b if b else default

def extract_date(ts):
    return ts[:10] if ts else ""

def main():
    # ── Load live positions ───────────────────────────────────────────────────
    print("Loading positions.json...")
    with open(POSITIONS_FILE) as f:
        pos_data = json.load(f)
    closed = pos_data.get("closed_positions", [])
    print(f"  {len(closed)} closed positions")

    # Group by date
    live_by_day = defaultdict(list)
    for p in closed:
        day = extract_date(p.get("opened_at", ""))
        if day:
            live_by_day[day].append(p)

    # ── Load shadow positions ─────────────────────────────────────────────────
    print("Snapshotting shadow_positions.json...")
    subprocess.run(["cp", str(SHADOW_FILE), str(SHADOW_SNAP)],
                    capture_output=True, timeout=120)
    with open(SHADOW_SNAP) as f:
        shadow_data = json.load(f)
    resolved = shadow_data.get("resolved", [])
    print(f"  {len(resolved)} resolved shadows")

    shadow_by_day = defaultdict(list)
    for s in resolved:
        day = extract_date(s.get("opened_at", ""))
        if day:
            shadow_by_day[day].append(s)

    # ── Build all dates ───────────────────────────────────────────────────────
    all_dates = sorted(set(list(live_by_day.keys()) + list(shadow_by_day.keys())))
    print(f"\nBuilding history for {len(all_dates)} dates: {all_dates[0]} to {all_dates[-1]}")

    history = []
    for day in all_dates:
        live_trades = live_by_day.get(day, [])
        shadows = shadow_by_day.get(day, [])

        # Live metrics
        live_pnls = [(p.get("realized_pnl") or 0) for p in live_trades]
        live_wins = sum(1 for pnl in live_pnls if pnl > 0)
        live_total_pnl = sum(live_pnls)
        live_edges = [p.get("entry_edge") or 0 for p in live_trades]
        live_fees = sum(p.get("total_fees") or 0 for p in live_trades)

        # Category breakdown
        by_cat = defaultdict(lambda: {"count": 0, "pnl": 0.0, "wins": 0})
        for p in live_trades:
            cat = p.get("category", "Unknown")
            pnl = p.get("realized_pnl") or 0
            by_cat[cat]["count"] += 1
            by_cat[cat]["pnl"] += round(pnl, 2)
            if pnl > 0:
                by_cat[cat]["wins"] += 1

        # Top winners/losers
        live_with_pnl = [(p, p.get("realized_pnl") or 0) for p in live_trades]
        live_sorted = sorted(live_with_pnl, key=lambda x: x[1])
        top_winners = [{"desc": p.get("description", "")[:60], "pnl": round(pnl, 2),
                         "edge": round(p.get("entry_edge") or 0, 3)}
                       for p, pnl in live_sorted[-3:][::-1] if pnl > 0]
        top_losers = [{"desc": p.get("description", "")[:60], "pnl": round(pnl, 2),
                        "edge": round(p.get("entry_edge") or 0, 3)}
                      for p, pnl in live_sorted[:3] if pnl < 0]

        # Shadow metrics
        shadow_wins = sum(1 for s in shadows if s.get("settlement_result") is True)
        shadow_total_pnl = sum(s.get("settlement_pnl") or 0 for s in shadows)
        shadow_also_live = sum(1 for s in shadows if s.get("also_live_trade"))

        record = {
            "date": day,
            "live_count": len(live_trades),
            "live_pnl": round(live_total_pnl, 2),
            "live_wr": round(safe_div(live_wins, len(live_trades)) * 100, 1),
            "live_wins": live_wins,
            "live_losses": len(live_trades) - live_wins,
            "live_avg_edge": round(safe_div(sum(live_edges), len(live_edges)), 4),
            "live_fees": round(live_fees, 2),
            "shadow_count": len(shadows),
            "shadow_pnl": round(shadow_total_pnl, 2),
            "shadow_wr": round(safe_div(shadow_wins, len(shadows)) * 100, 1),
            "shadow_also_live": shadow_also_live,
            "fill_orders_placed": 0,  # No historical fill delta available
            "fill_orders_filled": 0,
            "fill_ioc_rejects": 0,
            "by_category": {k: dict(v) for k, v in by_cat.items()},
            "top_winners": top_winners,
            "top_losers": top_losers,
            "ai_analysis": "",  # No AI analysis for backfill
            "generated_at": datetime.now(timezone.utc).isoformat(),
        }

        pnl_str = f"${live_total_pnl:+.2f}" if live_trades else "---"
        wr_str = f"{record['live_wr']}%" if live_trades else "---"
        print(f"  {day}: Live={len(live_trades)}t {pnl_str} {wr_str} | "
              f"Shadow={len(shadows)}t ${shadow_total_pnl:+.2f} {record['shadow_wr']}%")

        history.append(record)

    # ── Save ──────────────────────────────────────────────────────────────────
    with open(HISTORY_FILE, "w") as f:
        json.dump(history, f, indent=2, default=str)
    print(f"\n✓ Saved {len(history)} daily records to {HISTORY_FILE}")

    # Summary
    total_live_pnl = sum(r["live_pnl"] for r in history)
    total_shadow_pnl = sum(r["shadow_pnl"] for r in history)
    trading_days = sum(1 for r in history if r["live_count"] > 0)
    print(f"\nAll-time summary:")
    print(f"  Trading days: {trading_days}")
    print(f"  Total live PnL: ${total_live_pnl:.2f}")
    print(f"  Total shadow PnL: ${total_shadow_pnl:.2f}")
    print(f"  Avg live PnL/day: ${safe_div(total_live_pnl, trading_days):.2f}")

    # Cleanup
    if SHADOW_SNAP.exists():
        SHADOW_SNAP.unlink()

if __name__ == "__main__":
    main()
