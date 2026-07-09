import json
from datetime import datetime

# Part 1: How many shadow trades were opened overnight?
d = json.load(open("data/shadow_positions.json"))
resolved = d.get("resolved", [])
open_shadow = d.get("open", {})

print(f"Total shadow resolved: {len(resolved)}")
print(f"Currently open shadow: {len(open_shadow)}")

# Shadow trades opened since Mar 14 20:00 UTC (overnight)
overnight_shadow = [p for p in resolved if (p.get("opened_at","") or "") >= "2026-03-14T20"]
print(f"\nShadow trades opened since Mar 14 20:00 UTC: {len(overnight_shadow)}")

# Split by YES/NO
yes_ov = [p for p in overnight_shadow if p.get("side") == "YES"]
no_ov = [p for p in overnight_shadow if p.get("side") == "NO"]
print(f"  YES: {len(yes_ov)}")
print(f"  NO:  {len(no_ov)}")

# YES in our price range (50-97c)?
yes_inrange = [p for p in yes_ov if 0.50 <= p.get("entry_price",0) <= 0.97]
print(f"  YES 50-97c: {len(yes_inrange)}")

# Was it also live traded?
also_live = [p for p in yes_inrange if p.get("also_live_trade")]
blocked = [p for p in yes_inrange if p.get("live_blocked_by")]
neither = [p for p in yes_inrange if not p.get("also_live_trade") and not p.get("live_blocked_by")]
print(f"  Also live traded: {len(also_live)}")
print(f"  Blocked from live: {len(blocked)}")
print(f"  Neither (no live/blocked tag): {len(neither)}")

# What were the top block reasons?
print(f"\n=== Block Reasons for Overnight YES 50-97c Shadow ===")
reasons = {}
for p in blocked:
    r = p.get("live_blocked_by", "?")
    reasons[r] = reasons.get(r, 0) + 1
for r, c in sorted(reasons.items(), key=lambda x: -x[1]):
    print(f"  {c:>3d} | {r}")

# How many were bucket vs threshold?
print(f"\n=== Overnight Shadow YES 50-97c: Bucket vs Threshold ===")
yes_bucket = [p for p in yes_inrange if "-B" in p.get("ticker","")]
yes_thresh = [p for p in yes_inrange if "-T" in p.get("ticker","")]
print(f"  Bucket:    {len(yes_bucket)}")
print(f"  Threshold: {len(yes_thresh)}")

# Performance of overnight shadow trades
def stats(trades, label):
    if not trades: return
    pnl = sum((p.get("settlement_pnl",0) or 0) for p in trades)
    wins = sum(1 for p in trades if (p.get("settlement_pnl",0) or 0) >= 0)
    n = len(trades)
    print(f"  {label}: {wins}W/{n-wins}L ({wins/n*100:.0f}%) PnL=${pnl:.2f}")

stats(yes_inrange, "All YES 50-97c")
stats(yes_bucket, "Bucket")
stats(yes_thresh, "Threshold")

# Part 2: Show all overnight shadow YES 50-97c threshold trades (the ones we SHOULD have taken)
print(f"\n=== All Overnight Shadow THRESHOLD Trades (YES 50-97c) ===")
for p in sorted(yes_thresh, key=lambda x: x.get("opened_at","")):
    ticker = p.get("ticker","?")[:40]
    entry = p.get("entry_price",0)
    pnl = p.get("settlement_pnl",0) or 0
    live = "LIVE" if p.get("also_live_trade") else p.get("live_blocked_by","?")[:30]
    oa = (p.get("opened_at","") or "")[11:16]
    marker = "+" if pnl >= 0 else "-"
    print(f"  [{marker}] {oa} {ticker:40s} entry={entry:.0%} pnl=${pnl:+.2f} {live}")

# Part 3: What happened from the LIVE bot's perspective?
# Check the positions.json for trade execution
print(f"\n=== Live Trades Placed Overnight ===")
live = json.load(open("data/positions.json"))
live_closed = live.get("closed_positions", [])
recent_live = [p for p in live_closed if (p.get("opened_at","") or "") >= "2026-03-14T20"]
recent_live.sort(key=lambda x: x.get("opened_at",""))
for p in recent_live:
    ticker = p.get("market_id","?")[:40]
    pnl = p.get("realized_pnl",0) or 0
    ey = p.get("kalshi_yes",{})
    entry = ey.get("avg_price",0)
    reason = p.get("exit_reason","?")
    oa = (p.get("opened_at","") or "")[11:16]
    ca = (p.get("closed_at","") or "")[11:16]
    marker = "+" if pnl >= 0 else "-"
    print(f"  [{marker}] {oa}->{ca} {ticker:40s} entry={entry:.0%} pnl=${pnl:+.2f} {reason}")

# Part 4: Count shadow signals per hour
print(f"\n=== Shadow YES 50-97c Signals Per Hour (overnight) ===")
by_hour = {}
for p in yes_inrange:
    oa = p.get("opened_at","") or ""
    if len(oa) >= 13:
        hr = oa[:13]
        by_hour[hr] = by_hour.get(hr, 0) + 1

for hr in sorted(by_hour.keys()):
    print(f"  {hr}: {by_hour[hr]} signals")

# Part 5: Block reasons for THRESHOLD trades specifically
print(f"\n=== Block Reasons for Overnight Threshold YES 50-97c ===")
thresh_blocked = [p for p in yes_thresh if p.get("live_blocked_by")]
thresh_reasons = {}
for p in thresh_blocked:
    r = p.get("live_blocked_by","?")
    thresh_reasons[r] = thresh_reasons.get(r, 0) + 1
for r, c in sorted(thresh_reasons.items(), key=lambda x: -x[1]):
    print(f"  {c:>3d} | {r}")

# Part 6: How many pending orders unfilled?
print(f"\n=== Stale Cancel / Fill Rate Context ===")
# Look at shadow trades where also_live_trade = true
live_attempted = [p for p in yes_inrange if p.get("also_live_trade")]
print(f"  Shadow signals that were also live: {len(live_attempted)}")
