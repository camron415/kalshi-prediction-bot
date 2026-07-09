#!/usr/bin/env python3
"""Weather Shadow Trade Grid Analysis — April 2026

Analyzes all resolved weather shadow trades to find profitable
entry filter + exit strategy combinations.
"""

import json
import sys
from collections import defaultdict
from datetime import datetime

DATA_FILE = "data/weather_all.json"

def load_data():
    with open(DATA_FILE) as f:
        return json.load(f)

def get_best_exit(trade, exit_name_prefix):
    """Get the LAST crossing for a given exit strategy (most favorable)."""
    crossings = trade.get("exit_crossings", [])
    matches = [c for c in crossings if c["exit_name"].startswith(exit_name_prefix)]
    if not matches:
        # For exact match
        matches = [c for c in crossings if c["exit_name"] == exit_name_prefix]
    return matches[-1] if matches else None

def get_exit_pnl(trade, exit_name):
    """Get the simulated P&L for a specific exit strategy.
    Returns (pnl_dollars, pnl_pct, was_triggered)
    """
    crossings = trade.get("exit_crossings", [])
    # Find exact match
    matches = [c for c in crossings if c["exit_name"] == exit_name]
    if matches:
        last = matches[-1]
        return last["simulated_pnl"], last["simulated_pnl_pct"], True
    return None, None, False

def get_first_exit_pnl(trade, exit_name):
    """Get the FIRST crossing for a given exit strategy."""
    crossings = trade.get("exit_crossings", [])
    matches = [c for c in crossings if c["exit_name"] == exit_name]
    if matches:
        first = matches[0]
        return first["simulated_pnl"], first["simulated_pnl_pct"], True
    return None, None, False

def simulate_combo_exit(trade, tp_name, sl_name):
    """Simulate a combined TP+SL exit: whichever triggers first wins."""
    crossings = trade.get("exit_crossings", [])
    tp_first = None
    sl_first = None
    for c in crossings:
        if c["exit_name"] == tp_name and tp_first is None:
            tp_first = c
        if c["exit_name"] == sl_name and sl_first is None:
            sl_first = c
    
    if tp_first and sl_first:
        # whichever triggered first chronologically
        tp_time = tp_first["crossed_at"]
        sl_time = sl_first["crossed_at"]
        if tp_time <= sl_time:
            return tp_first["simulated_pnl"], tp_first["simulated_pnl_pct"], "TP"
        else:
            return sl_first["simulated_pnl"], sl_first["simulated_pnl_pct"], "SL"
    elif tp_first:
        return tp_first["simulated_pnl"], tp_first["simulated_pnl_pct"], "TP"
    elif sl_first:
        return sl_first["simulated_pnl"], sl_first["simulated_pnl_pct"], "SL"
    else:
        # neither triggered → settle
        return trade.get("settlement_pnl", 0), None, "SETTLE"

def simulate_trail_or_settle(trade, trail_name):
    """Simulate a trailing stop: if triggered use that exit, otherwise settle."""
    crossings = trade.get("exit_crossings", [])
    matches = [c for c in crossings if c["exit_name"] == trail_name]
    if matches:
        first = matches[0]
        return first["simulated_pnl"], first["simulated_pnl_pct"], "TRAIL"
    return trade.get("settlement_pnl", 0), None, "SETTLE"

def simulate_time_exit(trade, time_name):
    """Simulate a time-based exit."""
    crossings = trade.get("exit_crossings", [])
    matches = [c for c in crossings if c["exit_name"] == time_name]
    if matches:
        first = matches[0]
        return first["simulated_pnl"], first["simulated_pnl_pct"], True
    return None, None, False

def simulate_combo_tp_sl_trail(trade, tp_name, sl_name, trail_name):
    """Simulate TP + SL + trailing: first to trigger wins."""
    crossings = trade.get("exit_crossings", [])
    first_events = {}
    for exit_type, name in [("TP", tp_name), ("SL", sl_name), ("TRAIL", trail_name)]:
        for c in crossings:
            if c["exit_name"] == name:
                first_events[exit_type] = c
                break
    
    if not first_events:
        return trade.get("settlement_pnl", 0), None, "SETTLE"
    
    # Find chronologically first
    winner = min(first_events.items(), key=lambda x: x[1]["crossed_at"])
    return winner[1]["simulated_pnl"], winner[1]["simulated_pnl_pct"], winner[0]


