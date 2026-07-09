#!/usr/bin/env python3
"""
Daily Performance Summary — Kalshi Trading Bot
Runs via cron at 00:15 UTC daily. Collects the day's trades,
computes metrics, asks Grok for analysis, and sends via ntfy.sh.
"""

import json
import os
import sys
import subprocess
from datetime import datetime, timedelta, timezone
from collections import defaultdict
from pathlib import Path

# ── Config ────────────────────────────────────────────────────────────────────
DATA_DIR = Path(os.environ.get("BOT_DATA_DIR", "/root/kalshi-bot/data"))
ENV_FILE = Path(os.environ.get("BOT_ENV_FILE", "/root/kalshi-bot/.env"))
HISTORY_FILE = DATA_DIR / "daily_history.json"
POSITIONS_FILE = DATA_DIR / "positions.json"
SHADOW_FILE = DATA_DIR / "shadow_positions.json"
SHADOW_SNAP = Path("/tmp/shadow_snap_summary.json")
FILL_STATS_FILE = DATA_DIR / "fill_stats.json"
FILL_STATS_PREV = DATA_DIR / "fill_stats_prev.json"

# ── Load .env ─────────────────────────────────────────────────────────────────
def load_env(env_path: Path) -> dict:
    """Parse a .env file into a dict."""
    env = {}
    if env_path.exists():
        for line in env_path.read_text().splitlines():
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            if "=" in line:
                k, v = line.split("=", 1)
                env[k.strip()] = v.strip().strip('"').strip("'")
    return env

env = load_env(ENV_FILE)
XAI_API_KEY = env.get("XAI_API_KEY", os.environ.get("XAI_API_KEY", ""))
XAI_MODEL = env.get("XAI_MODEL", os.environ.get("XAI_MODEL", "grok-3-fast"))
NTFY_TOPIC = env.get("NTFY_TOPIC", os.environ.get("NTFY_TOPIC", ""))
NTFY_SERVER = env.get("NTFY_SERVER", os.environ.get("NTFY_SERVER", "https://ntfy.sh"))

# ── Helpers ───────────────────────────────────────────────────────────────────
def load_json(path: Path) -> dict | list | None:
    try:
        with open(path) as f:
            return json.load(f)
    except (FileNotFoundError, json.JSONDecodeError) as e:
        print(f"⚠ Could not load {path}: {e}")
        return None

