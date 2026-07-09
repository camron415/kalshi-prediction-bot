import json
import sys
from datetime import datetime, timedelta

d = json.load(open("data/positions.json"))
closed = d.get("closed_positions", [])
open_pos = d.get("positions", {})
atp = d.get("all_time_pnl", 0)
dpnl = d.get("daily_realized_pnl", 0)
tdate = d.get("trading_date")
print(f"All-time PnL: ${atp:.2f}")
print(f"Daily PnL: ${dpnl:.2f}")
print(f"Trading date: {tdate}")
print(f"Total closed: {len(closed)}")
print(f"Open positions: {len(open_pos)}")
print()

# Last 8 hours
cutoff = "2026-03-14T20"
recent = [p for p in closed if (p.get("opened_at","") or "") >= cutoff]
recent.sort(key=lambda x: x.get("opened_at", ""))

print(f"=== Trades opened since Mar 14 8PM UTC (~last 8h) ===")
wins, losses = 0, 0
bucket_w, bucket_l, bucket_pnl = 0, 0, 0.0
thresh_w, thresh_l, thresh_pnl = 0, 0, 0.0
total_pnl = 0.0

for p in recent:
    ticker = p.get("market_id", "?")
    pnl = p.get("realized_pnl", 0) or 0
    total_pnl += pnl
    ey = p.get("kalshi_yes", {})
    en = p.get("kalshi_no", {})
    entry_price = ey.get("avg_price", 0) if ey.get("avg_price", 0) > 0 else en.get("avg_price", 0)
    reason = p.get("exit_reason", "?")
    cat = p.get("category", "?")
    desc = (p.get("description", "") or "")[:55]
    oa = (p.get("opened_at", "") or "")[11:16]
    ca = (p.get("closed_at", "") or "")[11:16]
    is_bucket = "-B" in ticker
    mtype = "BUCKET" if is_bucket else "THRESH"
    win = pnl >= 0
    if win:
        wins += 1
    else:
        losses += 1
    if is_bucket:
        bucket_pnl += pnl
        if win: bucket_w += 1
        else: bucket_l += 1
    else:
        thresh_pnl += pnl
        if win: thresh_w += 1
        else: thresh_l += 1
    marker = "+" if win else "-"
    print(f"  [{marker}] {oa}->{ca} {ticker[:35]:35s} {mtype:6s} entry={entry_price:.0%} pnl=${pnl:+.2f} {reason}")

total = wins + losses
if total > 0:
    print(f"\nOvernight: {wins}W/{losses}L ({wins/total*100:.0f}%) | PnL=${total_pnl:+.2f}")
    bn = bucket_w + bucket_l
    tn = thresh_w + thresh_l
    if bn > 0: print(f"  Bucket:  {bucket_w}W/{bucket_l}L ({bucket_w/bn*100:.0f}%) PnL=${bucket_pnl:+.2f}")
    if tn > 0: print(f"  Thresh:  {thresh_w}W/{thresh_l}L ({thresh_w/tn*100:.0f}%) PnL=${thresh_pnl:+.2f}")

print()

# Overall beta1 stats  
all_w = sum(1 for p in closed if (p.get("realized_pnl",0) or 0) >= 0)
all_l = len(closed) - all_w
bucket_all_w = sum(1 for p in closed if (p.get("realized_pnl",0) or 0) >= 0 and "-B" in p.get("market_id",""))
bucket_all_l = sum(1 for p in closed if (p.get("realized_pnl",0) or 0) < 0 and "-B" in p.get("market_id",""))
bucket_all_pnl = sum((p.get("realized_pnl",0) or 0) for p in closed if "-B" in p.get("market_id",""))
thresh_all_w = sum(1 for p in closed if (p.get("realized_pnl",0) or 0) >= 0 and "-T" in p.get("market_id",""))
thresh_all_l = sum(1 for p in closed if (p.get("realized_pnl",0) or 0) < 0 and "-T" in p.get("market_id",""))
thresh_all_pnl = sum((p.get("realized_pnl",0) or 0) for p in closed if "-T" in p.get("market_id",""))

print(f"=== All-time Beta1 ===")
print(f"  Overall: {all_w}W/{all_l}L ({all_w/len(closed)*100:.1f}%) PnL=${atp:.2f}")
bn = bucket_all_w + bucket_all_l
tn = thresh_all_w + thresh_all_l
if bn > 0: print(f"  Bucket:  {bucket_all_w}W/{bucket_all_l}L ({bucket_all_w/bn*100:.1f}%) PnL=${bucket_all_pnl:.2f} n={bn}")
if tn > 0: print(f"  Thresh:  {thresh_all_w}W/{thresh_all_l}L ({thresh_all_w/tn*100:.1f}%) PnL=${thresh_all_pnl:.2f} n={tn}")

