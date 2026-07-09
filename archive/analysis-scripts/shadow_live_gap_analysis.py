#!/usr/bin/env python3
"""
Shadow-Live Gap Analysis (beta2, last ~2 weeks)
Deterministic: seed 42, pandas, rounds to 2 decimals.
Output: JSON only.
From Grok chat: Focus on depth gates, soft veto, real-time spot feeds.
"""
import json
import pandas as pd
import numpy as np
from collections import defaultdict
from datetime import datetime, timezone

np.random.seed(42)

# ─── 1. Load & Match ─────────────────────────────────────────────

LEDGER_PATH = "data/trade_ledger_beta2_backup.jsonl"
SHADOW_PATH = "data/shadow_positions_beta2_backup.json"

# Load live ledger
live_trades = []
with open(LEDGER_PATH) as f:
    for line in f:
        line = line.strip()
        if line:
            live_trades.append(json.loads(line))

# Filter to last 2 weeks (Mar 18 - Mar 31, 2026)
cutoff = "2026-03-18"
live_trades = [t for t in live_trades if (t.get("opened_at", "") or "")[:10] >= cutoff]

# Load shadow resolved
with open(SHADOW_PATH) as f:
    shadow_data = json.load(f)
shadow_resolved = shadow_data["resolved"]

# Build DataFrames
live_df = pd.DataFrame(live_trades)
shadow_df = pd.DataFrame(shadow_resolved)

# ─── Match by ticker + side (case-insensitive) ───────────────────
# Shadow entries flagged also_live_trade are the overlap
shadow_live = shadow_df[shadow_df["also_live_trade"] == True].copy()

# Normalize side to lowercase for matching
live_df["side_norm"] = live_df["side"].str.lower()
shadow_live["side_norm"] = shadow_live["side"].str.lower()
shadow_df["side_norm"] = shadow_df["side"].str.lower()

# Create match keys
live_df["match_key"] = live_df["ticker"] + "|" + live_df["side_norm"]
shadow_live["match_key"] = shadow_live["ticker"] + "|" + shadow_live["side_norm"]

# De-duplicate live: keep first occurrence per match_key (avoid cardinality explosion)
live_deduped = live_df.drop_duplicates(subset="match_key", keep="first")
shadow_live_deduped = shadow_live.drop_duplicates(subset="match_key", keep="first")

# Merge: inner join for matched, flag unmatched
matched = pd.merge(
    live_deduped, shadow_live_deduped,
    on="match_key", how="inner",
    suffixes=("_live", "_shadow")
)

# Unmatched live entries (dupes, resets, etc.)
matched_keys = set(matched["match_key"].unique())
unmatched_live = live_df[~live_df["match_key"].isin(shadow_live["match_key"])].copy()
# Duplicate live entries (same match_key appearing >1 time in live)
live_dupes = live_df[live_df.duplicated(subset="match_key", keep=False)]
dupe_keys = set(live_dupes["match_key"]) - set(shadow_live["match_key"])

# Also check: shadow signals that were NOT in live (would-be fills that didn't happen)
shadow_only = shadow_df[shadow_df["also_live_trade"] == False].copy()

# ─── 2. Compute Metrics ──────────────────────────────────────────

results = {"metrics": {}, "patterns": [], "notes": ""}

# --- 2a. Directional accuracy ---
# Shadow win = settlement_pnl >= 0, live win = is_win or realized_pnl >= 0
if len(matched) > 0:
    matched["shadow_win"] = matched["settlement_pnl"].apply(lambda x: x is not None and x >= 0)
    matched["live_win"] = matched["is_win"].fillna(False)
    # For unsettled live trades, fallback to realized_pnl
    mask_no_result = matched["settlement_result_live"].isna() | (matched["settlement_result_live"] == "")
    matched.loc[mask_no_result, "live_win"] = matched.loc[mask_no_result, "realized_pnl"].fillna(0) >= 0
    
    direction_match = (matched["shadow_win"] == matched["live_win"]).sum()
    directional_accuracy = round(direction_match / len(matched) * 100, 2)
