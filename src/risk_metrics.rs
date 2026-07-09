//! risk_metrics.rs
//!
//! Statistical risk metrics for market filtering and portfolio management.
//!
//! Implements R-score, Z-score, Kelly criterion, and portfolio-level risk
//! controls inspired by OctagonAI's approach.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tracing::{debug, info};

// ─── Market-Level Risk Metrics ───────────────────────────────────

/// Risk assessment for a single market opportunity
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketRiskMetrics {
    /// Research probability (our estimate)
    pub research_prob: f64,
    /// Market probability (current price)
    pub market_prob: f64,
    /// Raw edge = research_prob - market_prob (positive = we think YES is underpriced)
    pub edge: f64,
    /// Absolute edge magnitude
    pub abs_edge: f64,
    /// R-score: edge reliability metric (higher = more reliable edge)
    pub r_score: f64,
    /// Z-score: statistical significance of edge
    pub z_score: f64,
    /// Kelly fraction (optimal bet sizing as fraction of bankroll)
    pub kelly_fraction: f64,
    /// Half-Kelly (conservative sizing)
    pub half_kelly: f64,
    /// Expected value per dollar risked
    pub expected_value: f64,
    /// Confidence from LLM research
    pub confidence: f64,
    /// Whether this passes all risk filters
    pub is_tradeable: bool,
    /// Reason if not tradeable
    pub rejection_reason: Option<String>,
}

/// Configuration for risk thresholds
#[derive(Debug, Clone)]
pub struct RiskConfig {
    /// Minimum absolute edge to consider (default: 5%)
    pub min_edge: f64,
    /// Minimum absolute edge for stat-model markets (default: 3%)
    /// Stat model is well-calibrated (MAE ~4%), so lower threshold is safe.
    pub min_edge_stat: f64,
    /// Minimum R-score to trade (default: 0.15)
    pub min_r_score: f64,
    /// Minimum Z-score to trade (default: 1.5)
    pub min_z_score: f64,
    /// Minimum confidence from research (default: 0.5)
    pub min_confidence: f64,
    /// Maximum Kelly fraction to use (default: 0.25)
    pub max_kelly: f64,
    /// Kelly multiplier (1.0 = full Kelly, 0.5 = half Kelly)
    pub kelly_multiplier: f64,
    /// Maximum single bet as fraction of bankroll (default: 0.05)
    pub max_bet_fraction: f64,
    /// Maximum portfolio exposure as fraction of bankroll (default: 0.40)
    pub max_portfolio_exposure: f64,
    /// Maximum number of open positions
    pub max_positions: usize,
    /// Maximum daily loss as fraction of bankroll (default: 0.10)
    pub max_daily_loss_fraction: f64,
    /// Maximum fraction of max-portfolio-exposure in one direction for a correlated asset class (default: 0.60)
    pub max_directional_concentration: f64,
    /// Maximum open positions per underlying asset (BTC, ETH, SOL, S&P, NASDAQ each separate)
    /// Prevents correlated concentration that caused the Mar 13 -$8 loss.
    pub max_positions_per_underlying: usize,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            min_edge: env_f64("MIN_EDGE", 0.05),
            min_edge_stat: env_f64("MIN_EDGE_STAT", 0.03),
            min_r_score: env_f64("MIN_R_SCORE", 0.08),
            min_z_score: env_f64("MIN_Z_SCORE", 1.4),
            min_confidence: env_f64("MIN_CONFIDENCE", 0.5),
            max_kelly: env_f64("MAX_KELLY", 0.25),
            kelly_multiplier: env_f64("KELLY_MULTIPLIER", 0.5),
            max_bet_fraction: env_f64("MAX_BET_FRACTION", 0.04),
            max_portfolio_exposure: env_f64("MAX_PORTFOLIO_EXPOSURE", 0.60),
            max_positions: std::env::var("MAX_POSITIONS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(50),
            max_daily_loss_fraction: env_f64("MAX_DAILY_LOSS_FRACTION", 0.08),
            max_directional_concentration: env_f64("MAX_DIRECTIONAL_CONCENTRATION", 0.25),
            max_positions_per_underlying: std::env::var("MAX_POSITIONS_PER_UNDERLYING")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(4),
        }
    }
}

