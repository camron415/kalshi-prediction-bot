# KALSHI BOT: Complete Alpha→Beta Archaeological Report

## Executive Summary

**Core finding**: The bot was profitable in paper (alpha17: 89.4% WR, +$20.72) and during two specific live windows (Mar 6-13: +$55.96, Mar 22-27: +$25.46). It went negative across the full beta2 lifecycle (-$22.28 on 2,650 trades). Three specific changes — **IOC routing**, **price filter widening**, and **YES-side underperformance** — account for nearly all losses.

---

## Part 1: Complete Performance Timeline

### Early Alpha (Paper) — Feb 16-24
| Run | Dates | Trades | WR | PnL | Notes |
|-----|-------|--------|------|------|-------|
| test10 | Feb 16 | 21 | 76.2% | +$255.96 | Large positions ($100+), LLM-driven |
| test11 | Feb 16-17 | 67 | 70.1% | +$672.21 | Best total ever, large positions |
| alpha9 | Feb 21-22 | 12 | 33.3% | -$0.27 | First $1/position, 18.8% fill rate |
| alpha10 | Feb 22-23 | 11 | 45.5% | +$1.59 | Category tracking added, 15.2% fill |
| alpha11 | Feb 23-24 | 3 | 0% | -$0.30 | Filters too tight |
| alpha12 | Feb 24 | 5 | 60% | +$0.55 | Filter relaxation |

### Paper Runs (alpha16-20) — Mar 3-15
| Run | Trades | WR | PnL | Avg Entry | Key Config |
|-----|--------|------|------|-----------|------------|
| alpha16 | 76 | 59.2% | -$17.14 | $0.756 | FORCE_SIDE=YES, PRICE_LOW=0.40, EDGE≥0.02 |
| alpha17 | 47 | **89.4%** | **+$20.72** | $0.636 | No force side, PRICE_LOW=0.50, EDGE≥0.01 |
| alpha18-19 | (paper, data sparse) | — | — | — | Progressive filter loosening |
| alpha20 | (paper) | — | — | — | FORCE_SIDE=YES, PRICE_LOW=0.60, EDGE=0 |

### Beta2 (LIVE) — Mar 2-31
| Phase | Dates | Trades | WR | PnL | Avg Entry | Key Pattern |
|-------|-------|--------|------|------|-----------|-------------|
| **Phase 1** | Mar 2-5 | 97 | **30.9%** | **-$92.64** | $0.653 | First live, all IOC, catastrophic |
| **Phase 2** | Mar 6-13 | 428 | **78.7%** | **+$55.96** | $0.685 | 98% YES, 86% settlement, all IOC |
| Phase 3 | Mar 15-21 | 587 | 70.4% | -$18.78 | $0.739 | price_floor_sl introduced, -$27.82 drag |
| **Phase 4** | Mar 22-27 | 969 | **82.1%** | **+$25.46** | $0.785 | NO side = 89.3% WR, +$31.75 |
| Phase 5 | Mar 28-31 | 549 | 77.0% | +$4.03 | $0.761 | Maker added, maker beats IOC |

**Beta2 total: 2,650 closed, $-22.28, 76.2% WR**

### Beta3/4 (LIVE) — Mar 31 - Apr 2
| Run | Trades | WR | PnL | Avg Entry | Key Issue |
|-----|--------|------|------|-----------|-----------|
| beta3 | 52 | 55.8% | -$4.73 | $0.699 | IOC: 28t, maker: 19t |
| beta4 | 12 | 50.0% | -$3.32 | $0.766 | 92% crypto |

---

## Part 2: The Five Things That Broke Profitability

### 1. IOC Routing Is a Consistent Loser

IOC was introduced in commit `58f20e9` ("Strategy J: IOC-first entry") and `054ae24` (fill escalation → IOC@ceiling).

| Route | Trades | PnL | WR | Avg Entry |
|-------|--------|------|------|-----------|
| **IOC (beta2)** | 2,493 | **-$31.35** | 75.6% | $0.744 |
| **Maker (beta2)** | 98 | **+$6.25** | 85.7% | $0.838 |
| **IOC (beta3/4)** | 35 | **-$5.88** | 40.0% | $0.641 |
| **Maker (beta3/4)** | 23 | **-$1.30** | 73.9% | $0.796 |

**IOC costs ~1.3¢/trade more than maker** on average, and the worse fill prices compound into negative PnL. With 1-contract trades, even 1¢ of adverse fill = 1-5% of the trade value.

### 2. YES Side Underperforms in Live Trading

The paper runs showed YES-only at ~90% WR, leading to FORCE_SIDE=YES in alpha16/20. But in live:

| Side | Trades | PnL | WR | Period |
|------|--------|------|------|--------|
| YES (beta2) | 1,733 | **-$49.12** | 72.9% | Full beta2 |
| NO (beta2) | 897 | **+$23.15** | **81.9%** | Full beta2 |
| YES (beta3/4) | 23 | **-$8.23** | 34.8% | Current |
| NO (beta3/4) | 41 | +$0.18 | 65.9% | Current |

**The NO side is consistently 8-10% higher WR in live trading.** This is the opposite of what paper testing showed. YES buys at higher prices and loses more when wrong.

### 3. Price Filter Opened Too Wide (0.50→0.03)

Entry price vs PnL from beta2 data (2,650 trades):

| Price Range | Trades | PnL | WR | Avg Win | Avg Loss |
|-------------|--------|------|------|---------|----------|
| <20¢ | 60 | +$19.47 | 70.0% | +$0.527 | -$0.148 |
| **20-39¢** | **22** | **-$9.95** | **0.0%** | — | -$0.452 |
| **40-59¢** | **370** | **-$38.28** | **49.5%** | +$0.474 | -$0.668 |
| **60-69¢** | **465** | **-$28.48** | **62.4%** | +$0.414 | -$0.849 |
| 70-79¢ | 551 | +$24.23 | 78.4% | +$0.300 | -$0.885 |
| 80-89¢ | 570 | +$6.56 | 86.5% | +$0.179 | -$1.058 |
| 90-97¢ | 607 | +$4.10 | 94.6% | +$0.070 | -$1.101 |

**The 20-69¢ range is responsible for -$76.71 of losses** (857 trades, 55.2% WR). Trades above 70¢ net +$34.89 (1,728 trades, 85.4% WR). The profitable alpha17 paper run had PRICE_LOW=0.50 and most entries at ~64¢, but live data shows even 50¢ isn't high enough.

### 4. Emergency Stop Loss Effectively Disabled (0.95→0.99→1.00)

| Era | ESL Setting | ESL PnL Impact | Notes |
|-----|-------------|----------------|-------|
| alpha16 | 0.95 | — | Paper |
| beta2 early | 0.95→0.99 | -$66.61 (59 trades) | Phase 2 had ESL losses |
| beta4 | 1.00 | disabled | Positions bleed to full loss |

During Phase 2 (profitable era), ESL cost -$66.61 on 59 trades. But **without ESL, the same positions would have lost even more to settlement**. The problem isn't ESL — it's that ESL fired on positions that were ultimately correct. The solution was to disable ESL, but that means wrong-direction positions now lose their full entry price.

### 5. Loss:Win Ratio Asymmetry

The fundamental problem at every entry price:
- **Wins are small** (avg +$0.07 to +$0.53 depending on price range)
- **Losses are large** (avg -$0.15 to -$1.10 depending on price range)
- At 80-89¢ entry: WR=86.5% but avg_loss/avg_win = 5.9x — you need 85.5% WR just to break even
- At 70-79¢ entry: WR=78.4% but avg_loss/avg_win = 2.9x — you need 75% WR to break even

This means **the margin for error is razor thin**. Any execution quality degradation (IOC fills, bad timing) immediately flips profitable WR zones into losses.

---

## Part 3: Configuration Drift Timeline

| Parameter | alpha16 | alpha17 | alpha19 | alpha20 | beta2 | beta4 |
|-----------|---------|---------|---------|---------|-------|-------|
| DRY_RUN | true | true | true | true | **false** | false |
| FORCE_SIDE | YES | (none) | (none) | YES | **(none)** | (none) |
| PRICE_LOW | 0.40 | 0.50 | **0.75** | 0.60 | **0.03** | 0.03 |
| MIN_EDGE_STAT | 0.02 | **0.01** | **0.00** | 0.00 | **0.03** | 0.03 |
| FIXED_CONTRACTS | 3 | 3 | 3 | 3 | **1** | 1 |
| MAX_POSITIONS | 15 | 15 | 15 | 15 | **65** | 50 |
| ESL | 0.95 | 0.95 | 0.95 | 0.95 | **0.99** | **1.00** |
| MAX_ENTRY_PRICE | 0.97 | 0.97 | 0.97 | 0.97 | 0.97 | **0.88** |
| MIN_EXPIRY | 240 | 240 | **30** | 30 | 30 | 30 |
| SETTLEMENT_HOLD | 3h | **0h** | 0h | 0h | 0h | 0h |
| IOC_ENTRY | — | — | — | — | (code) | **enabled** |
| CB_DAILY_LOSS | 5 | 5 | 5 | 5 | **10** | 8 |

---

## Part 4: Code Changes That Impacted Performance