else:
    directional_accuracy = 0.0

results["metrics"]["directional_accuracy_pct"] = directional_accuracy
results["metrics"]["matched_trades"] = len(matched)
results["metrics"]["unmatched_live"] = len(unmatched_live)
results["metrics"]["live_dupes_flagged"] = len(dupe_keys)

# --- 2b. Fill rate ---
# shadow signals = all shadow resolved (total evaluated)
# live fills = live trades that settled or have fill
total_shadow_signals = len(shadow_df)
total_live_fills = len(live_df[live_df["settlement_result"].notna() & (live_df["settlement_result"] != "")])
fill_rate = round(total_live_fills / total_shadow_signals * 100, 2) if total_shadow_signals > 0 else 0.0
# Also: live_fills / shadow_also_live (more direct)
fill_rate_matched = round(len(live_df) / len(shadow_live) * 100, 2) if len(shadow_live) > 0 else 0.0

results["metrics"]["fill_rate_vs_all_shadow_pct"] = fill_rate
results["metrics"]["fill_rate_vs_matched_shadow_pct"] = fill_rate_matched
results["metrics"]["total_shadow_signals"] = total_shadow_signals
results["metrics"]["total_live_fills"] = int(total_live_fills)

# --- 2c. Adverse delta ---
# avg(live_entry_price - shadow_entry_price) for price mismatches
if len(matched) > 0:
    matched["entry_delta"] = matched["entry_price_live"].astype(float) - matched["entry_price_shadow"].astype(float)
    # For YES side: higher price = worse fill (paying more)
    # For NO side: higher price = worse fill (paying more, since NO costs 1-price)
    # Actually: positive delta means live paid MORE => worse for buyer
    adverse = matched[matched["entry_delta"].abs() > 0.001]
    avg_adverse_delta = round(adverse["entry_delta"].mean(), 4) if len(adverse) > 0 else 0.0
    # Break down by side
    yes_adverse = adverse[adverse["side_live"] == "yes"]["entry_delta"].mean()
    no_adverse = adverse[adverse["side_live"] == "no"]["entry_delta"].mean()
    
    results["metrics"]["adverse_delta"] = {
        "avg_all": round(float(avg_adverse_delta), 4),
        "avg_yes_side": round(float(yes_adverse), 4) if pd.notna(yes_adverse) else None,
        "avg_no_side": round(float(no_adverse), 4) if pd.notna(no_adverse) else None,
        "trades_with_price_diff": len(adverse),
        "positive_means_worse_live_fill": True
    }
else:
    results["metrics"]["adverse_delta"] = {"avg_all": 0.0, "trades_with_price_diff": 0}

# --- 2d. PNL divergence ---
live_settled = live_df[live_df["settlement_result"].notna() & (live_df["settlement_result"] != "")]
live_pnl_sum = round(live_settled["realized_pnl"].fillna(0).sum(), 2)

shadow_with_pnl = shadow_df[shadow_df["settlement_pnl"].notna()]
shadow_pnl_sum = round(shadow_with_pnl["settlement_pnl"].sum(), 2)

# Also: only compare also_live shadow trades
shadow_live_pnl = round(shadow_live[shadow_live["settlement_pnl"].notna()]["settlement_pnl"].sum(), 2)

results["metrics"]["pnl_divergence"] = {
    "live_pnl_sum": float(live_pnl_sum),
    "shadow_pnl_sum_all": float(shadow_pnl_sum),
    "shadow_pnl_sum_also_live": float(shadow_live_pnl),
    "gap_live_minus_shadow_also_live": round(float(live_pnl_sum - shadow_live_pnl), 2)
}

