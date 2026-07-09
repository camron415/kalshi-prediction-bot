import json
import itertools

d = json.load(open("data/shadow_positions.json"))
resolved = d.get("resolved", [])
print(f"Total shadow resolved: {len(resolved)}")

# YES 50-97c universe only
universe = [p for p in resolved if p.get("side") == "YES" and 0.50 <= p.get("entry_price",0) <= 0.97]
print(f"YES 50-97c universe: {len(universe)}")

def get_pnl(p):
    return p.get("settlement_pnl", 0) or 0

def evaluate(trades, label=""):
    if not trades:
        return {"n": 0, "wr": 0, "pnl": 0, "avg": 0}
    wins = sum(1 for p in trades if get_pnl(p) >= 0)
    n = len(trades)
    pnl = sum(get_pnl(p) for p in trades)
    return {"n": n, "wr": wins/n*100, "pnl": pnl, "avg": pnl/n, "w": wins, "l": n-wins}

# Baseline
base = evaluate(universe)
print(f"\nBASELINE (no filters): {base['w']}W/{base['l']}L ({base['wr']:.1f}%) PnL=${base['pnl']:.2f} n={base['n']}")

# ===== Part 1: Individual filter sweeps at FINE granularity =====
print("\n" + "="*80)
print("PART 1: INDIVIDUAL FILTER SWEEPS (fine granularity)")
print("="*80)

# Edge sweep: 0.1% increments
print("\n--- Entry Edge (0.1% steps) ---")
print(f"{'Min Edge':>10s} {'W':>5s} {'L':>5s} {'WR':>6s} {'PnL':>8s} {'N':>5s} {'avg':>8s} {'delta_wr':>9s} {'delta_pnl':>10s}")
for edge_pct_x10 in range(0, 51):  # 0.0% to 5.0%
    min_edge = edge_pct_x10 / 1000.0
    filtered = [p for p in universe if abs(p.get("entry_edge", 0) or 0) >= min_edge]
    r = evaluate(filtered)
    if r["n"] == 0: break
    dwr = r["wr"] - base["wr"]
    dpnl = r["pnl"] - base["pnl"]
    print(f"  {min_edge*100:>6.1f}%  {r.get('w',0):>5d} {r.get('l',0):>5d} {r['wr']:>5.1f}% ${r['pnl']:>7.2f} {r['n']:>5d} ${r['avg']:>7.4f}  {dwr:>+7.1f}pp  ${dpnl:>+8.2f}")

# R-score sweep: 0.01 increments
print("\n--- R-Score (0.01 steps) ---")
print(f"{'Min R':>10s} {'W':>5s} {'L':>5s} {'WR':>6s} {'PnL':>8s} {'N':>5s} {'avg':>8s} {'delta_wr':>9s} {'delta_pnl':>10s}")
for r_x100 in range(0, 31):  # 0.00 to 0.30
    min_r = r_x100 / 100.0
    filtered = [p for p in universe if (p.get("entry_r_score", 0) or 0) >= min_r]
    r = evaluate(filtered)
    if r["n"] == 0: break
    dwr = r["wr"] - base["wr"]
    dpnl = r["pnl"] - base["pnl"]
    print(f"  {min_r:>7.2f}  {r.get('w',0):>5d} {r.get('l',0):>5d} {r['wr']:>5.1f}% ${r['pnl']:>7.2f} {r['n']:>5d} ${r['avg']:>7.4f}  {dwr:>+7.1f}pp  ${dpnl:>+8.2f}")

# Z-score sweep: 0.1 increments
print("\n--- Z-Score (0.1 steps) ---")
print(f"{'Min Z':>10s} {'W':>5s} {'L':>5s} {'WR':>6s} {'PnL':>8s} {'N':>5s} {'avg':>8s} {'delta_wr':>9s} {'delta_pnl':>10s}")
for z_x10 in range(0, 31):  # 0.0 to 3.0
    min_z = z_x10 / 10.0
    filtered = [p for p in universe if (p.get("entry_z_score", 0) or 0) >= min_z]
    r = evaluate(filtered)
    if r["n"] == 0: break
    dwr = r["wr"] - base["wr"]
    dpnl = r["pnl"] - base["pnl"]
    print(f"  {min_z:>7.1f}  {r.get('w',0):>5d} {r.get('l',0):>5d} {r['wr']:>5.1f}% ${r['pnl']:>7.2f} {r['n']:>5d} ${r['avg']:>7.4f}  {dwr:>+7.1f}pp  ${dpnl:>+8.2f}")