impl RiskConfig {
    /// Conservative preset (for initial deployment / small bankroll)
    pub fn conservative() -> Self {
        Self {
            min_edge: 0.08,
            min_edge_stat: 0.05,
            min_r_score: 0.20,
            min_z_score: 2.0,
            min_confidence: 0.6,
            max_kelly: 0.15,
            kelly_multiplier: 0.33,
            max_bet_fraction: 0.03,
            max_portfolio_exposure: 0.25,
            max_positions: 10,
            max_daily_loss_fraction: 0.05,
            max_directional_concentration: 0.50,
            max_positions_per_underlying: 2,
        }
    }

    /// Aggressive preset (for proven strategies / larger bankroll)
    pub fn aggressive() -> Self {
        Self {
            min_edge: 0.04,
            min_edge_stat: 0.02,
            min_r_score: 0.10,
            min_z_score: 1.2,
            min_confidence: 0.4,
            max_kelly: 0.30,
            kelly_multiplier: 0.6,
            max_bet_fraction: 0.08,
            max_portfolio_exposure: 0.50,
            max_positions: 30,
            max_daily_loss_fraction: 0.15,
            max_directional_concentration: 0.75,
            max_positions_per_underlying: 6,
        }
    }
}

// ─── Risk Calculator ─────────────────────────────────────────────

/// Computes risk metrics for individual markets and portfolio-level checks
pub struct RiskCalculator {
    pub config: RiskConfig,
}

impl RiskCalculator {
    pub fn new(config: RiskConfig) -> Self {
        Self { config }
    }

    /// Compute all risk metrics for a market opportunity
    pub fn assess_market(
        &self,
        research_prob: f64,
        market_prob: f64,
        confidence: f64,
        volume_24h: u64,
    ) -> MarketRiskMetrics {
        let edge = research_prob - market_prob;
        let abs_edge = edge.abs();

        // R-score: reliability of edge (combines edge magnitude with confidence and volume signal)
        let r_score = compute_r_score(research_prob, market_prob, confidence, volume_24h);

        // Z-score: statistical significance
        let z_score = compute_z_score(research_prob, market_prob, confidence);

        // Kelly criterion
        let kelly = compute_kelly(research_prob, market_prob, edge);
        let half_kelly = (kelly * self.config.kelly_multiplier).clamp(0.0, self.config.max_kelly);

        // Expected value per dollar risked
        let ev = compute_expected_value(research_prob, market_prob);

        // Apply risk filters
        let (is_tradeable, rejection_reason) = self.apply_filters(
            abs_edge, r_score, z_score, confidence, half_kelly,
        );

        let metrics = MarketRiskMetrics {
            research_prob,
            market_prob,
            edge,
            abs_edge,
            r_score,
            z_score,
            kelly_fraction: kelly,
            half_kelly,
            expected_value: ev,
            confidence,
            is_tradeable,
            rejection_reason,
        };

        debug!(
            "[Risk] edge={:.1}%, r={:.3}, z={:.2}, kelly={:.1}%, EV={:.3}, tradeable={}",
            edge * 100.0, r_score, z_score, half_kelly * 100.0, ev, is_tradeable
        );

        metrics
    }

    /// Compute position size in dollars
    pub fn position_size(
        &self,
        metrics: &MarketRiskMetrics,
        bankroll: f64,
        current_exposure: f64,
    ) -> f64 {
        if !metrics.is_tradeable {
            return 0.0;
        }

        // Check portfolio-level constraint
        let remaining_exposure = (self.config.max_portfolio_exposure * bankroll) - current_exposure;
        if remaining_exposure <= 0.0 {
            return 0.0;
        }

        // Base size from Kelly
        let kelly_amount = metrics.half_kelly * bankroll;

        // Cap by max bet fraction
        let max_bet = self.config.max_bet_fraction * bankroll;

        // Cap by remaining portfolio exposure
        let size = kelly_amount.min(max_bet).min(remaining_exposure);

        // Round to nearest cent
        (size * 100.0).round() / 100.0
    }