# Group by hour (UTC) — flag hours where live < shadow by >10%
if len(matched) > 0:
    matched["hour_utc"] = pd.to_datetime(matched["opened_at_live"]).dt.hour
    hourly = []
    for hour, grp in matched.groupby("hour_utc"):
        lp = grp["realized_pnl"].fillna(0).sum()
        sp = grp["settlement_pnl"].fillna(0).sum()
        pct_diff = round((lp - sp) / abs(sp) * 100, 2) if abs(sp) > 0.001 else 0.0
        flagged = pct_diff < -10
        hourly.append({
            "hour_utc": int(hour),
            "live_pnl": round(float(lp), 2),
            "shadow_pnl": round(float(sp), 2),
            "pct_diff": pct_diff,
            "count": len(grp),
            "flagged_underperform_gt10pct": flagged
        })
    hourly.sort(key=lambda x: x["pct_diff"])
    results["metrics"]["pnl_by_hour_utc"] = hourly
    
    flagged_hours = [h for h in hourly if h["flagged_underperform_gt10pct"]]
    results["metrics"]["overnight_killer_hours"] = [h["hour_utc"] for h in flagged_hours]
else:
    results["metrics"]["pnl_by_hour_utc"] = []
    results["metrics"]["overnight_killer_hours"] = []

# --- 2e. Size impact ---
if "contracts" in live_df.columns:
    size_groups = []
    for sz, grp in live_settled.groupby("contracts"):
        avg_pnl = round(grp["realized_pnl"].fillna(0).mean(), 4)
        total_pnl = round(grp["realized_pnl"].fillna(0).sum(), 2)
        wr = round((grp["is_win"].fillna(False).sum() / len(grp)) * 100, 2)
        size_groups.append({
            "contracts": int(sz),
            "count": len(grp),
            "avg_pnl": float(avg_pnl),
            "total_pnl": float(total_pnl),
            "win_rate_pct": float(wr)
        })
    results["metrics"]["size_impact"] = size_groups
else:
    results["metrics"]["size_impact"] = []

# ─── 3. Identify Patterns (top 5) ────────────────────────────────

patterns = []

# --- 3a. Thin books / low volume ---
if len(matched) > 0:
    vol_col = "volume_24h_live" if "volume_24h_live" in matched.columns else "volume_24h"
    matched["vol_24h_live"] = matched[vol_col].fillna(0) if vol_col in matched.columns else 0
    low_vol = matched[matched["vol_24h_live"] < 500]
    high_vol = matched[matched["vol_24h_live"] >= 500]
    
    low_vol_pnl = round(low_vol["realized_pnl"].fillna(0).mean(), 4) if len(low_vol) > 0 else 0
    high_vol_pnl = round(high_vol["realized_pnl"].fillna(0).mean(), 4) if len(high_vol) > 0 else 0
    
    low_vol_wr = round((low_vol["is_win"].fillna(False).sum() / len(low_vol)) * 100, 2) if len(low_vol) > 0 else 0
    high_vol_wr = round((high_vol["is_win"].fillna(False).sum() / len(high_vol)) * 100, 2) if len(high_vol) > 0 else 0
    
    patterns.append({
        "pattern": "thin_books_low_volume",
        "description": "Trades with 24h volume < 500 vs >= 500",
        "low_vol_avg_pnl": float(low_vol_pnl),
        "high_vol_avg_pnl": float(high_vol_pnl),
        "low_vol_count": len(low_vol),
        "high_vol_count": len(high_vol),
        "low_vol_win_rate": float(low_vol_wr),
        "high_vol_win_rate": float(high_vol_wr),
        "verdict": "thin books hurt" if low_vol_pnl < high_vol_pnl else "volume neutral"
    })

