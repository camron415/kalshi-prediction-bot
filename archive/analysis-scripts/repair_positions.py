#!/usr/bin/env python3
"""
Comprehensive PnL repair for positions damaged by Kalshi API v2 field migration.

Root cause: KalshiOrderDetails used yes_price/no_price (integer cents), but Kalshi
migrated to dollar-string fields. This caused all deferred fills to record price=0,
inflating PnL by ~$21 (35 affected positions across Mar 12-13).

Recovery strategy:
  1. Shadow tracker independently recorded entry prices → best source (33/35 match)
  2. Fallback: midpoint of price filter range (0.735) for the 2 unmatched tickers
  3. Recalculate realized_pnl for each resolved position
  4. Rebuild all_time_pnl and daily_realized_pnl from scratch

Run on the VPS WHILE the bot is stopped:
  systemctl stop kalshi-bot
  python3 repair_positions.py
  systemctl start kalshi-bot
"""

import json
import shutil
from datetime import datetime

POSITIONS_FILE = "data/positions.json"
SHADOW_FILE = "data/shadow_positions.json"
BACKUP_SUFFIX = f".bak.pre_pnl_repair_{datetime.now().strftime('%Y%m%d_%H%M%S')}"

PRICE_FILTER_LOW = 0.50
PRICE_FILTER_HIGH = 0.97
MIDPOINT_ESTIMATE = round((PRICE_FILTER_LOW + PRICE_FILTER_HIGH) / 2, 4)  # 0.735


def load_shadow_prices():
    """Load shadow tracker and build ticker -> entry_price map."""
    try:
        with open(SHADOW_FILE, "r") as f:
            sd = json.load(f)
    except (FileNotFoundError, json.JSONDecodeError) as e:
        print(f"  Warning: Could not load shadow positions: {e}")
        return {}

    shadow = {}
    for sp in sd.get("resolved", []) + sd.get("open", []):
        ticker = sp.get("ticker", "")
        entry = sp.get("entry_price", 0)
        side = sp.get("side", "").upper()
        if side == "YES" and PRICE_FILTER_LOW <= entry <= PRICE_FILTER_HIGH:
            if ticker not in shadow:
                shadow[ticker] = entry
    return shadow


def is_damaged(pos):
    """Check if position has zero entry cost despite having contracts."""
    yes = pos.get("kalshi_yes", {})
    no = pos.get("kalshi_no", {})
    yes_cost = yes.get("cost_basis", 0) or 0
    no_cost = no.get("cost_basis", 0) or 0
    yes_c = yes.get("contracts", 0) or 0
    no_c = no.get("contracts", 0) or 0
    return (yes_cost + no_cost) == 0 and (yes_c + no_c) > 0


def repair_position(pos, shadow_prices, label=""):
    """Repair a single position's entry price. Returns (repaired, source)."""
    mid = pos.get("market_id", "")
    yes = pos.get("kalshi_yes", {})
    no = pos.get("kalshi_no", {})
    yes_c = yes.get("contracts", 0) or 0
    no_c = no.get("contracts", 0) or 0

    # Determine best entry price
    if mid in shadow_prices:
        est_price = shadow_prices[mid]
        source = "shadow"
    else:
        est_price = MIDPOINT_ESTIMATE
        source = "estimate"

    # Repair YES side
    if yes_c > 0 and (yes.get("avg_price", 0) or 0) == 0:
        yes["avg_price"] = est_price
        yes["cost_basis"] = round(est_price * yes_c, 6)
        pos["kalshi_yes"] = yes

    # Repair NO side
    if no_c > 0 and (no.get("avg_price", 0) or 0) == 0:
        no_price = round(1.0 - est_price, 4)
        no["avg_price"] = no_price
        no["cost_basis"] = round(no_price * no_c, 6)
        pos["kalshi_no"] = no

    # Fix entry_market_price if zero
    if (pos.get("entry_market_price", 0) or 0) == 0:
        pos["entry_market_price"] = est_price

    return source, est_price


