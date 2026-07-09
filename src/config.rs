//! System configuration constants (Kalshi-only).

/// Kalshi REST API base URL
pub const KALSHI_API_BASE: &str = "https://api.elections.kalshi.com/trade-api/v2";

/// Kalshi API rate limit delay (milliseconds between requests)
/// Kalshi limit: 20 req/sec = 50ms minimum. We use 60ms for safety margin.
pub const KALSHI_API_DELAY_MS: u64 = 60;

/// Estimate Kalshi taker fee for a single contract trade.
///
/// Kalshi charges a percentage of the "expected earnings" per contract:
///   expected_earnings = min(price, 1 - price)
///   fee = TAKER_RATE × expected_earnings
///
/// Taker rate is ~7% of expected earnings (range: $0.07–$1.75 per contract
/// depending on contract price). This gives a conservative estimate.
///
/// Fee is charged on BOTH entry and exit trades.
pub fn estimate_kalshi_fee(contracts: f64, price_cents: f64) -> f64 {
    const TAKER_RATE: f64 = 0.07;
    let price_frac = price_cents / 100.0;
    let expected_earnings = price_frac.min(1.0 - price_frac);
    let fee_per_contract = TAKER_RATE * expected_earnings;
    contracts * fee_per_contract
}

/// Estimate Kalshi maker fee for a single contract trade.
///
/// Maker fees are significantly lower than taker fees on Kalshi.
/// On most markets, maker fees are 0. On some markets, there may be
/// a small maker fee. We use a conservative estimate of ~1% of expected
/// earnings (vs 7% for taker). In practice, most markets charge 0.
///
/// This is used for dry-run/simulation fee tracking.
pub fn estimate_kalshi_maker_fee(contracts: f64, price_cents: f64) -> f64 {
    const MAKER_RATE: f64 = 0.01; // Conservative; often 0 in practice
    let price_frac = price_cents / 100.0;
    let expected_earnings = price_frac.min(1.0 - price_frac);
    let fee_per_contract = MAKER_RATE * expected_earnings;
    contracts * fee_per_contract
}

// ═══════════════════════════════════════════════════════════════════
// PAPER TRADE REALISM — Fill Simulator
// ═══════════════════════════════════════════════════════════════════
//
// Simulates real-world fill friction so paper trade P&L is realistic:
//  1. Spread penalty on entry (you pay bid+1, not mid-price)
//  2. Volume-based partial fill skip (low-volume markets may not fill)
//  3. Slippage on emergency/stop-loss exits (price moves while exiting)
//  4. Fill rate calibration: matches real 18% maker fill rate
//  5. Taker fee on forced exits (ESL, SL, edge_evaporated)
//  6. Fill delay simulation: realistic time-to-fill based on volume

/// Configuration for realistic paper trade fill simulation
#[derive(Debug, Clone)]
pub struct PaperFillConfig {
    /// Whether the fill simulator is enabled
    pub enabled: bool,
    /// Spread penalty added to entry price (cents). Simulates bid+1 aggressive pricing.
    /// Real data: bid+1 = 1¢ above mid. Set to 1 for realistic bid+1.
    pub spread_penalty_cents: f64,
    /// Volume threshold below which trades have a chance of being skipped.
    /// Markets with volume_24h >= this are always filled.
    pub volume_always_fill: u64,
    /// Skip probability for markets with very low volume (<100).
    /// 0.0 = never skip, 1.0 = always skip.
    pub low_volume_skip_prob: f64,
    /// Slippage on stop-loss exits (cents). Price worsens by this during normal SL.
    pub sl_slippage_cents: f64,
    /// Slippage on emergency stop-loss exits (cents). Worse because urgent/panicky.
    pub esl_slippage_cents: f64,
    /// Slippage on take-profit exits (cents). Usually small — less urgency.
    pub tp_slippage_cents: f64,
    /// Whether to apply taker fees on forced exits (ESL, SL, edge_evaporated).
    /// Real data shows taker rate = 7% of expected earnings.
    pub taker_fee_on_exit: bool,
    /// Base fill rate for maker orders (0.0-1.0).
    /// Real data from alpha15: 18.1% fill rate (26 filled / 144 placed).
    /// Set > 0 to simulate realistic unfilled orders.
    pub base_fill_rate: f64,
    /// Average fill time in seconds (for logging/tracking).
    /// Real data: 112s average fill time on filled orders.
    pub avg_fill_time_secs: u64,
}

impl PaperFillConfig {
    pub fn from_env() -> Self {
        Self {
            enabled: std::env::var("PAPER_FILL_SIM")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(true),
            spread_penalty_cents: std::env::var("PAPER_SPREAD_PENALTY_CENTS")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(1.0),
            volume_always_fill: std::env::var("PAPER_VOLUME_ALWAYS_FILL")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(1000),
            low_volume_skip_prob: std::env::var("PAPER_LOW_VOL_SKIP_PROB")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(0.50),
            sl_slippage_cents: std::env::var("PAPER_SL_SLIPPAGE_CENTS")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(1.0),
            esl_slippage_cents: std::env::var("PAPER_ESL_SLIPPAGE_CENTS")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(2.0),
            tp_slippage_cents: std::env::var("PAPER_TP_SLIPPAGE_CENTS")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(0.0),
            taker_fee_on_exit: std::env::var("PAPER_TAKER_FEE_ON_EXIT")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(true),
            base_fill_rate: std::env::var("PAPER_BASE_FILL_RATE")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(0.30),
            avg_fill_time_secs: std::env::var("PAPER_AVG_FILL_TIME_SECS")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(112),
        }
    }