    /// Apply all risk filters
    fn apply_filters(
        &self,
        abs_edge: f64,
        r_score: f64,
        z_score: f64,
        confidence: f64,
        half_kelly: f64,
    ) -> (bool, Option<String>) {
        if abs_edge < self.config.min_edge {
            return (false, Some(format!(
                "Edge {:.1}% < min {:.1}%",
                abs_edge * 100.0,
                self.config.min_edge * 100.0
            )));
        }

        if r_score < self.config.min_r_score {
            return (false, Some(format!(
                "R-score {:.3} < min {:.3}",
                r_score, self.config.min_r_score
            )));
        }

        if z_score < self.config.min_z_score {
            return (false, Some(format!(
                "Z-score {:.2} < min {:.2}",
                z_score, self.config.min_z_score
            )));
        }

        if confidence < self.config.min_confidence {
            return (false, Some(format!(
                "Confidence {:.0}% < min {:.0}%",
                confidence * 100.0,
                self.config.min_confidence * 100.0
            )));
        }

        if half_kelly < 0.001 {
            return (false, Some("Kelly fraction too small".to_string()));
        }

        (true, None)
    }
}

// ─── Asset Class Helper ──────────────────────────────────────────

/// Determine the asset class from a ticker for directional correlation tracking.
pub fn asset_class_from_ticker(ticker: &str) -> String {
    let t = ticker.to_uppercase();
    if t.starts_with("KXBTC") || t.starts_with("KXETH") || t.starts_with("KXSOL") {
        "Crypto".to_string()
    } else if t.starts_with("KXSPX") || t.starts_with("KXNDX") || t.starts_with("KXDOW")
        || t.starts_with("KXRUT") || t.starts_with("KXNAS") {
        "Finance".to_string()
    } else {
        "Other".to_string()
    }
}

/// Determine the specific underlying asset from a ticker.
/// More granular than asset_class — separates BTC/ETH/SOL/S&P/NASDAQ individually
/// so per-underlying position caps prevent correlated concentration.
pub fn underlying_from_ticker(ticker: &str) -> String {
    let t = ticker.to_uppercase();
    if t.starts_with("KXBTC") { return "BTC".to_string(); }
    if t.starts_with("KXETH") { return "ETH".to_string(); }
    if t.starts_with("KXSOL") { return "SOL".to_string(); }
    if t.starts_with("KXSPX") || t.starts_with("KXINX") { return "S&P".to_string(); }
    if t.starts_with("KXNDX") || t.starts_with("KXNAS") || t.starts_with("KXCOMP") { return "NASDAQ".to_string(); }
    if t.starts_with("KXDOW") { return "DOW".to_string(); }
    if t.starts_with("KXRUT") { return "RUSSELL".to_string(); }
    "Other".to_string()
}

// ─── Portfolio Risk State ────────────────────────────────────────

/// Tracks portfolio-level risk state across the trading session
pub struct PortfolioRisk {
    pub config: RiskConfig,
    /// Total current exposure (sum of all position sizes)
    pub total_exposure: f64,
    /// Number of open positions
    pub open_positions: usize,
    /// Daily realized P&L
    pub daily_pnl: f64,
    /// Event tickers of current positions (for correlation check)
    pub position_events: Vec<String>,
    /// Open position count per underlying asset (BTC, ETH, SOL, S&P, NASDAQ, etc.)
    pub positions_per_underlying: HashMap<String, usize>,
    /// Directional exposure per asset class: asset_class -> (yes_$, no_$)
    pub directional_exposure: HashMap<String, (f64, f64)>,
    /// Bankroll
    pub bankroll: f64,
}

impl PortfolioRisk {
    pub fn new(config: RiskConfig, bankroll: f64) -> Self {
        Self {
            config,
            total_exposure: 0.0,
            open_positions: 0,
            daily_pnl: 0.0,
            position_events: Vec::new(),
            positions_per_underlying: HashMap::new(),
            directional_exposure: HashMap::new(),
            bankroll,
        }
    }

