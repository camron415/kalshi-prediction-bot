#!/usr/bin/env python3
"""
Deterministic trade historian: close-to-spot (≤0.3%) vs far (>0.3%) analysis.
Uses trade_ledger.jsonl (live) + shadow_positions.json (resolved shadows).
Recomputes strike distance from ticker structure since logged values unreliable.
"""
import json, re, sys, math
import numpy as np
np.random.seed(42)

LEDGER_PATH = "/root/kalshi-bot/data/trade_ledger.jsonl"
SHADOW_PATH = "/root/kalshi-bot/data/shadow_positions.json"
CLOSE_THRESHOLD = 0.003  # 0.3%

# ─── Helpers ────────────────────────────────────────────────────────

def parse_ticker_strike(ticker, question=""):
    """Extract strike value and type from ticker.
    Returns (strike_value, strike_type) where strike_type is 'threshold' or 'bucket'.
    Threshold: KXBTC-...-T83500 → strike at $83,500
    Bucket: KXBTC-...-B85000 → bucket boundary
    """
    # Threshold markets: -T followed by digits (possibly with decimal)
    m = re.search(r'-T(\d+\.?\d*)', ticker)
    if m:
        return float(m.group(1)), 'threshold'
    # Bucket markets: -B followed by digits
    m = re.search(r'-B(\d+\.?\d*)', ticker)
    if m:
        return float(m.group(1)), 'bucket'
    return None, None

def infer_spot_from_settlement(entry):
    """Infer approximate spot at entry time.
    For threshold markets: settlement result tells us if price was above/below.
    Use entry_strike_distance if it's plausible, else use ticker structure.
    """
    result = entry.get("settlement_result")
    if isinstance(result, str):
        result = result.lower() in ("yes", "true")
    return result

def parse_asset_from_ticker(ticker):
    """Extract asset (BTC, ETH, SOL, SPX, etc.) from ticker."""
    ticker_upper = ticker.upper()
    if "KXBTCD" in ticker_upper or "KXBTC-" in ticker_upper:
        return "BTC"
    if "KXETHD" in ticker_upper or "KXETH-" in ticker_upper:
        return "ETH"
    if "KXSOLD" in ticker_upper or "KXSOL-" in ticker_upper:
        return "SOL"
    if "KXSPX" in ticker_upper or "KXSPY" in ticker_upper:
        return "SPX"
    if "KXNDX" in ticker_upper or "KXNAS" in ticker_upper:
        return "NDX"
    if "KXGOLD" in ticker_upper:
        return "GOLD"
    if "KXOIL" in ticker_upper or "KXWTI" in ticker_upper:
        return "OIL"
    return "OTHER"

def extract_spot_from_question(question):
    """Try to extract spot price from signal_reasoning or question context.
    Many signals have 'spot=$XXXX' in reasoning.
    """
    m = re.search(r'spot=\$?([\d,]+\.?\d*)', question)
    if m:
        return float(m.group(1).replace(',', ''))
    return None

def compute_strike_distance(entry, source="shadow"):
    """Recompute strike distance using available data.
    Strategy:
    1. Extract strike from ticker
    2. Try to get spot from signal_reasoning
    3. Fall back to entry_strike_distance if > 0
    4. For bucket markets, parse bracket from question
    """
    ticker = entry.get("ticker", "")
    strike, stype = parse_ticker_strike(ticker)
    if strike is None:
        return None

    # Try to get spot from reasoning
    reasoning = entry.get("signal_reasoning", "") or ""
    spot = extract_spot_from_question(reasoning)

    # Also try question field for bucket context
    question = entry.get("question", "")

    if spot is not None and strike > 0 and spot > 0:
        if stype == 'threshold':
            return abs(spot - strike) / spot
        elif stype == 'bucket':
            # For bucket, check if spot is inside the bracket
            # Parse bracket edges from question: "$X to Y.99" or "$X to $Y"
            bracket = re.findall(r'\$?([\d,]+\.?\d*)', question)
            if len(bracket) >= 2:
                low = float(bracket[-2].replace(',', ''))
                high = float(bracket[-1].replace(',', ''))
                if spot >= low and spot <= high:
                    return 0.0  # inside bracket
                dist = min(abs(spot - low), abs(spot - high))
                return dist / spot if spot > 0 else None
            # Fallback for bucket: distance from strike boundary
            return abs(spot - strike) / spot

    # Fallback: use logged strike_distance if available and non-zero
    logged = entry.get("strike_distance") or entry.get("entry_strike_distance")
    if logged and logged > 0:
        return logged

    return None


