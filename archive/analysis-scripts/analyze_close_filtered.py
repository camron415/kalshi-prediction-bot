#!/usr/bin/env python3
"""
Deep close-to-spot analysis with CURRENT QUALITY FILTERS applied retroactively.
Uses settlement events from shadow_trades.jsonl (8310 trades with full enrichment).
Applies: momentum penalty, dvol hard gate, asset penalty, entry gates,
strike distance filter, bucket gates — to project real filtered performance.
"""
import json, re, sys, math
from collections import defaultdict
import numpy as np

JSONL = "/root/kalshi-bot/data/shadow_trades.jsonl"
LEDGER = "/root/kalshi-bot/data/trade_ledger.jsonl"

# ─── Current .env config (as deployed) ─────────────────────────────
DVOL_MAX_ENTRY = 0.60           # Hard block: dvol > 60% → blocked
ETH_CONF_PENALTY = 0.15         # -15% confidence for ETH
SOL_CONF_PENALTY = 0.10         # -10% confidence for SOL
MIN_EDGE_STAT = 0.015           # 1.5% min edge
MIN_CONFIDENCE = 0.50           # 50% min confidence
HOURLY_MIN_ENTRY_CENTS = 60     # hourly floor
MIN_ENTRY_PRICE_CENTS = 60      # daily floor ($0.60)
BUCKET_YES_MIN = 70
BUCKET_YES_MAX = 89
BUCKET_NO_MIN = 65
BUCKET_NO_MAX = 95
MIN_STRIKE_DIST_BASE = 0.015    # 1.5% base vol-adjusted

# ─── Load settlements from JSONL ───────────────────────────────────
print("Loading settlement events from JSONL...", file=sys.stderr)
settlements = []
ledger_trades = []

with open(JSONL) as f:
    for line in f:
        line = line.strip()
        if not line:
            continue
        try:
            d = json.loads(line)
            if isinstance(d, dict):
                if d.get("event") == "settlement":
                    pos = d.get("position", {})
                    pos["_settlement_time"] = d.get("timestamp", "")
                    settlements.append(pos)
        except:
            pass

print(f"Loaded {len(settlements)} settlement events", file=sys.stderr)

# Load ledger
with open(LEDGER) as f:
    for line in f:
        try:
            ledger_trades.append(json.loads(line.strip()))
        except:
            pass
print(f"Loaded {len(ledger_trades)} live trades", file=sys.stderr)

# ─── Normalize ──────────────────────────────────────────────────────

def parse_asset(ticker):
    t = ticker.upper()
    if "KXBTC" in t: return "BTC"
    if "KXETH" in t: return "ETH"
    if "KXSOL" in t: return "SOL"
    if "KXSPX" in t or "KXSPY" in t: return "SPX"
    if "KXNDX" in t or "KXNAS" in t: return "NDX"
    return "OTHER"

def is_crypto(cat):
    return (cat or "").lower() == "crypto"

def is_bucket(ticker):
    return bool(re.search(r'-B\d', ticker))

def get_market_type(ticker):
    # Daily tickers: KXBTCD, KXETHD, KXSOLD (D suffix before date)
    # Or KXBTC-26... (daily without D)
    if re.search(r'KXBTCD|KXETHD|KXSOLD', ticker.upper()):
        return "daily"
    return "hourly"