# Confidence sweep: 0.05 increments
print("\n--- Confidence (0.05 steps) ---")
print(f"{'Min Conf':>10s} {'W':>5s} {'L':>5s} {'WR':>6s} {'PnL':>8s} {'N':>5s} {'avg':>8s} {'delta_wr':>9s} {'delta_pnl':>10s}")
for c_x100 in range(0, 96, 5):  # 0.00 to 0.95
    min_c = c_x100 / 100.0
    filtered = [p for p in universe if (p.get("entry_confidence", 0) or 0) >= min_c]
    r = evaluate(filtered)
    if r["n"] == 0: break
    dwr = r["wr"] - base["wr"]
    dpnl = r["pnl"] - base["pnl"]
    print(f"  {min_c:>7.2f}  {r.get('w',0):>5d} {r.get('l',0):>5d} {r['wr']:>5.1f}% ${r['pnl']:>7.2f} {r['n']:>5d} ${r['avg']:>7.4f}  {dwr:>+7.1f}pp  ${dpnl:>+8.2f}")

# Entry score sweep
print("\n--- Entry Score (0.5 steps) ---")
print(f"{'Min Score':>10s} {'W':>5s} {'L':>5s} {'WR':>6s} {'PnL':>8s} {'N':>5s} {'avg':>8s} {'delta_wr':>9s} {'delta_pnl':>10s}")
for s_x10 in range(0, 61):  # 0.0 to 6.0
    min_s = s_x10 / 10.0
    filtered = [p for p in universe if (p.get("entry_score", 0) or 0) >= min_s]
    r = evaluate(filtered)
    if r["n"] == 0: break
    dwr = r["wr"] - base["wr"]
    dpnl = r["pnl"] - base["pnl"]
    print(f"  {min_s:>7.1f}  {r.get('w',0):>5d} {r.get('l',0):>5d} {r['wr']:>5.1f}% ${r['pnl']:>7.2f} {r['n']:>5d} ${r['avg']:>7.4f}  {dwr:>+7.1f}pp  ${dpnl:>+8.2f}")


# ===== Part 2: Cross-test COMBINATIONS =====
print("\n" + "="*80)
print("PART 2: FILTER COMBINATIONS (grid search)")
print("="*80)

# Test key combinations: edge × R-score × confidence
edge_vals = [0.0, 0.005, 0.01, 0.015, 0.02, 0.03, 0.04, 0.05]
rscore_vals = [0.0, 0.01, 0.02, 0.03, 0.05, 0.08, 0.10]
conf_vals = [0.0, 0.50, 0.55, 0.60, 0.65, 0.70]
zscore_vals = [0.0, 0.3, 0.5, 0.8, 1.0]

results = []
for min_edge, min_r, min_conf, min_z in itertools.product(edge_vals, rscore_vals, conf_vals, zscore_vals):
    filtered = [p for p in universe
        if abs(p.get("entry_edge", 0) or 0) >= min_edge
        and (p.get("entry_r_score", 0) or 0) >= min_r
        and (p.get("entry_confidence", 0) or 0) >= min_conf
        and (p.get("entry_z_score", 0) or 0) >= min_z
    ]
    r = evaluate(filtered)
    if r["n"] < 50: continue  # Need enough trades to be meaningful
    results.append({
        "edge": min_edge, "rscore": min_r, "conf": min_conf, "zscore": min_z,
        **r
    })

# Sort by PnL and show top 20
results.sort(key=lambda x: x["pnl"], reverse=True)
print(f"\n--- Top 20 by PnL (min 50 trades) ---")
print(f"{'Edge':>6s} {'R':>5s} {'Conf':>5s} {'Z':>4s} | {'W':>5s} {'L':>5s} {'WR':>6s} {'PnL':>8s} {'N':>5s} {'avg':>8s}")
for r in results[:20]:
    print(f"  {r['edge']*100:>4.1f}% {r['rscore']:>5.2f} {r['conf']:>5.2f} {r['zscore']:>4.1f} | {r['w']:>5d} {r['l']:>5d} {r['wr']:>5.1f}% ${r['pnl']:>7.2f} {r['n']:>5d} ${r['avg']:>7.4f}")

# Sort by WR with decent PnL
results_wr = [r for r in results if r["pnl"] > 0]
results_wr.sort(key=lambda x: x["wr"], reverse=True)
print(f"\n--- Top 20 by Win Rate (PnL>0, min 50 trades) ---")
print(f"{'Edge':>6s} {'R':>5s} {'Conf':>5s} {'Z':>4s} | {'W':>5s} {'L':>5s} {'WR':>6s} {'PnL':>8s} {'N':>5s} {'avg':>8s}")
for r in results_wr[:20]:
    print(f"  {r['edge']*100:>4.1f}% {r['rscore']:>5.2f} {r['conf']:>5.2f} {r['zscore']:>4.1f} | {r['w']:>5d} {r['l']:>5d} {r['wr']:>5.1f}% ${r['pnl']:>7.2f} {r['n']:>5d} ${r['avg']:>7.4f}")

