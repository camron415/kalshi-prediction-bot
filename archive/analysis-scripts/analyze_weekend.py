#!/usr/bin/env python3
"""Detailed daily breakdown + weekend/bucket analysis."""
import json
from collections import defaultdict
from datetime import datetime

d = json.load(open("data/positions.json"))
closed = d.get("closed_positions", [])
print(f"Total closed: {len(closed)}")

daily = defaultdict(lambda: {"w": 0, "l": 0, "pnl": 0.0, "bucket_w": 0, "bucket_l": 0, "thresh_w": 0, "thresh_l": 0})
hour_pnl = defaultdict(lambda: {"n": 0, "pnl": 0.0, "w": 0, "l": 0})
weekend_stats = {"n": 0, "pnl": 0.0, "w": 0, "l": 0}
weekday_stats = {"n": 0, "pnl": 0.0, "w": 0, "l": 0}
bucket_all = {"w": 0, "l": 0, "pnl": 0.0}
thresh_all = {"w": 0, "l": 0, "pnl": 0.0}
side_stats = {"yes": {"w": 0, "l": 0, "pnl": 0.0}, "no": {"w": 0, "l": 0, "pnl": 0.0}}

for p in closed:
    pnl = p.get("realized_pnl")
    if pnl is None:
        pnl = 0.0
    opened = p.get("opened_at", "")
    ticker = p.get("market_id", "")
    side = "yes" if p.get("kalshi_yes", {}).get("contracts", 0) > 0 else "no"
    if not opened:
        continue
    try:
        dt = datetime.fromisoformat(opened.replace("Z", "+00:00"))
    except:
        continue

    day = opened[:10]
    is_bucket = "-B" in ticker
    win = pnl >= 0

    # Daily
    dd = daily[day]
    dd["pnl"] += pnl
    if win:
        dd["w"] += 1
        if is_bucket:
            dd["bucket_w"] += 1
        else:
            dd["thresh_w"] += 1
    else:
        dd["l"] += 1
        if is_bucket:
            dd["bucket_l"] += 1
        else:
            dd["thresh_l"] += 1

    # Hour of day
    hh = hour_pnl[dt.hour]
    hh["n"] += 1
    hh["pnl"] += pnl
    if win:
        hh["w"] += 1
    else:
        hh["l"] += 1

    # Weekend
    if dt.weekday() >= 5:
        weekend_stats["n"] += 1
        weekend_stats["pnl"] += pnl
        if win: weekend_stats["w"] += 1
        else: weekend_stats["l"] += 1
    else:
        weekday_stats["n"] += 1
        weekday_stats["pnl"] += pnl
        if win: weekday_stats["w"] += 1
        else: weekday_stats["l"] += 1

    # Bucket vs threshold
    target = bucket_all if is_bucket else thresh_all
    target["pnl"] += pnl
    if win:
        target["w"] += 1
    else:
        target["l"] += 1

    # Side
    ss = side_stats[side]
    ss["pnl"] += pnl
    if win:
        ss["w"] += 1
    else:
        ss["l"] += 1

print("\n=== Daily Breakdown (by open date) ===")
for day in sorted(daily.keys()):
    dd = daily[day]
    dt_day = datetime.fromisoformat(day)
    dow = ["Mon","Tue","Wed","Thu","Fri","Sat","Sun"][dt_day.weekday()]
    total = dd["w"] + dd["l"]
    wr = dd["w"]/total*100 if total > 0 else 0
    marker = "RED" if dd["pnl"] < 0 else "GRN"
    bw = dd["bucket_w"]
    bl = dd["bucket_l"]
    tw = dd["thresh_w"]
    tl = dd["thresh_l"]
    print(f"  [{marker}] {day} ({dow}) | {dd['w']}W/{dd['l']}L ({wr:.0f}%) | ${dd['pnl']:+.2f} | bucket={bw}W/{bl}L thresh={tw}W/{tl}L")

print("\n=== Weekend vs Weekday ===")
for label, s in [("Weekend", weekend_stats), ("Weekday", weekday_stats)]:
    n = s["n"]
    if n == 0:
        print(f"  {label}: 0 trades")
        continue
    wr = s["w"]/n*100
    print(f"  {label}: {n} trades, {s['w']}W/{s['l']}L ({wr:.0f}%), ${s['pnl']:+.2f}, avg ${s['pnl']/n:+.3f}/trade")

print("\n=== Bucket vs Threshold (all live) ===")
for label, s in [("Bucket", bucket_all), ("Threshold", thresh_all)]:
    n = s["w"] + s["l"]
    if n == 0:
        print(f"  {label}: 0 trades")
        continue
    wr = s["w"]/n*100
    print(f"  {label}: {n} trades, {s['w']}W/{s['l']}L ({wr:.0f}%), ${s['pnl']:+.2f}, avg ${s['pnl']/n:+.3f}/trade")

print("\n=== YES vs NO Side (all live) ===")
for label, s in side_stats.items():
    n = s["w"] + s["l"]
    if n == 0:
        print(f"  {label.upper()}: 0 trades")
        continue
    wr = s["w"]/n*100
    print(f"  {label.upper()}: {n} trades, {s['w']}W/{s['l']}L ({wr:.0f}%), ${s['pnl']:+.2f}, avg ${s['pnl']/n:+.3f}/trade")

print("\n=== Quiet Hours Analysis (00-08 UTC = 8PM-4AM ET) ===")
quiet = {"n": 0, "pnl": 0.0, "w": 0, "l": 0}
active = {"n": 0, "pnl": 0.0, "w": 0, "l": 0}
for h in range(24):
    hh = hour_pnl[h]
    if hh["n"] == 0:
        continue
    target = quiet if h < 8 or h >= 22 else active
    target["n"] += hh["n"]
    target["pnl"] += hh["pnl"]
    target["w"] += hh["w"]
    target["l"] += hh["l"]

for label, s in [("Quiet (10PM-8AM UTC)", quiet), ("Active (8AM-10PM UTC)", active)]:
    n = s["n"]
    if n == 0:
        print(f"  {label}: 0 trades")
        continue
    wr = s["w"]/n*100
    print(f"  {label}: {n} trades, {s['w']}W/{s['l']}L ({wr:.0f}%), ${s['pnl']:+.2f}, avg ${s['pnl']/n:+.3f}/trade")