def norm_settlement(s):
    ticker = s.get("ticker", "")
    cat = s.get("category", "")
    if not is_crypto(cat):
        return None  # Focus on crypto per analysis scope
    
    side = (s.get("side") or "").upper()
    if side not in ("YES", "NO"):
        return None
    
    # Settlement outcome
    result = s.get("settlement_result")
    pnl = s.get("settlement_pnl", 0) or 0
    if isinstance(result, bool):
        is_win = (result and side == "YES") or (not result and side == "NO")
    elif isinstance(result, str):
        sy = result.lower() in ("yes", "true", "1")
        is_win = (sy and side == "YES") or (not sy and side == "NO")
    else:
        is_win = pnl > 0
    
    # Enrichment fields
    ep = s.get("entry_price", 0) or s.get("entry_market_price", 0) or 0
    ep_cents = int(round(ep * 100)) if 0 < ep <= 1.0 else int(round(ep))
    sd = s.get("entry_strike_distance")
    edge = s.get("entry_edge", 0) or 0
    conf = s.get("entry_confidence", 0) or 0
    z = s.get("entry_z_score", 0) or 0
    r = s.get("entry_r_score", 0) or 0
    score = s.get("entry_score", 0) or 0
    kelly = s.get("entry_kelly", 0) or 0
    dvol = s.get("entry_dvol")
    momentum = s.get("entry_momentum_4h")
    mom_penalty = s.get("entry_momentum_penalty", 0) or 0
    asset_penalty = s.get("entry_asset_penalty", 0) or 0
    vol24h = s.get("entry_volume_24h", 0) or 0
    also_live = s.get("also_live_trade", False)
    opened = s.get("opened_at", "")
    mins = s.get("mins_to_expiry")
    hour_utc = s.get("entry_hour_utc")
    dow = s.get("entry_day_of_week", "")
    hwm = s.get("high_water_mark", 0) or 0
    lwm = s.get("low_water_mark", 0) or 0
    prob = s.get("entry_prob", 0) or 0
    
    asset = parse_asset(ticker)
    mtype = get_market_type(ticker)
    bucket = is_bucket(ticker)
    
    return {
        "ticker": ticker,
        "asset": asset,
        "side": side,
        "pnl": float(pnl),
        "is_win": is_win,
        "ep_cents": ep_cents,
        "sd": float(sd) if sd is not None else None,
        "edge": abs(float(edge)),
        "raw_edge": float(edge),
        "conf": float(conf),
        "z": float(z),
        "r": float(r),
        "score": float(score),
        "kelly": float(kelly),
        "dvol": float(dvol) if dvol is not None else None,
        "momentum": float(momentum) if momentum is not None else None,
        "mom_penalty": float(mom_penalty),
        "asset_penalty": float(asset_penalty),
        "vol24h": int(vol24h),
        "also_live": also_live,
        "opened": opened,
        "mtype": mtype,
        "bucket": bucket,
        "mins_to_expiry": mins,
        "hour_utc": hour_utc,
        "dow": dow,
        "hwm": hwm,
        "lwm": lwm,
        "prob": float(prob),
    }

all_trades = []
for s in settlements:
    n = norm_settlement(s)
    if n:
        all_trades.append(n)

print(f"Total crypto settlements: {len(all_trades)}", file=sys.stderr)

# ─── Apply current quality filters retroactively ────────────────────

def compute_momentum_penalty(momentum):
    """Exact logic from decision_engine.rs L1109-1122"""
    if momentum is None:
        return 0.0
    abs_4h = abs(momentum)
    if abs_4h > 0.03:
        return min(0.08 + (abs_4h - 0.03) * 3.5, 0.15)
    elif abs_4h > 0.015:
        return (abs_4h - 0.015) * 5.0
    return 0.0

def compute_asset_penalty(asset):
    if asset == "ETH":
        return ETH_CONF_PENALTY
    elif asset == "SOL":
        return SOL_CONF_PENALTY
    return 0.0