def categorize(entry):
    """Classify as crypto or finance."""
    cat = (entry.get("category") or "").lower()
    if cat in ("crypto",):
        return "crypto"
    elif cat in ("finance", "commodities", "forex"):
        return "finance"
    return None


def compute_metrics(trades):
    """Compute standard metrics for a group of trades."""
    if not trades:
        return {
            "count": 0, "win_rate": None, "avg_pnl": None,
            "avg_winner": None, "avg_loser": None,
            "max_loss": None, "loss_vol": None,
        }

    winners = [t for t in trades if t["pnl"] > 0]
    losers = [t for t in trades if t["pnl"] <= 0]
    pnls = [t["pnl"] for t in trades]

    wr = len(winners) / len(trades) * 100 if trades else 0
    avg_pnl = round(np.mean(pnls), 4)
    avg_winner = round(np.mean([t["pnl"] for t in winners]), 4) if winners else 0
    avg_loser = round(np.mean([t["pnl"] for t in losers]), 4) if losers else 0
    max_loss = round(min(pnls), 4) if pnls else 0

    # Max drawdown from cumulative P&L
    cum = np.cumsum(pnls)
    running_max = np.maximum.accumulate(cum)
    drawdowns = running_max - cum
    max_dd = round(float(np.max(drawdowns)), 4) if len(drawdowns) > 0 else 0

    return {
        "count": len(trades),
        "win_rate": round(wr, 2),
        "avg_pnl": avg_pnl,
        "avg_winner": avg_winner,
        "avg_loser": avg_loser,
        "max_loss": max_loss,
        "max_drawdown": max_dd,
        "total_pnl": round(sum(pnls), 4),
    }


# ─── Load data ──────────────────────────────────────────────────────

print("Loading data...", file=sys.stderr)

# Live ledger
ledger = []
with open(LEDGER_PATH) as f:
    for line in f:
        try:
            d = json.loads(line.strip())
            d["_source"] = "live"
            ledger.append(d)
        except:
            pass

# Shadow resolved
with open(SHADOW_PATH) as f:
    shadow_data = json.load(f)
shadows = []
for r in shadow_data.get("resolved", []):
    r["_source"] = "shadow"
    shadows.append(r)

print(f"Loaded {len(ledger)} live trades, {len(shadows)} resolved shadows", file=sys.stderr)

# ─── Normalize fields ──────────────────────────────────────────────

def normalize(entry):
    """Create a normalized trade record."""
    source = entry["_source"]
    ticker = entry.get("ticker", "")
    cat = categorize(entry)
    if cat is None:
        return None

    asset = parse_asset_from_ticker(ticker)
    side = (entry.get("side") or "").upper()

    # PNL
    if source == "live":
        pnl = entry.get("realized_pnl", 0) or 0
        is_win = entry.get("is_win", pnl > 0)
        entry_price = entry.get("entry_price", 0) or 0
        reasoning = entry.get("signal_reasoning", "") or ""
    else:
        pnl = entry.get("settlement_pnl", 0) or 0
        result = entry.get("settlement_result")
        if isinstance(result, bool):
            is_win = (result and side == "YES") or (not result and side == "NO")
        elif isinstance(result, str):
            settled_yes = result.lower() in ("yes", "true")
            is_win = (settled_yes and side == "YES") or (not settled_yes and side == "NO")
        else:
            is_win = pnl > 0
        entry_price = entry.get("entry_price", 0) or entry.get("entry_market_price", 0) or 0
        reasoning = ""

    # Recompute strike distance
    dist = compute_strike_distance(entry, source)

    # Market type
    market_type = entry.get("market_type", "")
    if not market_type:
        if "D-" in ticker or "KXBTCD" in ticker or "KXETHD" in ticker or "KXSOLD" in ticker:
            market_type = "daily"
        else:
            market_type = "hourly"

    # Opened at
    opened_at = entry.get("opened_at", "")

    # Is threshold
    _, stype = parse_ticker_strike(ticker)

    return {
        "ticker": ticker,
        "source": source,
        "category": cat,
        "asset": asset,
        "side": side,
        "pnl": float(pnl),
        "is_win": bool(is_win),
        "entry_price": float(entry_price),
        "strike_distance": dist,
        "market_type": market_type,
        "strike_type": stype or "unknown",
        "opened_at": opened_at,
        "reasoning": reasoning,
        "also_live": entry.get("also_live_trade", False),
    }