def apply_filters(trades, filters):
    """Apply a set of entry filters to trades."""
    result = []
    for t in trades:
        passed = True
        for fname, fval in filters.items():
            if fname == "min_edge":
                if (t.get("entry_edge") or 0) < fval:
                    passed = False; break
            elif fname == "min_confidence":
                if (t.get("entry_confidence") or 0) < fval:
                    passed = False; break
            elif fname == "max_ensemble_std":
                std = t.get("weather_ensemble_std")
                if std is not None and std > fval:
                    passed = False; break
            elif fname == "min_ensemble_std":
                std = t.get("weather_ensemble_std")
                if std is not None and std < fval:
                    passed = False; break
            elif fname == "min_nearest_gap":
                gap = t.get("weather_nearest_gap")
                if gap is not None and gap < fval:
                    passed = False; break
            elif fname == "max_nearest_gap":
                gap = t.get("weather_nearest_gap")
                if gap is not None and gap > fval:
                    passed = False; break
            elif fname == "inside_bracket":
                if t.get("weather_inside_bracket") != fval:
                    passed = False; break
            elif fname == "max_entry_price":
                if (t.get("entry_price") or 0) > fval:
                    passed = False; break
            elif fname == "min_entry_price":
                if (t.get("entry_price") or 0) < fval:
                    passed = False; break
            elif fname == "side":
                if t.get("side") != fval:
                    passed = False; break
            elif fname == "max_nws_disagree":
                dis = t.get("weather_forecast_nws_disagree")
                if dis is not None and dis > fval:
                    passed = False; break
            elif fname == "min_nws_disagree":
                dis = t.get("weather_forecast_nws_disagree")
                if dis is not None and dis < fval:
                    passed = False; break
            elif fname == "stat_model":
                if t.get("stat_model") != fval:
                    passed = False; break
            elif fname == "min_entry_score":
                if (t.get("entry_score") or 0) < fval:
                    passed = False; break
            elif fname == "min_kelly":
                if (t.get("entry_kelly") or 0) < fval:
                    passed = False; break
            elif fname == "is_low_market":
                if t.get("weather_is_low", False) != fval:
                    passed = False; break
            elif fname == "min_volume":
                if (t.get("entry_volume_24h") or 0) < fval:
                    passed = False; break
            elif fname == "max_entry_hour":
                if (t.get("entry_hour_utc") or 0) > fval:
                    passed = False; break
            elif fname == "min_entry_hour":
                if (t.get("entry_hour_utc") or 0) < fval:
                    passed = False; break
        if passed:
            result.append(t)
    return result


def strat_pnl(trades, exit_fn):
    """Compute aggregate stats for an exit strategy on a set of trades."""
    pnls = []
    details = {"TP": 0, "SL": 0, "TRAIL": 0, "SETTLE": 0, "triggered": 0, "missed": 0}
    for t in trades:
        pnl, pct, meta = exit_fn(t)
        if pnl is not None:
            pnls.append(pnl)
            if isinstance(meta, str):
                details[meta] = details.get(meta, 0) + 1
            elif meta:
                details["triggered"] += 1
            else:
                details["missed"] += 1
        else:
            # exit not triggered, use settlement
            spnl = t.get("settlement_pnl")
            if spnl is not None:
                pnls.append(spnl)
                details["SETTLE"] += 1

    if not pnls:
        return None
    
    total = sum(pnls)
    wins = sum(1 for p in pnls if p > 0)
    losses = sum(1 for p in pnls if p < 0)
    flat = sum(1 for p in pnls if p == 0)
    avg = total / len(pnls)
    win_rate = wins / len(pnls) * 100 if pnls else 0
    avg_win = sum(p for p in pnls if p > 0) / wins if wins else 0
    avg_loss = sum(p for p in pnls if p < 0) / losses if losses else 0
    
    return {
        "total_pnl": total,
        "avg_pnl": avg,
        "trades": len(pnls),
        "wins": wins,
        "losses": losses,
        "flat": flat,
        "win_rate": win_rate,
        "avg_win": avg_win,
        "avg_loss": avg_loss,
        "profit_factor": abs(sum(p for p in pnls if p > 0) / sum(p for p in pnls if p < 0)) if sum(p for p in pnls if p < 0) != 0 else float('inf'),
        "details": details,
        "max_win": max(pnls) if pnls else 0,
        "max_loss": min(pnls) if pnls else 0,
    }


def print_strat_result(name, result, indent=2):
    if result is None or result["trades"] == 0:
        return
    r = result
    prefix = " " * indent
    pf_str = f"{r['profit_factor']:.2f}" if r['profit_factor'] != float('inf') else "∞"
    print(f"{prefix}{name}")
    print(f"{prefix}  Trades: {r['trades']}  |  W/L: {r['wins']}/{r['losses']}  |  Win%: {r['win_rate']:.1f}%")
    print(f"{prefix}  Total P&L: ${r['total_pnl']:.4f}  |  Avg: ${r['avg_pnl']:.4f}  |  PF: {pf_str}")
    print(f"{prefix}  Avg Win: ${r['avg_win']:.4f}  |  Avg Loss: ${r['avg_loss']:.4f}")
    print(f"{prefix}  Max Win: ${r['max_win']:.4f}  |  Max Loss: ${r['max_loss']:.4f}")
    if any(v for k, v in r['details'].items()):
        det = {k: v for k, v in r['details'].items() if v}
        print(f"{prefix}  Exit breakdown: {det}")
    print()


