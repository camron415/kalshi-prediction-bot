# Strategy Analysis: What Worked, What Didn't, and Far Strikes

**Date:** May 2026  
**Based on:** 2,700+ live trades (beta2–beta5), 40,696 shadow positions, full forensic audit

---

## What Actually Worked

### The Real Edge: Settlement-Hold + Price Band

The bot's genuine, statistically significant edge came from one specific combination:

- **Entry price: 70–79¢** (z-score 3.44, p<0.001 — confirmed real at 99.9% confidence)
- **Exit: Hold to settlement** (no early exits)
- **Side: NO or direction-neutral** (live data showed NO outperforms YES by 8–10% WR)

Win rates by price band on 2,553 settlement-only live trades:

| Band | Trades | Win Rate | Breakeven WR | z-score |
|:-----|-------:|:--------:|:------------:|:-------:|
| 60–69¢ | 432 | 68.3% | 66.0% | 1.00 (not significant) |
| **70–79¢** | 528 | **82.4%** | 76.0% | **3.44 (p<0.001)** |
| 80–89¢ | 568 | 87.9% | 86.0% | 1.27 (not significant) |
| 90–97¢ | 627 | 94.7% | 95.0% | -0.30 (not significant) |

The 80–89¢ and 90–97¢ zones look strong but they're actually near-breakeven after fees at 1-contract scale because you pay 5–10¢ per contract and win only 2–4¢ edge. **The 70–79¢ zone is the sweet spot**: meaningful edge over breakeven at contract sizes that actually fill.

### What the "Golden Week" Proved (Mar 6–10)

Before any of the bad strategy decisions were added, the first clean live run produced:

- **96.0% win rate** over ~270 trades
- **+$102.24** net PnL
- 99.6% YES side (worked in early data, then reversed)
- 0 non-settlement exits
- Average entry price: 0.751

This was the baseline. Simple config, moderate volume, one side, no early exit logic, no IOC. The signal was clean.

---

## What Didn't Work

### The Three Killers (in order of damage)

**1. Non-Settlement Exits: -$155 drag on 159 trades**

Adding early exit logic (ESL stop-loss, price floor stop-loss, beta3 stop-loss) destroyed 80%+ of the edge on those positions. Why: the bot's edge is about where the market price will *settle*, not where it goes intraday. Exiting early at a loss locks in noise, not signal.

**2. Price Filter Widening: -$76 on 857 trades below 60¢**

Opening the entry floor from 50¢ to 3¢ to capture more volume introduced a massive cohort of low-probability trades with no real edge. Win rate on 20–69¢ trades was 55.2% — barely above random, not enough to cover fees.

**3. IOC Routing: -$38 vs maker across all phases**

IOC ("take at any price now") consistently underperformed patient maker orders. The spread cost alone was 1–3¢ per trade. Maker orders get queue priority, pay no crossing cost, and produce 85.7% WR vs IOC's 75.6% on comparable signals.

---

## Far Strikes: Honest Analysis

You asked specifically about "far strikes" — positions priced in the 70–85¢ range where the market's implied probability is already high (or low). This is the core of what worked.

### The Case For

**The edge mechanism is sound.** When a crypto daily close market prices at 75¢ ("75% chance BTC settles above $X"), and your model (combining LLM, volatility, strike distance, VIX regime) says 85%, that 10% gap *is* real edge — not noise. The 3.44 z-score proves it holds across hundreds of trades.

**Fill rate is actually reasonable at far strikes.** Unlike near-the-money markets which can be illiquid in both directions, far strikes often have 100–500 contracts resting on the bid. At 1-contract size, you fill cleanly as a maker.

**Fees are manageable.** On a 75¢ contract, Kalshi's fee is ~5¢. You need to win about 77% of the time to break even. The data shows 82.4% at this price band — real margin.

**Low capital requirement.** 1 contract at 75¢ = 75¢ at risk. You can run meaningful data collection at genuinely tiny scale.

### The Case Against (Be Honest)

**Volume is very limited.** At 1 contract per trade, $0.82/day requires ~40 trades/day at the beta5 configuration. The signal pipeline only generates 38 viable trades/day currently — meaning you're already at the ceiling without scaling contracts or loosening filters (which historically destroys the edge).

**Scaling contracts is not trivial.** Going from 1 to 5 contracts per trade multiplies PnL but also multiplies fee drag and fill risk. The edge per trade is ~$0.022 at 1 contract. At 5 contracts, you need bigger markets with more depth, which are harder to find edge in.

**No VPS means no 24/7 operation.** The edge in crypto markets is 24/7. Running on a laptop locally means missing overnight sessions, which historically ran negative anyway (5 of 6 overnight sessions negative in beta2 data) — so this is less critical than it sounds.

**The LLM cost is real.** Each cycle calls xAI Grok (grok-3-fast or grok-4). At $75 bankroll and $0.82/day expected PnL, API costs need to stay under ~$0.50/day or the edge disappears. Caching and cycle frequency tuning is essential.

**The setup cost has crossed the payoff.** VPS: ~$6/month. API keys (Kalshi, xAI): required. At $0.82/day = $25/month expected PnL before costs, you'd net ~$19/month. That's not an investment case — it's continued data collection at a loss-adjusted breakeven.

### Verdict: Should You Run Far Strikes at Small Scale?

**Yes, but only if the goal is data collection and continued learning — not profit.**

The honest case for running it:
- You already built the infrastructure; the marginal cost of running it is API fees
- Far strikes (70–85¢) are the one price band with confirmed real edge
- Each additional month of live data moves toward statistical certainty on the 80–89¢ zone
- It legitimately continues the Lomani project with real data

The honest case against:
- Expected net PnL after API costs is near breakeven or slightly negative at small scale
- The liquidity/fill rate issues that plagued beta2 are structural, not fixable
- Without a VPS, 24/7 operation requires leaving your machine running
- Any configuration drift (loosening filters, adding IOC) will destroy the edge again fast

**If you restart: use exactly this config and nothing else.**

```
DRY_RUN=false
BANKROLL=50
MIN_ENTRY_PRICE=0.65       # 65¢ floor — stay in the proven zone
MAX_ENTRY_PRICE=0.90       # Cap below 90¢ where edge disappears
MAKER_ONLY=true            # No IOC at all
SETTLEMENT_HOLD=true       # No early exits
MAX_POSITIONS=15
CB_MAX_DAILY_LOSS=5
LIVE_EXCLUDE_CATEGORIES=Weather,Forex
```

Don't touch these settings. The edge is fragile and the history proves it.

---

## Bottom Line

The project validated a real, measurable prediction market edge. The bot is technically impressive — Rust, WebSocket, RSA auth, shadow infrastructure, real-time dashboard, 63-field per-trade logging. The strategy had a genuine edge destroyed by specific, identifiable decisions. That's a better story than "it just didn't work," and it's honest.

For a portfolio/resume: this is a strong project. The statistical rigor, the forensic analysis of what went wrong, and the full Rust production system are all genuine differentiators.

For continued trading: small-scale far strikes is viable as a data project at $25–50 bankroll with the config locked to the known-good settings above. Don't expect to make money. Expect to learn more and build toward the scale where the edge actually pays out.