    /// Check if we can take on a new position
    pub fn can_open_position(&self, event_ticker: &str) -> Result<(), String> {
        if self.open_positions >= self.config.max_positions {
            return Err(format!(
                "Max positions reached ({}/{})",
                self.open_positions, self.config.max_positions
            ));
        }

        if self.total_exposure >= self.config.max_portfolio_exposure * self.bankroll {
            return Err(format!(
                "Max portfolio exposure reached (${:.0}/${:.0})",
                self.total_exposure,
                self.config.max_portfolio_exposure * self.bankroll
            ));
        }

        let daily_loss_limit = self.config.max_daily_loss_fraction * self.bankroll;
        if self.daily_pnl < -daily_loss_limit {
            return Err(format!(
                "Daily loss limit reached (${:.0} > ${:.0})",
                -self.daily_pnl, daily_loss_limit
            ));
        }

        // Check correlation: don't over-concentrate in one event
        let same_event_count = self.position_events.iter()
            .filter(|e| *e == event_ticker)
            .count();
        if same_event_count >= 3 {
            return Err(format!(
                "Already have {} positions in event {}",
                same_event_count, event_ticker
            ));
        }

        // Check per-underlying concentration (BTC, ETH, SOL, S&P, NASDAQ individually)
        let underlying = underlying_from_ticker(event_ticker);
        if underlying != "Other" {
            let current_count = self.positions_per_underlying
                .get(&underlying)
                .copied()
                .unwrap_or(0);
            if current_count >= self.config.max_positions_per_underlying {
                return Err(format!(
                    "Per-underlying cap: already have {}/{} positions in {}",
                    current_count, self.config.max_positions_per_underlying, underlying
                ));
            }
        }

        Ok(())
    }

    /// Record a new position opened
    pub fn record_open(&mut self, amount: f64, event_ticker: &str, side: &str) {
        self.total_exposure += amount;
        self.open_positions += 1;
        self.position_events.push(event_ticker.to_string());

        // Track per-underlying count
        let underlying = underlying_from_ticker(event_ticker);
        *self.positions_per_underlying.entry(underlying).or_insert(0) += 1;

        // Track directional exposure
        let asset_class = asset_class_from_ticker(event_ticker);
        let entry = self.directional_exposure.entry(asset_class).or_insert((0.0, 0.0));
        if side == "yes" {
            entry.0 += amount;
        } else {
            entry.1 += amount;
        }

        info!(
            "[Portfolio] Opened position: ${:.2} in {} (total exposure: ${:.0}, positions: {})",
            amount, event_ticker, self.total_exposure, self.open_positions
        );
    }

    /// Record P&L from a resolved position
    pub fn record_pnl(&mut self, pnl: f64, amount: f64, event_ticker: &str, side: &str) {
        self.daily_pnl += pnl;
        self.total_exposure = (self.total_exposure - amount).max(0.0);
        self.open_positions = self.open_positions.saturating_sub(1);
        if let Some(pos) = self.position_events.iter().position(|e| e == event_ticker) {
            self.position_events.remove(pos);
        }

        // Decrement per-underlying count
        let underlying = underlying_from_ticker(event_ticker);
        if let Some(count) = self.positions_per_underlying.get_mut(&underlying) {
            *count = count.saturating_sub(1);
        }

        // Remove directional exposure
        let asset_class = asset_class_from_ticker(event_ticker);
        if let Some(entry) = self.directional_exposure.get_mut(&asset_class) {
            if side == "yes" {
                entry.0 = (entry.0 - amount).max(0.0);
            } else {
                entry.1 = (entry.1 - amount).max(0.0);
            }
        }
    }