# Sort by best avg PnL per trade (efficiency)
results_avg = [r for r in results if r["pnl"] > 0 and r["n"] >= 100]
results_avg.sort(key=lambda x: x["avg"], reverse=True)
print(f"\n--- Top 20 by Avg PnL/trade (PnL>0, min 100 trades) ---")
print(f"{'Edge':>6s} {'R':>5s} {'Conf':>5s} {'Z':>4s} | {'W':>5s} {'L':>5s} {'WR':>6s} {'PnL':>8s} {'N':>5s} {'avg':>8s}")
for r in results_avg[:20]:
    print(f"  {r['edge']*100:>4.1f}% {r['rscore']:>5.2f} {r['conf']:>5.2f} {r['zscore']:>4.1f} | {r['w']:>5d} {r['l']:>5d} {r['wr']:>5.1f}% ${r['pnl']:>7.2f} {r['n']:>5d} ${r['avg']:>7.4f}")

# ===== Part 2b: Bucket-ONLY cross-test =====
print("\n" + "="*80)
print("PART 2b: BUCKET-ONLY FILTER COMBINATIONS")
print("="*80)

bucket_universe = [p for p in universe if "-B" in p.get("ticker","")]
base_b = evaluate(bucket_universe)
print(f"Bucket baseline: {base_b['w']}W/{base_b['l']}L ({base_b['wr']:.1f}%) PnL=${base_b['pnl']:.2f} n={base_b['n']}")

b_results = []
for min_edge, min_r, min_conf in itertools.product(
    [0.0, 0.01, 0.02, 0.03, 0.05, 0.08, 0.10, 0.15],
    [0.0, 0.01, 0.02, 0.03, 0.05],
    [0.0, 0.50, 0.55, 0.60, 0.65, 0.70, 0.75, 0.80]
):
    filtered = [p for p in bucket_universe
        if abs(p.get("entry_edge", 0) or 0) >= min_edge
        and (p.get("entry_r_score", 0) or 0) >= min_r
        and (p.get("entry_confidence", 0) or 0) >= min_conf
    ]
    r = evaluate(filtered)
    if r["n"] < 10: continue
    b_results.append({"edge": min_edge, "rscore": min_r, "conf": min_conf, **r})

b_results.sort(key=lambda x: x["wr"], reverse=True)
print(f"\n--- Top 20 Bucket combinations by WR (min 10 trades) ---")
print(f"{'Edge':>6s} {'R':>5s} {'Conf':>5s} | {'W':>5s} {'L':>5s} {'WR':>6s} {'PnL':>8s} {'N':>5s} {'avg':>8s}")
for r in b_results[:20]:
    print(f"  {r['edge']*100:>4.1f}% {r['rscore']:>5.2f} {r['conf']:>5.2f} | {r['w']:>5d} {r['l']:>5d} {r['wr']:>5.1f}% ${r['pnl']:>7.2f} {r['n']:>5d} ${r['avg']:>7.4f}")

b_results_pnl = [r for r in b_results if r["pnl"] > 0]
b_results_pnl.sort(key=lambda x: x["pnl"], reverse=True)
print(f"\n--- Top 20 Bucket combinations by PnL ---")
print(f"{'Edge':>6s} {'R':>5s} {'Conf':>5s} | {'W':>5s} {'L':>5s} {'WR':>6s} {'PnL':>8s} {'N':>5s} {'avg':>8s}")
for r in b_results_pnl[:20]:
    print(f"  {r['edge']*100:>4.1f}% {r['rscore']:>5.2f} {r['conf']:>5.2f} | {r['w']:>5d} {r['l']:>5d} {r['wr']:>5.1f}% ${r['pnl']:>7.2f} {r['n']:>5d} ${r['avg']:>7.4f}")

# Bucket entry price filter combined with quality filters
print(f"\n--- Bucket: Entry Price Floor + Edge combo ---")
print(f"{'MinEntry':>8s} {'MinEdge':>7s} | {'W':>5s} {'L':>5s} {'WR':>6s} {'PnL':>8s} {'N':>5s} {'avg':>8s}")
for min_entry_c in [50, 55, 60, 65, 70, 75]:
    for min_edge_pct in [0, 1, 2, 3, 5]:
        min_e = min_entry_c / 100.0
        min_edge = min_edge_pct / 100.0
        filtered = [p for p in bucket_universe
            if p.get("entry_price",0) >= min_e
            and abs(p.get("entry_edge", 0) or 0) >= min_edge
        ]
        r = evaluate(filtered)
        if r["n"] < 5: continue
        print(f"  {min_entry_c:>5d}c  {min_edge_pct:>5d}%  | {r.get('w',0):>5d} {r.get('l',0):>5d} {r['wr']:>5.1f}% ${r['pnl']:>7.2f} {r['n']:>5d} ${r['avg']:>7.4f}")