    /// Should this entry be skipped due to low volume / fill rate simulation?
    ///
    /// Two-layer model:
    /// 1. Base fill rate: calibrated to real maker fill rate (~18-30%). 
    ///    Markets with high volume get a bonus.
    /// 2. Low-volume skip: additional penalty for very illiquid markets.
    ///
    /// Uses a hash of ticker + attempt_id so the result varies per cycle.
    pub fn should_skip_entry(&self, ticker: &str, volume_24h: u64, attempt_id: u64) -> bool {
        if !self.enabled { return false; }

        // Mix ticker hash with attempt_id (cycle number) so each attempt gets a fresh roll
        let base: u64 = ticker.bytes().enumerate()
            .fold(5381u64, |h, (i, b)| h.wrapping_mul(33).wrapping_add(b as u64).wrapping_add(i as u64));
        let hash = base.wrapping_mul(6364136223846793005).wrapping_add(attempt_id.wrapping_mul(1442695040888963407));
        let roll = (hash % 1000) as f64 / 1000.0;

        // Volume-adjusted fill probability
        // Base rate applies to all trades, then volume gives a boost
        let fill_prob = if volume_24h >= self.volume_always_fill {
            // High volume: guaranteed fill (volume_always_fill threshold)
            1.0
        } else if volume_24h < 50 {
            // Ultra-low volume: very low fill chance
            self.base_fill_rate * 0.3
        } else if volume_24h < 200 {
            // Low volume
            self.base_fill_rate * 0.6
        } else if volume_24h < 500 {
            // Medium-low volume
            self.base_fill_rate * 0.85
        } else {
            // Medium volume: base rate with mild boost up to 1.0
            let frac = (volume_24h as f64 - 500.0) / (self.volume_always_fill as f64 - 500.0);
            let boost = 1.0 + frac * ((1.0 / self.base_fill_rate) - 1.0);
            (self.base_fill_rate * boost).min(1.0)
        };

        roll >= fill_prob
    }

    /// Compute the entry price after spread penalty (in fractional 0-1 price).
    /// For YES buys: price goes UP (you pay more). For NO buys: YES ref price goes DOWN (you pay more for NO).
    pub fn adjust_entry_price(&self, market_prob: f64, side: &str) -> f64 {
        if !self.enabled { return market_prob; }
        let penalty = self.spread_penalty_cents / 100.0;
        if side == "yes" {
            (market_prob + penalty).min(0.99)
        } else {
            // Buying NO = YES price is lower → our NO cost is higher
            (market_prob - penalty).max(0.01)
        }
    }

    /// Compute slippage cost for an exit (in cents, to SUBTRACT from P&L).
    /// Returns (slippage_cents_total, label).
    pub fn exit_slippage(&self, reason: &str, contracts: i64) -> (f64, &'static str) {
        if !self.enabled { return (0.0, ""); }
        let per_contract = match reason {
            "emergency_stop_loss" => self.esl_slippage_cents,
            "stop_loss" => self.sl_slippage_cents,
            "take_profit" => self.tp_slippage_cents,
            "trailing_stop" => self.sl_slippage_cents, // similar urgency to SL
            _ => 1.0, // edge evaporated, etc.
        };
        let label = match reason {
            "emergency_stop_loss" => " [sim: ESL slippage]",
            "stop_loss" => " [sim: SL slippage]",
            "take_profit" => " [sim: TP slippage]",
            "trailing_stop" => " [sim: trailing slippage]",
            _ => " [sim: exit slippage]",
        };
        (per_contract * contracts as f64, label)
    }

    /// Estimate taker fee for a forced exit (ESL, SL, edge_evaporated, trailing).
    /// Settlement exits don't incur taker fees (no order needed).
    /// Returns fee in dollars.
    pub fn estimate_exit_taker_fee(&self, reason: &str, contracts: i64, exit_price_cents: f64) -> f64 {
        if !self.enabled || !self.taker_fee_on_exit { return 0.0; }
        // Settlement exits are free — no order placed
        if reason == "settlement" || reason == "expiry" || reason.is_empty() { return 0.0; }
        // For all active exits, assume taker because we need to get out NOW
        estimate_kalshi_fee(contracts as f64, exit_price_cents)
    }

    /// Log a summary of the paper fill config for startup banners.
    pub fn log_summary(&self) {
        if self.enabled {
            tracing::info!(
                "  Fill Sim: ON (spread={}¢, SL slip={}¢, ESL slip={}¢, fill_rate={:.0}%, taker_exit={}, vol_fill={}, avg_fill={}s)",
                self.spread_penalty_cents,
                self.sl_slippage_cents,
                self.esl_slippage_cents,
                self.base_fill_rate * 100.0,
                if self.taker_fee_on_exit { "yes" } else { "no" },
                self.volume_always_fill,
                self.avg_fill_time_secs,
            );
        }
    }
}
