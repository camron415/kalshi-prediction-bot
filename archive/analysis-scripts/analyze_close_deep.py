#!/usr/bin/env python3
"""
Deep-dive: find profitable strategy combos at close-to-spot (≤0.3% SD).
Analyzes 7918 resolved shadows + 179 live trades.
Focus: what filters/combos make close-to-spot profitable?
"""
import json, re, sys, math
from collections import defaultdict, Counter
import numpy as np
np.random.seed(42)

SHADOW_PATH = "/root/kalshi-bot/data/shadow_positions.json"
LEDGER_PATH = "/root/kalshi-bot/data/trade_ledger.jsonl"

# ─── Load ───────────────────────────────────────────────────────────
print("Loading...", file=sys.stderr)
with open(SHADOW_PATH) as f:
    shadow_data = json.load(f)
shadows = shadow_data.get("resolved", [])

ledger = []
with open(LEDGER_PATH) as f:
    for line in f:
        try:
            ledger.append(json.loads(line.strip()))
        except:
            pass

print(f"Loaded {len(shadows)} shadows, {len(ledger)} live", file=sys.stderr)

# ─── Normalize ──────────────────────────────────────────────────────

def parse_asset(ticker):
    t = ticker.upper()
    if "KXBTCD" in t or "KXBTC-" in t: return "BTC"
    if "KXETHD" in t or "KXETH-" in t: return "ETH"
    if "KXSOLD" in t or "KXSOL-" in t: return "SOL"
    if "KXSPX" in t or "KXSPY" in t: return "SPX"
    if "KXNDX" in t or "KXNAS" in t: return "NDX"
    return "OTHER"

def is_crypto(cat):
    return (cat or "").lower() == "crypto"

def is_finance(cat):
    return (cat or "").lower() in ("finance", "commodities", "forex")

def get_market_type(entry, ticker):
    mt = entry.get("market_type", "")
    if mt: return mt
    if "D-" in ticker or "KXBTCD" in ticker or "KXETHD" in ticker or "KXSOLD" in ticker:
        return "daily"
    return "hourly"

def norm_shadow(s):
    ticker = s.get("ticker", "")
    cat = s.get("category", "")
    if not (is_crypto(cat) or is_finance(cat)):
        return None
    side = (s.get("side") or "").upper()
    pnl = s.get("settlement_pnl", 0) or 0
    result = s.get("settlement_result")
    if isinstance(result, bool):
        is_win = (result and side == "YES") or (not result and side == "NO")
    elif isinstance(result, str):
        sy = result.lower() in ("yes", "true")
        is_win = (sy and side == "YES") or (not sy and side == "NO")
    else:
        is_win = pnl > 0

    ep = s.get("entry_price", 0) or s.get("entry_market_price", 0) or 0
    ep_cents = int(round(ep * 100)) if ep < 1.01 else int(round(ep))
    sd = s.get("entry_strike_distance")
    edge = s.get("entry_edge", 0) or 0
    conf = s.get("entry_confidence", 0) or 0
    z = s.get("entry_z_score", 0) or 0
    r = s.get("entry_r_score", 0) or 0
    score = s.get("entry_score", 0) or 0
    kelly = s.get("entry_kelly", 0) or 0
    vol = s.get("entry_volume_24h", 0) or 0
    dvol = s.get("entry_dvol") 
    mom = s.get("entry_momentum_4h")
    also_live = s.get("also_live_trade", False)
    opened = s.get("opened_at", "")
    mins = s.get("mins_to_expiry")
    hour = s.get("entry_hour_utc")
    dow = s.get("entry_day_of_week", "")
    
    # Price high/low water marks for understanding price movement
    hwm = s.get("high_water_mark", 0) or 0
    lwm = s.get("low_water_mark", 0) or 0
    
    _, stype = None, None
    m = re.search(r'-T(\d+\.?\d*)', ticker)
    if m: stype = "threshold"
    else:
        m = re.search(r'-B(\d+\.?\d*)', ticker)
        if m: stype = "bucket"

    return {
        "ticker": ticker,
        "cat": "crypto" if is_crypto(cat) else "finance",
        "asset": parse_asset(ticker),
        "side": side,
        "pnl": float(pnl),
        "is_win": is_win,
        "ep_cents": ep_cents,
        "sd": sd,
        "edge": abs(float(edge)),
        "conf": float(conf),
        "z": float(z),
        "r": float(r),
        "score": float(score),
        "kelly": float(kelly),
        "vol24h": int(vol),
        "dvol": float(dvol) if dvol else None,
        "momentum": float(mom) if mom else None,
        "also_live": also_live,
        "opened": opened,
        "mtype": get_market_type(s, ticker),
        "stype": stype or "unknown",
        "mins_to_expiry": mins,
        "hour_utc": hour,
        "dow": dow,
        "hwm": hwm,
        "lwm": lwm,
        "source": "shadow",
    }