    /// Check whether adding a new position would exceed directional concentration limits.
    /// Prevents stacking too much exposure in one direction for correlated asset classes
    /// (e.g., all NO on Crypto).
    ///
    /// Post-Test-6: also enforces a TOTAL asset-class cap (both directions combined).
    /// KXBTC NO + KXBTCD YES are correlated even though they're opposite directions,
    /// because they share the same underlying (Bitcoin).
    pub fn check_directional_limit(
        &self,
        event_ticker: &str,
        side: &str,
        amount: f64,
    ) -> Result<(), String> {
        let asset_class = asset_class_from_ticker(event_ticker);
        if asset_class == "Other" {
            return Ok(()); // no concentration check for uncorrelated categories
        }

        let max_directional = self.config.max_directional_concentration
            * self.config.max_portfolio_exposure
            * self.bankroll;

        let (yes_exp, no_exp) = self.directional_exposure
            .get(&asset_class)
            .copied()
            .unwrap_or((0.0, 0.0));

        let new_exposure = if side == "yes" {
            yes_exp + amount
        } else {
            no_exp + amount
        };

        let dir_label = side.to_uppercase();

        if new_exposure > max_directional {
            return Err(format!(
                "Directional limit: {} {} ${:.0} + ${:.0} = ${:.0} > ${:.0} cap ({:.0}%)",
                asset_class, dir_label, if side == "yes" { yes_exp } else { no_exp },
                amount, new_exposure, max_directional,
                self.config.max_directional_concentration * 100.0,
            ));
        }

        // ── Total asset-class cap: both directions combined ──
        // Even opposite-direction bets on the same asset class are correlated
        // (both lose if the model is mis-calibrated).
        // Cap total at 1.5× the per-direction limit.
        let total_class_cap = max_directional * 1.5;
        let total_class_exposure = yes_exp + no_exp + amount;
        if total_class_exposure > total_class_cap {
            return Err(format!(
                "Total {} cap: YES ${:.0} + NO ${:.0} + ${:.0} = ${:.0} > ${:.0} limit",
                asset_class, yes_exp, no_exp, amount, total_class_exposure, total_class_cap,
            ));
        }

        Ok(())
    }

    /// Summary for logging
    pub fn summary(&self) -> String {
        format!(
            "Exposure: ${:.0}/{:.0} | Positions: {}/{} | Daily P&L: ${:.2}",
            self.total_exposure,
            self.config.max_portfolio_exposure * self.bankroll,
            self.open_positions,
            self.config.max_positions,
            self.daily_pnl,
        )
    }
}

// ─── Core Statistical Functions ──────────────────────────────────

/// R-score: reliability of edge
///
/// Combines:
/// - Edge magnitude (bigger = better)
/// - Confidence (higher = more reliable)
/// - Volume signal (higher volume = more efficient market, so edge is more meaningful)
///
/// Range: 0.0 to ~1.0 (can exceed 1.0 in extreme cases)
fn compute_r_score(research_prob: f64, market_prob: f64, confidence: f64, volume_24h: u64) -> f64 {
    let abs_edge = (research_prob - market_prob).abs();

    // Volume efficiency factor: high volume = edge is more meaningful
    // Low volume = edge might just be thin market, less reliable
    let volume_factor = if volume_24h > 10000 {
        1.0
    } else if volume_24h > 1000 {
        0.8
    } else if volume_24h > 100 {
        0.5
    } else {
        0.2
    };

    // R-score formula: edge * confidence * volume_factor
    // This penalizes low-confidence edges and edges in thin markets
    abs_edge * confidence * volume_factor
}

/// Z-score: statistical significance of edge
///
/// Measures how significant our perceived edge is, accounting for
/// the inherent uncertainty of binary outcomes and our confidence.
///
/// Higher Z = more statistically significant edge
fn compute_z_score(research_prob: f64, market_prob: f64, confidence: f64) -> f64 {
    let edge = (research_prob - market_prob).abs();

    // Standard deviation of a binary outcome at market price
    let sigma = (market_prob * (1.0 - market_prob)).sqrt();
    if sigma < 0.01 {
        return 0.0; // Market near 0% or 100%, skip
    }

    // Uncertainty factor: inversely proportional to confidence
    // At confidence=1.0, uncertainty is minimal (0.1 floor)
    // At confidence=0.5, uncertainty is 0.6
    // At confidence=0.1, uncertainty is 1.0
    let uncertainty = (1.0 - confidence).max(0.1);

    edge / (sigma * uncertainty)
}

