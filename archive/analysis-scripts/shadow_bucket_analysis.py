import json

# Compare shadow data bucket performance to live
shadow = json.load(open("data/shadow_positions.json"))
resolved = shadow.get("resolved_positions", [])
print(f"Total shadow resolved: {len(resolved)}")

# Filter to YES 50-97c universe (same as live)
yes_universe = []
for p in resolved:
    side = p.get("side", "")
    ey = p.get("kalshi_yes", {})
    en = p.get("kalshi_no", {})
    entry = ey.get("avg_price", 0) if side == "yes" or ey.get("avg_price", 0) > 0 else en.get("avg_price", 0)
    if side != "yes": continue
    if entry < 0.50 or entry > 0.97: continue
    yes_universe.append((p, entry))

print(f"YES 50-97c universe: {len(yes_universe)}")

# Split bucket vs threshold
bucket_trades = [(p,e) for p,e in yes_universe if "-B" in p.get("market_id","")]
thresh_trades = [(p,e) for p,e in yes_universe if "-T" in p.get("market_id","")]

print(f"\nBucket trades: {len(bucket_trades)}")
print(f"Threshold trades: {len(thresh_trades)}")

# Win rates
def analyze(trades, label):
    if not trades:
        print(f"\n{label}: No trades")
        return
    wins = sum(1 for p,e in trades if (p.get("pnl",0) or p.get("realized_pnl",0) or 0) >= 0)
    losses = len(trades) - wins
    total_pnl = sum((p.get("pnl",0) or p.get("realized_pnl",0) or 0) for p,e in trades)
    print(f"\n{label}: {wins}W/{losses}L ({wins/len(trades)*100:.1f}%) PnL=${total_pnl:.2f}")
    
    # By entry bucket
    by_entry = {}
    for p, entry in trades:
        cents = int(entry * 100)
        bk = f"{(cents//10)*10}-{(cents//10)*10+9}"
        if bk not in by_entry: by_entry[bk] = {"w":0,"l":0,"pnl":0.0}
        pnl = p.get("pnl",0) or p.get("realized_pnl",0) or 0
        if pnl >= 0: by_entry[bk]["w"] += 1
        else: by_entry[bk]["l"] += 1
        by_entry[bk]["pnl"] += pnl
    
    for b in sorted(by_entry.keys()):
        s = by_entry[b]
        t = s["w"]+s["l"]
        wr = s["w"]/t*100 if t > 0 else 0
        print(f"  {b}c: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t}")

analyze(bucket_trades, "SHADOW Bucket")
analyze(thresh_trades, "SHADOW Threshold")

# Now look at bucket by underlying
print("\n=== Shadow Bucket by Underlying ===")
by_under = {}
for p, entry in bucket_trades:
    ticker = p.get("market_id", "")
    # Extract underlying: KXETH, KXSOLE, etc.
    parts = ticker.split("-")
    if parts:
        # e.g. KXETH from KXETH-26MAR1423-B2090
        under = parts[0]
    else:
        under = "?"
    if under not in by_under: by_under[under] = {"w":0,"l":0,"pnl":0.0,"entries":[]}
    pnl = p.get("pnl",0) or p.get("realized_pnl",0) or 0
    if pnl >= 0: by_under[under]["w"] += 1
    else: by_under[under]["l"] += 1
    by_under[under]["pnl"] += pnl
    by_under[under]["entries"].append(entry)

for u in sorted(by_under.keys(), key=lambda x: by_under[x]["w"]+by_under[x]["l"], reverse=True):
    s = by_under[u]
    t = s["w"]+s["l"]
    wr = s["w"]/t*100 if t > 0 else 0
    avg_entry = sum(s["entries"])/len(s["entries"]) if s["entries"] else 0
    print(f"  {u:15s}: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t} avg_entry={avg_entry:.0%}")

# Shadow bucket: expiry time analysis (how far from expiry were trades entered?)
print("\n=== Shadow Bucket: Edge by Entry Price ===")
# Check if there's a polymarket_yes field or signal quality indicator
sample = bucket_trades[0][0] if bucket_trades else None
if sample:
    keys = list(sample.keys())
    print(f"Fields available: {keys}")
    # Check edge
    pe = sample.get("polymarket_yes", {})
    print(f"Sample polymarket: {pe}")
    print(f"Sample edge_pct: {sample.get('edge_pct')}")
    print(f"Sample kalshi_yes: {sample.get('kalshi_yes')}")
    print(f"Sample market_id: {sample.get('market_id')}")

# Edge analysis for buckets
print("\n=== Shadow Bucket: Edge Distribution ===")
edges = []
for p, entry in bucket_trades:
    edge = p.get("edge_pct")
    if edge is not None:
        pnl = p.get("pnl",0) or p.get("realized_pnl",0) or 0
        edges.append((edge, pnl, entry, p.get("market_id","")))

if edges:
    # Sort by edge and bucket
    edge_buckets = {}
    for edge, pnl, entry, mid in edges:
        eb = f"{int(edge//2)*2}-{int(edge//2)*2+2}"
        if eb not in edge_buckets: edge_buckets[eb] = {"w":0,"l":0,"pnl":0.0}
        if pnl >= 0: edge_buckets[eb]["w"] += 1
        else: edge_buckets[eb]["l"] += 1
        edge_buckets[eb]["pnl"] += pnl
    
    for b in sorted(edge_buckets.keys(), key=lambda x: float(x.split("-")[0])):
        s = edge_buckets[b]
        t = s["w"]+s["l"]
        wr = s["w"]/t*100 if t > 0 else 0
        print(f"  Edge {b}%: {s['w']}W/{s['l']}L ({wr:.0f}%) PnL=${s['pnl']:+.2f} n={t}")
else:
    print("  No edge data available")