def norm_live(l):
    ticker = l.get("ticker", "")
    cat = l.get("category", "")
    if not (is_crypto(cat) or is_finance(cat)):
        return None
    side = (l.get("side") or "").upper()
    pnl = l.get("realized_pnl", 0) or 0
    is_win = l.get("is_win", pnl > 0)
    ep = l.get("entry_price", 0) or 0
    ep_cents = int(round(ep * 100)) if ep < 1.01 else int(round(ep))
    sd = l.get("strike_distance")
    edge = l.get("signal_abs_edge", 0) or l.get("signal_edge", 0) or 0
    conf = l.get("signal_confidence", 0) or 0
    z = l.get("signal_z_score", 0) or 0
    r = l.get("signal_r_score", 0) or 0
    score = l.get("signal_score", 0) or 0
    kelly = l.get("signal_kelly", 0) or 0
    vol = l.get("volume_24h", 0) or 0
    opened = l.get("opened_at", "")
    
    _, stype = None, None
    m = re.search(r'-T(\d+\.?\d*)', ticker)
    if m: stype = "threshold"
    else:
        m = re.search(r'-B(\d+\.?\d*)', ticker)
        if m: stype = "bucket"

    return {
        "ticker": ticker,
        "cat": "crypto" if is_crypto(cat) else "finance",
        "asset": parse_asset(ticker),
        "side": side,
        "pnl": float(pnl),
        "is_win": is_win,
        "ep_cents": ep_cents,
        "sd": sd,
        "edge": abs(float(edge)),
        "conf": float(conf),
        "z": float(z),
        "r": float(r),
        "score": float(score),
        "kelly": float(kelly),
        "vol24h": int(vol),
        "dvol": None,
        "momentum": None,
        "also_live": True,
        "opened": opened,
        "mtype": get_market_type(l, ticker),
        "stype": stype or "unknown",
        "mins_to_expiry": None,
        "hour_utc": None,
        "dow": "",
        "hwm": 0,
        "lwm": 0,
        "source": "live",
    }

all_trades = []
for s in shadows:
    n = norm_shadow(s)
    if n: all_trades.append(n)
for l in ledger:
    n = norm_live(l)
    if n: all_trades.append(n)

crypto = [t for t in all_trades if t["cat"] == "crypto"]
finance = [t for t in all_trades if t["cat"] == "finance"]

print(f"Total normalized: {len(all_trades)} (crypto={len(crypto)}, finance={len(finance)})", file=sys.stderr)

# ─── Helpers ────────────────────────────────────────────────────────

def metrics(trades):
    if not trades:
        return {"n": 0}
    wins = [t for t in trades if t["is_win"]]
    pnls = [t["pnl"] for t in trades]
    wr = len(wins) / len(trades) * 100
    return {
        "n": len(trades),
        "wr": round(wr, 1),
        "avg_pnl": round(np.mean(pnls), 4),
        "total_pnl": round(sum(pnls), 2),
        "avg_win": round(np.mean([t["pnl"] for t in wins]), 4) if wins else 0,
        "avg_loss": round(np.mean([t["pnl"] for t in trades if not t["is_win"]]), 4) if len(wins) < len(trades) else 0,
        "med_pnl": round(float(np.median(pnls)), 4),
    }

