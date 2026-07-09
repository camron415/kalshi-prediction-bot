import json

d = json.load(open("data/shadow_positions.json"))
resolved = d.get("resolved", [])
print(f"Total shadow resolved: {len(resolved)}")

# Filter to YES 50-97c universe
yes_universe = []
for p in resolved:
    side = p.get("side", "")
    if side != "YES": continue
    entry = p.get("entry_price", 0)
    if entry < 0.50 or entry > 0.97: continue
    yes_universe.append(p)

print(f"YES 50-97c universe: {len(yes_universe)}")

# Split bucket vs threshold
bucket_trades = [p for p in yes_universe if "-B" in p.get("ticker","")]
thresh_trades = [p for p in yes_universe if "-T" in p.get("ticker","")]

print(f"Bucket trades: {len(bucket_trades)}")
print(f"Threshold trades: {len(thresh_trades)}")

def get_pnl(p):
    return p.get("settlement_pnl", 0) or 0

def analyze(trades, label):
    if not trades:
        print(f"\n{label}: No trades")
        return
    wins = sum(1 for p in trades if get_pnl(p) >= 0)
    losses = len(trades) - wins
    total_pnl = sum(get_pnl(p) for p in trades)
    avg_pnl = total_pnl / len(trades)
    print(f"\n{label}: {wins}W/{losses}L ({wins/len(trades)*100:.1f}%) PnL=${total_pnl:.2f} avg=${avg_pnl:.4f}")
    
    # By entry bucket
    by_entry = {}
    for p in trades:
        entry = p.get("entry_price", 0)
        cents = int(entry * 100)
        bk = f"{(cents//10)*10}-{(cents//10)*10+9}"
        if bk not in by_entry: by_entry[bk] = {"w":0,"l":0,"pnl":0.0}
        pnl = get_pnl(p)
        if pnl >= 0: by_entry[bk]["w"] += 1
        else: by_entry[bk]["l"] += 1
        by_entry[bk]["pnl"] += pnl
    
    for b in sorted(by_entry.keys()):
        s = by_entry[b]
        t = s["w"]+s["l"]
        wr = s["w"]/t*100 if t > 0 else 0
        print(f"  {b}c: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t} avg=${s['pnl']/t:+.4f}")

analyze(bucket_trades, "SHADOW Bucket (hold-to-settlement)")
analyze(thresh_trades, "SHADOW Threshold (hold-to-settlement)")

# Also tracked
also_live = [p for p in yes_universe if p.get("also_live_trade")]
blocked = [p for p in yes_universe if p.get("live_blocked_by")]
print(f"\n=== Signal Tracking ===")
print(f"Also live traded: {len(also_live)}")
print(f"Blocked signals: {len(blocked)}")

# bucket by underlying
print("\n=== Shadow Bucket by Underlying ===")
by_under = {}
for p in bucket_trades:
    ticker = p.get("ticker", "")
    under = ticker.split("-")[0] if ticker else "?"
    if under not in by_under: by_under[under] = {"w":0,"l":0,"pnl":0.0}
    pnl = get_pnl(p)
    if pnl >= 0: by_under[under]["w"] += 1
    else: by_under[under]["l"] += 1
    by_under[under]["pnl"] += pnl

for u in sorted(by_under.keys(), key=lambda x: by_under[x]["w"]+by_under[x]["l"], reverse=True):
    s = by_under[u]
    t = s["w"]+s["l"]
    wr = s["w"]/t*100 if t > 0 else 0
    print(f"  {u:15s}: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t}")

# Edge analysis for bucket trades
print("\n=== Shadow Bucket: Entry Edge Distribution ===")
edge_buckets = {}
for p in bucket_trades:
    edge = p.get("entry_edge", 0) or 0
    # Convert to percentage
    edge_pct = edge * 100
    if edge_pct < 3:
        eb = "0-3"
    elif edge_pct < 5:
        eb = "3-5"
    elif edge_pct < 7:
        eb = "5-7"
    elif edge_pct < 10:
        eb = "7-10"
    elif edge_pct < 15:
        eb = "10-15"
    else:
        eb = "15+"
    if eb not in edge_buckets: edge_buckets[eb] = {"w":0,"l":0,"pnl":0.0}
    pnl = get_pnl(p)
    if pnl >= 0: edge_buckets[eb]["w"] += 1
    else: edge_buckets[eb]["l"] += 1
    edge_buckets[eb]["pnl"] += pnl

for b in ["0-3","3-5","5-7","7-10","10-15","15+"]:
    if b in edge_buckets:
        s = edge_buckets[b]
        t = s["w"]+s["l"]
        wr = s["w"]/t*100 if t > 0 else 0
        print(f"  Edge {b}%: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t}")

# Confidence score analysis for bucket trades
print("\n=== Shadow Bucket: Confidence Score ===")
conf_buckets = {}
for p in bucket_trades:
    conf = p.get("entry_confidence", 0) or 0
    if conf < 0.5: cb = "<0.5"
    elif conf < 0.6: cb = "0.5-0.6"
    elif conf < 0.7: cb = "0.6-0.7"
    elif conf < 0.8: cb = "0.7-0.8"
    elif conf < 0.9: cb = "0.8-0.9"
    else: cb = "0.9+"
    if cb not in conf_buckets: conf_buckets[cb] = {"w":0,"l":0,"pnl":0.0}
    pnl = get_pnl(p)
    if pnl >= 0: conf_buckets[cb]["w"] += 1
    else: conf_buckets[cb]["l"] += 1
    conf_buckets[cb]["pnl"] += pnl