all_trades = []
for e in ledger:
    n = normalize(e)
    if n:
        all_trades.append(n)
for e in shadows:
    n = normalize(e)
    if n:
        all_trades.append(n)

print(f"Normalized {len(all_trades)} trades (crypto+finance)", file=sys.stderr)

# ─── Split by distance ─────────────────────────────────────────────

has_dist = [t for t in all_trades if t["strike_distance"] is not None]
no_dist = [t for t in all_trades if t["strike_distance"] is None]

close_trades = [t for t in has_dist if t["strike_distance"] <= CLOSE_THRESHOLD]
far_trades = [t for t in has_dist if t["strike_distance"] > CLOSE_THRESHOLD]

print(f"Has distance: {len(has_dist)}, no distance: {len(no_dist)}", file=sys.stderr)
print(f"Close (≤0.3%): {len(close_trades)}, Far (>0.3%): {len(far_trades)}", file=sys.stderr)

# ─── Break down by category ────────────────────────────────────────

def subset(trades, **filters):
    result = trades
    for k, v in filters.items():
        result = [t for t in result if t.get(k) == v]
    return result

# Crypto close vs far
crypto_close = subset(close_trades, category="crypto")
crypto_far = subset(far_trades, category="crypto")
finance_close = subset(close_trades, category="finance")
finance_far = subset(far_trades, category="finance")

# Live vs shadow split
crypto_close_live = subset(crypto_close, source="live")
crypto_close_shadow = subset(crypto_close, source="shadow")
crypto_far_live = subset(crypto_far, source="live")
crypto_far_shadow = subset(crypto_far, source="shadow")

# ─── Directional edge for hourly crypto ─────────────────────────────

hourly_crypto_close = [t for t in crypto_close if t["market_type"] == "hourly"]
hourly_crypto_far = [t for t in crypto_far if t["market_type"] == "hourly"]

# YES side = betting price goes up (above threshold)
# NO side = betting price goes down (below threshold)
yes_close = [t for t in hourly_crypto_close if t["side"] == "YES"]
no_close = [t for t in hourly_crypto_close if t["side"] == "NO"]
yes_far = [t for t in hourly_crypto_far if t["side"] == "YES"]
no_far = [t for t in hourly_crypto_far if t["side"] == "NO"]

# ─── Per asset breakdown ────────────────────────────────────────────

asset_close = {}
for t in crypto_close:
    a = t["asset"]
    asset_close.setdefault(a, []).append(t)

asset_far = {}
for t in crypto_far:
    a = t["asset"]
    asset_far.setdefault(a, []).append(t)

# ─── Build output ──────────────────────────────────────────────────

crypto_close_metrics = compute_metrics(crypto_close)
crypto_far_metrics = compute_metrics(crypto_far)
finance_close_metrics = compute_metrics(finance_close)
finance_far_metrics = compute_metrics(finance_far)

# Hourly directional
yes_close_m = compute_metrics(yes_close)
no_close_m = compute_metrics(no_close)
yes_far_m = compute_metrics(yes_far)
no_far_m = compute_metrics(no_far)

# Per-asset close
asset_summaries = {}
for asset in sorted(asset_close.keys()):
    m = compute_metrics(asset_close[asset])
    m_far = compute_metrics(asset_far.get(asset, []))
    asset_summaries[asset] = {
        "close": m,
        "far": m_far,
    }