def filt(trades, **kw):
    r = trades
    for k, v in kw.items():
        if callable(v):
            r = [t for t in r if v(t.get(k))]
        else:
            r = [t for t in r if t.get(k) == v]
    return r

# ─── Distance bins ──────────────────────────────────────────────────

print("\n" + "="*80)
print("SECTION 1: DISTANCE BINS — Crypto Shadow Trades")
print("="*80)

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

has_sd = [t for t in crypto if t["sd"] is not None and t["sd"] >= 0]

print(f"\n{'Bin':<12} {'N':>6} {'WR':>6} {'AvgPnL':>8} {'TotPnL':>10} {'YES_WR':>7} {'NO_WR':>7} {'YES_n':>6} {'NO_n':>6}")
print("-" * 85)
for label, lo, hi in dist_bins:
    subset = [t for t in has_sd if lo <= t["sd"] < hi]
    yes_sub = [t for t in subset if t["side"] == "YES"]
    no_sub = [t for t in subset if t["side"] == "NO"]
    m = metrics(subset)
    ym = metrics(yes_sub)
    nm = metrics(no_sub)
    if m["n"] == 0: continue
    print(f"{label:<12} {m['n']:>6} {m['wr']:>5.1f}% {m['avg_pnl']:>8.4f} {m['total_pnl']:>10.2f} "
          f"{ym.get('wr',0):>6.1f}% {nm.get('wr',0):>6.1f}% {ym.get('n',0):>6} {nm.get('n',0):>6}")

# ─── SECTION 2: Close trades by side + asset ────────────────────────

print("\n" + "="*80)
print("SECTION 2: CLOSE (≤0.3%) BY SIDE × ASSET — Crypto Only")
print("="*80)

close = [t for t in has_sd if t["sd"] <= 0.003]

print(f"\n{'Asset':<8} {'Side':<5} {'N':>6} {'WR':>6} {'AvgPnL':>8} {'TotPnL':>10} {'AvgEdge':>8} {'AvgZ':>6} {'AvgScore':>9}")
print("-" * 80)
for asset in ["BTC", "ETH", "SOL"]:
    for side in ["YES", "NO"]:
        sub = [t for t in close if t["asset"] == asset and t["side"] == side]
        m = metrics(sub)
        if m["n"] == 0: continue
        avg_edge = round(np.mean([t["edge"] for t in sub]), 4)
        avg_z = round(np.mean([t["z"] for t in sub]), 2)
        avg_score = round(np.mean([t["score"] for t in sub]), 2)
        print(f"{asset:<8} {side:<5} {m['n']:>6} {m['wr']:>5.1f}% {m['avg_pnl']:>8.4f} {m['total_pnl']:>10.2f} "
              f"{avg_edge:>8.4f} {avg_z:>6.2f} {avg_score:>9.2f}")

# ─── SECTION 3: Strategy combos on close trades ─────────────────────

print("\n" + "="*80)
print("SECTION 3: STRATEGY COMBO GRID — Close ≤0.3%, Crypto")
print("What filters can make close trades profitable?")
print("="*80)

# Test: NO-only
print("\n--- Filter: NO-only ---")
no_close = filt(close, side="NO")
m = metrics(no_close)
print(f"NO close: n={m['n']}, WR={m.get('wr',0):.1f}%, avg_pnl=${m.get('avg_pnl',0):.4f}, total=${m.get('total_pnl',0):.2f}")

# Hourly NO-only
print("\n--- Filter: Hourly + NO-only ---")
hourly_no_close = filt(no_close, mtype="hourly")
m = metrics(hourly_no_close)
print(f"Hourly NO close: n={m['n']}, WR={m.get('wr',0):.1f}%, avg_pnl=${m.get('avg_pnl',0):.4f}, total=${m.get('total_pnl',0):.2f}")

# Test edge thresholds on close NO
print("\n--- Filter: Close NO + edge thresholds ---")
for min_edge in [0.03, 0.05, 0.08, 0.10, 0.15, 0.20, 0.30, 0.50]:
    sub = [t for t in no_close if t["edge"] >= min_edge]
    m = metrics(sub)
    if m["n"] > 0:
        print(f"  edge≥{min_edge:.0%}: n={m['n']:>5}, WR={m.get('wr',0):>5.1f}%, avg=${m.get('avg_pnl',0):>7.4f}, total=${m.get('total_pnl',0):>8.2f}")