for b in ["<0.5","0.5-0.6","0.6-0.7","0.7-0.8","0.8-0.9","0.9+"]:
    if b in conf_buckets:
        s = conf_buckets[b]
        t = s["w"]+s["l"]
        wr = s["w"]/t*100 if t > 0 else 0
        print(f"  Conf {b}: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t}")

# r-score analysis for bucket trades
print("\n=== Shadow Bucket: R-Score ===")
r_buckets = {}
for p in bucket_trades:
    rscore = p.get("entry_r_score", 0) or 0
    if rscore < 0.5: rb = "<0.5"
    elif rscore < 0.6: rb = "0.5-0.6"
    elif rscore < 0.7: rb = "0.6-0.7"
    elif rscore < 0.8: rb = "0.7-0.8"
    elif rscore < 0.9: rb = "0.8-0.9"
    else: rb = "0.9+"
    if rb not in r_buckets: r_buckets[rb] = {"w":0,"l":0,"pnl":0.0}
    pnl = get_pnl(p)
    if pnl >= 0: r_buckets[rb]["w"] += 1
    else: r_buckets[rb]["l"] += 1
    r_buckets[rb]["pnl"] += pnl

for b in ["<0.5","0.5-0.6","0.6-0.7","0.7-0.8","0.8-0.9","0.9+"]:
    if b in r_buckets:
        s = r_buckets[b]
        t = s["w"]+s["l"]
        wr = s["w"]/t*100 if t > 0 else 0
        print(f"  R-Score {b}: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t}")

# Strike distance analysis for bucket trades
print("\n=== Shadow Bucket: Strike Distance ===")
sd_buckets = {}
for p in bucket_trades:
    sd = p.get("entry_strike_distance", 0) or 0
    if sd < 0.5: sb = "<0.5%"
    elif sd < 1.0: sb = "0.5-1%"
    elif sd < 2.0: sb = "1-2%"
    elif sd < 3.0: sb = "2-3%"
    else: sb = "3%+"
    if sb not in sd_buckets: sd_buckets[sb] = {"w":0,"l":0,"pnl":0.0}
    pnl = get_pnl(p)
    if pnl >= 0: sd_buckets[sb]["w"] += 1
    else: sd_buckets[sb]["l"] += 1
    sd_buckets[sb]["pnl"] += pnl

for b in ["<0.5%","0.5-1%","1-2%","2-3%","3%+"]:
    if b in sd_buckets:
        s = sd_buckets[b]
        t = s["w"]+s["l"]
        wr = s["w"]/t*100 if t > 0 else 0
        print(f"  Strike dist {b}: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t}")

# Entry price vs settlement outcome for buckets
print("\n=== Shadow Bucket: Entry Price vs Win Rate ===")
# Finer-grained (5c buckets)
for lo in range(50, 100, 5):
    hi = lo + 5
    trades_in = [p for p in bucket_trades if lo/100 <= p.get("entry_price",0) < hi/100]
    if not trades_in: continue
    wins = sum(1 for p in trades_in if get_pnl(p) >= 0)
    total = len(trades_in)
    pnl = sum(get_pnl(p) for p in trades_in)
    print(f"  {lo}-{hi}c: {wins}W/{total-wins}L ({wins/total*100:.0f}%) PnL=${pnl:+.2f} n={total}")

# Minutes to expiry for buckets
print("\n=== Shadow Bucket: Minutes to Expiry at Entry ===")
mte_buckets = {}
for p in bucket_trades:
    mte = p.get("mins_to_expiry", 0) or 0
    if mte < 15: mb = "<15m"
    elif mte < 30: mb = "15-30m"
    elif mte < 45: mb = "30-45m"
    elif mte < 60: mb = "45-60m"
    else: mb = "60m+"
    if mb not in mte_buckets: mte_buckets[mb] = {"w":0,"l":0,"pnl":0.0}
    pnl = get_pnl(p)
    if pnl >= 0: mte_buckets[mb]["w"] += 1
    else: mte_buckets[mb]["l"] += 1
    mte_buckets[mb]["pnl"] += pnl

for b in ["<15m","15-30m","30-45m","45-60m","60m+"]:
    if b in mte_buckets:
        s = mte_buckets[b]
        t = s["w"]+s["l"]
        wr = s["w"]/t*100 if t > 0 else 0
        print(f"  {b}: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t}")

# What about the live blocked reason for bucket trades?
print("\n=== Shadow Bucket: Why were signals blocked from live? ===")
block_reasons = {}
for p in bucket_trades:
    reason = p.get("live_blocked_by", "")
    if not reason: reason = "(live traded)" if p.get("also_live_trade") else "(no block reason)"
    if reason not in block_reasons: block_reasons[reason] = 0
    block_reasons[reason] += 1

for r, c in sorted(block_reasons.items(), key=lambda x: -x[1]):
    print(f"  {r}: {c}")