def apply_current_filters(t):
    """
    Apply ALL current quality gates retroactively.
    Returns (passes: bool, adjusted_conf: float, block_reason: str)
    """
    reasons = []
    
    # 1. DVOL hard gate (most important)
    if t["dvol"] is not None and t["dvol"] > DVOL_MAX_ENTRY:
        reasons.append(f"dvol={t['dvol']:.2f}>{DVOL_MAX_ENTRY}")
    
    # 2. Momentum penalty → reduce confidence
    mom_pen = compute_momentum_penalty(t["momentum"])
    
    # 3. Asset penalty
    asset_pen = compute_asset_penalty(t["asset"])
    
    # 4. Adjusted confidence
    adj_conf = t["conf"] - mom_pen - asset_pen
    
    # 5. Confidence floor
    if adj_conf < MIN_CONFIDENCE:
        reasons.append(f"adj_conf={adj_conf:.2f}<{MIN_CONFIDENCE}")
    
    # 6. Edge minimum
    if t["edge"] < MIN_EDGE_STAT:
        reasons.append(f"edge={t['edge']:.3f}<{MIN_EDGE_STAT}")
    
    # 7. Entry price gates
    if t["mtype"] == "hourly":
        min_entry = HOURLY_MIN_ENTRY_CENTS
    else:
        min_entry = MIN_ENTRY_PRICE_CENTS
    
    if t["ep_cents"] < min_entry:
        reasons.append(f"entry={t['ep_cents']}¢<{min_entry}¢")
    
    # 8. Bucket gates
    if t["bucket"]:
        if t["side"] == "YES":
            if t["ep_cents"] < BUCKET_YES_MIN or t["ep_cents"] > BUCKET_YES_MAX:
                reasons.append(f"bucket_YES_{t['ep_cents']}¢_outside_{BUCKET_YES_MIN}-{BUCKET_YES_MAX}")
        else:
            if t["ep_cents"] < BUCKET_NO_MIN or t["ep_cents"] > BUCKET_NO_MAX:
                reasons.append(f"bucket_NO_{t['ep_cents']}¢_outside_{BUCKET_NO_MIN}-{BUCKET_NO_MAX}")
    
    # 9. Fee-eaten
    if t["ep_cents"] >= 99:
        reasons.append("fee_eaten")
    
    return len(reasons) == 0, adj_conf, "; ".join(reasons), mom_pen, asset_pen

# Apply filters to all trades
for t in all_trades:
    passes, adj_conf, block_reason, mom_pen, asset_pen = apply_current_filters(t)
    t["passes_current_filters"] = passes
    t["adj_conf"] = adj_conf
    t["block_reason"] = block_reason
    t["computed_mom_penalty"] = mom_pen
    t["computed_asset_penalty"] = asset_pen

passed = [t for t in all_trades if t["passes_current_filters"]]
blocked = [t for t in all_trades if not t["passes_current_filters"]]

print(f"After current filters: {len(passed)} pass, {len(blocked)} blocked", file=sys.stderr)

# ─── Helpers ────────────────────────────────────────────────────────

def metrics(trades):
    if not trades:
        return {"n": 0, "wr": 0, "avg_pnl": 0, "total_pnl": 0, "med_pnl": 0}
    wins = [t for t in trades if t["is_win"]]
    pnls = [t["pnl"] for t in trades]
    wr = len(wins) / len(trades) * 100
    return {
        "n": len(trades),
        "wr": round(wr, 1),
        "avg_pnl": round(np.mean(pnls), 4),
        "total_pnl": round(sum(pnls), 2),
        "med_pnl": round(float(np.median(pnls)), 4),
    }

def pr(label, trades):
    m = metrics(trades)
    if m["n"] == 0:
        print(f"  {label}: n=0")
        return m
    print(f"  {label}: n={m['n']:>5}, WR={m['wr']:>5.1f}%, avg=${m['avg_pnl']:>7.4f}, total=${m['total_pnl']:>8.2f}, med=${m['med_pnl']:>7.4f}")
    return m

# ─── Distance classification ────────────────────────────────────────

has_sd = [t for t in all_trades if t["sd"] is not None and t["sd"] >= 0]
passed_has_sd = [t for t in passed if t["sd"] is not None and t["sd"] >= 0]

# Close = ≤0.3%, Mid = 0.3-1%, Far = >1%
def classify_dist(t):
    if t["sd"] is None or t["sd"] < 0: return "unknown"
    if t["sd"] <= 0.003: return "close"
    if t["sd"] <= 0.01: return "mid"
    return "far"

for t in all_trades:
    t["dist_class"] = classify_dist(t)

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 1: DATASET OVERVIEW")
print("="*90)

print(f"\nTotal crypto settlements: {len(all_trades)}")
print(f"  With strike distance data: {len(has_sd)} ({len(has_sd)/len(all_trades)*100:.0f}%)")
print(f"  With dvol data: {sum(1 for t in all_trades if t['dvol'] is not None)}")
print(f"  With momentum data: {sum(1 for t in all_trades if t['momentum'] is not None)}")
print(f"  With hour_utc: {sum(1 for t in all_trades if t['hour_utc'] is not None)}")
print(f"\nAfter applying ALL current quality filters retroactively:")
print(f"  PASS: {len(passed)} ({len(passed)/len(all_trades)*100:.1f}%)")
print(f"  BLOCKED: {len(blocked)} ({len(blocked)/len(all_trades)*100:.1f}%)")

