#!/usr/bin/env python3
"""
Fix trade_ledger.jsonl PnL data.

Root cause: 543 records are is_open=False but have no settlement_result.
The reconstruction script assigned them negative realized_pnl (as if they were losses),
contributing -$413 of phantom losses. The dashboard sums all closed trades' realized_pnl,
showing a false -$318 total.

Fix:
1. Zero out realized_pnl on all records with no settlement_result (unsettled)
2. Normalize settlement_result case ('yes'->'YES', 'no'->'NO')
3. Back up the original file first

Does NOT touch: live pipeline code, bot process, positions.json, or any source files.
"""
import json
import shutil
import os
from datetime import datetime

LEDGER_PATH = "data/trade_ledger.jsonl"
BACKUP_PATH = f"data/trade_ledger.jsonl.backup-{datetime.now().strftime('%Y%m%d_%H%M%S')}"

# Back up original
shutil.copy2(LEDGER_PATH, BACKUP_PATH)
print(f"Backed up to {BACKUP_PATH}")

# Read all trades
trades = []
with open(LEDGER_PATH) as f:
    for line in f:
        line = line.strip()
        if line:
            trades.append(json.loads(line))

print(f"Loaded {len(trades)} records")

# Stats before fix
settled_before = [t for t in trades if t.get("settlement_result", "") not in ("", None)]
unsettled_before = [t for t in trades if t.get("settlement_result", "") in ("", None)]
pnl_before = sum(t.get("realized_pnl", 0) or 0 for t in trades if not t.get("is_open"))
print(f"Before fix: settled={len(settled_before)}, unsettled={len(unsettled_before)}")
print(f"Before fix: closed PnL sum = ${pnl_before:.2f}")

fixed_count = 0
normalized_count = 0

for t in trades:
    result = t.get("settlement_result", "") or ""

    # Normalize case: 'yes' -> 'YES', 'no' -> 'NO'
    if result.lower() == "yes" and result != "YES":
        t["settlement_result"] = "YES"
        normalized_count += 1
    elif result.lower() == "no" and result != "NO":
        t["settlement_result"] = "NO"
        normalized_count += 1

    # Zero out PnL on unsettled records
    if result == "" or result is None:
        old_pnl = t.get("realized_pnl", 0) or 0
        if old_pnl != 0:
            t["realized_pnl"] = 0.0
            fixed_count += 1

# Stats after fix
pnl_after = sum(t.get("realized_pnl", 0) or 0 for t in trades if not t.get("is_open"))
print(f"\nFixed {fixed_count} records (zeroed PnL on unsettled)")
print(f"Normalized {normalized_count} settlement_result case values")
print(f"After fix: closed PnL sum = ${pnl_after:.2f}")
print(f"PnL change: ${pnl_after - pnl_before:+.2f}")

# Write back
with open(LEDGER_PATH, "w") as f:
    for t in trades:
        f.write(json.dumps(t) + "\n")

print(f"\nWrote {len(trades)} records to {LEDGER_PATH}")
print(f"Backup at {BACKUP_PATH}")

# Verify
verify_trades = []
with open(LEDGER_PATH) as f:
    for line in f:
        line = line.strip()
        if line:
            verify_trades.append(json.loads(line))

verify_pnl = sum(t.get("realized_pnl", 0) or 0 for t in verify_trades if not t.get("is_open"))
print(f"Verification: {len(verify_trades)} records, closed PnL = ${verify_pnl:.2f}")

# Final breakdown
settled = [t for t in verify_trades if (t.get("settlement_result", "") or "") in ("YES", "NO")]
unsettled_closed = [t for t in verify_trades if (t.get("settlement_result", "") or "") == "" and not t.get("is_open")]
open_trades = [t for t in verify_trades if t.get("is_open")]
print(f"\nBreakdown:")
print(f"  Settled (YES/NO): {len(settled)}, PnL=${sum(t.get('realized_pnl', 0) or 0 for t in settled):.2f}")
print(f"  Unsettled closed: {len(unsettled_closed)}, PnL=${sum(t.get('realized_pnl', 0) or 0 for t in unsettled_closed):.2f}")
print(f"  Open: {len(open_trades)}, PnL=${sum(t.get('realized_pnl', 0) or 0 for t in open_trades):.2f}")