# Source split
live_close = compute_metrics([t for t in close_trades if t["source"] == "live"])
shadow_close = compute_metrics([t for t in close_trades if t["source"] == "shadow"])
live_far = compute_metrics([t for t in far_trades if t["source"] == "live"])
shadow_far = compute_metrics([t for t in far_trades if t["source"] == "shadow"])

# Adverse delta: live entry vs shadow entry for same ticker
# (shadow = "ideal" baseline; live = what we actually got)
adverse_deltas = []
live_by_ticker = {t["ticker"]: t for t in all_trades if t["source"] == "live"}
for t in all_trades:
    if t["source"] == "shadow" and t.get("also_live") and t["ticker"] in live_by_ticker:
        lt = live_by_ticker[t["ticker"]]
        delta = lt["entry_price"] - t["entry_price"]
        adverse_deltas.append(delta)

avg_adverse = round(np.mean(adverse_deltas), 4) if adverse_deltas else None

# Directional edge assessment
dir_edge = "No"
best_side_wr = 0
if yes_close_m["count"] >= 5 and yes_close_m["win_rate"] and yes_close_m["win_rate"] >= 70:
    dir_edge = f"Yes—YES (up) {yes_close_m['win_rate']}% on {yes_close_m['count']} spot-tight hourlies"
    best_side_wr = yes_close_m["win_rate"]
if no_close_m["count"] >= 5 and no_close_m["win_rate"] and no_close_m["win_rate"] >= 70:
    if no_close_m["win_rate"] > best_side_wr:
        dir_edge = f"Yes—NO (down) {no_close_m['win_rate']}% on {no_close_m['count']} spot-tight hourlies"
        best_side_wr = no_close_m["win_rate"]

# Close vs far comparison
win_diff = None
risk_note = ""
if crypto_close_metrics["win_rate"] is not None and crypto_far_metrics["win_rate"] is not None:
    win_diff = round(crypto_close_metrics["win_rate"] - crypto_far_metrics["win_rate"], 2)
    if win_diff < -5:
        risk_note = f"Close is riskier: {abs(win_diff)}pp lower win rate"
    elif win_diff > 5:
        risk_note = f"Close is BETTER: {win_diff}pp higher win rate"
    else:
        risk_note = f"Similar win rates (diff={win_diff}pp)"

# Volume proxy: how many close vs far per day
from collections import Counter
close_dates = Counter()
far_dates = Counter()
for t in close_trades:
    d = (t.get("opened_at") or "")[:10]
    if d:
        close_dates[d] += 1
for t in far_trades:
    d = (t.get("opened_at") or "")[:10]
    if d:
        far_dates[d] += 1

avg_close_per_day = round(np.mean(list(close_dates.values())), 1) if close_dates else 0
avg_far_per_day = round(np.mean(list(far_dates.values())), 1) if far_dates else 0

# Distance distribution
dist_values = [t["strike_distance"] for t in has_dist if t["category"] == "crypto"]
dist_pctiles = {}
if dist_values:
    for p in [10, 25, 50, 75, 90]:
        dist_pctiles[f"p{p}"] = round(float(np.percentile(dist_values, p)), 6)

# ─── Conclusion ─────────────────────────────────────────────────────

conclusion_parts = []
if crypto_close_metrics["count"] >= 20:
    wr = crypto_close_metrics["win_rate"]
    if wr >= 75:
        conclusion_parts.append(f"Yes—{wr}% win rate on {crypto_close_metrics['count']} close crypto trades")
    elif wr >= 65:
        conclusion_parts.append(f"Marginal—{wr}% win rate, viable with depth check")
    else:
        conclusion_parts.append(f"No—{wr}% too low on {crypto_close_metrics['count']} close trades")
else:
    conclusion_parts.append(f"Insufficient close crypto data ({crypto_close_metrics['count']} trades, need 20+)")

if finance_close_metrics["count"] >= 10:
    wr = finance_close_metrics["win_rate"]
    conclusion_parts.append(f"Finance close: {wr}% on {finance_close_metrics['count']} trades")