# Block reason breakdown
reason_counts = defaultdict(int)
for t in blocked:
    for r in t["block_reason"].split("; "):
        key = r.split("=")[0] if "=" in r else r.split("_")[0]
        reason_counts[key] += 1
print(f"\n  Block reasons:")
for r, cnt in sorted(reason_counts.items(), key=lambda x: -x[1]):
    print(f"    {r}: {cnt}")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 2: RAW vs FILTERED — Distance Bins")
print("(What current filters DO to close-to-spot trades)")
print("="*90)

dist_bins = [
    ("0-0.1%", 0, 0.001),
    ("0.1-0.2%", 0.001, 0.002),
    ("0.2-0.3%", 0.002, 0.003),
    ("0.3-0.5%", 0.003, 0.005),
    ("0.5-1%", 0.005, 0.01),
    ("1-2%", 0.01, 0.02),
    ("2-5%", 0.02, 0.05),
    ("5%+", 0.05, 999),
]

print(f"\n{'Bin':<10} {'RAW_n':>6} {'RAW_WR':>7} {'FILT_n':>7} {'FILT_WR':>8} {'WR_LIFT':>8} {'Surv%':>6}")
print("-" * 60)
for label, lo, hi in dist_bins:
    raw = [t for t in has_sd if lo <= t["sd"] < hi]
    filt = [t for t in raw if t["passes_current_filters"]]
    rm = metrics(raw)
    fm = metrics(filt)
    if rm["n"] == 0: continue
    lift = fm["wr"] - rm["wr"] if fm["n"] > 0 else 0
    surv = fm["n"] / rm["n"] * 100 if rm["n"] > 0 else 0
    print(f"{label:<10} {rm['n']:>6} {rm['wr']:>6.1f}% {fm['n']:>7} {fm['wr']:>7.1f}% {lift:>+7.1f}% {surv:>5.0f}%")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 3: FILTERED CLOSE (≤0.3%) BY SIDE × ASSET")
print("Only trades that PASS all current quality filters")
print("="*90)

close_filt = [t for t in passed_has_sd if t["sd"] <= 0.003]
close_raw = [t for t in has_sd if t["sd"] <= 0.003]

print(f"\nRaw close: {len(close_raw)} → Filtered close: {len(close_filt)} ({len(close_filt)/max(1,len(close_raw))*100:.0f}% survival)")

print(f"\n{'Asset':<6} {'Side':<4} {'RawN':>5} {'RawWR':>6} {'FiltN':>6} {'FiltWR':>7} {'Lift':>7} {'AvgPnL':>8} {'TotPnL':>9}")
print("-" * 70)
for asset in ["BTC", "ETH", "SOL"]:
    for side in ["YES", "NO"]:
        raw = [t for t in close_raw if t["asset"] == asset and t["side"] == side]
        filt = [t for t in close_filt if t["asset"] == asset and t["side"] == side]
        rm = metrics(raw)
        fm = metrics(filt)
        if rm["n"] == 0: continue
        lift = fm["wr"] - rm["wr"] if fm["n"] > 0 else 0
        print(f"{asset:<6} {side:<4} {rm['n']:>5} {rm['wr']:>5.1f}% {fm['n']:>6} {fm.get('wr',0):>6.1f}% {lift:>+6.1f}% {fm.get('avg_pnl',0):>8.4f} {fm.get('total_pnl',0):>9.2f}")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 4: HOURLY vs DAILY — Filtered close ≤0.3%")
print("="*90)

for mtype in ["hourly", "daily"]:
    for side in ["YES", "NO"]:
        raw = [t for t in close_raw if t["mtype"] == mtype and t["side"] == side]
        filt = [t for t in close_filt if t["mtype"] == mtype and t["side"] == side]
        rm = metrics(raw)
        fm = metrics(filt)
        if rm["n"] == 0: continue
        lift = fm["wr"] - rm["wr"] if fm["n"] > 0 else 0
        print(f"  {mtype:>6} {side}: raw n={rm['n']:>5} WR={rm['wr']:>5.1f}% → filt n={fm['n']:>5} WR={fm.get('wr',0):>5.1f}% (lift {lift:>+.1f}%)")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 5: DVOL REGIME IMPACT — Close ≤0.3%, NO trades")