# --- 3b. Edge closeness (direction flips when edge < 5%) ---
if len(matched) > 0:
    edge_col = "signal_edge" if "signal_edge" in matched.columns else "signal_abs_edge"
    matched["edge_live"] = matched[edge_col].fillna(0).abs() if edge_col in matched.columns else 0
    close_edge = matched[matched["edge_live"] < 0.05]
    wide_edge = matched[matched["edge_live"] >= 0.05]
    
    close_pnl = round(close_edge["realized_pnl"].fillna(0).mean(), 4) if len(close_edge) > 0 else 0
    wide_pnl = round(wide_edge["realized_pnl"].fillna(0).mean(), 4) if len(wide_edge) > 0 else 0
    close_wr = round((close_edge["is_win"].fillna(False).sum() / len(close_edge)) * 100, 2) if len(close_edge) > 0 else 0
    
    patterns.append({
        "pattern": "edge_closeness_flips",
        "description": "Trades with abs edge < 5% (direction flip risk) vs >= 5%",
        "close_edge_count": len(close_edge),
        "wide_edge_count": len(wide_edge),
        "close_edge_avg_pnl": float(close_pnl),
        "wide_edge_avg_pnl": float(wide_pnl),
        "close_edge_win_rate": float(close_wr),
        "verdict": "edge < 5% is toxic" if close_pnl < 0 else "edge < 5% holds"
    })

# --- 3c. Shadow veto test ---
# % of live losses where shadow prob > live market_price + 5% (shadow saw better signal)
if len(matched) > 0:
    live_losses = matched[matched["realized_pnl"].fillna(0) < 0].copy()
    if len(live_losses) > 0:
        live_losses["shadow_prob"] = live_losses["entry_prob"].fillna(0)
        live_losses["live_mkt_price"] = live_losses["signal_market_price"].fillna(0)
        veto_would_save = live_losses[live_losses["shadow_prob"] > live_losses["live_mkt_price"] + 0.05]
        veto_pct = round(len(veto_would_save) / len(live_losses) * 100, 2)
        veto_savings = round(veto_would_save["realized_pnl"].fillna(0).sum(), 2)
        
        patterns.append({
            "pattern": "shadow_veto_test",
            "description": "% of live losses where shadow prob > live mkt price + 5% (veto would have blocked entry)",
            "total_live_losses": len(live_losses),
            "veto_would_save_count": len(veto_would_save),
            "veto_save_pct": float(veto_pct),
            "veto_savings_pnl": float(veto_savings),
            "verdict": f"Soft veto would have caught {veto_pct}% of losses (${abs(veto_savings):.2f} saved)"
        })
    else:
        patterns.append({
            "pattern": "shadow_veto_test",
            "description": "No live losses to analyze",
            "verdict": "N/A"
        })

# --- 3d. Over-expansion: category performance ---
if len(live_settled) > 0:
    cat_perf = []
    for cat, grp in live_settled.groupby("category"):
        avg_pnl = round(grp["realized_pnl"].fillna(0).mean(), 4)
        total_pnl = round(grp["realized_pnl"].fillna(0).sum(), 2)
        wr = round((grp["is_win"].fillna(False).sum() / len(grp)) * 100, 2)
        
        # Get corresponding shadow performance for this category
        shadow_cat = shadow_live[shadow_live["category"] == cat]
        shadow_cat_pnl = round(shadow_cat["settlement_pnl"].fillna(0).mean(), 4) if len(shadow_cat) > 0 else 0
        
        cat_perf.append({
            "category": cat,
            "live_count": len(grp),
            "live_avg_pnl": float(avg_pnl),
            "live_total_pnl": float(total_pnl),
            "live_win_rate": float(wr),
            "shadow_avg_pnl": float(shadow_cat_pnl),
            "adverse_gap": round(float(avg_pnl - shadow_cat_pnl), 4)
        })
    cat_perf.sort(key=lambda x: x["adverse_gap"])
    
    patterns.append({
        "pattern": "over_expansion_category",
        "description": "Live vs shadow performance by category (Commodity/Forex vs Crypto)",
        "by_category": cat_perf,
        "verdict": f"Worst category: {cat_perf[0]['category']} (gap={cat_perf[0]['adverse_gap']:.4f})" if cat_perf else "N/A"
    })