# Test Z-score thresholds
print("\n--- Filter: Close NO + Z-score thresholds ---")
for min_z in [1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0]:
    sub = [t for t in no_close if t["z"] >= min_z]
    m = metrics(sub)
    if m["n"] > 0:
        print(f"  Z≥{min_z:.1f}: n={m['n']:>5}, WR={m.get('wr',0):>5.1f}%, avg=${m.get('avg_pnl',0):>7.4f}, total=${m.get('total_pnl',0):>8.2f}")

# Test confidence thresholds
print("\n--- Filter: Close NO + confidence thresholds ---")
for min_conf in [0.5, 0.6, 0.7, 0.75, 0.8, 0.85, 0.9]:
    sub = [t for t in no_close if t["conf"] >= min_conf]
    m = metrics(sub)
    if m["n"] > 0:
        print(f"  conf≥{min_conf:.0%}: n={m['n']:>5}, WR={m.get('wr',0):>5.1f}%, avg=${m.get('avg_pnl',0):>7.4f}, total=${m.get('total_pnl',0):>8.2f}")

# Test score thresholds
print("\n--- Filter: Close NO + score thresholds ---")
for min_score in [3, 5, 8, 10, 15, 20, 30]:
    sub = [t for t in no_close if t["score"] >= min_score]
    m = metrics(sub)
    if m["n"] > 0:
        print(f"  score≥{min_score:>2}: n={m['n']:>5}, WR={m.get('wr',0):>5.1f}%, avg=${m.get('avg_pnl',0):>7.4f}, total=${m.get('total_pnl',0):>8.2f}")

# Test entry price ranges on close NO
print("\n--- Filter: Close NO + entry price tiers ---")
for lo, hi in [(1, 20), (20, 40), (40, 60), (60, 80), (80, 95)]:
    sub = [t for t in no_close if lo <= t["ep_cents"] <= hi]
    m = metrics(sub)
    if m["n"] > 0:
        print(f"  {lo}-{hi}¢: n={m['n']:>5}, WR={m.get('wr',0):>5.1f}%, avg=${m.get('avg_pnl',0):>7.4f}, total=${m.get('total_pnl',0):>8.2f}")

# Test volume thresholds
print("\n--- Filter: Close NO + volume thresholds ---")
for min_vol in [100, 500, 1000, 5000, 10000]:
    sub = [t for t in no_close if t["vol24h"] >= min_vol]
    m = metrics(sub)
    if m["n"] > 0:
        print(f"  vol≥{min_vol:>5}: n={m['n']:>5}, WR={m.get('wr',0):>5.1f}%, avg=${m.get('avg_pnl',0):>7.4f}, total=${m.get('total_pnl',0):>8.2f}")

# Test minutes to expiry 
print("\n--- Filter: Close NO + mins to expiry ---")
close_no_with_mins = [t for t in no_close if t["mins_to_expiry"] is not None]
for min_mins in [15, 20, 25, 30, 35, 40, 45, 50]:
    sub = [t for t in close_no_with_mins if t["mins_to_expiry"] >= min_mins]
    m = metrics(sub)
    if m["n"] > 0:
        print(f"  ≥{min_mins:>2}min: n={m['n']:>5}, WR={m.get('wr',0):>5.1f}%, avg=${m.get('avg_pnl',0):>7.4f}, total=${m.get('total_pnl',0):>8.2f}")