print("(DVOL hard-gate at 60% is the single biggest quality filter)")
print("="*90)

close_no = [t for t in has_sd if t["sd"] <= 0.003 and t["side"] == "NO"]
close_no_dvol = [t for t in close_no if t["dvol"] is not None]

if close_no_dvol:
    dvol_bins = [(0, 0.30, "calm (<30%)"), (0.30, 0.45, "low (30-45%)"), (0.45, 0.55, "med (45-55%)"),
                 (0.55, 0.60, "elevated (55-60%)"), (0.60, 0.70, "BLOCKED (60-70%)"), (0.70, 999, "BLOCKED (70%+)")]
    print(f"\n{'DVOL Range':<22} {'N':>5} {'WR':>6} {'AvgPnL':>8} {'TotPnL':>9} {'Status':>12}")
    print("-" * 70)
    for lo, hi, label in dvol_bins:
        sub = [t for t in close_no_dvol if lo <= t["dvol"] < hi]
        m = metrics(sub)
        if m["n"] == 0: continue
        status = "ALLOWED" if hi <= 0.60 else "BLOCKED"
        print(f"{label:<22} {m['n']:>5} {m['wr']:>5.1f}% {m['avg_pnl']:>8.4f} {m['total_pnl']:>9.2f} {status:>12}")

# Also show YES side dvol for completeness
close_yes_dvol = [t for t in has_sd if t["sd"] <= 0.003 and t["side"] == "YES" and t["dvol"] is not None]
if close_yes_dvol:
    print(f"\n  YES close dvol breakdown:")
    for lo, hi, label in dvol_bins:
        sub = [t for t in close_yes_dvol if lo <= t["dvol"] < hi]
        m = metrics(sub)
        if m["n"] == 0: continue
        status = "ALLOWED" if hi <= 0.60 else "BLOCKED"
        print(f"    {label:<22} {m['n']:>5} {m['wr']:>5.1f}% {status}")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 6: MOMENTUM IMPACT — Close ≤0.3%, NO trades")
print("="*90)

close_no_mom = [t for t in close_no if t["momentum"] is not None]
if close_no_mom:
    mom_bins = [(0, 0.005, "|mom|<0.5%"), (0.005, 0.01, "0.5-1%"), (0.01, 0.015, "1-1.5% (no penalty)"),
                (0.015, 0.02, "1.5-2% (small pen)"), (0.02, 0.03, "2-3% (med pen)"), (0.03, 999, "3%+ (heavy pen)")]
    print(f"\n{'Momentum':<22} {'N':>5} {'WR':>6} {'AvgPnL':>8} {'Penalty':>8}")
    print("-" * 55)
    for lo, hi, label in mom_bins:
        sub = [t for t in close_no_mom if lo <= abs(t["momentum"]) < hi]
        m = metrics(sub)
        if m["n"] == 0: continue
        avg_pen = np.mean([compute_momentum_penalty(t["momentum"]) for t in sub])
        print(f"{label:<22} {m['n']:>5} {m['wr']:>5.1f}% {m['avg_pnl']:>8.4f} {avg_pen:>7.1%}")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 7: ENTRY PRICE TIERS — Filtered close ≤0.3%, NO")
print("="*90)

close_no_filt = [t for t in close_filt if t["side"] == "NO"]
close_no_raw = [t for t in close_raw if t["side"] == "NO"]

price_tiers = [(1, 20), (20, 40), (40, 50), (50, 60), (60, 70), (70, 80), (80, 90), (90, 100)]
print(f"\n{'Tier':>8} {'RawN':>5} {'RawWR':>7} {'FiltN':>6} {'FiltWR':>7} {'FiltPnL':>8}")
print("-" * 50)
for lo, hi in price_tiers:
    raw = [t for t in close_no_raw if lo <= t["ep_cents"] < hi]
    filt = [t for t in close_no_filt if lo <= t["ep_cents"] < hi]
    rm = metrics(raw)
    fm = metrics(filt)
    if rm["n"] == 0: continue
    print(f"{lo:>3}-{hi:<3}¢ {rm['n']:>5} {rm['wr']:>6.1f}% {fm['n']:>6} {fm.get('wr',0):>6.1f}% {fm.get('avg_pnl',0):>8.4f}")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 8: HOUR-OF-DAY — Filtered close ≤0.3%, NO")