def main():
    print("=== Kalshi PnL Repair Script ===\n")

    with open(POSITIONS_FILE, "r") as f:
        data = json.load(f)

    shadow_prices = load_shadow_prices()
    print(f"Shadow prices loaded for {len(shadow_prices)} tickers\n")

    positions = data.get("positions", {})
    closed = data.get("closed_positions", [])
    old_all_time = data.get("all_time_pnl", 0) or 0

    repaired_closed = 0
    repaired_active = 0

    # === Fix closed/resolved positions ===
    print("--- Repairing resolved positions ---")
    for i, p in enumerate(closed):
        if not is_damaged(p):
            continue

        mid = p.get("market_id", "")
        old_pnl = p.get("realized_pnl", 0) or 0
        yes_c = p.get("kalshi_yes", {}).get("contracts", 0) or 0

        source, est_price = repair_position(p, shadow_prices, "closed")

        # Recalculate realized_pnl
        yes = p.get("kalshi_yes", {})
        no = p.get("kalshi_no", {})
        total_cost = (yes.get("cost_basis", 0) or 0) + (no.get("cost_basis", 0) or 0) + (p.get("total_fees", 0) or 0)

        # Determine payout: if old pnl was positive, YES won → payout = yes_c * $1.00
        # If old pnl was 0 and we had contracts, YES lost → payout = 0
        # With 0-cost bug, winning YES trades showed pnl = yes_c (= contracts * $1 payout - $0 cost)
        # Losing trades showed pnl = 0 (= $0 payout - $0 cost)
        if old_pnl > 0:
            payout = yes_c  # YES won: $1 per contract
        else:
            payout = 0  # YES lost: $0 per contract

        new_pnl = round(payout - total_cost, 6)
        p["realized_pnl"] = new_pnl

        closed[i] = p
        repaired_closed += 1
        print(f"  [{source:8s}] {mid[:50]:50s}  entry=${est_price:.2f}  pnl ${old_pnl:+.4f} → ${new_pnl:+.4f}")

    # === Fix active positions ===
    print(f"\n--- Repairing active positions ---")
    for mid, p in positions.items():
        if not is_damaged(p):
            continue

        source, est_price = repair_position(p, shadow_prices, "active")
        status = p.get("status", "unknown")
        repaired_active += 1
        print(f"  [{source:8s}] {mid[:50]:50s}  entry=${est_price:.2f}  ({status})")

    # === Rebuild all_time_pnl from scratch ===
    new_all_time = 0.0
    for p in closed:
        new_all_time += (p.get("realized_pnl", 0) or 0)
    for mid, p in positions.items():
        if p.get("status") in ("resolved", "closed"):
            new_all_time += (p.get("realized_pnl", 0) or 0)
    new_all_time = round(new_all_time, 6)

    # === Rebuild daily_realized_pnl for current trading date ===
    today = data.get("trading_date", datetime.utcnow().strftime("%Y-%m-%d"))
    old_daily = data.get("daily_realized_pnl", 0) or 0
    new_daily = 0.0
    for p in closed:
        closed_at = (p.get("closed_at", "") or "")[:10]
        if closed_at == today:
            new_daily += (p.get("realized_pnl", 0) or 0)
    new_daily = round(new_daily, 6)

    # === Summary ===
    print(f"\n{'='*60}")
    print(f"  Repaired closed positions:  {repaired_closed}")
    print(f"  Repaired active positions:  {repaired_active}")
    print(f"  all_time_pnl:  ${old_all_time:.4f}  →  ${new_all_time:.4f}")
    print(f"  daily_pnl ({today}):  ${old_daily:.4f}  →  ${new_daily:.4f}")
    print(f"{'='*60}")

    if repaired_closed == 0 and repaired_active == 0:
        print("\nNo damaged positions found — nothing to repair.")
        return

    # Apply corrections
    data["closed_positions"] = closed
    data["all_time_pnl"] = new_all_time
    data["daily_realized_pnl"] = new_daily

    # Backup original
    backup_path = POSITIONS_FILE + BACKUP_SUFFIX
    shutil.copy2(POSITIONS_FILE, backup_path)
    print(f"\nBackup saved to: {backup_path}")

    # Write repaired data
    with open(POSITIONS_FILE, "w") as f:
        json.dump(data, f, indent=2)
    print(f"Repaired positions written to: {POSITIONS_FILE}")

    # Verification pass
    wins = losses = 0
    total = 0.0
    for p in data["closed_positions"]:
        pnl = p.get("realized_pnl", 0) or 0
        total += pnl
        if pnl >= 0:
            wins += 1
        else:
            losses += 1
    wr = wins / (wins + losses) * 100 if (wins + losses) > 0 else 0
    print(f"\nVerification: {wins+losses} resolved trades, {wins}W/{losses}L ({wr:.1f}% WR), total PnL: ${total:.4f}")


if __name__ == "__main__":
    main()
