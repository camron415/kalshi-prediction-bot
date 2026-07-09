import json

# Deep dive on live bucket trades: what would have happened with various filters
d = json.load(open("data/positions.json"))
closed = d.get("closed_positions", [])

# All bucket trades
bucket_live = [p for p in closed if "-B" in p.get("market_id", "")]
print(f"=== ALL {len(bucket_live)} LIVE BUCKET TRADES ===\n")

# Break down by exit reason
by_reason = {}
for p in bucket_live:
    reason = p.get("exit_reason", "?")
    pnl = p.get("realized_pnl", 0) or 0
    if reason not in by_reason: by_reason[reason] = {"w":0,"l":0,"pnl":0.0}
    if pnl >= 0: by_reason[reason]["w"] += 1
    else: by_reason[reason]["l"] += 1
    by_reason[reason]["pnl"] += pnl

print("Exit reason breakdown:")
for r, s in sorted(by_reason.items(), key=lambda x: x[1]["w"]+x[1]["l"], reverse=True):
    t = s["w"]+s["l"]
    wr = s["w"]/t*100 if t > 0 else 0
    print(f"  {r:25s}: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f}")

# SL bucket trades vs settlement bucket trades
print("\n=== SL FIRED BUCKET TRADES ANALYSIS ===")
sl_trades = [p for p in bucket_live if "floor_sl" in (p.get("exit_reason","") or "")]
for p in sl_trades:
    ticker = p.get("market_id", "?")[:40]
    pnl = p.get("realized_pnl", 0) or 0
    ey = p.get("kalshi_yes", {})
    entry = ey.get("avg_price", 0)
    oa = (p.get("opened_at","") or "")[:16]
    ca = (p.get("closed_at","") or "")[:16]
    # Duration between open and close
    print(f"  {ticker:40s} entry={entry:.0%} pnl=${pnl:+.2f} {oa} -> {ca}")

# What if we had an entry MINIMUM of 65c for bucket markets?
print("\n=== WHAT-IF: Entry minimum 65c for bucket markets ===")
for min_entry in [60, 65, 70, 75, 80]:
    filtered = [p for p in bucket_live if int((p.get("kalshi_yes",{}).get("avg_price",0))*100) >= min_entry]
    wins = sum(1 for p in filtered if (p.get("realized_pnl",0) or 0) >= 0)
    losses = len(filtered) - wins
    pnl = sum((p.get("realized_pnl",0) or 0) for p in filtered)
    total = len(filtered)
    wr = wins/total*100 if total > 0 else 0
    # Losses avoided 
    excluded = [p for p in bucket_live if int((p.get("kalshi_yes",{}).get("avg_price",0))*100) < min_entry]
    excluded_losses = sum(1 for p in excluded if (p.get("realized_pnl",0) or 0) < 0)
    excluded_wins = len(excluded) - excluded_losses
    excluded_pnl = sum((p.get("realized_pnl",0) or 0) for p in excluded)
    print(f"  Min {min_entry}c: {wins}W/{losses}L ({wr:.0f}%) PnL=${pnl:+.2f} | Excluded: {excluded_wins}W/{excluded_losses}L PnL=${excluded_pnl:+.2f}")

# Shadow: same analysis
print("\n=== SHADOW: Entry minimum filter on bucket trades ===")
shadow = json.load(open("data/shadow_positions.json"))
resolved = shadow.get("resolved", [])
shadow_buckets = [p for p in resolved if p.get("side") == "YES" and "-B" in p.get("ticker","") and 0.50 <= p.get("entry_price",0) <= 0.97]

for min_entry in [60, 65, 70, 75, 80]:
    me = min_entry / 100.0
    filtered = [p for p in shadow_buckets if p.get("entry_price",0) >= me]
    wins = sum(1 for p in filtered if (p.get("settlement_pnl",0) or 0) >= 0)
    losses = len(filtered) - wins
    pnl = sum((p.get("settlement_pnl",0) or 0) for p in filtered)
    total = len(filtered)
    wr = wins/total*100 if total > 0 else 0
    
    excluded = [p for p in shadow_buckets if p.get("entry_price",0) < me]
    excl_wins = sum(1 for p in excluded if (p.get("settlement_pnl",0) or 0) >= 0)
    excl_losses = len(excluded) - excl_wins
    excl_pnl = sum((p.get("settlement_pnl",0) or 0) for p in excluded)
    print(f"  Min {min_entry}c: {wins}W/{losses}L ({wr:.0f}%) PnL=${pnl:+.2f} n={total} | Excluded: {excl_wins}W/{excl_losses}L PnL=${excl_pnl:+.2f}")