print("="*90)

close_no_filt_hour = [t for t in close_no_filt if t["hour_utc"] is not None]
hourly = defaultdict(list)
for t in close_no_filt_hour:
    hourly[t["hour_utc"]].append(t)

print(f"\n{'Hour':>5} {'N':>5} {'WR':>6} {'AvgPnL':>8} {'TotPnL':>9}")
print("-" * 42)
for h in sorted(hourly.keys()):
    m = metrics(hourly[h])
    print(f"{h:>5} {m['n']:>5} {m['wr']:>5.1f}% {m['avg_pnl']:>8.4f} {m['total_pnl']:>9.2f}")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 9: COMBO GRID SEARCH — Filtered close ≤0.3%, NO")
print("Looking for best additional filters on top of current gates")
print("="*90)

# All close NO that already pass current filters
base = close_no_filt

results = []
for min_edge in [0.02, 0.05, 0.08, 0.10, 0.15]:
    for min_adj_conf in [0.50, 0.60, 0.70, 0.80]:
        for ep_lo in [40, 50, 60]:  # min entry_cents
            sub = [t for t in base if 
                   t["edge"] >= min_edge and 
                   t["adj_conf"] >= min_adj_conf and
                   t["ep_cents"] >= ep_lo]
            if len(sub) >= 8:
                m = metrics(sub)
                results.append({
                    "edge": min_edge, "conf": min_adj_conf, "ep_lo": ep_lo,
                    "n": m["n"], "wr": m["wr"], "avg_pnl": m["avg_pnl"], "total": m["total_pnl"],
                })

results.sort(key=lambda x: x["wr"] * math.sqrt(x["n"]) if x["wr"] > 50 else 0, reverse=True)

print(f"\nBase (all filtered close NO): n={len(base)}")
fm = metrics(base)
print(f"  WR={fm.get('wr',0):.1f}%, avg=${fm.get('avg_pnl',0):.4f}, total=${fm.get('total_pnl',0):.2f}")

print(f"\n{'Edge':>5} {'Conf':>5} {'EP≥':>4} {'N':>5} {'WR':>6} {'AvgPnL':>8} {'TotPnL':>9}")
print("-" * 50)
seen = set()
for r in results[:20]:
    key = (r["wr"], r["n"])  # dedup identical combos
    if key in seen: continue
    seen.add(key)
    print(f"{r['edge']:>4.0%} {r['conf']:>5.0%} {r['ep_lo']:>3}¢ {r['n']:>5} {r['wr']:>5.1f}% {r['avg_pnl']:>8.4f} {r['total']:>9.2f}")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 10: YES + THRESHOLD CLOSE — Can filtered YES work?")
print("="*90)

close_yes_filt = [t for t in close_filt if t["side"] == "YES"]

# Bucket vs threshold split
yes_thresh_filt = [t for t in close_yes_filt if not t["bucket"]]
yes_bucket_filt = [t for t in close_yes_filt if t["bucket"]]
yes_thresh_raw = [t for t in close_raw if t["side"] == "YES" and not t["bucket"]]
yes_bucket_raw = [t for t in close_raw if t["side"] == "YES" and t["bucket"]]

print(f"\nYES threshold close: raw n={len(yes_thresh_raw)} → filt n={len(yes_thresh_filt)}")
pr("  raw", yes_thresh_raw)
pr("  filtered", yes_thresh_filt)

print(f"\nYES bucket close: raw n={len(yes_bucket_raw)} → filt n={len(yes_bucket_filt)}")
pr("  raw", yes_bucket_raw)
pr("  filtered", yes_bucket_filt)

# Per-asset filtered YES close
print(f"\nFiltered YES close by asset:")
for asset in ["BTC", "ETH", "SOL"]:
    sub = [t for t in close_yes_filt if t["asset"] == asset]
    if sub:
        pr(f"  {asset}", sub)

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 11: THE BIG PICTURE — Filtered performance by distance")
print("Complete view: what every distance tier looks like with current filters")
print("="*90)