conclusion = "; ".join(conclusion_parts)

# ─── Final JSON ─────────────────────────────────────────────────────

output = {
    "crypto_close_summary": {
        "win_rate": f"{crypto_close_metrics['win_rate']}%",
        "count": crypto_close_metrics["count"],
        "avg_pnl": crypto_close_metrics["avg_pnl"],
        "avg_winner": crypto_close_metrics["avg_winner"],
        "avg_loser": crypto_close_metrics["avg_loser"],
        "max_loss": crypto_close_metrics["max_loss"],
        "max_drawdown": crypto_close_metrics["max_drawdown"],
        "total_pnl": crypto_close_metrics["total_pnl"],
        "risk_notes": f"Max drawdown ${crypto_close_metrics['max_drawdown']}, avg loss ${crypto_close_metrics['avg_loser']}",
        "by_asset": {a: {
            "close_wr": f"{v['close']['win_rate']}%",
            "close_n": v["close"]["count"],
            "close_avg_pnl": v["close"]["avg_pnl"],
            "far_wr": f"{v['far']['win_rate']}%",
            "far_n": v["far"]["count"],
        } for a, v in asset_summaries.items()},
        "hourly_directional": {
            "yes_close": {"win_rate": f"{yes_close_m['win_rate']}%", "count": yes_close_m["count"], "avg_pnl": yes_close_m["avg_pnl"]},
            "no_close": {"win_rate": f"{no_close_m['win_rate']}%", "count": no_close_m["count"], "avg_pnl": no_close_m["avg_pnl"]},
            "yes_far": {"win_rate": f"{yes_far_m['win_rate']}%", "count": yes_far_m["count"], "avg_pnl": yes_far_m["avg_pnl"]},
            "no_far": {"win_rate": f"{no_far_m['win_rate']}%", "count": no_far_m["count"], "avg_pnl": no_far_m["avg_pnl"]},
        },
    },
    "finance_close_summary": {
        "win_rate": f"{finance_close_metrics['win_rate']}%",
        "count": finance_close_metrics["count"],
        "avg_pnl": finance_close_metrics["avg_pnl"],
        "avg_winner": finance_close_metrics["avg_winner"],
        "avg_loser": finance_close_metrics["avg_loser"],
        "max_drawdown": finance_close_metrics["max_drawdown"],
        "total_pnl": finance_close_metrics["total_pnl"],
    },
    "close_vs_far": {
        "crypto_close_wr": f"{crypto_close_metrics['win_rate']}%",
        "crypto_far_wr": f"{crypto_far_metrics['win_rate']}%",
        "win_diff": f"{win_diff}pp" if win_diff is not None else "N/A",
        "risk_increase": risk_note,
        "finance_close_wr": f"{finance_close_metrics['win_rate']}%",
        "finance_far_wr": f"{finance_far_metrics['win_rate']}%",
        "avg_close_per_day": avg_close_per_day,
        "avg_far_per_day": avg_far_per_day,
    },
    "source_split": {
        "live_close": {"win_rate": f"{live_close['win_rate']}%", "count": live_close["count"], "avg_pnl": live_close["avg_pnl"]},
        "shadow_close": {"win_rate": f"{shadow_close['win_rate']}%", "count": shadow_close["count"], "avg_pnl": shadow_close["avg_pnl"]},
        "live_far": {"win_rate": f"{live_far['win_rate']}%", "count": live_far["count"], "avg_pnl": live_far["avg_pnl"]},
        "shadow_far": {"win_rate": f"{shadow_far['win_rate']}%", "count": shadow_far["count"], "avg_pnl": shadow_far["avg_pnl"]},
        "adverse_delta_avg_cents": round(avg_adverse * 100, 2) if avg_adverse else None,
        "n_adverses": len(adverse_deltas),
    },
    "distance_distribution_crypto": dist_pctiles,
    "directional_edge": dir_edge,
    "conclusion": conclusion,
    "questions": [],
}

print(json.dumps(output, indent=2))