# Test Deribit IV (dvol) — does vol regime matter?
print("\n--- Filter: Close NO + dvol (Deribit IV) ---")
close_no_dvol = [t for t in no_close if t["dvol"] is not None]
if close_no_dvol:
    dvol_vals = [t["dvol"] for t in close_no_dvol]
    print(f"  Has dvol: {len(close_no_dvol)}, median={np.median(dvol_vals):.2f}")
    for dv_lo, dv_hi in [(0, 0.3), (0.3, 0.5), (0.5, 0.7), (0.7, 1.0), (1.0, 99)]:
        sub = [t for t in close_no_dvol if dv_lo <= t["dvol"] < dv_hi]
        m = metrics(sub)
        if m["n"] > 0:
            print(f"  dvol {dv_lo:.1f}-{dv_hi:.1f}: n={m['n']:>5}, WR={m.get('wr',0):>5.1f}%, avg=${m.get('avg_pnl',0):>7.4f}")

# ─── SECTION 4: Best combo on YES side? ─────────────────────────────

print("\n" + "="*80)
print("SECTION 4: CAN YES WORK CLOSE? (Crypto close ≤0.3%)")
print("="*80)

yes_close = filt(close, side="YES")
print(f"\nTotal YES close: n={len(yes_close)}")

# High edge YES
print("\n--- High-edge YES close ---")
for min_edge in [0.05, 0.10, 0.20, 0.30, 0.50]:
    sub = [t for t in yes_close if t["edge"] >= min_edge]
    m = metrics(sub)
    if m["n"] > 0:
        print(f"  edge≥{min_edge:.0%}: n={m['n']:>5}, WR={m.get('wr',0):>5.1f}%, avg=${m.get('avg_pnl',0):>7.4f}, total=${m.get('total_pnl',0):>8.2f}")

# High Z YES
print("\n--- High-Z YES close ---")
for min_z in [2.0, 3.0, 4.0, 5.0]:
    sub = [t for t in yes_close if t["z"] >= min_z]
    m = metrics(sub)
    if m["n"] > 0:
        print(f"  Z≥{min_z:.1f}: n={m['n']:>5}, WR={m.get('wr',0):>5.1f}%, avg=${m.get('avg_pnl',0):>7.4f}, total=${m.get('total_pnl',0):>8.2f}")

# Threshold vs bucket YES
print("\n--- YES close: threshold vs bucket ---")
for st in ["threshold", "bucket"]:
    sub = filt(yes_close, stype=st)
    m = metrics(sub)
    if m["n"] > 0:
        print(f"  {st}: n={m['n']:>5}, WR={m.get('wr',0):>5.1f}%, avg=${m.get('avg_pnl',0):>7.4f}, total=${m.get('total_pnl',0):>8.2f}")

# ─── SECTION 5: BEST COMBOS GRID ────────────────────────────────────

print("\n" + "="*80)
print("SECTION 5: TOP COMBO SEARCH — Close ≤0.3% Crypto NO trades")
print("Testing combos of (edge, Z, conf, score, vol, mins)")
print("="*80)

# Grid search on close NO trades
results = []
for min_edge in [0.03, 0.05, 0.10, 0.20]:
    for min_z in [1.0, 2.0, 3.0]:
        for min_conf in [0.5, 0.7, 0.8]:
            for min_score in [3, 5, 10]:
                sub = [t for t in no_close if 
                       t["edge"] >= min_edge and 
                       t["z"] >= min_z and
                       t["conf"] >= min_conf and
                       t["score"] >= min_score]
                if len(sub) >= 10:
                    m = metrics(sub)
                    results.append({
                        "edge": min_edge, "z": min_z, "conf": min_conf, "score": min_score,
                        "n": m["n"], "wr": m["wr"], "avg_pnl": m["avg_pnl"], "total": m["total_pnl"],
                    })

# Sort by WR * sqrt(n) to balance quality and volume
results.sort(key=lambda x: x["wr"] * math.sqrt(x["n"]) if x["wr"] > 50 else 0, reverse=True)

print(f"\n{'Edge':>6} {'Z':>5} {'Conf':>5} {'Score':>6} {'N':>6} {'WR':>6} {'AvgPnL':>8} {'TotPnL':>9}")
print("-" * 65)
for r in results[:25]:
    print(f"{r['edge']:>5.0%} {r['z']:>5.1f} {r['conf']:>5.0%} {r['score']:>6} "
          f"{r['n']:>6} {r['wr']:>5.1f}% {r['avg_pnl']:>8.4f} {r['total']:>9.2f}")