# Impact of the price floor SL: how many bucket trades that settled as wins were SL'd out?
print("\n=== FLOOR SL ANALYSIS: Did overnight SLs save or hurt? ===")
# The floor SL trades - check if they would have won at settlement
# We can't know for sure from the data, but we CAN check the settlement time vs when SL fired
print("Floor SL bucket trades:")
for p in sl_trades:
    ticker = p.get("market_id", "?")
    pnl = p.get("realized_pnl", 0) or 0
    ey = p.get("kalshi_yes", {})
    entry = ey.get("avg_price", 0)
    entry_cents = int(entry * 100)
    # What would the floor be?
    if 50 <= entry_cents <= 59:
        floor = int(entry_cents * 0.95)
        label = "5% SL"
    elif 60 <= entry_cents <= 69:
        floor = 10
        label = "10c floor"
    elif 70 <= entry_cents <= 79:
        floor = 15
        label = "15c floor"
    elif 80 <= entry_cents <= 89:
        floor = int(entry_cents * 0.50)
        label = "50% SL"
    else:
        floor = 0
        label = "exempt"
    
    # What would have been loss at settlement? entry_price - 0 (total loss) 
    worst_case_loss = -entry_cents / 100.0
    saved = worst_case_loss - pnl
    print(f"  {ticker}: entry={entry_cents}c {label}(floor={floor}c) actual_pnl=${pnl:+.2f} worst_case=${worst_case_loss:+.2f} saved=${saved:+.2f}")

# Threshold trades WR analysis for comparison
print("\n=== THRESHOLD TRADE ANALYSIS (for contrast) ===")
thresh_live = [p for p in closed if "-T" in p.get("market_id", "")]
tw = sum(1 for p in thresh_live if (p.get("realized_pnl",0) or 0) >= 0)
tl = len(thresh_live) - tw
print(f"Threshold: {tw}W/{tl}L ({tw/len(thresh_live)*100:.1f}%) PnL=${sum((p.get('realized_pnl',0) or 0) for p in thresh_live):.2f}")

# Threshold by entry price
for lo in range(50, 100, 10):
    hi = lo + 10
    trades_in = [p for p in thresh_live if lo <= int((p.get("kalshi_yes",{}).get("avg_price",0))*100) < hi]
    if not trades_in: continue
    wins = sum(1 for p in trades_in if (p.get("realized_pnl",0) or 0) >= 0)
    pnl = sum((p.get("realized_pnl",0) or 0) for p in trades_in)
    total = len(trades_in)
    wr = wins/total*100
    print(f"  {lo}-{hi}c: {wins}W/{total-wins}L ({wr:.0f}%) PnL=${pnl:+.2f} n={total}")

# Overall comparison: if we removed ALL bucket trades, what would beta1 look like?
print("\n=== WHAT-IF: NO BUCKET TRADES AT ALL ===")
non_bucket = [p for p in closed if "-B" not in p.get("market_id", "")]
nw = sum(1 for p in non_bucket if (p.get("realized_pnl",0) or 0) >= 0)
nl = len(non_bucket) - nw
npnl = sum((p.get("realized_pnl",0) or 0) for p in non_bucket)
print(f"Without buckets: {nw}W/{nl}L ({nw/len(non_bucket)*100:.1f}%) PnL=${npnl:+.2f}")
print(f"With buckets:    {sum(1 for p in closed if (p.get('realized_pnl',0) or 0) >= 0)}W/{sum(1 for p in closed if (p.get('realized_pnl',0) or 0) < 0)}L PnL=${sum((p.get('realized_pnl',0) or 0) for p in closed):.2f}")