Key commits (chronological):
1. **`058135d` alpha16**: Fixed 3 contracts — 3x position size vs current 1x
2. **`2b32689` "remove MaxValue early exit"**: Let positions ride to settlement — removed an exit that was clipping both winners AND losers
3. **`786857f` "Add shadow gate"**: Only trades if shadow accepts — SHOULD help, but depends on shadow accuracy
4. **`3945f58` "entry-cost filter no longer blocks cheap NO"**: Opened NO-side trades — data shows NO is actually MORE profitable
5. **`58f20e9` "Strategy J: IOC-first entry"**: ⚠️ **THE BIGGEST NEGATIVE CHANGE** — introduced IOC as primary entry, which consistently loses
6. **`054ae24` "fill escalation → IOC@ceiling"**: Escalates stale maker orders to IOC, increasing IOC exposure
7. **`dd3b313` "adaptive floor"**: Dynamic entry price floor — adds complexity, unclear if it helps or hurts
8. **`3977286` "block YES bucket trades"**: Started blocking YES trades in favor of NO — aligns with data showing NO is better

---

## Part 5: What Actually Worked (The Profitable Windows)

### Window 1: alpha17 paper (89.4% WR, +$20.72)
- config: PRICE_LOW=0.50, FORCE_SIDE=(none), MIN_EDGE=0.01, FIXED=3 contracts
- Paper fills are optimistic, but the signal quality was real

### Window 2: Beta2 Phase 2, Mar 6-13 (+$55.96, 78.7% WR)
- 428 trades, 98% YES side, 86% settled naturally, all IOC route
- Avg entry: 0.685 → moderately priced
- Key: **market conditions were favorable** (low vol, trending crypto)

### Window 3: Beta2 Phase 4, Mar 22-27 (+$25.46, 82.1% WR)
- 969 trades, YES $-6.29 vs **NO +$31.75 (89.3% WR)**
- 99.8% settlement exits (only 2 ESL)
- Higher avg entry: 0.785
- Key: **NO side carried the profits**, not YES

### Window 4: Best single day Mar 23 (+$16.14, 91.6% WR)
- 202 trades, avg entry 0.826, avg edge 0.084
- YES: 88.1% WR, NO: 95.0% WR — both sides worked
- 100% settlement exits
- Key: **high entry prices + both sides + pure settlement**

---

## Part 6: Root Cause Diagnosis

The bot's edge comes from **statistical pricing model accuracy at high-probability markets that settle naturally**. The model works when:
1. Entry price is 70¢+ (high probability, small edge, but very high WR)
2. Exits are via settlement (not stops, not IOC exits)
3. Fill quality is good (maker, not IOC)
4. Both sides are allowed (NO is stronger than YES in live)

**What broke it:**
1. **Price filter opened to 3¢** → flooded with garbage 20-60¢ trades that lose
2. **IOC routing** → 1-2¢ adverse fills on 1-contract trades = massive PnL drag
3. **Settlement hold removed** (3h → 0h) → no longer protecting positions near settlement
4. **ESL disabled** (→1.00) → wrong-direction positions bleed to full loss
5. **Position size cut** (3→1 contracts) → less room for adverse fills, less profit per winner

The combination of (smaller positions) × (worse fill quality) × (wider price range) × (no protective exits) created a system where the statistical edge is consumed by execution costs.

---

## Part 7: Recommended Recovery Configuration

Based on what the data proves works:

```env
# Price filter: only 70¢+ entries (85%+ WR zone proven in 1,728 trades)
PRICE_FILTER_LOW=0.70
PRICE_FILTER_HIGH=0.97

# Both sides allowed — NO is MORE profitable in live
FORCE_SIDE=

# Maker-only entry (85.7% WR vs IOC 75.6%)
IOC_ENTRY_ENABLED=false

# Re-enable settlement hold (let positions ride near settlement)
EXIT_SETTLEMENT_HOLD_HOURS=3

# Moderate ESL (not disabled, not too tight)
EXIT_EMERGENCY_STOP_LOSS_PCT=0.50

# Higher edge requirement for 70¢+ entries
MIN_EDGE_STAT=0.03

# Restore per-trade sizing
FIXED_CONTRACTS=1
MAX_CONTRACTS_PER_TRADE=3

# Tighter circuit breaker
CB_MAX_DAILY_LOSS=5
```

**Expected impact based on historical data:**
- 70¢+ entries in beta2: 1,728 trades, +$34.89, 85.4% WR
- Maker-only would improve fill quality by ~1-2¢/trade
- Settlement hold at 3h would prevent premature exits near settlement
- Both sides allowed captures the NO-side edge (81.9% vs 72.9% WR)