def save_json(path: Path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w") as f:
        json.dump(data, f, indent=2, default=str)

def extract_date(ts: str) -> str:
    """Extract YYYY-MM-DD from an ISO timestamp."""
    return ts[:10] if ts else ""

def safe_div(a, b, default=0.0):
    return a / b if b else default

# ── Data Loading ──────────────────────────────────────────────────────────────
def load_live_trades(target_date: str) -> list[dict]:
    """Load live closed positions for the target date."""
    data = load_json(POSITIONS_FILE)
    if not data:
        return []
    closed = data.get("closed_positions", [])
    return [p for p in closed if extract_date(p.get("opened_at", "")) == target_date]

def load_shadow_trades(target_date: str) -> list[dict]:
    """Snapshot shadow file and filter resolved trades for the target date."""
    if SHADOW_FILE.exists():
        subprocess.run(["cp", str(SHADOW_FILE), str(SHADOW_SNAP)],
                        capture_output=True, timeout=60)
    data = load_json(SHADOW_SNAP)
    if not data:
        return []
    resolved = data.get("resolved", [])
    return [s for s in resolved if extract_date(s.get("opened_at", "")) == target_date]

def load_fill_stats_delta() -> dict:
    """Compute today's fill stats delta from previous snapshot."""
    current = load_json(FILL_STATS_FILE) or {}
    previous = load_json(FILL_STATS_PREV) or {}
    delta = {}
    for key in current:
        if isinstance(current[key], (int, float)):
            delta[key] = current[key] - previous.get(key, 0)
    # Save current as previous for next run
    save_json(FILL_STATS_PREV, current)
    return delta

def load_history() -> list[dict]:
    """Load historical daily summaries."""
    data = load_json(HISTORY_FILE)
    return data if isinstance(data, list) else []

# ── Metrics Computation ──────────────────────────────────────────────────────
def compute_live_metrics(trades: list[dict]) -> dict:
    """Compute metrics from live trades."""
    if not trades:
        return {"count": 0, "pnl": 0.0, "wins": 0, "losses": 0, "wr": 0.0,
                "avg_edge": 0.0, "by_category": {}, "by_exit_reason": {},
                "top_winners": [], "top_losers": [], "avg_entry_price": 0.0,
                "total_fees": 0.0, "stat_model_pct": 0.0}

    pnls = [(p, p.get("realized_pnl") or 0) for p in trades]
    wins = [(p, pnl) for p, pnl in pnls if pnl > 0]
    losses = [(p, pnl) for p, pnl in pnls if pnl <= 0]

    by_cat = defaultdict(lambda: {"count": 0, "pnl": 0.0, "wins": 0})
    by_exit = defaultdict(int)
    edges = []
    entry_prices = []
    fees = 0.0
    stat_count = 0

    for p, pnl in pnls:
        cat = p.get("category", "Unknown")
        by_cat[cat]["count"] += 1
        by_cat[cat]["pnl"] += pnl
        if pnl > 0:
            by_cat[cat]["wins"] += 1
        by_exit[p.get("exit_reason", "unknown")] += 1
        edge = p.get("entry_edge") or 0
        edges.append(edge)
        # Get entry price from the side they traded
        for side in ["kalshi_yes", "kalshi_no"]:
            s = p.get(side, {})
            if s.get("contracts", 0) > 0:
                entry_prices.append(s.get("avg_price", 0))
        fees += p.get("total_fees") or 0
        if p.get("stat_model"):
            stat_count += 1

    total_pnl = sum(pnl for _, pnl in pnls)
    sorted_by_pnl = sorted(pnls, key=lambda x: x[1])
    top_winners = [{"desc": p.get("description", "")[:60], "pnl": round(pnl, 2),
                     "edge": round(p.get("entry_edge") or 0, 3)}
                   for p, pnl in sorted_by_pnl[-3:][::-1] if pnl > 0]
    top_losers = [{"desc": p.get("description", "")[:60], "pnl": round(pnl, 2),
                    "edge": round(p.get("entry_edge") or 0, 3)}
                  for p, pnl in sorted_by_pnl[:3] if pnl < 0]

    return {
        "count": len(trades),
        "pnl": round(total_pnl, 2),
        "wins": len(wins),
        "losses": len(losses),
        "wr": round(safe_div(len(wins), len(trades)) * 100, 1),
        "avg_edge": round(safe_div(sum(edges), len(edges)), 4),
        "avg_win_edge": round(safe_div(sum(p.get("entry_edge") or 0 for p, _ in wins), len(wins)), 4),
        "avg_loss_edge": round(safe_div(sum(p.get("entry_edge") or 0 for p, _ in losses), len(losses)), 4),
        "by_category": {k: dict(v) for k, v in by_cat.items()},
        "by_exit_reason": dict(by_exit),
        "top_winners": top_winners,
        "top_losers": top_losers,
        "avg_entry_price": round(safe_div(sum(entry_prices), len(entry_prices)), 3),
        "total_fees": round(fees, 2),
        "stat_model_pct": round(safe_div(stat_count, len(trades)) * 100, 1),
    }

def compute_shadow_metrics(shadows: list[dict]) -> dict:
    """Compute metrics from shadow trades."""
    if not shadows:
        return {"count": 0, "pnl": 0.0, "wins": 0, "wr": 0.0,
                "also_live": 0, "blocked_reasons": {}, "avg_edge": 0.0}

    wins = [s for s in shadows if s.get("settlement_result") is True]
    also_live = sum(1 for s in shadows if s.get("also_live_trade"))
    total_pnl = sum(s.get("settlement_pnl") or 0 for s in shadows)
    edges = [s.get("entry_edge") or 0 for s in shadows]

    blocked = defaultdict(int)
    for s in shadows:
        if not s.get("also_live_trade"):
            reason = s.get("live_blocked_by") or "unknown"
            # Simplify reason — just take the first part
            reason_short = reason.split(":")[0] if ":" in reason else reason
            blocked[reason_short] += 1

    return {
        "count": len(shadows),
        "pnl": round(total_pnl, 2),
        "wins": len(wins),
        "wr": round(safe_div(len(wins), len(shadows)) * 100, 1),
        "also_live": also_live,
        "blocked_reasons": dict(sorted(blocked.items(), key=lambda x: -x[1])[:8]),
        "avg_edge": round(safe_div(sum(edges), len(edges)), 4),
        "missed_pnl": round(total_pnl - sum((s.get("settlement_pnl") or 0) for s in shadows if s.get("also_live_trade")), 2),
    }

def compute_historical_averages(history: list[dict], lookback: int = 7) -> dict:
    """Compute averages from historical daily summaries."""
    recent = history[-lookback:] if len(history) >= lookback else history
    if not recent:
        return {"avg_pnl": 0, "avg_wr": 0, "avg_trades": 0, "avg_shadow_wr": 0, "days": 0}

    return {
        "avg_pnl": round(safe_div(sum(d.get("live_pnl", 0) for d in recent), len(recent)), 2),
        "avg_wr": round(safe_div(sum(d.get("live_wr", 0) for d in recent), len(recent)), 1),
        "avg_trades": round(safe_div(sum(d.get("live_count", 0) for d in recent), len(recent)), 0),
        "avg_shadow_wr": round(safe_div(sum(d.get("shadow_wr", 0) for d in recent), len(recent)), 1),
        "days": len(recent),
    }

# ── Grok AI Analysis ─────────────────────────────────────────────────────────
def call_grok(prompt: str) -> str:
    """Call the XAI Grok API for analysis via curl (avoids Cloudflare blocks)."""
    if not XAI_API_KEY:
        return "⚠ No XAI_API_KEY configured — skipping AI analysis."

    payload = json.dumps({
        "model": XAI_MODEL,
        "messages": [
            {"role": "system", "content": (
                "You are a quantitative trading analyst reviewing a daily performance report "
                "for a Kalshi prediction market trading bot. Be concise, data-driven, and "
                "actionable. Use bullet points. Focus on patterns and specific improvements. "
                "Keep your response under 800 characters for notification readability."
            )},
            {"role": "user", "content": prompt}
        ],
        "temperature": 0.3,
        "max_tokens": 500,
    })

    try:
        result = subprocess.run(
            ["curl", "-s", "-X", "POST", "https://api.x.ai/v1/chat/completions",
             "-H", "Content-Type: application/json",
             "-H", f"Authorization: Bearer {XAI_API_KEY}",
             "-d", payload],
            capture_output=True, text=True, timeout=45
        )
        if result.returncode != 0:
            return f"⚠ curl failed: {result.stderr[:200]}"
        resp = json.loads(result.stdout)
        return resp["choices"][0]["message"]["content"]
    except Exception as e:
        return f"⚠ Grok API error: {e}"

def build_grok_prompt(target_date: str, live: dict, shadow: dict,
                       fill_delta: dict, hist_avg: dict) -> str:
    """Build the analysis prompt for Grok."""
    return f"""Daily trading report for {target_date}:

LIVE TRADES:
- {live['count']} trades, PnL: ${live['pnl']}, Win Rate: {live['wr']}%
- By category: {json.dumps(live['by_category'])}
- Exit reasons: {json.dumps(live['by_exit_reason'])}
- Avg entry edge: {live['avg_edge']}, Winners avg edge: {live['avg_win_edge']}, Losers avg edge: {live['avg_loss_edge']}
- Stat model usage: {live['stat_model_pct']}%
- Top winners: {json.dumps(live['top_winners'])}
- Top losers: {json.dumps(live['top_losers'])}

SHADOW (PAPER) TRADES:
- {shadow['count']} signals, PnL: ${shadow['pnl']}, Win Rate: {shadow['wr']}%
- {shadow['also_live']} also went live, {shadow['count'] - shadow['also_live']} were shadow-only
- Top blocked reasons: {json.dumps(shadow['blocked_reasons'])}
- Missed opportunity PnL: ${shadow['missed_pnl']}

FILL STATS TODAY:
- Orders placed: {fill_delta.get('entry_orders_placed', 'N/A')}
- Orders filled: {fill_delta.get('entry_orders_filled', 'N/A')}
- IOC spread rejects: {fill_delta.get('ioc_spread_rejects', 'N/A')}

HISTORICAL AVERAGES ({hist_avg['days']}-day):
- Avg daily PnL: ${hist_avg['avg_pnl']}, Avg WR: {hist_avg['avg_wr']}%
- Avg trades/day: {hist_avg['avg_trades']}

Analyze this day's performance. Identify:
1. Key patterns in wins vs losses
2. Whether today was above/below average and why
3. The biggest improvement opportunity based on the data
4. Scaling readiness assessment (are signals consistent enough to increase contracts?)"""

# ── Notification ──────────────────────────────────────────────────────────────
def send_ntfy(title: str, message: str, priority: str = "default"):
    """Send a notification via ntfy.sh using curl (proper UTF-8 handling)."""
    if not NTFY_TOPIC:
        print("⚠ No NTFY_TOPIC configured — printing to stdout instead.")
        print(f"\n{'='*60}")
        print(f"📊 {title}")
        print(f"{'='*60}")
        print(message)
        return False

    url = f"{NTFY_SERVER}/{NTFY_TOPIC}"

    try:
        result = subprocess.run(
            ["curl", "-s", "-X", "POST", url,
             "-H", f"Title: {title}",
             "-H", f"Priority: {priority}",
             "-H", "Tags: chart_with_upwards_trend",
             "-H", "Markdown: yes",
             "-d", message],
            capture_output=True, text=True, timeout=15
        )
        if result.returncode == 0:
            print(f"✓ Notification sent to {NTFY_TOPIC}")
            return True
        else:
            print(f"✗ curl failed: {result.stderr[:200]}")
            return False
    except Exception as e:
        print(f"✗ Failed to send notification: {e}")
        return False

# ── Report Formatting ────────────────────────────────────────────────────────
def format_report(target_date: str, live: dict, shadow: dict,
                   fill_delta: dict, hist_avg: dict, ai_analysis: str) -> str:
    """Format the daily report as a readable notification."""
    lines = []

    # ── Header
    pnl_emoji = "🟢" if live["pnl"] >= 0 else "🔴"
    lines.append(f"📅 {target_date}")
    lines.append("")

    # ── Scorecard
    lines.append(f"**Daily Scorecard**")
    lines.append(f"{pnl_emoji} PnL: **${live['pnl']:.2f}** | Trades: {live['count']} | WR: {live['wr']}%")
    if hist_avg["days"] > 0:
        pnl_vs = live["pnl"] - hist_avg["avg_pnl"]
        wr_vs = live["wr"] - hist_avg["avg_wr"]
        pnl_dir = "↑" if pnl_vs >= 0 else "↓"
        wr_dir = "↑" if wr_vs >= 0 else "↓"
        lines.append(f"vs {hist_avg['days']}d avg: PnL {pnl_dir}${abs(pnl_vs):.2f} | WR {wr_dir}{abs(wr_vs):.1f}pp")
    lines.append(f"Fees: ${live['total_fees']:.2f} | Net: ${live['pnl'] - live['total_fees']:.2f}")
    lines.append("")

    # ── Category Breakdown
    if live["by_category"]:
        lines.append("**By Category**")
        for cat, data in live["by_category"].items():
            cat_wr = safe_div(data["wins"], data["count"]) * 100
            lines.append(f"  {cat}: {data['count']}t ${data['pnl']:.2f} ({cat_wr:.0f}% WR)")
        lines.append("")

    # ── Top Trades
    if live["top_winners"]:
        lines.append("**Top Winners**")
        for t in live["top_winners"][:3]:
            lines.append(f"  +${t['pnl']:.2f} (edge {t['edge']}) {t['desc']}")
    if live["top_losers"]:
        lines.append("**Top Losers**")
        for t in live["top_losers"][:3]:
            lines.append(f"  ${t['pnl']:.2f} (edge {t['edge']}) {t['desc']}")
    if live["top_winners"] or live["top_losers"]:
        lines.append("")

    # ── Edge Analysis
    lines.append("**Edge Analysis**")
    lines.append(f"  Avg edge: {live['avg_edge']:.3f} | Win edge: {live['avg_win_edge']:.3f} | Loss edge: {live['avg_loss_edge']:.3f}")
    lines.append(f"  Stat model: {live['stat_model_pct']}% of trades")
    lines.append("")

    # ── Shadow Comparison
    if shadow["count"] > 0:
        lines.append("**Shadow Comparison**")
        lines.append(f"  Signals: {shadow['count']} | Shadow WR: {shadow['wr']}% | Live WR: {live['wr']}%")
        lines.append(f"  Live captured: {shadow['also_live']}/{shadow['count']} ({safe_div(shadow['also_live'], shadow['count'])*100:.1f}%)")
        lines.append(f"  Shadow PnL: ${shadow['pnl']:.2f} | Missed: ${shadow['missed_pnl']:.2f}")
        if shadow["blocked_reasons"]:
            top_blocks = list(shadow["blocked_reasons"].items())[:4]
            block_str = ", ".join(f"{r}: {c}" for r, c in top_blocks)
            lines.append(f"  Blocked: {block_str}")
        lines.append("")

    # ── Fill Rate
    orders_placed = fill_delta.get("entry_orders_placed", 0)
    orders_filled = fill_delta.get("entry_orders_filled", 0)
    ioc_rejects = fill_delta.get("ioc_spread_rejects", 0)
    if orders_placed > 0:
        fill_rate = safe_div(orders_filled, orders_placed) * 100
        lines.append("**Fill Rate**")
        lines.append(f"  Orders: {orders_placed} placed → {orders_filled} filled ({fill_rate:.1f}%)")
        lines.append(f"  IOC spread rejects: {ioc_rejects} ({safe_div(ioc_rejects, orders_placed)*100:.0f}%)")
        lines.append("")

    # ── Grok AI Analysis
    if ai_analysis and not ai_analysis.startswith("⚠"):
        lines.append("**🤖 AI Analysis**")
        lines.append(ai_analysis)
    elif ai_analysis:
        lines.append(ai_analysis)

    return "\n".join(lines)

# ── Main ──────────────────────────────────────────────────────────────────────
def run_daily_summary(target_date: str = None):
    """Generate and send the daily summary."""
    # Default to yesterday (since we run just after midnight UTC)
    if target_date is None:
        yesterday = datetime.now(timezone.utc) - timedelta(days=1)
        target_date = yesterday.strftime("%Y-%m-%d")

    print(f"📊 Generating daily summary for {target_date}...")

    # Load data
    live_trades = load_live_trades(target_date)
    shadow_trades = load_shadow_trades(target_date)
    fill_delta = load_fill_stats_delta()
    history = load_history()

    # Compute metrics
    live = compute_live_metrics(live_trades)
    shadow = compute_shadow_metrics(shadow_trades)
    hist_avg = compute_historical_averages(history)

    print(f"  Live: {live['count']} trades, ${live['pnl']} PnL, {live['wr']}% WR")
    print(f"  Shadow: {shadow['count']} signals, ${shadow['pnl']} PnL, {shadow['wr']}% WR")

    # Grok AI analysis
    ai_analysis = ""
    if live["count"] > 0 or shadow["count"] > 0:
        print("  Calling Grok for AI analysis...")
        prompt = build_grok_prompt(target_date, live, shadow, fill_delta, hist_avg)
        ai_analysis = call_grok(prompt)
        print(f"  AI response: {len(ai_analysis)} chars")

    # Format report
    report = format_report(target_date, live, shadow, fill_delta, hist_avg, ai_analysis)

    # Send notification
    title = f"Kalshi Bot — ${live['pnl']:.2f} | {live['count']}t | {live['wr']}% WR"
    send_ntfy(title, report, priority="high" if abs(live["pnl"]) > 10 else "default")

    # Save to history
    summary_record = {
        "date": target_date,
        "live_count": live["count"],
        "live_pnl": live["pnl"],
        "live_wr": live["wr"],
        "live_wins": live["wins"],
        "live_losses": live["losses"],
        "live_avg_edge": live["avg_edge"],
        "live_fees": live["total_fees"],
        "shadow_count": shadow["count"],
        "shadow_pnl": shadow["pnl"],
        "shadow_wr": shadow["wr"],
        "shadow_also_live": shadow.get("also_live", 0),
        "fill_orders_placed": fill_delta.get("entry_orders_placed", 0),
        "fill_orders_filled": fill_delta.get("entry_orders_filled", 0),
        "fill_ioc_rejects": fill_delta.get("ioc_spread_rejects", 0),
        "by_category": live["by_category"],
        "top_winners": live["top_winners"],
        "top_losers": live["top_losers"],
        "ai_analysis": ai_analysis[:500] if ai_analysis else "",
        "generated_at": datetime.now(timezone.utc).isoformat(),
    }
    history.append(summary_record)
    save_json(HISTORY_FILE, history)
    print(f"  ✓ Saved to {HISTORY_FILE}")

    # Cleanup shadow snapshot
    if SHADOW_SNAP.exists():
        SHADOW_SNAP.unlink()

    return summary_record


if __name__ == "__main__":
    # Allow passing a specific date: python3 daily_summary.py 2026-03-23
    date_arg = sys.argv[1] if len(sys.argv) > 1 else None
    run_daily_summary(date_arg)