# Per-day breakdown
print()
print(f"=== Daily Breakdown ===")
by_day = {}
for p in closed:
    oa = (p.get("opened_at","") or "")[:10]
    if not oa: continue
    if oa not in by_day: by_day[oa] = {"w":0,"l":0,"pnl":0.0,"bucket_w":0,"bucket_l":0,"thresh_w":0,"thresh_l":0}
    pnl = p.get("realized_pnl",0) or 0
    by_day[oa]["pnl"] += pnl
    is_b = "-B" in p.get("market_id","")
    if pnl >= 0:
        by_day[oa]["w"] += 1
        if is_b: by_day[oa]["bucket_w"] += 1
        else: by_day[oa]["thresh_w"] += 1
    else:
        by_day[oa]["l"] += 1
        if is_b: by_day[oa]["bucket_l"] += 1
        else: by_day[oa]["thresh_l"] += 1

for day in sorted(by_day.keys()):
    s = by_day[day]
    t = s["w"]+s["l"]
    wr = s["w"]/t*100 if t > 0 else 0
    bkt = s["bucket_w"]+s["bucket_l"]
    thr = s["thresh_w"]+s["thresh_l"]
    print(f"  {day}: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} | Bucket={bkt} Thresh={thr}")

# Entry bucket analysis
print()
print(f"=== Entry Price Bucket Analysis (all-time) ===")
buckets = {}
for p in closed:
    ey = p.get("kalshi_yes", {})
    en = p.get("kalshi_no", {})
    entry_price = ey.get("avg_price", 0) if ey.get("avg_price", 0) > 0 else en.get("avg_price", 0)
    entry_cents = int(entry_price * 100)
    bucket = f"{(entry_cents // 10) * 10}-{(entry_cents // 10) * 10 + 9}"
    if bucket not in buckets: buckets[bucket] = {"w":0,"l":0,"pnl":0.0}
    pnl = p.get("realized_pnl",0) or 0
    if pnl >= 0: buckets[bucket]["w"] += 1
    else: buckets[bucket]["l"] += 1
    buckets[bucket]["pnl"] += pnl

for b in sorted(buckets.keys()):
    s = buckets[b]
    t = s["w"]+s["l"]
    wr = s["w"]/t*100 if t > 0 else 0
    print(f"  {b}c: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t}")

# Category analysis
print()
print(f"=== Category Analysis ===")
cats = {}
for p in closed:
    cat = p.get("category","unknown") or "unknown"
    if cat not in cats: cats[cat] = {"w":0,"l":0,"pnl":0.0}
    pnl = p.get("realized_pnl",0) or 0
    if pnl >= 0: cats[cat]["w"] += 1
    else: cats[cat]["l"] += 1
    cats[cat]["pnl"] += pnl

for c in sorted(cats.keys(), key=lambda x: cats[x]["w"]+cats[x]["l"], reverse=True):
    s = cats[c]
    t = s["w"]+s["l"]
    wr = s["w"]/t*100 if t > 0 else 0
    print(f"  {c:20s}: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t}")

# Exit reason analysis 
print()
print(f"=== Exit Reason Analysis ===")
exits = {}
for p in closed:
    reason = p.get("exit_reason","?") or "?"
    if reason not in exits: exits[reason] = {"w":0,"l":0,"pnl":0.0}
    pnl = p.get("realized_pnl",0) or 0
    if pnl >= 0: exits[reason]["w"] += 1
    else: exits[reason]["l"] += 1
    exits[reason]["pnl"] += pnl

for r in sorted(exits.keys(), key=lambda x: exits[x]["w"]+exits[x]["l"], reverse=True):
    s = exits[r]
    t = s["w"]+s["l"]
    wr = s["w"]/t*100 if t > 0 else 0
    print(f"  {r:30s}: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f}")

# Bucket vs threshold detailed: look at losing bucket trades
print()
print(f"=== All Losing Bucket Trades (Forensics) ===")
bucket_losers = [p for p in closed if (p.get("realized_pnl",0) or 0) < 0 and "-B" in p.get("market_id","")]
bucket_losers.sort(key=lambda x: x.get("realized_pnl",0) or 0)
for p in bucket_losers:
    ticker = p.get("market_id", "?")
    pnl = p.get("realized_pnl", 0) or 0
    ey = p.get("kalshi_yes", {})
    en = p.get("kalshi_no", {})
    entry_price = ey.get("avg_price", 0) if ey.get("avg_price", 0) > 0 else en.get("avg_price", 0)
    reason = p.get("exit_reason", "?")
    cat = p.get("category", "?")
    oa = (p.get("opened_at", "") or "")[:16]
    ca = (p.get("closed_at", "") or "")[:16]
    print(f"  ${pnl:+.2f} {ticker[:40]:40s} entry={entry_price:.0%} {reason} cat={cat} {oa}")

# Open positions
print()
print(f"=== Open Positions ===")
for pid, p in open_pos.items():
    ticker = p.get("market_id", "?")
    ey = p.get("kalshi_yes", {})
    en = p.get("kalshi_no", {})
    entry_price = ey.get("avg_price", 0) if ey.get("avg_price", 0) > 0 else en.get("avg_price", 0)
    qty = ey.get("quantity", 0) or en.get("quantity", 0) 
    is_bucket = "-B" in ticker
    status = p.get("status", "?")
    oa = (p.get("opened_at", "") or "")[:16]
    print(f"  {ticker[:40]:40s} entry={entry_price:.0%} qty={qty} status={status} opened={oa}")