for label, lo, hi in dist_bins:
    for side in ["YES", "NO"]:
        raw = [t for t in has_sd if lo <= t["sd"] < hi and t["side"] == side]
        filt = [t for t in raw if t["passes_current_filters"]]
        rm = metrics(raw)
        fm = metrics(filt)
        if rm["n"] == 0: continue
        surv = fm["n"] / rm["n"] * 100 if rm["n"] > 0 else 0
        lift = fm["wr"] - rm["wr"] if fm["n"] > 0 else 0
        print(f"  {label:>8} {side:<3}: raw {rm['n']:>5} @ {rm['wr']:>5.1f}% → filt {fm['n']:>5} @ {fm.get('wr',0):>5.1f}% (lift {lift:>+5.1f}%, surv {surv:>4.0f}%)")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 12: SCALE PROJECTIONS — Current-filtered close NO")
print("="*90)

# How many filtered close NO per day?
dates = defaultdict(list)
for t in close_no_filt:
    d = t["opened"][:10]
    if d: dates[d].append(t)

days_active = len(dates)
total_filt = len(close_no_filt)
avg_per_day = total_filt / days_active if days_active > 0 else 0

fm = metrics(close_no_filt)

print(f"\nDays with data: {days_active}")
print(f"Filtered close NO trades total: {total_filt}")
print(f"Per day avg: {avg_per_day:.1f}")
print(f"WR: {fm.get('wr',0):.1f}%")
print(f"Avg PnL per trade: ${fm.get('avg_pnl',0):.4f}")

print(f"\n{'Contracts':>10} {'Daily PnL':>10} {'Monthly':>10} {'Yearly':>10}")
print("-" * 45)
for contracts in [1, 5, 10, 25, 50]:
    daily = avg_per_day * fm.get("avg_pnl", 0) * contracts
    print(f"{contracts:>10} ${daily:>9.2f} ${daily*30:>9.0f} ${daily*365:>9.0f}")

# Also show what "best combo" on top would look like
if results:
    best = results[0]
    best_trades = [t for t in close_no_filt if
                   t["edge"] >= best["edge"] and
                   t["adj_conf"] >= best["conf"] and
                   t["ep_cents"] >= best["ep_lo"]]
    best_dates = defaultdict(list)
    for t in best_trades:
        d = t["opened"][:10]
        if d: best_dates[d].append(t)
    best_per_day = len(best_trades) / max(1, days_active)
    bm = metrics(best_trades)
    
    print(f"\nBest additional combo (e≥{best['edge']:.0%}, adjConf≥{best['conf']:.0%}, ep≥{best['ep_lo']}¢):")
    print(f"  n={bm['n']}, WR={bm.get('wr',0):.1f}%, per day={best_per_day:.1f}")
    print(f"\n{'Contracts':>10} {'Daily PnL':>10} {'Monthly':>10}")
    print("-" * 35)
    for contracts in [1, 5, 10, 25, 50]:
        daily = best_per_day * bm.get("avg_pnl", 0) * contracts
        print(f"{contracts:>10} ${daily:>9.2f} ${daily*30:>9.0f}")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 13: BLOCKED TRADES — What does the DVOL gate save us from?")
print("="*90)

# Show performance of trades blocked by dvol only
dvol_blocked = [t for t in has_sd if t["sd"] <= 0.003 and 
                t["dvol"] is not None and t["dvol"] > DVOL_MAX_ENTRY]
dvol_passed = [t for t in has_sd if t["sd"] <= 0.003 and 
               (t["dvol"] is None or t["dvol"] <= DVOL_MAX_ENTRY)]

print(f"\nClose trades BLOCKED by dvol>60%:")
pr("  all blocked", dvol_blocked)
for side in ["YES", "NO"]:
    pr(f"  {side} blocked", [t for t in dvol_blocked if t["side"] == side])

print(f"\nClose trades ALLOWED by dvol≤60%:")
pr("  all allowed", dvol_passed)
for side in ["YES", "NO"]:
    pr(f"  {side} allowed", [t for t in dvol_passed if t["side"] == side])

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 14: ALSO-LIVE VALIDATION — Do live results match shadow?")
print("="*90)