/// Kelly criterion for binary outcomes
///
/// f* = (p * b - q) / b
/// where:
///   p = our probability of winning
///   q = 1 - p
///   b = odds (payout ratio)
fn compute_kelly(research_prob: f64, market_prob: f64, edge: f64) -> f64 {
    if edge.abs() < 0.001 {
        return 0.0;
    }

    // For prediction markets: if we buy YES at market_prob
    // We pay market_prob, get 1.0 if correct
    // b = (1 - market_prob) / market_prob (net payout per unit risked)

    if edge > 0.0 {
        // Buy YES
        let p = research_prob;
        let q = 1.0 - p;
        let cost = market_prob;
        if cost <= 0.0 || cost >= 1.0 { return 0.0; }
        let b = (1.0 - cost) / cost;
        if b <= 0.0 { return 0.0; }
        let f = (p * b - q) / b;
        f.max(0.0)
    } else {
        // Buy NO
        let p = 1.0 - research_prob; // prob NO wins
        let q = research_prob;
        let cost = 1.0 - market_prob; // cost of NO
        if cost <= 0.0 || cost >= 1.0 { return 0.0; }
        let b = market_prob / cost; // (1 - cost_no) / cost_no
        if b <= 0.0 { return 0.0; }
        let f = (p * b - q) / b;
        f.max(0.0)
    }
}

/// Expected value per dollar risked
fn compute_expected_value(research_prob: f64, market_prob: f64) -> f64 {
    let edge = research_prob - market_prob;
    if edge > 0.0 {
        // Buying YES: pay market_prob, get 1.0 with prob research_prob
        if market_prob > 0.0 {
            (research_prob / market_prob) - 1.0
        } else {
            0.0
        }
    } else if edge < 0.0 {
        // Buying NO: pay (1-market_prob), get 1.0 with prob (1-research_prob)
        let no_cost = 1.0 - market_prob;
        if no_cost > 0.0 {
            ((1.0 - research_prob) / no_cost) - 1.0
        } else {
            0.0
        }
    } else {
        0.0
    }
}

/// Helper: read f64 from environment with default
fn env_f64(key: &str, default: f64) -> f64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