# ─── SECTION 6: Hour-of-day analysis for close NO ───────────────────

print("\n" + "="*80)
print("SECTION 6: HOUR-OF-DAY — Close ≤0.3% Crypto NO (shadow)")
print("="*80)

no_close_shadow = [t for t in no_close if t["source"] == "shadow" and t["hour_utc"] is not None]
print(f"\n{'Hour':>5} {'N':>6} {'WR':>6} {'AvgPnL':>8} {'TotPnL':>9}")
print("-" * 42)
hourly_data = defaultdict(list)
for t in no_close_shadow:
    hourly_data[t["hour_utc"]].append(t)
for h in sorted(hourly_data.keys()):
    m = metrics(hourly_data[h])
    print(f"{h:>5} {m['n']:>6} {m['wr']:>5.1f}% {m['avg_pnl']:>8.4f} {m['total_pnl']:>9.2f}")

# ─── SECTION 7: Day-of-week ────────────────────────────────────────

print("\n" + "="*80)
print("SECTION 7: DAY-OF-WEEK — Close ≤0.3% Crypto NO (shadow)")
print("="*80)

dow_data = defaultdict(list)
for t in no_close_shadow:
    if t["dow"]:
        dow_data[t["dow"]].append(t)

print(f"\n{'Day':>5} {'N':>6} {'WR':>6} {'AvgPnL':>8} {'TotPnL':>9}")
print("-" * 42)
for d in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]:
    if d in dow_data:
        m = metrics(dow_data[d])
        print(f"{d:>5} {m['n']:>6} {m['wr']:>5.1f}% {m['avg_pnl']:>8.4f} {m['total_pnl']:>9.2f}")

# ─── SECTION 8: Also-live trades at close ───────────────────────────

print("\n" + "="*80)
print("SECTION 8: ALSO-LIVE vs SHADOW-ONLY — Close ≤0.3% Crypto")
print("(also_live = shadow trade that bot also took live)")
print("="*80)

also_live = [t for t in close if t["also_live"] and t["source"] == "shadow"]
shadow_only = [t for t in close if not t["also_live"] and t["source"] == "shadow"]

for label, subset in [("Also-live", also_live), ("Shadow-only", shadow_only)]:
    m = metrics(subset)
    yes_m = metrics([t for t in subset if t["side"] == "YES"])
    no_m = metrics([t for t in subset if t["side"] == "NO"])
    print(f"\n{label}: n={m['n']}, WR={m.get('wr',0):.1f}%, total=${m.get('total_pnl',0):.2f}")
    print(f"  YES: n={yes_m.get('n',0)}, WR={yes_m.get('wr',0):.1f}%")
    print(f"  NO:  n={no_m.get('n',0)}, WR={no_m.get('wr',0):.1f}%")

# ─── SECTION 9: Price movement analysis ─────────────────────────────

print("\n" + "="*80)
print("SECTION 9: PRICE MOVEMENT — How much do close trades move?")
print("(High/low water marks from shadow tracker)")
print("="*80)

close_with_hwm = [t for t in close if t["hwm"] > 0 and t["lwm"] > 0 and t["source"] == "shadow"]
if close_with_hwm:
    for side in ["YES", "NO"]:
        sub = [t for t in close_with_hwm if t["side"] == side]
        if not sub: continue
        # For YES: favorable = hwm - entry, adverse = entry - lwm
        # For NO: favorable = entry - lwm, adverse = hwm - entry
        if side == "YES":
            favorable = [t["hwm"] - t["ep_cents"]/100 for t in sub]
            adverse = [t["ep_cents"]/100 - t["lwm"] for t in sub]
        else:
            favorable = [t["ep_cents"]/100 - t["lwm"] for t in sub]
            adverse = [t["hwm"] - t["ep_cents"]/100 for t in sub]
        
        print(f"\n{side} close trades (n={len(sub)}):")
        print(f"  Favorable move: avg={np.mean(favorable):.3f}, med={np.median(favorable):.3f}, p90={np.percentile(favorable,90):.3f}")
        print(f"  Adverse move:   avg={np.mean(adverse):.3f}, med={np.median(adverse):.3f}, p90={np.percentile(adverse,90):.3f}")
        print(f"  Trades that moved ≥10¢ favorable: {sum(1 for f in favorable if f >= 0.10)} ({sum(1 for f in favorable if f >= 0.10)/len(sub)*100:.1f}%)")
        print(f"  Trades that moved ≥10¢ adverse:   {sum(1 for a in adverse if a >= 0.10)} ({sum(1 for a in adverse if a >= 0.10)/len(sub)*100:.1f}%)")