def main():
    data = load_data()
    
    # Focus on resolved trades with settlement
    resolved = [t for t in data if t.get("settlement_result") is not None]
    all_trades = data  # includes open for filter stat analysis
    
    print("=" * 80)
    print("   WEATHER SHADOW TRADE GRID ANALYSIS")
    print("=" * 80)
    print(f"\nTotal weather trades: {len(data)}")
    print(f"Resolved (with settlement): {len(resolved)}")
    print(f"Open (still active): {len([t for t in data if t.get('status') == 'open'])}")
    
    # === OVERVIEW OF RESOLVED TRADES ===
    print("\n" + "=" * 80)
    print("  SECTION 1: BASELINE — HOLD TO SETTLEMENT")
    print("=" * 80)
    
    stl_pnls = [t.get("settlement_pnl", 0) for t in resolved]
    wins = sum(1 for p in stl_pnls if p > 0)
    losses = sum(1 for p in stl_pnls if p < 0)
    total = sum(stl_pnls)
    print(f"\n  Settlement P&L: ${total:.4f}")
    print(f"  Trades: {len(resolved)}  |  Wins: {wins}  |  Losses: {losses}")
    print(f"  Win Rate: {wins/len(resolved)*100:.1f}%")
    print(f"  Avg Win: ${sum(p for p in stl_pnls if p > 0)/max(wins,1):.4f}")
    print(f"  Avg Loss: ${sum(p for p in stl_pnls if p < 0)/max(losses,1):.4f}")
    
    # Side breakdown
    yes_trades = [t for t in resolved if t.get("side") == "YES"]
    no_trades = [t for t in resolved if t.get("side") == "NO"]
    print(f"\n  YES side: {len(yes_trades)} trades, P&L=${sum(t.get('settlement_pnl',0) for t in yes_trades):.4f}")
    print(f"  NO side:  {len(no_trades)} trades, P&L=${sum(t.get('settlement_pnl',0) for t in no_trades):.4f}")
    
    # Inside vs outside bracket
    inside = [t for t in resolved if t.get("weather_inside_bracket")]
    outside = [t for t in resolved if not t.get("weather_inside_bracket")]
    print(f"\n  Inside bracket:  {len(inside)} trades, P&L=${sum(t.get('settlement_pnl',0) for t in inside):.4f}")
    print(f"  Outside bracket: {len(outside)} trades, P&L=${sum(t.get('settlement_pnl',0) for t in outside):.4f}")
    
    # City breakdown
    print("\n  --- By City ---")
    from collections import Counter
    cities = {}
    for t in resolved:
        ticker = t.get("ticker", "")
        if "KXHIGHNY" in ticker or "KXLOWTNY" in ticker:
            city = "NYC"
        elif "KXHIGHCHI" in ticker or "KXLOWTCHI" in ticker:
            city = "CHI"
        elif "KXHIGHMIA" in ticker or "KXLOWTMIA" in ticker:
            city = "MIA"
        elif "KXHIGHLAX" in ticker or "KXLOWTLAX" in ticker:
            city = "LAX"
        elif "KXHIGHDEN" in ticker or "KXLOWTDEN" in ticker:
            city = "DEN"
        elif "KXHIGHSEA" in ticker or "KXLOWTSEA" in ticker:
            city = "SEA"
        elif "KXHIGHBOS" in ticker or "KXLOWTBOS" in ticker:
            city = "BOS"
        elif "KXHIGHATL" in ticker or "KXLOWTATL" in ticker:
            city = "ATL"
        elif "KXHIGHDAL" in ticker or "KXLOWTDAL" in ticker:
            city = "DAL"
        elif "KXHIGHOKC" in ticker or "KXLOWTOKC" in ticker:
            city = "OKC"
        elif "KXHIGHPHL" in ticker or "KXLOWTPHL" in ticker:
            city = "PHL"
        elif "KXHIGHAUS" in ticker or "KXLOWTAUS" in ticker:
            city = "AUS"
        elif "KXHIGHHOU" in ticker or "KXLOWTHOU" in ticker:
            city = "HOU"
        else:
            city = "OTHER"
        cities.setdefault(city, []).append(t)
    
    for city in sorted(cities.keys()):
        trades = cities[city]
        pnl = sum(t.get("settlement_pnl", 0) for t in trades)
        w = sum(1 for t in trades if t.get("settlement_pnl", 0) > 0)
        print(f"    {city:5s}: {len(trades):2d} trades  |  W/L: {w}/{len(trades)-w}  |  P&L: ${pnl:.4f}")
    
    # === SECTION 2: EXIT STRATEGY GRID ===
    print("\n" + "=" * 80)
    print("  SECTION 2: EXIT STRATEGY PERFORMANCE (ALL RESOLVED)")
    print("=" * 80)
    
    # Define all exit strategies to test
    sl_levels = ["SL_3", "SL_5", "SL_8", "SL_10", "SL_15", "SL_20", "SL_25", "SL_30", "SL_35"]
    tp_levels = ["TP_3", "TP_5", "TP_8", "TP_10", "TP_15", "TP_20", "TP_25", "TP_30", "TP_35", "TP_50"]
    trail_levels = ["trail_3_3", "trail_5_5", "trail_5_6", "trail_5_8", "trail_8_5", "trail_8_8", 
                    "trail_10_8", "trail_10_10", "trail_12_10", "trail_15_12", "trail_15_15",
                    "trail_20_15", "trail_20_20"]
    time_levels = ["time_15m", "time_30m", "time_60m", "time_120m", "time_240m", "time_480m", "time_720m"]
    weather_exits = ["weather_90c", "weather_93c", "weather_95c"]
    esl_levels = ["ESL_20", "ESL_25", "ESL_30", "ESL_35"]
    
    print("\n  --- Pure Stop-Loss (first trigger → exit, else settle) ---")
    for sl in sl_levels:
        def make_fn(name):
            def fn(t):
                pnl, pct, triggered = get_first_exit_pnl(t, name)
                if triggered:
                    return pnl, pct, "SL"
                return t.get("settlement_pnl", 0), None, "SETTLE"
            return fn
        result = strat_pnl(resolved, make_fn(sl))
        if result:
            print_strat_result(sl, result, indent=4)
    
    print("\n  --- Pure Take-Profit (first trigger → exit, else settle) ---")
    for tp in tp_levels:
        def make_fn(name):
            def fn(t):
                pnl, pct, triggered = get_first_exit_pnl(t, name)
                if triggered:
                    return pnl, pct, "TP"
                return t.get("settlement_pnl", 0), None, "SETTLE"
            return fn
        result = strat_pnl(resolved, make_fn(tp))
        if result:
            print_strat_result(tp, result, indent=4)
    
    print("\n  --- Trailing Stop (first trigger → exit, else settle) ---")
    for trail in trail_levels:
        def make_fn(name):
            return lambda t, n=name: simulate_trail_or_settle(t, n)
        result = strat_pnl(resolved, make_fn(trail))
        if result:
            print_strat_result(trail, result, indent=4)
    
    print("\n  --- Weather-Specific Exits ---")
    for wx in weather_exits:
        def make_fn(name):
            def fn(t):
                pnl, pct, triggered = get_first_exit_pnl(t, name)
                if triggered:
                    return pnl, pct, "TP"
                return t.get("settlement_pnl", 0), None, "SETTLE"
            return fn
        result = strat_pnl(resolved, make_fn(wx))
        if result:
            print_strat_result(wx, result, indent=4)
    
    print("\n  --- Emergency Stop-Loss ---")
    for esl in esl_levels:
        def make_fn(name):
            def fn(t):
                pnl, pct, triggered = get_first_exit_pnl(t, name)
                if triggered:
                    return pnl, pct, "SL"
                return t.get("settlement_pnl", 0), None, "SETTLE"
            return fn
        result = strat_pnl(resolved, make_fn(esl))
        if result:
            print_strat_result(esl, result, indent=4)

    print("\n  --- Time-Based Exits ---")
    for tm in time_levels:
        def make_fn(name):
            def fn(t):
                pnl, pct, triggered = simulate_time_exit(t, name)
                if triggered:
                    return pnl, pct, "triggered"
                return t.get("settlement_pnl", 0), None, "SETTLE"
            return fn
        result = strat_pnl(resolved, make_fn(tm))
        if result:
            print_strat_result(tm, result, indent=4)
    
    # === SECTION 3: COMBINED TP+SL GRID ===
    print("\n" + "=" * 80)
    print("  SECTION 3: TP+SL COMBO GRID (first-to-trigger)")
    print("=" * 80)
    
    best_combos = []
    
    tp_test = ["TP_5", "TP_8", "TP_10", "TP_15", "TP_20", "TP_25", "TP_30", "TP_50"]
    sl_test = ["SL_5", "SL_8", "SL_10", "SL_15", "SL_20", "SL_25", "SL_30"]
    
    print(f"\n  {'':20s}", end="")
    for sl in sl_test:
        print(f" {sl:>8s}", end="")
    print()
    print("  " + "-" * (20 + 9 * len(sl_test)))
    
    for tp in tp_test:
        print(f"  {tp:20s}", end="")
        for sl in sl_test:
            def make_fn(tp_n, sl_n):
                return lambda t, tp=tp_n, sl=sl_n: simulate_combo_exit(t, tp, sl)
            result = strat_pnl(resolved, make_fn(tp, sl))
            if result:
                pnl = result["total_pnl"]
                best_combos.append((f"{tp}+{sl}", result))
                if pnl > 0:
                    print(f" \033[92m{pnl:>+7.3f}\033[0m", end="")
                else:
                    print(f" \033[91m{pnl:>+7.3f}\033[0m", end="")
            else:
                print(f" {'N/A':>8s}", end="")
        print()
    
    # Sort by total P&L and show top combos
    best_combos.sort(key=lambda x: x[1]["total_pnl"], reverse=True)
    print(f"\n  Top 10 TP+SL Combos by Total P&L:")
    for name, r in best_combos[:10]:
        pf_str = f"{r['profit_factor']:.2f}" if r['profit_factor'] != float('inf') else "∞"
        print(f"    {name:25s} P&L=${r['total_pnl']:>+.4f}  WR={r['win_rate']:.0f}%  PF={pf_str}  W/L={r['wins']}/{r['losses']}")
    
    # === SECTION 4: TP+SL+TRAIL COMBOS ===
    print("\n" + "=" * 80)
    print("  SECTION 4: TRIPLE COMBO TP+SL+TRAIL (first-to-trigger)")
    print("=" * 80)
    
    triple_combos = []
    trail_test = ["trail_5_5", "trail_5_8", "trail_8_5", "trail_8_8", "trail_10_8", "trail_10_10", "trail_15_12"]
    tp_test2 = ["TP_10", "TP_15", "TP_20", "TP_25", "TP_30"]
    sl_test2 = ["SL_10", "SL_15", "SL_20", "SL_25"]
    
    for tp in tp_test2:
        for sl in sl_test2:
            for trail in trail_test:
                def make_fn(tp_n, sl_n, tr_n):
                    return lambda t, tp=tp_n, sl=sl_n, tr=tr_n: simulate_combo_tp_sl_trail(t, tp, sl, tr)
                result = strat_pnl(resolved, make_fn(tp, sl, trail))
                if result:
                    triple_combos.append((f"{tp}+{sl}+{trail}", result))
    
    triple_combos.sort(key=lambda x: x[1]["total_pnl"], reverse=True)
    print(f"\n  Top 20 Triple Combos by Total P&L:")
    for name, r in triple_combos[:20]:
        pf_str = f"{r['profit_factor']:.2f}" if r['profit_factor'] != float('inf') else "∞"
        det = {k: v for k, v in r['details'].items() if v}
        print(f"    {name:40s} P&L=${r['total_pnl']:>+.4f}  WR={r['win_rate']:.0f}%  PF={pf_str}  W/L={r['wins']}/{r['losses']}  {det}")
    
    # === SECTION 5: ENTRY FILTER ANALYSIS ===
    print("\n" + "=" * 80)
    print("  SECTION 5: ENTRY FILTER ANALYSIS (settlement P&L)")
    print("=" * 80)
    
    # Edge filters
    print("\n  --- By Entry Edge ---")
    for min_edge in [0.05, 0.08, 0.10, 0.12, 0.15, 0.20, 0.25]:
        filtered = apply_filters(resolved, {"min_edge": min_edge})
        if filtered:
            pnl = sum(t.get("settlement_pnl", 0) for t in filtered)
            w = sum(1 for t in filtered if t.get("settlement_pnl", 0) > 0)
            print(f"    Edge >= {min_edge:.2f}: {len(filtered):3d} trades  |  W/L: {w}/{len(filtered)-w}  |  P&L: ${pnl:>+.4f}  |  WR: {w/len(filtered)*100:.0f}%")
    
    # Confidence filters
    print("\n  --- By Entry Confidence ---")
    for min_conf in [0.50, 0.55, 0.60, 0.65, 0.70, 0.75, 0.80]:
        filtered = apply_filters(resolved, {"min_confidence": min_conf})
        if filtered:
            pnl = sum(t.get("settlement_pnl", 0) for t in filtered)
            w = sum(1 for t in filtered if t.get("settlement_pnl", 0) > 0)
            print(f"    Conf >= {min_conf:.2f}: {len(filtered):3d} trades  |  W/L: {w}/{len(filtered)-w}  |  P&L: ${pnl:>+.4f}  |  WR: {w/len(filtered)*100:.0f}%")
    
    # Ensemble std filters
    print("\n  --- By Ensemble Std Dev ---")
    for max_std in [2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0]:
        filtered = apply_filters(resolved, {"max_ensemble_std": max_std})
        if filtered:
            pnl = sum(t.get("settlement_pnl", 0) for t in filtered)
            w = sum(1 for t in filtered if t.get("settlement_pnl", 0) > 0)
            print(f"    Std <= {max_std:.1f}°F: {len(filtered):3d} trades  |  W/L: {w}/{len(filtered)-w}  |  P&L: ${pnl:>+.4f}  |  WR: {w/len(filtered)*100:.0f}%")
    
    # Nearest gap filters
    print("\n  --- By Nearest Bracket Gap ---")
    for min_gap in [0.0, 0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0]:
        filtered = apply_filters(resolved, {"min_nearest_gap": min_gap})
        if filtered:
            pnl = sum(t.get("settlement_pnl", 0) for t in filtered)
            w = sum(1 for t in filtered if t.get("settlement_pnl", 0) > 0)
            print(f"    Gap >= {min_gap:.1f}°F: {len(filtered):3d} trades  |  W/L: {w}/{len(filtered)-w}  |  P&L: ${pnl:>+.4f}  |  WR: {w/len(filtered)*100:.0f}%")
    
    # NWS disagree
    print("\n  --- By NWS Forecast Disagreement ---")
    for max_dis in [1.0, 2.0, 3.0, 4.0, 5.0, 8.0]:
        filtered = apply_filters(resolved, {"max_nws_disagree": max_dis})
        if filtered:
            pnl = sum(t.get("settlement_pnl", 0) for t in filtered)
            w = sum(1 for t in filtered if t.get("settlement_pnl", 0) > 0)
            print(f"    NWS Δ <= {max_dis:.1f}°F: {len(filtered):3d} trades  |  W/L: {w}/{len(filtered)-w}  |  P&L: ${pnl:>+.4f}  |  WR: {w/len(filtered)*100:.0f}%")
    
    # Entry price buckets
    print("\n  --- By Entry Price Bucket ---")
    for lo, hi, label in [(0.03, 0.20, "3-20¢"), (0.20, 0.40, "20-40¢"), (0.40, 0.60, "40-60¢"), 
                           (0.60, 0.80, "60-80¢"), (0.80, 0.97, "80-97¢")]:
        filtered = apply_filters(resolved, {"min_entry_price": lo, "max_entry_price": hi})
        if filtered:
            pnl = sum(t.get("settlement_pnl", 0) for t in filtered)
            w = sum(1 for t in filtered if t.get("settlement_pnl", 0) > 0)
            print(f"    {label:10s}: {len(filtered):3d} trades  |  W/L: {w}/{len(filtered)-w}  |  P&L: ${pnl:>+.4f}  |  WR: {w/len(filtered)*100:.0f}%")
    
    # Entry score
    print("\n  --- By Entry Score ---")
    for min_score in [2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]:
        filtered = apply_filters(resolved, {"min_entry_score": min_score})
        if filtered:
            pnl = sum(t.get("settlement_pnl", 0) for t in filtered)
            w = sum(1 for t in filtered if t.get("settlement_pnl", 0) > 0)
            print(f"    Score >= {min_score:.1f}: {len(filtered):3d} trades  |  W/L: {w}/{len(filtered)-w}  |  P&L: ${pnl:>+.4f}  |  WR: {w/len(filtered)*100:.0f}%")
    
    # Kelly
    print("\n  --- By Kelly Fraction ---")
    for min_k in [0.10, 0.20, 0.30, 0.40, 0.50, 0.60]:
        filtered = apply_filters(resolved, {"min_kelly": min_k})
        if filtered:
            pnl = sum(t.get("settlement_pnl", 0) for t in filtered)
            w = sum(1 for t in filtered if t.get("settlement_pnl", 0) > 0)
            print(f"    Kelly >= {min_k:.2f}: {len(filtered):3d} trades  |  W/L: {w}/{len(filtered)-w}  |  P&L: ${pnl:>+.4f}  |  WR: {w/len(filtered)*100:.0f}%")
    
    # Entry hour
    print("\n  --- By Entry Hour (UTC) ---")
    for lo_h, hi_h, label in [(0, 8, "Night 0-8"), (8, 14, "Morning 8-14"), (14, 20, "Afternoon 14-20"), (20, 24, "Evening 20-24")]:
        filtered = apply_filters(resolved, {"min_entry_hour": lo_h, "max_entry_hour": hi_h - 1})
        if filtered:
            pnl = sum(t.get("settlement_pnl", 0) for t in filtered)
            w = sum(1 for t in filtered if t.get("settlement_pnl", 0) > 0)
            print(f"    {label:18s}: {len(filtered):3d} trades  |  W/L: {w}/{len(filtered)-w}  |  P&L: ${pnl:>+.4f}  |  WR: {w/len(filtered)*100:.0f}%")
    
    # === SECTION 6: COMBINED FILTER + EXIT STRATEGIES ===
    print("\n" + "=" * 80)
    print("  SECTION 6: BEST COMBINED FILTER + EXIT STRATEGIES")
    print("=" * 80)
    
    # Define filter presets
    filter_presets = {
        "NO_FILTER": {},
        "high_conf": {"min_confidence": 0.65},
        "high_edge": {"min_edge": 0.12},
        "tight_ensemble": {"max_ensemble_std": 4.0},
        "wide_gap": {"min_nearest_gap": 2.0},
        "outside_bracket": {"inside_bracket": False},
        "inside_bracket": {"inside_bracket": True},
        "YES_only": {"side": "YES"},
        "NO_only": {"side": "NO"},
        "low_disagree": {"max_nws_disagree": 3.0},
        "high_score": {"min_entry_score": 5.0},
        "premium_entry": {"min_edge": 0.10, "min_confidence": 0.60, "max_ensemble_std": 6.0},
        "conservative": {"min_edge": 0.15, "min_confidence": 0.70, "min_nearest_gap": 2.0},
        "wide_gap+high_conf": {"min_nearest_gap": 2.0, "min_confidence": 0.60},
        "tight_ens+edge": {"max_ensemble_std": 4.0, "min_edge": 0.10},
        "outside+edge": {"inside_bracket": False, "min_edge": 0.10},
        "low_disagree+conf": {"max_nws_disagree": 3.0, "min_confidence": 0.60},
    }
    
    exit_presets = {
        "SETTLE": lambda t: (t.get("settlement_pnl", 0), None, "SETTLE"),
        "SL_10": lambda t: (get_first_exit_pnl(t, "SL_10")[0], get_first_exit_pnl(t, "SL_10")[1], "SL") if get_first_exit_pnl(t, "SL_10")[2] else (t.get("settlement_pnl", 0), None, "SETTLE"),
        "SL_15": lambda t: (get_first_exit_pnl(t, "SL_15")[0], get_first_exit_pnl(t, "SL_15")[1], "SL") if get_first_exit_pnl(t, "SL_15")[2] else (t.get("settlement_pnl", 0), None, "SETTLE"),
        "SL_20": lambda t: (get_first_exit_pnl(t, "SL_20")[0], get_first_exit_pnl(t, "SL_20")[1], "SL") if get_first_exit_pnl(t, "SL_20")[2] else (t.get("settlement_pnl", 0), None, "SETTLE"),
        "TP_10+SL_15": lambda t: simulate_combo_exit(t, "TP_10", "SL_15"),
        "TP_15+SL_15": lambda t: simulate_combo_exit(t, "TP_15", "SL_15"),
        "TP_15+SL_20": lambda t: simulate_combo_exit(t, "TP_15", "SL_20"),
        "TP_20+SL_15": lambda t: simulate_combo_exit(t, "TP_20", "SL_15"),
        "TP_20+SL_20": lambda t: simulate_combo_exit(t, "TP_20", "SL_20"),
        "TP_25+SL_20": lambda t: simulate_combo_exit(t, "TP_25", "SL_20"),
        "TP_30+SL_20": lambda t: simulate_combo_exit(t, "TP_30", "SL_20"),
        "trail_5_5": lambda t: simulate_trail_or_settle(t, "trail_5_5"),
        "trail_8_5": lambda t: simulate_trail_or_settle(t, "trail_8_5"),
        "trail_10_8": lambda t: simulate_trail_or_settle(t, "trail_10_8"),
        "trail_15_12": lambda t: simulate_trail_or_settle(t, "trail_15_12"),
        "weather_93c": lambda t: (get_first_exit_pnl(t, "weather_93c")[0], get_first_exit_pnl(t, "weather_93c")[1], "TP") if get_first_exit_pnl(t, "weather_93c")[2] else (t.get("settlement_pnl", 0), None, "SETTLE"),
        "TP_20+SL_15+trail_8_5": lambda t: simulate_combo_tp_sl_trail(t, "TP_20", "SL_15", "trail_8_5"),
        "TP_25+SL_20+trail_10_8": lambda t: simulate_combo_tp_sl_trail(t, "TP_25", "SL_20", "trail_10_8"),
        "TP_30+SL_20+trail_15_12": lambda t: simulate_combo_tp_sl_trail(t, "TP_30", "SL_20", "trail_15_12"),
    }
    
    all_results = []
    
    for filter_name, filters in filter_presets.items():
        filtered = apply_filters(resolved, filters)
        if len(filtered) < 3:  # need minimum trades
            continue
        for exit_name, exit_fn in exit_presets.items():
            result = strat_pnl(filtered, exit_fn)
            if result and result["trades"] >= 3:
                all_results.append((filter_name, exit_name, result, len(filtered)))
    
    # Sort by total P&L
    all_results.sort(key=lambda x: x[2]["total_pnl"], reverse=True)
    
    print(f"\n  === TOP 30 PROFITABLE STRATEGIES ===\n")
    print(f"  {'#':>3s}  {'Filter':25s}  {'Exit':30s}  {'N':>3s}  {'P&L':>8s}  {'Avg':>7s}  {'WR%':>5s}  {'PF':>6s}  {'W/L':>5s}")
    print(f"  " + "-" * 105)
    
    for i, (fn, en, r, n) in enumerate(all_results[:30], 1):
        pf_str = f"{r['profit_factor']:.2f}" if r['profit_factor'] != float('inf') else "∞"
        print(f"  {i:3d}  {fn:25s}  {en:30s}  {r['trades']:3d}  ${r['total_pnl']:>+.4f}  ${r['avg_pnl']:>+.4f}  {r['win_rate']:5.1f}  {pf_str:>6s}  {r['wins']}/{r['losses']}")
    
    # Also show worst strategies
    print(f"\n  === BOTTOM 10 (WORST) STRATEGIES ===\n")
    print(f"  {'#':>3s}  {'Filter':25s}  {'Exit':30s}  {'N':>3s}  {'P&L':>8s}  {'Avg':>7s}  {'WR%':>5s}  {'PF':>6s}  {'W/L':>5s}")
    print(f"  " + "-" * 105)
    
    for i, (fn, en, r, n) in enumerate(all_results[-10:], 1):
        pf_str = f"{r['profit_factor']:.2f}" if r['profit_factor'] != float('inf') else "∞"
        print(f"  {i:3d}  {fn:25s}  {en:30s}  {r['trades']:3d}  ${r['total_pnl']:>+.4f}  ${r['avg_pnl']:>+.4f}  {r['win_rate']:5.1f}  {pf_str:>6s}  {r['wins']}/{r['losses']}")
    
    # === SECTION 7: DEEP DIVE ON BEST STRATEGIES ===
    print("\n" + "=" * 80)
    print("  SECTION 7: DEEP DIVE — TOP 5 STRATEGIES")
    print("=" * 80)
    
    for i, (fn, en, r, n) in enumerate(all_results[:5], 1):
        filters = filter_presets[fn]
        exit_fn = exit_presets[en]
        filtered = apply_filters(resolved, filters)
        
        print(f"\n  ━━━ #{i}: {fn} + {en} ━━━")
        print(f"  Filter: {filters if filters else 'None'}")
        print_strat_result(f"Exit: {en}", r, indent=2)
        
        # Trade-by-trade breakdown
        print(f"    Trade-by-trade:")
        for t in filtered:
            pnl, pct, meta = exit_fn(t)
            if pnl is None:
                pnl = t.get("settlement_pnl", 0)
                meta = "SETTLE"
            ticker = t.get("ticker", "")[:30]
            side = t.get("side", "?")
            entry = t.get("entry_price", 0)
            edge = t.get("entry_edge", 0)
            stl_pnl = t.get("settlement_pnl", 0)
            print(f"      {ticker:30s} {side:3s} @{entry:.2f} edge={edge:.3f} → {meta:6s} P&L=${pnl:>+.4f} (settle=${stl_pnl:>+.4f})")
    
    # === SECTION 8: WEATHER-SPECIFIC INSIGHTS ===
    print("\n" + "=" * 80)
    print("  SECTION 8: WEATHER-SPECIFIC INSIGHTS")
    print("=" * 80)
    
    # Forecast accuracy analysis
    print("\n  --- Forecast Accuracy Analysis ---")
    for t in resolved:
        forecast = t.get("weather_forecast_f")
        actual = t.get("weather_settlement_temp_f")
        if forecast and actual:
            error = abs(forecast - actual)
            ticker = t.get("ticker", "")
            side = t.get("side", "?")
            pnl = t.get("settlement_pnl", 0)
            inside = "IN" if t.get("weather_inside_bracket") else "OUT"
            gap = t.get("weather_nearest_gap", 0) or 0
            std = t.get("weather_ensemble_std", 0) or 0
            nws_dis = t.get("weather_forecast_nws_disagree", 0) or 0
            print(f"    {ticker:35s} Fcst={forecast:.1f}°F  Act={actual:.1f}°F  Err={error:.1f}°F  Gap={gap:.1f}  Std={std:.1f}  NWS_Δ={nws_dis:.1f}  {inside}  ${pnl:>+.4f}")
    
    # Error vs P&L correlation
    print("\n  --- Forecast Error vs Win/Loss ---")
    errors_win = []
    errors_loss = []
    for t in resolved:
        forecast = t.get("weather_forecast_f")
        actual = t.get("weather_settlement_temp_f")
        pnl = t.get("settlement_pnl", 0)
        if forecast and actual:
            error = abs(forecast - actual)
            if pnl > 0:
                errors_win.append(error)
            else:
                errors_loss.append(error)
    
    if errors_win:
        print(f"    Winners avg forecast error: {sum(errors_win)/len(errors_win):.2f}°F  (n={len(errors_win)})")
    if errors_loss:
        print(f"    Losers avg forecast error:  {sum(errors_loss)/len(errors_loss):.2f}°F  (n={len(errors_loss)})")
    
    # Ensemble std vs win/loss
    print("\n  --- Ensemble Std vs Win/Loss ---")
    std_win = [t.get("weather_ensemble_std", 0) for t in resolved if t.get("settlement_pnl", 0) > 0 and t.get("weather_ensemble_std") is not None]
    std_loss = [t.get("weather_ensemble_std", 0) for t in resolved if t.get("settlement_pnl", 0) < 0 and t.get("weather_ensemble_std") is not None]
    if std_win:
        print(f"    Winners avg ensemble std: {sum(std_win)/len(std_win):.2f}°F  (n={len(std_win)})")
    if std_loss:
        print(f"    Losers avg ensemble std:  {sum(std_loss)/len(std_loss):.2f}°F  (n={len(std_loss)})")
    
    # Gap vs win/loss
    print("\n  --- Bracket Gap vs Win/Loss ---")
    gap_win = [t.get("weather_nearest_gap", 0) for t in resolved if t.get("settlement_pnl", 0) > 0 and t.get("weather_nearest_gap") is not None]
    gap_loss = [t.get("weather_nearest_gap", 0) for t in resolved if t.get("settlement_pnl", 0) < 0 and t.get("weather_nearest_gap") is not None]
    if gap_win:
        print(f"    Winners avg bracket gap: {sum(gap_win)/len(gap_win):.2f}°F  (n={len(gap_win)})")
    if gap_loss:
        print(f"    Losers avg bracket gap:  {sum(gap_loss)/len(gap_loss):.2f}°F  (n={len(gap_loss)})")
    
    # === SECTION 9: OPEN TRADE FORECAST STATUS ===
    print("\n" + "=" * 80)
    print("  SECTION 9: CURRENTLY OPEN WEATHER TRADES")
    print("=" * 80)
    
    open_trades = [t for t in data if t.get("status") == "open"]
    print(f"\n  {len(open_trades)} open weather trades")
    for t in sorted(open_trades, key=lambda x: x.get("ticker", "")):
        ticker = t.get("ticker", "")
        side = t.get("side", "?")
        entry = t.get("entry_price", 0)
        current = t.get("current_price", 0)
        edge = t.get("entry_edge", 0)
        conf = t.get("entry_confidence", 0)
        forecast = t.get("weather_forecast_f")
        gap = t.get("weather_nearest_gap", 0) or 0
        std = t.get("weather_ensemble_std", 0) or 0
        inside = "IN" if t.get("weather_inside_bracket") else "OUT"
        hwm = t.get("high_water_mark", 0)
        unrealized = current - entry if side == "YES" else entry - current
        print(f"    {ticker:35s} {side:3s} @{entry:.2f}→{current:.2f} (hwm={hwm:.2f}) edge={edge:.3f} conf={conf:.3f} fcst={forecast or 0:.1f}°F gap={gap:.1f} std={std:.1f} {inside} ur=${unrealized:>+.3f}")
    
    print("\n" + "=" * 80)
    print("  END OF ANALYSIS")
    print("=" * 80)


if __name__ == "__main__":
    main()