// ─── Tests ───────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_kelly_buy_yes() {
        // Research says 70%, market says 50%
        // b = 0.5/0.5 = 1.0
        // f = (0.7 * 1.0 - 0.3) / 1.0 = 0.4
        let f = compute_kelly(0.7, 0.5, 0.2);
        assert!((f - 0.4).abs() < 0.01, "Kelly = {}, expected ~0.4", f);
    }

    #[test]
    fn test_kelly_buy_no() {
        // Research says 30%, market says 50% -> buy NO
        // p_no = 0.7, cost_no = 0.5, b = 0.5/0.5 = 1.0
        // f = (0.7 * 1.0 - 0.3) / 1.0 = 0.4
        let f = compute_kelly(0.3, 0.5, -0.2);
        assert!((f - 0.4).abs() < 0.01, "Kelly = {}, expected ~0.4", f);
    }

    #[test]
    fn test_kelly_no_edge() {
        let f = compute_kelly(0.5, 0.5, 0.0);
        assert!(f.abs() < 0.001);
    }

    #[test]
    fn test_z_score() {
        // Large edge, high confidence -> high z-score
        let z = compute_z_score(0.8, 0.5, 0.9);
        assert!(z > 2.0, "Z-score should be high: {}", z);

        // Small edge -> low z-score
        let z2 = compute_z_score(0.52, 0.5, 0.9);
        assert!(z2 < 1.0, "Z-score should be low: {}", z2);
    }

    #[test]
    fn test_r_score() {
        // High edge + high confidence + high volume = high R-score
        let r1 = compute_r_score(0.8, 0.5, 0.9, 5000);
        assert!(r1 > 0.15, "R-score should be high: {}", r1);

        // Same edge but low confidence
        let r2 = compute_r_score(0.8, 0.5, 0.2, 5000);
        assert!(r2 < r1, "Lower confidence should give lower R: {} vs {}", r2, r1);

        // Same edge but low volume
        let r3 = compute_r_score(0.8, 0.5, 0.9, 50);
        assert!(r3 < r1, "Lower volume should give lower R: {} vs {}", r3, r1);
    }

    #[test]
    fn test_expected_value() {
        // Research 70%, market 50%
        // EV = 0.7/0.5 - 1.0 = 0.4 (40% expected profit)
        let ev = compute_expected_value(0.7, 0.5);
        assert!((ev - 0.4).abs() < 0.01, "EV = {}, expected 0.4", ev);

        // Research 30%, market 50% -> buy no
        // EV = 0.7/0.5 - 1.0 = 0.4
        let ev2 = compute_expected_value(0.3, 0.5);
        assert!((ev2 - 0.4).abs() < 0.01, "EV = {}, expected 0.4", ev2);
    }

    #[test]
    fn test_risk_filter() {
        let calc = RiskCalculator::new(RiskConfig::default());

        // Strong opportunity
        let m1 = calc.assess_market(0.8, 0.5, 0.9, 5000);
        assert!(m1.is_tradeable, "Should be tradeable: {:?}", m1.rejection_reason);
        assert!(m1.half_kelly > 0.0);

        // Weak opportunity (small edge)
        let m2 = calc.assess_market(0.52, 0.5, 0.9, 5000);
        assert!(!m2.is_tradeable, "Should NOT be tradeable");
    }

    #[test]
    fn test_position_sizing() {
        let calc = RiskCalculator::new(RiskConfig::default());
        let metrics = calc.assess_market(0.8, 0.5, 0.9, 5000);
        let size = calc.position_size(&metrics, 10000.0, 0.0);
        assert!(size > 0.0, "Size should be positive: {}", size);
        assert!(size <= 500.0, "Size should be <= 5% of bankroll: {}", size);
    }

    #[test]
    fn test_portfolio_risk() {
        let config = RiskConfig::default();
        let mut portfolio = PortfolioRisk::new(config, 10000.0);

        assert!(portfolio.can_open_position("EV1").is_ok());

        portfolio.record_open(500.0, "EV1", "no");
        assert_eq!(portfolio.open_positions, 1);
        assert_eq!(portfolio.total_exposure, 500.0);

        // Record loss
        portfolio.record_pnl(-200.0, 500.0, "EV1", "no");
        assert_eq!(portfolio.open_positions, 0);
        assert!(portfolio.daily_pnl < 0.0);
    }

    #[test]
    fn test_directional_concentration() {
        let config = RiskConfig::default();
        let mut portfolio = PortfolioRisk::new(config, 10000.0);
        // max_directional = 0.40 * 0.40 * 10000 = $1600

        // First NO crypto position — OK
        assert!(portfolio.check_directional_limit("KXBTCD-26FEB1317", "no", 500.0).is_ok());
        portfolio.record_open(500.0, "KXBTCD-26FEB1317", "no");

        // Second NO crypto — still under $1600
        assert!(portfolio.check_directional_limit("KXETHD-26FEB1317", "no", 500.0).is_ok());
        portfolio.record_open(500.0, "KXETHD-26FEB1317", "no");

        // Third NO crypto — $1500 total, still under $1600
        assert!(portfolio.check_directional_limit("KXBTCD-26FEB1117", "no", 500.0).is_ok());
        portfolio.record_open(500.0, "KXBTCD-26FEB1117", "no");

        // Fourth NO crypto — $2000 would exceed $1600 cap
        assert!(portfolio.check_directional_limit("KXETHD-26FEB1117", "no", 500.0).is_err());

        // YES crypto is separate direction — still OK
        assert!(portfolio.check_directional_limit("KXBTCD-26FEB1117", "yes", 500.0).is_ok());

        // Non-crypto "Other" is uncapped
        assert!(portfolio.check_directional_limit("KXPGATOUR-ATPBP26", "no", 5000.0).is_ok());
    }
}