close_also_live = [t for t in close_raw if t["also_live"]]
close_shadow_only = [t for t in close_raw if not t["also_live"]]

print(f"\nAlso-live close trades:")
pr("  all", close_also_live)
for side in ["YES", "NO"]:
    pr(f"  {side}", [t for t in close_also_live if t["side"] == side])

# Check if also-live ones were appropriately filtered
also_live_passed = [t for t in close_also_live if t["passes_current_filters"]]
also_live_blocked = [t for t in close_also_live if not t["passes_current_filters"]]
print(f"\n  Of {len(close_also_live)} also-live: {len(also_live_passed)} would pass current filters, {len(also_live_blocked)} would be blocked")
if also_live_blocked:
    print(f"  Blocked live trades had:")
    pr("    blocked", also_live_blocked)
    print(f"  Passed live trades had:")
    pr("    passed", also_live_passed)

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 15: MOMENTUM DIRECTION — Does 4h direction matter?")
print("(Positive momentum = price rising, negative = falling)")
print("="*90)

close_no_mom_filt = [t for t in close_no_filt if t["momentum"] is not None]
if close_no_mom_filt:
    pos_mom = [t for t in close_no_mom_filt if t["momentum"] > 0]
    neg_mom = [t for t in close_no_mom_filt if t["momentum"] <= 0]
    print(f"\nFiltered close NO:")
    pr("  momentum > 0 (rising)", pos_mom)
    pr("  momentum ≤ 0 (falling)", neg_mom)
    
    # For NO trades, falling price = favorable
    # Check if we can profit by trading NO when momentum is negative
    strong_neg = [t for t in close_no_mom_filt if t["momentum"] < -0.005]
    pr("  momentum < -0.5% (strong fall)", strong_neg)

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SECTION 16: CONFIDENCE-ADJUSTED WIN RATE")
print("(After momentum + asset penalties, what confidence levels win?)")
print("="*90)

conf_bins = [(0.5, 0.6), (0.6, 0.7), (0.7, 0.8), (0.8, 0.9), (0.9, 1.0)]
close_no_filt_conf = [t for t in close_no_filt]

print(f"\n{'Adj Conf':>10} {'N':>5} {'WR':>6} {'AvgPnL':>8}")
print("-" * 35)
for lo, hi in conf_bins:
    sub = [t for t in close_no_filt_conf if lo <= t["adj_conf"] < hi]
    m = metrics(sub)
    if m["n"] > 0:
        print(f"{lo:.0%}-{hi:.0%} {m['n']:>5} {m['wr']:>5.1f}% {m['avg_pnl']:>8.4f}")

# ═══════════════════════════════════════════════════════════════════
print("\n" + "="*90)
print("SUMMARY: CLOSE-TO-SPOT WITH CURRENT FILTERS")
print("="*90)

# Final summary
all_close_raw = [t for t in has_sd if t["sd"] <= 0.003]
all_close_filt = [t for t in all_close_raw if t["passes_current_filters"]]

print(f"\nTotal close crypto: {len(all_close_raw)} raw → {len(all_close_filt)} after current filters")
print(f"\nRAW close:")
pr("  YES", [t for t in all_close_raw if t["side"] == "YES"])
pr("  NO", [t for t in all_close_raw if t["side"] == "NO"])
print(f"\nFILTERED close (all current gates applied):")
pr("  YES", [t for t in all_close_filt if t["side"] == "YES"])
pr("  NO", [t for t in all_close_filt if t["side"] == "NO"])

# Show net PnL for close-to-spot under current regime
print(f"\nNET close-to-spot estimate with current filters:")
fnm = metrics([t for t in all_close_filt if t["side"] == "NO"])
fym = metrics([t for t in all_close_filt if t["side"] == "YES"])
total_net = fnm.get("total_pnl", 0) + fym.get("total_pnl", 0)
total_trades = fnm.get("n", 0) + fym.get("n", 0)
combined_wr = (fnm.get("wr",0)*fnm.get("n",0) + fym.get("wr",0)*fym.get("n",0)) / max(1, total_trades)
print(f"  Combined: n={total_trades}, WR={combined_wr:.1f}%, net PnL=${total_net:.2f}")

print("\n" + "="*90)
print("DONE")
print("="*90)