# ─── SECTION 10: Finance close ────────────────────────────────────

print("\n" + "="*80)
print("SECTION 10: FINANCE — Close ≤0.3% (same breakdown)")
print("="*80)

fin_has_sd = [t for t in finance if t["sd"] is not None and t["sd"] >= 0]
fin_close = [t for t in fin_has_sd if t["sd"] <= 0.003]

for side in ["YES", "NO"]:
    sub = [t for t in fin_close if t["side"] == side]
    m = metrics(sub)
    if m["n"] > 0:
        print(f"\n{side}: n={m['n']}, WR={m.get('wr',0):.1f}%, avg=${m.get('avg_pnl',0):.4f}, total=${m.get('total_pnl',0):.2f}")
        for min_edge in [0.05, 0.10, 0.20]:
            esub = [t for t in sub if t["edge"] >= min_edge]
            em = metrics(esub)
            if em["n"] > 0:
                print(f"  edge≥{min_edge:.0%}: n={em['n']:>5}, WR={em.get('wr',0):>5.1f}%, total=${em.get('total_pnl',0):>8.2f}")

# ─── SECTION 11: Scale math ─────────────────────────────────────────

print("\n" + "="*80)
print("SECTION 11: SCALE MATH — What daily PnL can close trades produce?")
print("="*80)

# How many close NO trades per day?
dates = defaultdict(list)
for t in no_close:
    d = t["opened"][:10]
    if d: dates[d].append(t)

days_active = len(dates)
total_close_no = len(no_close)
avg_per_day = total_close_no / days_active if days_active > 0 else 0

# Best combo from grid search
best = results[0] if results else None

print(f"\nDays with data: {days_active}")
print(f"Close NO trades total: {total_close_no}")
print(f"Close NO per day avg: {avg_per_day:.1f}")

if best:
    # How many per day with best filters?
    best_trades = [t for t in no_close if
                   t["edge"] >= best["edge"] and
                   t["z"] >= best["z"] and
                   t["conf"] >= best["conf"] and
                   t["score"] >= best["score"]]
    best_dates = defaultdict(list)
    for t in best_trades:
        d = t["opened"][:10]
        if d: best_dates[d].append(t)
    
    best_per_day = len(best_trades) / days_active if days_active > 0 else 0
    
    print(f"\nBest combo (e≥{best['edge']:.0%}, Z≥{best['z']:.1f}, c≥{best['conf']:.0%}, s≥{best['score']}):")
    print(f"  Total trades: {best['n']}")
    print(f"  Per day avg: {best_per_day:.1f}")
    print(f"  WR: {best['wr']:.1f}%")
    print(f"  Avg PnL: ${best['avg_pnl']:.4f}")
    
    for contracts in [1, 5, 10, 25, 50]:
        daily_pnl = best_per_day * best["avg_pnl"] * contracts
        print(f"  At {contracts:>2} contracts: ~${daily_pnl:.2f}/day (${daily_pnl*30:.0f}/month)")

# Also show unfiltered close NO scaling
print(f"\nUnfiltered close NO:")
unf = metrics(no_close)
print(f"  WR: {unf.get('wr',0):.1f}%, avg PnL: ${unf.get('avg_pnl',0):.4f}")
for contracts in [1, 5, 10, 25]:
    daily_pnl = avg_per_day * unf.get("avg_pnl", 0) * contracts
    print(f"  At {contracts:>2} contracts: ~${daily_pnl:.2f}/day (${daily_pnl*30:.0f}/month)")

print("\n" + "="*80)
print("DONE")
print("="*80)
