# Kalshi Predictive Trading Bot

> An algorithmic trading bot for [Kalshi](https://kalshi.com) prediction markets, built entirely from scratch in Rust with a Python analytics layer. It discovers statistically significant edges in crypto and finance prediction markets, executes orders via live REST + WebSocket APIs, and runs a real-time web dashboard — all on a $75 bankroll.

**For recruiters:** Portfolio systems project — Rust services, authenticated REST/WebSocket APIs, persistence, risk controls, and an honest postmortem on what worked in paper vs live. Not a frontend showcase; use VocalLearn / the career dashboard for UI work.

---

## The Project in One Paragraph

I built this because I thought prediction markets had exploitable mispricings. I was right — but proving it, isolating it, and not destroying it with bad strategy decisions turned out to be the real engineering challenge. Over ~3 months I went from an LLM-driven gut-feel approach to a system with **40,696 shadow-validated trades**, statistically significant edge at the **99.9% confidence level** (z=3.44, p<0.001) in the 70–79¢ price band, and a full understanding of exactly what killed profitability when it did. The bot ran live on a VPS for 28 days, executed 2,700+ real trades, and taught me more about the gap between "works in backtesting" and "works in production" than anything else I've built.

---

## Results (Honest)

| Phase | Trades | Win Rate | Net PnL | Notes |
|:------|-------:|:--------:|--------:|:------|
| Paper (best run) | 47 | **89.4%** | +$20.72 | alpha17, no forced side, 50¢ floor |
| Live — Golden Week (Mar 6–10) | ~270 | **96.0%** | +$102.24 | Clean config, settlement exits only |
| Live — Full beta2 lifecycle | 2,650 | 76.2% | **-$22.28** | Three specific mistakes (see below) |
| Live — Without the mistakes¹ | 2,553 | 80.4% | **+$124.93** | Settlement-only, 60¢+ entry floor |
| Beta5 (final config) | 451 | **80.5%** | +$9.87 | $0.82/day on $75 bankroll |

¹ *Counterfactual: same trades, removing 159 non-settlement exits and trades below 60¢.*

**The edge is real.** The 70–79¢ price band produced a **3.44 z-score** over 528 live trades — a less than 0.03% probability of being random noise. The problem was not the edge. The problem was the decisions made after finding it.

---

## What Broke Profitability (The Real Story)

I made three specific mistakes that turned a +$124 run into a -$22 one. Identifying them precisely is what I'm most proud of technically.

### 1. IOC Routing Introduced as "Improvement"

Commit `58f20e9` added IOC (Immediate-or-Cancel) order routing to guarantee fills. It felt like a fix. It was the opposite.

| Route | Trades | PnL | Win Rate |
|:------|-------:|----:|:--------:|
| Maker (patient limit orders) | 98 | **+$6.25** | 85.7% |
| IOC (aggressive taker) | 2,493 | **-$31.35** | 75.6% |

IOC pays the spread on every trade. On 1-contract positions worth 70–80¢, that's 1–3¢ of forced loss per trade, compounding across thousands of executions.

### 2. Price Floor Opened to 3¢ (from 50¢)

Chasing volume by loosening the entry filter allowed low-probability trades to flood in:

| Entry Price | Trades | Win Rate | PnL |
|:------------|-------:|:--------:|----:|
| 70–97¢ (target zone) | 1,728 | 85.4% | **+$34.89** |
| 20–69¢ (opened up) | 857 | 55.2% | **-$76.71** |

The 20–69¢ trades had near-breakeven win rates but amplified every bad day.

### 3. Yes-Side Assumption Was Wrong in Live Markets

Paper testing showed YES at ~90% WR, so `FORCE_SIDE=YES` was added. In live trading:

| Side | Trades | Win Rate | PnL |
|:-----|-------:|:--------:|----:|
| YES | 1,733 | 72.9% | -$49.12 |
| NO | 897 | **81.9%** | +$23.15 |

The NO side consistently outperformed by 8–10% win rate in live trading. YES bids higher in the orderbook, pays a worse fill price, and loses more per wrong trade.

---

## Architecture

Built in Rust for performance and reliability. The core trading loop cycles every 30–60 seconds, processing hundreds of markets in parallel.

```
src/
├── main.rs              Trading loop, startup/shutdown, day-rollover logic
├── decision_engine.rs   Full signal pipeline: LLM → stats → risk → order
├── predictor.rs         Two-stage AI pipeline (Research then Decision)
├── event_manager.rs     Groups markets by event for cross-market context
├── market_data.rs       External data hub: BTC/ETH spot, VIX, DVOL, weather
├── risk_metrics.rs      Z-score, Kelly criterion, portfolio concentration limits
├── position_manager.rs  Order lifecycle: entry → monitoring → exit routing
├── position_tracker.rs  Persistent state (positions.json), PnL accounting
├── shadow_tracker.rs    Paper-trade simulator running in parallel to live
├── kalshi.rs            REST + WebSocket client with RSA-SHA256 auth
├── order_manager.rs     Maker/IOC routing, fill polling, escalation logic
├── circuit_breaker.rs   Daily loss limits, auto-halt, error rate tracking
├── trade_ledger.rs      Append-only JSONL trade log (63 fields per trade)
├── api_server.rs        Axum HTTP server for real-time dashboard
├── ws_monitor.rs        WebSocket broadcaster for live dashboard updates
├── weather.rs           NOAA weather data integration
└── audit.rs             Per-decision CSV audit trail
```

### External Data Sources

| Source | Data | Used For |
|:-------|:-----|:---------|
| Kalshi REST API | Market prices, orderbook, positions | Core trading |
| Kalshi WebSocket | Real-time fills, market updates | Fast exit triggers |
| CoinGecko | BTC/ETH spot price | Strike distance calculation |
| Deribit | DVOL (implied volatility index) | Vol-adjusted edge |
| FRED / TwelveData | VIX regime | Market regime detection |
| NOAA | Temperature forecasts | Weather market prediction |

---

## How the Trading Pipeline Works

Each cycle, the bot:

1. **Fetches all open Kalshi markets** via REST (crypto, finance, weather, commodities)
2. **Groups by event** — so correlated markets (e.g., "BTC above $95K at 4pm" and "at 5pm") share context
3. **Pulls external data** — spot prices, VIX, DVOL, cached at configurable TTLs
4. **Runs two-stage LLM prediction** — Stage 1: probability estimate blind to market price. Stage 2: trade decision with price in context.
5. **Calculates statistical edge** — compares LLM probability to market-implied probability, applies vol adjustment (term structure, fat tails, DVOL blend)
6. **Filters through the entry gate** — 12-layer gate: position limits, portfolio concentration, stop-loss cooldowns, session caps, strike distance floor, category exclusions, circuit breaker
7. **Routes the order** — Maker-first (patient limit at bid) with IOC fallback on timeout
8. **Runs shadow in parallel** — every rejected live signal is paper-traded for ongoing validation
9. **Monitors fills via WebSocket** — exits at settlement or early-exit triggers
10. **Persists everything** — positions.json, trade_ledger.jsonl, per-day audit CSVs

---

## Shadow Trading Infrastructure

One of the most useful pieces I built was a full shadow trading system that runs in parallel to live:

- Every signal that passes the edge filter — whether or not it passes the live gate — gets paper-traded
- Shadow positions track fill simulation, exit crossing, and PnL independently from live
- This produced **40,696 validated shadow trades** used for strategy research
- Shadow trades that were *also* taken live had **93.2% win rate** vs 82.1% for shadow-only, confirming the live selection filter was finding the better setups

---

## Key Engineering Challenges

**Exact PnL accounting across 9 code paths.** PnL accumulates in three separate systems (`PositionTracker`, `PortfolioRisk`, `CircuitBreaker`), each updated from different code paths (WebSocket fills, REST poll, reconciliation). Getting all three to agree required building `alpha_run` filtering to isolate legacy positions from new runs.

**RSA-SHA256 request signing from scratch.** Kalshi's API requires every request to be signed with a private RSA key and a custom timestamp header. Implemented the full signing pipeline in Rust using the `rsa` and `pkcs1` crates without a Kalshi SDK.

**Orderbook-aware exit routing.** The exit system checks live orderbook depth before choosing a route — if the bid is thin, it falls back to a patient maker order rather than crossing the spread and eating slippage.

**Vol-adjusted edge calculation.** Raw edge (LLM probability − market price) is adjusted for: term structure (×1.30 for <60min expiry), fat-tail kurtosis (×1.15 for strikes >1.5σ from spot), and a 40/60 blend of historical vol with Deribit DVOL.

**Real-time web dashboard.** The bot serves a live dashboard over HTTP/WebSocket using Axum, broadcasting per-cycle updates to a browser without any frontend framework.

---

## What I Learned

**The hardest part of quantitative trading isn't finding the edge — it's not destroying it.** The 70–79¢ zone had a 3.44 z-score. It still lost money because of three unrelated execution decisions layered on top of it. Each individual decision (IOC routing, wider price filter, YES-side forcing) seemed reasonable in isolation. Together they turned a proven edge negative.

**Shadow ≠ live performance.** Shadow trading assumes immediate fills at the posted price. In live markets, fill rates on maker orders are 40–60%, and IOC crossing the spread costs ~1¢ per trade. Over thousands of trades, execution quality completely overwhelms edge size at small contract counts.

**Statistical significance requires large samples.** The 60–69¢ and 80–89¢ price bands *looked* profitable in shadow data but didn't reach significance in live — not enough trades yet. Patience to wait for significance before acting on a signal is a genuine skill.

---

## Project Structure

```
Kalshi-Predictive-Bot/
├── src/                    Rust source (trading engine, ~15,000 lines)
├── static/                 Web dashboard (HTML/JS, no framework)
├── scripts/                Operational utilities
│   ├── daily_summary.py    Print today's PnL and open positions
│   └── manual_exit.py      Emergency manual position exit
├── docs/                   Development history and analysis
│   ├── ARCHAEOLOGICAL_REPORT.md   Full alpha→beta performance timeline
│   ├── DEFINITIVE_ANALYSIS.md     Statistical edge validation
│   └── ROADMAP.md                 Phase plan and progress
├── data/                   Runtime state and trade history
│   ├── trade_ledger.jsonl  Append-only log of all live trades
│   ├── positions.json      Current position state
│   ├── audit/              Per-day decision audit CSVs (Feb–Apr 2026)
│   └── logs/               Bot runtime logs
├── Cargo.toml              Rust dependencies
├── deploy.sh               VPS deployment script
└── .env.example            Configuration template
```

---

## Quick Start

```bash
# 1. Clone and enter project
git clone https://github.com/camron415/kalshi-bot.git
cd Kalshi-Predictive-Bot

# 2. Set up environment
cp .env.example .env
# Edit .env with your API keys

# 3. Build and run (paper trading mode by default)
cargo build --release
cargo run --release

# 4. Open dashboard
open http://localhost:9090
```

## Required API Keys

| Key | Where to get it | Required? |
|:----|:---------------|:----------|
| `KALSHI_API_KEY_ID` | Kalshi API Settings | Yes |
| `KALSHI_PRIVATE_KEY_PATH` | Generated with Kalshi API key (RSA) | Yes |
| `XAI_API_KEY` | xAI Console — console.x.ai | Yes |
| `NEWSAPI_KEY` | newsapi.org | Optional |
| `TWELVEDATA_API_KEY` | twelvedata.com | Optional (VIX data) |

## Key Configuration

| Variable | Default | Description |
|:---------|:--------|:------------|
| `DRY_RUN` | `true` | Paper trading — no real money moves |
| `BANKROLL` | `100` | Starting bankroll in dollars |
| `MIN_ENTRY_PRICE` | `0.55` | Minimum contract price (55¢ floor) |
| `MAX_POSITIONS` | `20` | Absolute position cap |
| `CB_MAX_DAILY_LOSS` | `8` | Circuit breaker: halt if daily loss exceeds $X |
| `CYCLE_SECS` | `60` | Seconds between trading cycles |
| `ALPHA_RUN` | `beta5` | Run label for PnL isolation |

---

## Disclaimer

This is a personal research project and portfolio piece. It is not investment advice. Prediction market trading involves real financial risk. Always start with `DRY_RUN=true` and understand the mechanics before enabling live trading.
