#!/usr/bin/env python3
"""Diagnose trade_ledger.jsonl PnL issues"""
import json
from collections import defaultdict

trades = []
with open("data/trade_ledger.jsonl") as f:
    for line in f:
        line = line.strip()
        if line:
            trades.append(json.loads(line))

by_date = defaultdict(list)
for t in trades:
    d = (t.get("opened_at","") or "")[:10]
    by_date[d].append(t)

print("=== PNL SUM BY DATE ===")
for d in sorted(by_date.keys()):
    recs = by_date[d]
    settled = [t for t in recs if t.get("settlement_result","") not in ("", None)]
    unsettled = [t for t in recs if t.get("settlement_result","") in ("", None)]
    sp = sum(t.get("realized_pnl",0) or 0 for t in settled)
    up = sum(t.get("realized_pnl",0) or 0 for t in unsettled)
    print(f"  {d}: {len(recs)} total ({len(settled)} settled=${sp:+.2f}, {len(unsettled)} unsettled=${up:+.2f}) net=${sp+up:+.2f}")

recon = [t for t in trades if "reconstructed" in str(t.get("signal_reasoning",""))]
live_created = [t for t in trades if "reconstructed" not in str(t.get("signal_reasoning",""))]
print(f"\nReconstructed: {len(recon)}, Live-created: {len(live_created)}")

live_settled = [t for t in live_created if t.get("settlement_result","") not in ("", None)]
recon_settled = [t for t in recon if t.get("settlement_result","") not in ("", None)]
live_pnl = sum(t.get("realized_pnl",0) or 0 for t in live_settled)
recon_pnl = sum(t.get("realized_pnl",0) or 0 for t in recon_settled)
print(f"Live settled: {len(live_settled)}, pnl=${live_pnl:.2f}")
print(f"Recon settled: {len(recon_settled)}, pnl=${recon_pnl:.2f}")

# Check a few live-created records
print("\n=== SAMPLE LIVE-CREATED SETTLED ===")
for t in live_settled[:10]:
    side = t.get("side","?")
    ep = t.get("entry_price",0) or 0
    c = t.get("contracts",1) or 1
    result = t.get("settlement_result","?").upper()
    rpnl = t.get("realized_pnl",0) or 0
    
    # Expected PnL
    won = (side == "yes" and result == "YES") or (side == "no" and result == "NO")
    if won:
        expected = round((1.0 - ep) * c, 2)
    else:
        expected = round(-ep * c, 2)
    
    marker = "OK" if abs(rpnl - expected) < 0.02 else "*** WRONG"
    print(f"  {t['ticker'][:35]:35s} side={side:3s} ep={ep:.2f} c={c} result={result:3s} rpnl={rpnl:+.2f} expected={expected:+.2f} {marker}")

# Check unsettled records
unsettled_all = [t for t in trades if t.get("settlement_result","") in ("", None)]
print(f"\n=== UNSETTLED RECORDS: {len(unsettled_all)} ===")
unsettled_pnl = sum(t.get("realized_pnl",0) or 0 for t in unsettled_all)
print(f"Sum of realized_pnl on unsettled: ${unsettled_pnl:.2f}")
open_true = [t for t in unsettled_all if t.get("is_open") == True]
open_false = [t for t in unsettled_all if t.get("is_open") == False]
print(f"  is_open=True: {len(open_true)}, is_open=False: {len(open_false)}")

# Sample unsettled
for t in unsettled_all[:5]:
    ep = t.get("entry_price",0) or 0
    c = t.get("contracts",1) or 1
    rpnl = t.get("realized_pnl",0) or 0
    print(f"  {t['ticker'][:35]:35s} ep={ep:.2f} c={c} rpnl={rpnl:+.2f} is_open={t.get('is_open','?')}")