# --- 3e. Stale spot price / spread analysis ---
if len(matched) > 0 and "entry_spread_cents" in matched.columns:
    matched["spread"] = matched["entry_spread_cents"].fillna(0)
    wide_spread = matched[matched["spread"] > 5]
    narrow_spread = matched[matched["spread"] <= 5]
    
    wide_pnl = round(wide_spread["realized_pnl"].fillna(0).mean(), 4) if len(wide_spread) > 0 else 0
    narrow_pnl = round(narrow_spread["realized_pnl"].fillna(0).mean(), 4) if len(narrow_spread) > 0 else 0
    
    patterns.append({
        "pattern": "stale_price_wide_spread",
        "description": "Trades with entry spread > 5c (stale/thin) vs <= 5c",
        "wide_spread_count": len(wide_spread),
        "narrow_spread_count": len(narrow_spread),
        "wide_spread_avg_pnl": float(wide_pnl),
        "narrow_spread_avg_pnl": float(narrow_pnl),
        "verdict": "wide spreads toxic" if wide_pnl < narrow_pnl else "spread impact neutral"
    })

# ─── 3f. Weekend analysis ────────────────────────────────────────
if len(live_settled) > 0:
    live_settled_tmp = live_settled.copy()
    live_settled_tmp["dow"] = pd.to_datetime(live_settled_tmp["opened_at"]).dt.dayofweek
    weekend = live_settled_tmp[live_settled_tmp["dow"].isin([5, 6])]  # Sat=5, Sun=6
    weekday = live_settled_tmp[~live_settled_tmp["dow"].isin([5, 6])]
    
    we_pnl = round(weekend["realized_pnl"].fillna(0).sum(), 2) if len(weekend) > 0 else 0
    wd_pnl = round(weekday["realized_pnl"].fillna(0).sum(), 2) if len(weekday) > 0 else 0
    
    # This captures the "$60 weekend wipe" question
    weekend_info = {
        "weekend_trades": len(weekend),
        "weekend_total_pnl": float(we_pnl),
        "weekday_trades": len(weekday),
        "weekday_total_pnl": float(wd_pnl),
    }
    results["metrics"]["weekend_vs_weekday"] = weekend_info

results["patterns"] = patterns[:5]  # Top 5 only

# ─── Summary notes ────────────────────────────────────────────────
results["notes"] = (
    "No code changes suggested—assessments only. From Grok chat: Focus on depth gates, soft veto, real-time spot feeds. "
    f"Data scope: beta2 ledger ({len(live_df)} live trades from {cutoff}+), "
    f"shadow backup ({len(shadow_df)} resolved, {len(shadow_live)} also_live). "
    f"Matching window limited to shadow backup date range (Mar 30-31). "
    f"Earlier ledger entries (Mar 18-29) have no corresponding shadow data for matching—"
    f"only aggregate live metrics computed for those dates."
)

# ─── Additional: unmatched breakdown ──────────────────────────────
results["metrics"]["data_quality"] = {
    "live_total_in_window": len(live_df),
    "live_settled": int(live_settled.shape[0]),
    "shadow_total_resolved": len(shadow_df),
    "shadow_also_live": len(shadow_live),
    "matched_pairs": len(matched),
    "unmatched_live_no_shadow": len(unmatched_live),
    "shadow_only_no_live": len(shadow_only),
    "date_range_live": f"{live_df['opened_at'].min()[:10] if len(live_df) > 0 else 'N/A'} to {live_df['opened_at'].max()[:10] if len(live_df) > 0 else 'N/A'}",
    "date_range_shadow": f"{shadow_df['opened_at'].min()[:10] if len(shadow_df) > 0 else 'N/A'} to {shadow_df['opened_at'].max()[:10] if len(shadow_df) > 0 else 'N/A'}"
}

# ─── Output JSON ──────────────────────────────────────────────────
print(json.dumps(results, indent=2, default=str))
