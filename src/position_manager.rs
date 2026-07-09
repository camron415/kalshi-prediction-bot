//! position_manager.rs
//!
//! Full position lifecycle management:
//! 1. Settlement detection — check if held markets have settled, record real P&L
//! 2. Live price monitoring — track current price vs entry price
//! 3. Take-profit — sell if unrealized gain exceeds threshold
//! 4. Stop-loss — sell if unrealized loss exceeds threshold
//! 5. Trailing stop — lock in gains as price moves favorably
//! 6. Startup reconciliation — sync tracked positions with Kalshi account

use crate::kalshi::KalshiApiClient;
use crate::order_manager::OrderManager;
use crate::position_tracker::{ArbPosition, PositionTracker};
use crate::risk_metrics::PortfolioRisk;
use anyhow::Result;
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

// ─── Configuration ───────────────────────────────────────────────

/// Exit strategy configuration, loaded from environment
#[derive(Debug, Clone)]
pub struct ExitConfig {
    /// Take profit when unrealized gain exceeds this fraction of max potential gain
    /// e.g. 0.50 = sell when you've captured 50% of the max possible win
    pub take_profit_pct: f64,
    /// Stop loss when unrealized loss exceeds this fraction of position cost
    /// e.g. 0.30 = sell if position has lost 30% of what you paid
    pub stop_loss_pct: f64,
    /// HARD emergency stop loss — absolute max loss allowed on any position.
    /// Bypasses min_hold_secs. e.g. 0.25 = emergency exit if loss >= 25%.
    pub emergency_stop_loss_pct: f64,
    /// Trailing stop: lock in gains after price moves this far in your favor
    /// e.g. 0.20 = once up 20%+, if it drops back by trailing_drop_pct, sell
    pub trailing_activate_pct: f64,
    /// How far from the high-water mark before trailing stop triggers
    pub trailing_drop_pct: f64,
    /// Minimum position age in seconds before exits are considered
    /// (prevents immediate flip-flop)
    pub min_hold_secs: u64,
    /// Whether exit logic is enabled (can disable for pure hold-to-settlement)
    pub enabled: bool,
    /// Granular exit type toggles — only checked when `enabled` is true
    pub stop_loss_enabled: bool,
    pub take_profit_enabled: bool,
    pub trailing_stop_enabled: bool,
    /// Whether edge-evaporation exits are enabled (model recalculation triggers early exit)
    pub edge_evaporation_enabled: bool,
    /// Entry cost per contract above which tighter stop-loss applies (dollars).
    /// e.g. 0.70 = if you paid ≥70¢/contract, use high_cost_stop_loss_pct instead.
    /// This prevents large absolute losses on expensive entries where downside >> upside.
    pub high_cost_entry_threshold: f64,
    /// Tighter stop-loss percentage for high-cost entries.
    /// e.g. 0.10 = exit if position drops 10% when entry was ≥ threshold.
    pub high_cost_stop_loss_pct: f64,
    /// Rec 2: Distance-based SL scaling — distance threshold for widened SL
    pub sl_widen_distance: f64,
    /// Rec 2: Widened SL percentage when position is sl_widen_distance from strike
    pub sl_widen_pct: f64,
    /// Rec 2: Distance threshold for "very far" widest SL
    pub sl_very_far_distance: f64,
    /// Rec 2: Widest SL percentage when position is very far from strike
    pub sl_very_far_pct: f64,
    /// Rec 3: Distance threshold at which SL is disabled entirely (hold to settlement)
    pub hold_to_settlement_distance: f64,
    /// Minimum tick room: guarantee at least this many cents of room before SL/TP/trailing trigger.
    /// Widens percentage thresholds for cheap entries. Set to 0 to disable (for scaling up contracts).
    pub min_tick_room: f64,
    /// Settlement hold: when more than this many hours from settlement, disable TP and trailing.
    /// Only emergency SL and regular SL remain active. Prevents shaking out directionally-correct
    /// positions that would profit massively at settlement. Set to 0 to disable.
    pub settlement_hold_hours: f64,
    /// When true, skip maker sell attempts for exits and go straight to IOC taker.
    /// Eliminates the "post only cross" failure chain that adds latency and fee drag.
    pub ioc_exits: bool,
    /// Parking: minimum "our side" price to park a winning position (frees slot).
    /// e.g. 0.85 = park when our side is ≥ 85¢.
    pub park_min_price: f64,
    /// Parking: only park if within this many hours of settlement.
    /// Prevents parking positions that are hours away and could still reverse.
    pub park_max_hours: f64,
    /// Beta 3: simple cent-based stop loss. When enabled, replaces ALL other
    /// exit logic (TP, trailing, tiered SL) with a single rule: exit at -N cents.
    /// ESL remains as a catastrophic backstop. Default: OFF (Beta 2 unchanged).
    pub beta3_enabled: bool,
    /// Beta 3: stop loss threshold in cents. Exit when price drops this many
    /// cents from entry cost. Default: 15.
    pub beta3_sl_cents: i64,
}

impl ExitConfig {
    pub fn from_env() -> Self {
        let enabled = std::env::var("EXIT_ENABLED")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(true);
        Self {
            take_profit_pct: env_f64("EXIT_TAKE_PROFIT_PCT", 0.18),
            stop_loss_pct: env_f64("EXIT_STOP_LOSS_PCT", 0.15),
            emergency_stop_loss_pct: env_f64("EXIT_EMERGENCY_STOP_LOSS_PCT", 0.25),
            trailing_activate_pct: env_f64("EXIT_TRAILING_ACTIVATE_PCT", 0.08),
            trailing_drop_pct: env_f64("EXIT_TRAILING_DROP_PCT", 0.10),
            min_hold_secs: env_u64("EXIT_MIN_HOLD_SECS", 300),
            enabled,
            // Granular toggles default to ON when master switch ON
            stop_loss_enabled: std::env::var("EXIT_STOP_LOSS_ENABLED")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(true),
            take_profit_enabled: std::env::var("EXIT_TAKE_PROFIT_ENABLED")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(true),
            trailing_stop_enabled: std::env::var("EXIT_TRAILING_ENABLED")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(true),
            edge_evaporation_enabled: std::env::var("EXIT_EDGE_EVAPORATION_ENABLED")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(false),  // OFF by default — no shadow data to validate
            high_cost_entry_threshold: env_f64("EXIT_HIGH_COST_THRESHOLD", 0.70),
            high_cost_stop_loss_pct: env_f64("EXIT_HIGH_COST_STOP_LOSS_PCT", 0.10),
            // Rec 2: Distance-based SL scaling
            sl_widen_distance: env_f64("EXIT_SL_WIDEN_DISTANCE", 0.03),   // 3%
            sl_widen_pct: env_f64("EXIT_SL_WIDEN_PCT", 0.25),             // 25% SL
            sl_very_far_distance: env_f64("EXIT_SL_VERY_FAR_DISTANCE", 0.05), // 5%
            sl_very_far_pct: env_f64("EXIT_SL_VERY_FAR_PCT", 0.35),       // 35% SL
            // Rec 3: Hold-to-settlement for very safe positions
            hold_to_settlement_distance: env_f64("EXIT_HOLD_TO_SETTLEMENT_DISTANCE", 0.04), // 4%
            // Tick room floor: widen SL/TP/trailing for cheap entries so they aren't 1-2 ticks from exit.
            // Set EXIT_MIN_TICK_ROOM=0 to disable when scaling to larger contract sizes.
            min_tick_room: env_f64("EXIT_MIN_TICK_ROOM", 5.0), // 5 cents minimum room
            // Settlement hold: disable TP/trailing when far from settlement to let winners ride.
            settlement_hold_hours: env_f64("EXIT_SETTLEMENT_HOLD_HOURS", 3.0),
            // Settlement hold override: no longer used — trailing handles gain protection.
            // (kept as dead comment for reference)
            // IOC-first exits: skip maker sell (100% failure rate at alpha scale) to avoid "post only cross" latency.
            ioc_exits: std::env::var("EXIT_IOC_EXITS")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(true),
            // Parking: ride-to-settlement for nearly-won positions, freeing slots.
            park_min_price: env_f64("EXIT_PARK_MIN_PRICE", 0.85),  // our side >= 85¢
            park_max_hours: env_f64("EXIT_PARK_MAX_HOURS", 6.0),   // within 6h of settlement
            // Beta 3: cent-based SL that replaces all other exit logic.
            // Set BETA3_ENABLED=1 to activate. Default OFF = Beta 2 unchanged.
            beta3_enabled: std::env::var("BETA3_ENABLED")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(false),
            beta3_sl_cents: std::env::var("BETA3_SL_CENTS")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(15),
        }
    }

    /// Widen a percentage threshold so it requires at least `min_tick_room` cents of movement.
    /// For cheap entries (e.g. 17¢), 15% SL = 2.5¢ ≈ 3 ticks — too tight.
    /// This ensures at least N ticks of room. Returns the (possibly widened) percentage.
    /// Set EXIT_MIN_TICK_ROOM=0 to disable (revert for scaling).
    pub fn ensure_min_ticks(&self, pct: f64, entry_cost_cents: f64) -> f64 {
        if self.min_tick_room <= 0.0 || entry_cost_cents <= 0.0 {
            return pct;
        }
        // min_pct = min_tick_room / entry_cost_cents  (e.g. 5/17 = 29.4%)
        let min_pct = self.min_tick_room / entry_cost_cents;
        pct.max(min_pct)
    }

    /// Check if a market is eligible for Beta 3 (cent-based SL only).
    /// Beta 3 only applies to hourly and 15-min markets where settlement is
    /// near enough that winners rarely reverse >15c. Daily/weekly markets
    /// have avg hold times of 14-20h and 20% of winners dip >15c before
    /// recovering — a flat 15c SL would kill those winners.
    pub fn is_beta3_eligible(&self, ticker: &str) -> bool {
        if !self.beta3_enabled {
            return false;
        }
        // 15-minute markets
        if ticker.contains("15M") {
            return true;
        }
        // Weather → daily, not eligible
        if ticker.starts_with("KXHIGH") || ticker.starts_with("KXLOW") {
            return false;
        }
        let parts: Vec<&str> = ticker.split('-').collect();
        if parts.len() < 2 {
            return false; // unknown → treat as daily, not eligible
        }
        let event = parts[1];
        // Index/finance Hxxxx format: H1600 = daily close, others = hourly
        if let Some(h_pos) = event.rfind('H') {
            let after_h = &event[h_pos + 1..];
            if after_h.len() == 4 && after_h.chars().all(|c| c.is_ascii_digit()) {
                return after_h != "1600"; // H1600 = daily, others = hourly
            }
        }
        // Crypto: month-based format, hour 17 = weekly/daily, others = hourly
        let months = ["JAN","FEB","MAR","APR","MAY","JUN",
                      "JUL","AUG","SEP","OCT","NOV","DEC"];
        for m in &months {
            if let Some(mpos) = event.find(m) {
                let rest = &event[mpos + 3..];
                if rest.len() >= 4 {
                    if let Ok(sh) = rest[2..4].parse::<u32>() {
                        return sh != 17; // hour 17 = daily/weekly, others = hourly
                    }
                }
            }
        }
        false // unknown → not eligible
    }

    /// Returns the effective stop-loss percentage for a given entry cost and strike distance.
    /// Priority (highest to lowest):
    ///   1. Very far from strike (>= sl_very_far_distance) -> widest SL
    ///   2. Far from strike (>= sl_widen_distance) -> wider SL
    ///   3. High-cost entries (>= threshold) -> tighter SL
    ///   4. Default SL
    /// Then applies min_tick_room floor to guarantee enough ticks of room.
    pub fn effective_stop_loss_pct(&self, entry_cost_per_contract: f64, strike_distance: f64) -> f64 {
        let base_pct = if strike_distance >= self.sl_very_far_distance {
            self.sl_very_far_pct  // 35% — very far from strike, very safe
        } else if strike_distance >= self.sl_widen_distance {
            self.sl_widen_pct  // 25% — far from strike, wider SL
        } else if entry_cost_per_contract >= self.high_cost_entry_threshold {
            self.high_cost_stop_loss_pct
        } else {
            self.stop_loss_pct
        };
        // Apply tick floor: entry_cost is in dollars, convert to cents
        self.ensure_min_ticks(base_pct, entry_cost_per_contract * 100.0)
    }

    /// Compute the absolute stop-loss floor price (cents) based on entry price tier.
    /// Returns None for entries outside 50-89c (90c+ = exempt, <50c = use legacy SL).
    ///
    /// Cross-validated 10c tier analysis (train +$9.85 → test +$8.94):
    ///   50-59c → 10c floor (absolute — catches only true collapses, same as 60-69c)
    ///   60-69c → 10c floor (absolute — catches only true collapses)
    ///   70-79c → 15c floor (absolute)
    ///   80-89c → 50% SL   (wide — expensive entries need room)
    ///   90-97c → None      (hold to settlement, only ESL active)
    pub fn tiered_sl_floor_cents(&self, entry_cost_cents: i64) -> Option<i64> {
        match entry_cost_cents {
            50..=59 => Some(10), // absolute 10c floor (same as 60-69c)
            60..=69 => Some(10), // absolute 10c floor
            70..=79 => Some(15), // absolute 15c floor
            80..=89 => {
                // 50% loss from entry → floor = entry * 0.50
                Some(((entry_cost_cents as f64) * 0.50).floor() as i64)
            }
            _ => None, // 90c+ exempt; <50c shouldn't reach here (entry filter)
        }
    }
}

/// Calculate hours remaining until market settlement.
/// Returns None if close_time / expected_expiration_time is missing or unparseable.
/// Negative values mean the market has already passed close time.
fn hours_to_settlement(status: &MarketStatus) -> Option<f64> {
    let close_str = status.close_time.as_deref()
        .or(status.expected_expiration_time.as_deref())?;
    let close_time = chrono::DateTime::parse_from_rfc3339(close_str).ok()?;
    let now = chrono::Utc::now();
    let remaining = close_time.signed_duration_since(now);
    Some(remaining.num_minutes() as f64 / 60.0)
}

fn env_f64(key: &str, default: f64) -> f64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

// ─── Exit Action ─────────────────────────────────────────────────

/// Pre-filled IOC sell result from the WS monitor's fast-exit path.
/// When present, `apply_exit_actions` skips the sell and does bookkeeping only.
#[derive(Debug, Clone)]
pub struct WsFastExitFill {
    pub filled_count: i64,
    pub sell_revenue_cents: i64,
    pub fees_cents: i64,
}

/// An action the position manager wants the main loop to execute
#[derive(Debug, Clone)]
pub struct ExitAction {
    pub ticker: String,
    pub side: String,           // "yes" or "no" — the side we're SELLING
    pub contracts: i64,
    pub price_cents: i64,       // limit price for IOC sell
    pub reason: ExitReason,
    pub unrealized_pnl_cents: i64,
    /// If set, the WS monitor already fired the IOC sell — skip the sell, do bookkeeping only.
    pub ws_fill: Option<WsFastExitFill>,
    /// When exit logic decided to exit (RFC 3339). Empty if not captured.
    #[allow(dead_code)]
    pub exit_signal_at: String,
    /// WS tick count from position snapshot (for ledger)
    pub ws_tick_count: u32,
    /// MAE from tick-level tracking (cents, positive = drawdown)
    pub ws_mae_cents: i64,
    /// MFE from tick-level tracking (cents, positive = profit)
    pub ws_mfe_cents: i64,
}

impl ExitAction {
    /// Extract the event ticker from the market ticker.
    /// e.g. "KXBTCD-26FEB2017-T70749.99" → "KXBTCD-26FEB2017"
    pub fn event_ticker(&self) -> String {
        let parts: Vec<&str> = self.ticker.rsplitn(2, '-').collect();
        if parts.len() == 2 { parts[1].to_string() } else { self.ticker.clone() }
    }
}

#[derive(Debug, Clone)]
pub enum ExitReason {
    Settlement { result: String, pnl_cents: i64 },
    TakeProfit { gain_pct: f64 },
    StopLoss { loss_pct: f64 },
    EmergencyStopLoss { loss_pct: f64 },
    TrailingStop { high_water: f64, current: f64 },
    EdgeEvaporated { entry_edge: f64, current_edge: f64 },
    MaxValue { price_cents: i64 },
    /// Position parked — nearly-won, riding to settlement, slot freed for new trades.
    Parked { our_price_cents: i64 },
    /// Position unparked — price dropped below park threshold, returning to open for active monitoring.
    Unparked { our_price_cents: i64 },
    /// METAR observation threat — live weather data shows temperature breaching/approaching bracket.
    /// Alpha 11: triggers early exit to protect against observation surprises.
    ObservationThreat { description: String, severity: u8 },
    /// Tiered absolute price floor SL — cross-validated 10c entry buckets.
    /// Triggers when our-side price drops to or below the computed floor.
    PriceFloorStopLoss { floor_cents: i64, entry_cents: i64 },
    /// Beta 3: simple cent-based stop loss. Fires when price drops N cents from entry.
    /// Bypasses min_hold_secs, uses fast IOC execution.
    Beta3StopLoss { entry_cents: i64, drop_cents: i64 },
}

impl std::fmt::Display for ExitReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExitReason::Settlement { result, pnl_cents } => {
                write!(f, "SETTLED {} (P&L: {}¢)", result.to_uppercase(), pnl_cents)
            }
            ExitReason::TakeProfit { gain_pct } => {
                write!(f, "TAKE PROFIT ({:.1}% gain)", gain_pct * 100.0)
            }
            ExitReason::StopLoss { loss_pct } => {
                write!(f, "STOP LOSS ({:.1}% loss)", loss_pct * 100.0)
            }
            ExitReason::EmergencyStopLoss { loss_pct } => {
                write!(f, "EMERGENCY STOP LOSS ({:.1}% loss — hard cap)", loss_pct * 100.0)
            }
            ExitReason::TrailingStop { high_water, current } => {
                write!(f, "TRAILING STOP (high={:.0}¢, now={:.0}¢)", high_water * 100.0, current * 100.0)
            }
            ExitReason::EdgeEvaporated { entry_edge, current_edge } => {
                write!(f, "EDGE EVAPORATED (entry={:.1}% → now={:.1}%)", entry_edge * 100.0, current_edge * 100.0)
            }
            ExitReason::MaxValue { price_cents } => {
                write!(f, "MAX VALUE ({}¢ — simulated settlement)", price_cents)
            }
            ExitReason::Parked { our_price_cents } => {
                write!(f, "PARKED ({}¢ — riding to settlement, slot freed)", our_price_cents)
            }
            ExitReason::Unparked { our_price_cents } => {
                write!(f, "UNPARKED ({}¢ — returned to open for active monitoring)", our_price_cents)
            }
            ExitReason::ObservationThreat { description, severity } => {
                write!(f, "OBSERVATION THREAT [sev={}]: {}", severity, description)
            }
            ExitReason::PriceFloorStopLoss { floor_cents, entry_cents } => {
                write!(f, "PRICE FLOOR SL (floor={}¢, entry={}¢)", floor_cents, entry_cents)
            }
            ExitReason::Beta3StopLoss { entry_cents, drop_cents } => {
                write!(f, "BETA3 SL (entry={}¢, drop={}¢)", entry_cents, drop_cents)
            }
        }
    }
}

// ─── Market Status (from Kalshi API) ─────────────────────────────

#[derive(Debug, Deserialize)]
pub struct MarketStatusResponse {
    pub market: MarketStatus,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct MarketStatus {
    pub ticker: String,
    #[serde(default)]
    pub status: String,         // "open", "closed", "settled", "finalized"
    #[serde(default)]
    pub result: Option<String>, // "yes", "no", or null
    #[serde(default)]
    pub last_price: Option<i64>,
    #[serde(default)]
    pub yes_bid: Option<i64>,
    #[serde(default)]
    pub yes_ask: Option<i64>,
    // ── New dollar-string fields from Kalshi API v2 ──
    #[serde(default)]
    pub last_price_dollars: Option<String>,
    #[serde(default)]
    pub yes_bid_dollars: Option<String>,
    #[serde(default)]
    pub yes_ask_dollars: Option<String>,
    #[serde(default)]
    pub close_time: Option<String>,
    #[serde(default)]
    pub expected_expiration_time: Option<String>,
}

impl MarketStatus {
    /// Convert new dollar-string fields to legacy cent-based integers.
    pub fn normalize_prices(&mut self) {
        fn dollars_to_cents(s: &str) -> Option<i64> {
            s.parse::<f64>().ok().map(|v| (v * 100.0).round() as i64)
        }
        if self.last_price.is_none() {
            if let Some(ref s) = self.last_price_dollars {
                self.last_price = dollars_to_cents(s);
            }
        }
        if self.yes_bid.is_none() {
            if let Some(ref s) = self.yes_bid_dollars {
                self.yes_bid = dollars_to_cents(s);
            }
        }
        if self.yes_ask.is_none() {
            if let Some(ref s) = self.yes_ask_dollars {
                self.yes_ask = dollars_to_cents(s);
            }
        }
    }
}

// ─── Position Manager ────────────────────────────────────────────

/// Manages the full lifecycle of open positions
pub struct PositionManager {
    pub config: ExitConfig,
    /// High-water marks for trailing stops: ticker -> highest favorable price seen
    high_water: std::collections::HashMap<String, f64>,
    /// Cached close/settlement times: ticker -> RFC 3339 close_time
    /// Populated when check_positions fetches market status. Used by main loop
    /// to enforce settlement hold on WS exit signals.
    close_times: std::collections::HashMap<String, String>,
}

impl PositionManager {
    pub fn new(config: ExitConfig) -> Self {
        Self {
            config,
            high_water: std::collections::HashMap::new(),
            close_times: std::collections::HashMap::new(),
        }
    }

    /// Get cached close_time for a ticker (if fetched in a previous cycle).
    pub fn cached_close_time(&self, ticker: &str) -> Option<&str> {
        self.close_times.get(ticker).map(|s| s.as_str())
    }

    /// Main entry point: check all open positions and return any exit actions needed.
    /// Called once per cycle from the main loop.
    pub async fn check_positions(
        &mut self,
        tracker: &PositionTracker,
        kalshi: &KalshiApiClient,
        weather: &crate::weather::WeatherFetcher,
        dry_run: bool,
    ) -> Vec<ExitAction> {
        let open = tracker.open_positions();
        let parked = tracker.parked_positions();
        if open.is_empty() && parked.is_empty() {
            return Vec::new();
        }

        if !open.is_empty() {
            debug!("[PosMgr] Checking {} open positions", open.len());
        }
        if !parked.is_empty() {
            debug!("[PosMgr] Monitoring {} parked positions", parked.len());
        }
        let mut actions = Vec::new();

        // Pre-fetch portfolio positions for parked fallback (only when we have parked positions).
        // If fetch_market_status fails (market removed from API after settlement), we use
        // the portfolio to detect that the position has settled and been removed.
        let portfolio_fallback = if !parked.is_empty() {
            match kalshi.get_portfolio_positions().await {
                Ok(positions) => {
                    let map: std::collections::HashMap<String, i32> = positions.iter()
                        .map(|p| (p.ticker.clone(), p.position))
                        .collect();
                    Some(map)
                }
                Err(e) => {
                    debug!("[PosMgr] Could not pre-fetch portfolio for parked fallback: {}", e);
                    None
                }
            }
        } else {
            None
        };

        // ── Check PARKED positions: settlement, time-expired, or price drop ──
        for position in &parked {
            let ticker = &position.market_id;
            let status = match self.fetch_market_status(kalshi, ticker).await {
                Ok(s) => s,
                Err(e) => {
                    warn!("[PosMgr] Failed to fetch status for parked {}: {}", ticker, e);

                    // Fallback: if market API is gone (likely settled & removed),
                    // check portfolio to confirm position has been settled.
                    if let Some(ref portfolio) = portfolio_fallback {
                        let still_held = portfolio.get(ticker).map(|&pos| pos != 0).unwrap_or(false);
                        if !still_held {
                            // Position gone from Kalshi portfolio → market settled.
                            // Parked positions were parked at ≥80¢ on our side, so
                            // overwhelmingly likely our side won. Infer result.
                            if let Some((side, _contracts, _entry_price)) = self.dominant_side(position) {
                                let yes_won = side == "yes";
                                let payout_cents = if yes_won {
                                    (position.kalshi_yes.contracts * 100.0) as i64
                                } else {
                                    (position.kalshi_no.contracts * 100.0) as i64
                                };
                                let cost_cents = (position.total_cost() * 100.0) as i64;
                                let pnl_cents = payout_cents - cost_cents;
                                info!(
                                    "[PosMgr] 🎯 PARKED SETTLEMENT (portfolio fallback): {} → {} won | P&L={}¢ (market API gone, position cleared from portfolio)",
                                    ticker, side.to_uppercase(), pnl_cents,
                                );
                                actions.push(ExitAction {
                                    ticker: position.market_id.clone(),
                                    side: side.to_string(),
                                    contracts: 0,
                                    price_cents: 0,
                                    reason: ExitReason::Settlement {
                                        result: side.to_string(),
                                        pnl_cents,
                                    },
                                    unrealized_pnl_cents: pnl_cents,
                                    ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
                                });
                                continue;
                            }
                        }
                    }
                    continue;
                }
            };

            // Check if market has settled
            if let Some(action) = self.check_settlement(position, &status) {
                actions.push(action);
                continue;
            }
            // Check if close_time has passed
            if let Some(action) = self.check_time_expired(position, &status) {
                actions.push(action);
                continue;
            }

            // Check if our side has dropped below entry cost → return to open for active monitoring
            let current_price = self.extract_current_price(&status);
            if current_price > 0.0 && current_price < 1.0 {
                if let Some((side, contracts, _entry)) = self.dominant_side(position) {
                    let our_price = if side == "no" { 1.0 - current_price } else { current_price };
                    let our_cents = (our_price * 100.0).round() as i64;
                    let entry_cost = if side == "yes" {
                        position.kalshi_yes.avg_price
                    } else {
                        position.kalshi_no.avg_price
                    };
                    // Hysteresis: only unpark when price drops 5¢ below park threshold.
                    // Prevents park/unpark thrashing when price oscillates near threshold.
                    // e.g. park threshold=80¢ → price at 82¢ parks (≥80), drops to 76¢
                    // stays parked (76 ≥ 75), drops to 74¢ → unparks (74 < 75).
                    // Uses park_min_price (not entry_cost) so low-entry positions
                    // (e.g. 52¢ entry) properly unpark at 75¢ instead of 47¢.
                    let unpark_threshold = self.config.park_min_price - 0.05; // 5¢ hysteresis below park threshold
                    if our_price < unpark_threshold {
                        // Price dropped below park threshold — return to open for active monitoring
                        let pnl_cents = ((our_price - entry_cost) * contracts * 100.0) as i64;
                        warn!(
                            "[PosMgr] 📤 UNPARK: {} | {} now {}¢ < unpark threshold {}¢ (park {}¢ - 5¢) — returning to open",
                            ticker, side, our_cents,
                            (unpark_threshold * 100.0) as i64,
                            (self.config.park_min_price * 100.0) as i64,
                        );
                        actions.push(ExitAction {
                            ticker: position.market_id.clone(),
                            side: side.to_string(),
                            contracts: contracts as i64,
                            price_cents: our_cents,
                            reason: ExitReason::Unparked { our_price_cents: our_cents },
                            unrealized_pnl_cents: pnl_cents,
                            ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
                        });
                    } else {
                        debug!(
                            "[PosMgr] 🅿️ {} parked OK | {} @{}¢ ≥ unpark threshold {}¢",
                            ticker, side, our_cents, (unpark_threshold * 100.0) as i64,
                        );
                    }
                }
            }
        }

        // ── Check OPEN positions: normal exit logic + parking ──
        for position in &open {
            let ticker = &position.market_id;

            // Fetch current market status from Kalshi
            let status = match self.fetch_market_status(kalshi, ticker).await {
                Ok(s) => s,
                Err(e) => {
                    warn!("[PosMgr] Failed to fetch status for {}: {}", ticker, e);
                    continue;
                }
            };

            // Cache close_time for WS monitor settlement hold
            if let Some(ct) = status.close_time.as_deref().or(status.expected_expiration_time.as_deref()) {
                self.close_times.insert(ticker.to_string(), ct.to_string());
            }

            // 1. Check settlement
            if let Some(action) = self.check_settlement(position, &status) {
                actions.push(action);
                continue; // settled = no other action needed
            }

            // 1b. Check if market close_time has passed (Kalshi API lagging)
            //     Frees up position slots even before Kalshi finalizes settlement.
            if let Some(action) = self.check_time_expired(position, &status) {
                actions.push(action);
                continue;
            }

            // Skip early exit checks if disabled
            if !self.config.enabled {
                continue;
            }

            // Need a current price to evaluate exits
            let current_price = self.extract_current_price(&status);
            if current_price <= 0.0 || current_price >= 1.0 {
                warn!("[PosMgr] Skipping exit check for {} — price {:.4} is invalid/empty", ticker, current_price);
                continue; // invalid / empty-book price — don't trigger false exits
            }

            // (MaxValue early exit removed — let positions ride to actual settlement)

            if let Some((side, contracts, _entry)) = self.dominant_side(position) {
                let our_price = if side == "no" {
                    1.0 - current_price  // NO price
                } else {
                    current_price         // YES price
                };

                // PARKING CHECK: position is winning (our side ≥ threshold) and close
                // enough to settlement. Park it to free up a position slot for new trades.
                // Parked positions are monitored above — sold if price drops below threshold.
                if self.config.park_min_price > 0.0 && our_price >= self.config.park_min_price {
                    let should_park = match hours_to_settlement(&status) {
                        Some(h) if h <= self.config.park_max_hours && h > 0.0 => true,
                        _ => false,
                    };
                    if should_park {
                        // TP takes priority over parking — lock in gains instead of
                        // riding to settlement where the event can flip against us.
                        if self.config.take_profit_enabled {
                            if let Some(action) = self.check_take_profit(position, current_price, dry_run) {
                                info!(
                                    "[PosMgr] TP beats PARK: {} | TP fired at park-eligible price — taking profit instead of parking",
                                    position.market_id,
                                );
                                actions.push(action);
                                continue;
                            }
                        }

                        let our_cents = (our_price * 100.0).round() as i64;
                        info!(
                            "[PosMgr] 🅿️ PARKING: {} | {} @{}¢ ≥ {}¢ threshold — riding to settlement, slot freed",
                            position.market_id, side, our_cents,
                            (self.config.park_min_price * 100.0) as i64,
                        );
                        actions.push(ExitAction {
                            ticker: position.market_id.clone(),
                            side: side.to_string(),
                            contracts: contracts as i64,
                            price_cents: our_cents,
                            reason: ExitReason::Parked { our_price_cents: our_cents },
                            unrealized_pnl_cents: 0,
                            ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0, // not exiting, just parking
                        });
                        continue;
                    }
                }
            }

            // Skip if price is exactly 0 or 1 (no meaningful exit possible)
            if current_price <= 0.0 || current_price >= 1.0 {
                continue;
            }

            // 2. EMERGENCY STOP LOSS — bypasses min_hold_secs, hard cap at 25%
            //    Prevents catastrophic gap losses on young positions
            if let Some(action) = self.check_emergency_stop_loss(position, current_price, dry_run) {
                actions.push(action);
                continue;
            }

            // Skip remaining exit checks if position too young
            if !self.is_old_enough(position) {
                continue;
            }

            // ── Beta 3: ride to settlement (hourly/15min only) ────
            // When Beta 3 is active for this market, all exits except ESL
            // (above) and Beta3 SL (handled tick-by-tick in ws_monitor)
            // are disabled. Daily/weekly use normal Beta 2 exits.
            if self.config.is_beta3_eligible(&position.market_id) {
                debug!(
                    "[PosMgr] BETA3 HOLD: {} — skipping TP/SL/trailing (WS monitor handles Beta3 SL)",
                    position.market_id,
                );
                continue;
            }

            // ── Weather category: ride to settlement ─────────────────
            // Weather markets have a unique advantage: ensemble forecast accuracy
            // converges as settlement approaches (unlike crypto which stays volatile).
            // Disabling TP/SL/trailing lets us capture full convergence value.
            // Emergency SL above still protects against catastrophic errors.
            // Parking (above) still fires if weather pos hits 85¢+ near settlement.
            //
            // Alpha 11: Weather-specific TP at 93¢ — lock in gains when our side
            // has converged to near-certainty. At 93¢+ the remaining 7¢ upside
            // (~7.5%) isn't worth the tail risk of an observation surprise.
            // This would have saved the NYC snow trade (95¢ → crashed to 20¢).
            let is_weather = position.category == "Weather";
            if is_weather {
                // ── Alpha 11: METAR observation-triggered exit ──────────
                // Check live METAR observations for temperature threats.
                // If observations show the actual temp is breaching or
                // approaching our bracket, exit early before settlement crash.
                let city_code = crate::weather::identify_weather_market(
                    &position.market_id,
                    &position.description,
                );
                if let Some(city_code) = city_code {
                    let observations = weather.fetch_metar(city_code).await;
                    if !observations.is_empty() {
                        // Parse bracket from position question/ticker
                        let bracket = crate::weather::parse_weather_bracket(&position.description);
                        if let Some((bl, bh)) = bracket {
                            // Determine if our bet is that temp IS in bracket (YES) or NOT in bracket (NO)
                            let our_side_is_in_bracket = if let Some((side, _, _)) = self.dominant_side(position) {
                                // If we bought YES on this market: we bet temp IS in this bracket
                                // If we bought NO: we bet temp is NOT in this bracket
                                side == "yes"
                            } else {
                                false
                            };

                            if let Some((threat_desc, severity)) = weather.check_metar_threat(
                                &observations, bl, bh, our_side_is_in_bracket,
                            ) {
                                // Severity >= 2: exit on proximity or breach
                                // Severity 1 (trend only): log warning but don't exit yet
                                if severity >= 2 {
                                    if let Some((side, contracts, entry_price)) = self.dominant_side(position) {
                                        let our_price = if side == "no" { 1.0 - current_price } else { current_price };
                                        let entry_cost = if side == "yes" { entry_price } else { 1.0 - entry_price };
                                        let unrealized_cents = ((our_price - entry_cost) * contracts * 100.0) as i64;
                                        let sell_price = (our_price * 100.0).floor() as i64;

                                        warn!(
                                            "[PosMgr] 🌡️🚨 OBSERVATION EXIT: {} | {} | selling {} {} @{}¢ (entry {}¢, unrealized {}¢)",
                                            position.market_id, threat_desc,
                                            contracts, side, sell_price,
                                            (entry_cost * 100.0) as i64,
                                            unrealized_cents,
                                        );

                                        actions.push(ExitAction {
                                            ticker: position.market_id.clone(),
                                            side: side.to_string(),
                                            contracts: contracts as i64,
                                            price_cents: sell_price.max(1),
                                            reason: ExitReason::ObservationThreat {
                                                description: threat_desc,
                                                severity,
                                            },
                                            unrealized_pnl_cents: unrealized_cents,
                            ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
                                        });
                                        continue;
                                    }
                                } else {
                                    info!(
                                        "[PosMgr] 🌡️ METAR WARNING (sev={}): {} | {}",
                                        severity, position.market_id, threat_desc,
                                    );
                                }
                            }
                        }
                    }
                }

                // Weather TP at 93¢ (our side)
                if let Some((side, contracts, entry_price)) = self.dominant_side(position) {
                    let our_price = if side == "no" { 1.0 - current_price } else { current_price };
                    if our_price >= 0.93 {
                        let entry_cost = if side == "yes" { entry_price } else { 1.0 - entry_price };
                        let gain_per_contract = our_price - entry_cost;
                        let gain_pct = if entry_cost > 0.0 { gain_per_contract / entry_cost } else { 0.0 };
                        let unrealized_cents = (gain_per_contract * contracts * 100.0) as i64;
                        let sell_price = (our_price * 100.0).floor() as i64;
                        info!(
                            "[PosMgr] 🌡️ WEATHER TP: {} | {} @{}¢ ≥ 93¢ — locking in {:.0}% gain ({}¢) | entry {}¢",
                            position.market_id, side, sell_price,
                            gain_pct * 100.0, unrealized_cents,
                            (entry_cost * 100.0) as i64,
                        );
                        actions.push(ExitAction {
                            ticker: position.market_id.clone(),
                            side: side.to_string(),
                            contracts: contracts as i64,
                            price_cents: sell_price.max(1),
                            reason: ExitReason::TakeProfit { gain_pct },
                            unrealized_pnl_cents: unrealized_cents,
                            ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
                        });
                        continue;
                    }
                }

                debug!(
                    "[PosMgr] WEATHER HOLD: {} — riding to settlement (TP/SL/trailing disabled, emergency SL + 93¢ TP active)",
                    position.market_id,
                );
                continue;
            }

            // ── Settlement-adaptive exit strategy ────────────────────
            //
            // Both TP and trailing are .env-controlled. The settlement zone
            // determines whether they're active and how tight trailing is:
            //
            //   >3h (FAR):  TP + trailing disabled. Trust the prediction.
            //     At Phase 1 (1 contract), every non-settlement exit costs
            //     2-3¢ taker fees = 10-15% of profit. Settlement is free.
            //
            //   1-3h (MID): TP + trailing active with normal .env params.
            //     Position has been held long enough; let exits protect.
            //
            //   <1h (NEAR): TP disabled, trailing active with proportionally
            //     tightened params (scaled from base config, not hardcoded).
            //     Near settlement, trailing catches crashes while steady
            //     climbs ride to full payout.
            //
            // Phase scaling (controlled by .env, not code):
            //   Phase 1: trailing_activate=50%, drop=15% → zones stay wide → effectively settlement-only
            //   Phase 3: trailing_activate=8%, drop=10% → zones tighten → active reversal protection
            //
            let settlement_hours = hours_to_settlement(&status);

            let (settlement_skip_tp, settlement_skip_trailing) = if self.config.settlement_hold_hours > 0.0 {
                match settlement_hours {
                    Some(h) if h > self.config.settlement_hold_hours => {
                        // FAR zone: disable TP + trailing. Hold to settlement.
                        info!(
                            "[PosMgr] SETTLEMENT HOLD (far): {} | {:.1}h to settlement — TP/trailing disabled, SL active",
                            position.market_id, h,
                        );
                        (true, true)
                    }
                    Some(h) if h > 1.0 && h > 0.0 => {
                        // MID zone: TP + trailing active with normal params.
                        info!(
                            "[PosMgr] SETTLEMENT ZONE (mid): {} | {:.0}min to settlement — TP/trailing active (normal params)",
                            position.market_id, h * 60.0,
                        );
                        (false, false)
                    }
                    Some(h) if h > 0.0 => {
                        // NEAR zone: TP disabled (don't clip a winner about to settle),
                        // trailing active with proportionally tightened params.
                        info!(
                            "[PosMgr] SETTLEMENT ZONE (near): {} | {:.0}min to settlement — TP disabled, trailing active (tightened)",
                            position.market_id, h * 60.0,
                        );
                        (true, false)
                    }
                    _ => (false, false), // no settlement info or past due — normal behavior
                }
            } else {
                (false, false) // settlement hold feature disabled
            };

            // 3. Check take-profit (if enabled AND not in settlement hold)
            if self.config.take_profit_enabled && !settlement_skip_tp {
                if let Some(action) = self.check_take_profit(position, current_price, dry_run) {
                    actions.push(action);
                    continue;
                }
            }

            // 4. Check stop-loss (if enabled, normal 15% threshold)
            //    Rec 3: Skip SL entirely for positions far from strike (hold to settlement)
            //    SL remains active even during settlement hold — protects against bad direction calls
            if self.config.stop_loss_enabled {
                if position.strike_distance >= self.config.hold_to_settlement_distance
                    && self.config.hold_to_settlement_distance > 0.0
                {
                    // Far enough from strike — hold to settlement, emergency SL still protects above
                    info!(
                        "[PosMgr] HOLD-TO-SETTLEMENT: {} | dist={:.1}% >= {:.1}% threshold — SL disabled, holding to settlement",
                        position.market_id,
                        position.strike_distance * 100.0,
                        self.config.hold_to_settlement_distance * 100.0,
                    );
                    // Don't check SL, fall through to trailing stop
                } else if let Some(action) = self.check_stop_loss(position, current_price, dry_run) {
                    actions.push(action);
                    continue;
                }
            }

            // 5. Trailing stop — active when not in settlement hold.
            //    Params adapt near settlement (proportional to .env config).
            if self.config.trailing_stop_enabled && !settlement_skip_trailing {
                if let Some(action) = self.check_trailing_stop(position, current_price, dry_run, settlement_hours) {
                    actions.push(action);
                    continue;
                }
            }
        }

        actions
    }

    // ─── Settlement Check ────────────────────────────────────────

    fn check_settlement(&self, position: &ArbPosition, status: &MarketStatus) -> Option<ExitAction> {
        // Market must be settled with a result
        // Kalshi uses "finalized" (not "settled") for fully settled markets.
        if status.status != "settled" && status.status != "closed" && status.status != "finalized" {
            return None;
        }

        // Try explicit result first
        let result = match status.result.as_deref() {
            Some(r) if r == "yes" || r == "no" => r.to_string(),
            _ => {
                // Market is closed/settled but no result yet — infer from last_price.
                // This handles the race where Kalshi marks a market "closed" before
                // populating the result field (common for parked positions).
                if let Some(lp) = status.last_price {
                    if lp >= 90 {
                        info!(
                            "[PosMgr] {} status={} but no result — inferred YES from last_price={}¢",
                            position.market_id, status.status, lp,
                        );
                        "yes".to_string()
                    } else if lp <= 10 {
                        info!(
                            "[PosMgr] {} status={} but no result — inferred NO from last_price={}¢",
                            position.market_id, status.status, lp,
                        );
                        "no".to_string()
                    } else {
                        debug!(
                            "[PosMgr] {} status={} but no result and last_price={}¢ (ambiguous) — waiting",
                            position.market_id, status.status, lp,
                        );
                        return None;
                    }
                } else {
                    debug!(
                        "[PosMgr] {} status={} but no result or price data — waiting",
                        position.market_id, status.status,
                    );
                    return None;
                }
            }
        };
        let result = result.as_str();

        let yes_won = result == "yes";

        // Calculate P&L
        let payout_cents = if yes_won {
            (position.kalshi_yes.contracts * 100.0) as i64
        } else {
            (position.kalshi_no.contracts * 100.0) as i64
        };
        let cost_cents = (position.total_cost() * 100.0) as i64;
        let pnl_cents = payout_cents - cost_cents;

        info!(
            "[PosMgr] SETTLED: {} → {} | payout={}¢, cost={}¢, P&L={}¢",
            position.market_id, result.to_uppercase(), payout_cents, cost_cents, pnl_cents
        );

        // For settlements, we don't need to sell — Kalshi auto-settles.
        // The ExitAction here is just to update our internal tracking.
        Some(ExitAction {
            ticker: position.market_id.clone(),
            side: result.to_string(),
            contracts: 0, // no sell needed, auto-settled
            price_cents: 0,
            reason: ExitReason::Settlement {
                result: result.to_string(),
                pnl_cents,
            },
            unrealized_pnl_cents: pnl_cents,
                            ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
        })
    }

    // ─── Time-Expired Check (Kalshi API lag) ─────────────────────

    /// Detect positions whose market close_time has passed (by 30+ min)
    /// but Kalshi API hasn't confirmed settlement yet.
    /// Infers the result from the last known price to free up position slots.
    fn check_time_expired(&self, position: &ArbPosition, status: &MarketStatus) -> Option<ExitAction> {
        // Only act if Kalshi HASN'T confirmed settlement yet
        if status.status == "settled" || status.status == "closed" || status.status == "finalized" {
            return None; // check_settlement() will handle this
        }

        // Try close_time, then expected_expiration_time
        let close_str = status.close_time.as_deref()
            .or(status.expected_expiration_time.as_deref())?;

        // Parse the close time (ISO 8601 / RFC 3339)
        let close_time = chrono::DateTime::parse_from_rfc3339(close_str).ok()?;
        let now = chrono::Utc::now();
        let elapsed = now.signed_duration_since(close_time);

        // Must be past close_time by at least 30 minutes
        if elapsed.num_minutes() < 30 {
            return None;
        }

        // Infer result from raw last_price (not extract_current_price which
        // filters out 0 and 100 — those are valid settlement prices).
        // Also try bid/ask as fallback.
        let inferred_result = if let Some(lp) = status.last_price {
            // last_price in cents: 0 = NO won, 100 = YES won
            if lp >= 90 {
                Some("yes")
            } else if lp <= 10 {
                Some("no")
            } else {
                None // mid-range, ambiguous
            }
        } else if let (Some(bid), Some(ask)) = (status.yes_bid, status.yes_ask) {
            let mid = (bid + ask) / 2;
            if mid >= 90 { Some("yes") } else if mid <= 10 { Some("no") } else { None }
        } else {
            None // no price data at all
        };

        let inferred_result = match inferred_result {
            Some(r) => r,
            None => {
                // No clear signal — log and wait for Kalshi to confirm
                let lp_str = status.last_price.map(|p| format!("{}¢", p))
                    .unwrap_or_else(|| "none".to_string());
                info!(
                    "[PosMgr] ⏰ {} closed {}min ago but last_price={} — waiting for Kalshi",
                    position.market_id, elapsed.num_minutes(), lp_str,
                );
                return None;
            }
        };

        let yes_won = inferred_result == "yes";
        let payout_cents = if yes_won {
            (position.kalshi_yes.contracts * 100.0) as i64
        } else {
            (position.kalshi_no.contracts * 100.0) as i64
        };
        let cost_cents = (position.total_cost() * 100.0) as i64;
        let pnl_cents = payout_cents - cost_cents;

        info!(
            "[PosMgr] ⏰ TIME EXPIRED: {} | closed {}min ago | inferred={} (last_price={:?}) | P&L={}¢",
            position.market_id, elapsed.num_minutes(),
            inferred_result.to_uppercase(), status.last_price, pnl_cents,
        );

        Some(ExitAction {
            ticker: position.market_id.clone(),
            side: inferred_result.to_string(),
            contracts: 0, // no sell needed, already settled
            price_cents: 0,
            reason: ExitReason::Settlement {
                result: inferred_result.to_string(),
                pnl_cents,
            },
            unrealized_pnl_cents: pnl_cents,
                            ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
        })
    }

    // ─── Take Profit ─────────────────────────────────────────────

    fn check_take_profit(
        &self,
        position: &ArbPosition,
        current_price: f64,
        _dry_run: bool,
    ) -> Option<ExitAction> {
        let (side, contracts, entry_price) = self.dominant_side(position)?;

        // Calculate unrealized P&L as ROI (% of invested cost)
        // This makes TP symmetric with SL — both measure % of capital at risk
        let (gain_pct, unrealized_cents) = if side == "yes" {
            // Bought YES at entry_price: profit = current - entry
            let gain = current_price - entry_price;
            let pct = if entry_price > 0.0 { gain / entry_price } else { 0.0 };
            let cents = (gain * contracts * 100.0) as i64;
            (pct, cents)
        } else {
            // Bought NO: entry cost = 1.0 - entry_price (since entry_price is YES-ref)
            let entry_no = 1.0 - entry_price;
            let current_no = 1.0 - current_price;
            let gain = current_no - entry_no; // NO went up = profit
            let pct = if entry_no > 0.0 { gain / entry_no } else { 0.0 };
            let cents = (gain * contracts * 100.0) as i64;
            (pct, cents)
        };

        // Use dynamic take-profit if edge recalibration has widened it
        let base_tp = if position.dynamic_take_profit > 0.0 {
            position.dynamic_take_profit
        } else {
            self.config.take_profit_pct
        };
        // Apply tick floor so cheap entries aren't 1-2 ticks from TP
        let entry_cost_cents = if side == "yes" {
            entry_price * 100.0
        } else {
            (1.0 - entry_price) * 100.0
        };
        let take_profit_threshold = self.config.ensure_min_ticks(base_tp, entry_cost_cents);

        if gain_pct >= take_profit_threshold {
            let sell_price = if side == "yes" {
                (current_price * 100.0).floor() as i64 // sell YES at current bid
            } else {
                ((1.0 - current_price) * 100.0).floor() as i64 // sell NO
            };

            let tp_label = if position.dynamic_take_profit > 0.0 {
                format!(" [dynamic TP={:.0}%]", take_profit_threshold * 100.0)
            } else {
                String::new()
            };

            info!(
                "[PosMgr] TAKE PROFIT: {} | gain={:.1}% ({}¢){} | selling {} {} @{}¢",
                position.market_id,
                gain_pct * 100.0,
                unrealized_cents,
                tp_label,
                contracts,
                side,
                sell_price
            );

            return Some(ExitAction {
                ticker: position.market_id.clone(),
                side: side.to_string(),
                contracts: contracts as i64,
                price_cents: sell_price.max(1),
                reason: ExitReason::TakeProfit { gain_pct },
                unrealized_pnl_cents: unrealized_cents,
                            ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
            });
        }

        None
    }

    // ─── Emergency Stop Loss (bypasses min_hold_secs) ────────────

    /// Compute adaptive ESL threshold based on entry price.
    /// Cheap entries have extreme gamma — a small move creates a huge % loss.
    /// Tier the ESL tighter for cheap entries to catch blowups earlier.
    /// If base >= 0.90 (i.e. ESL effectively disabled via config), skip tiering.
    fn effective_esl_pct(&self, side: &str, entry_price: f64) -> f64 {
        let our_cost = if side == "yes" { entry_price } else { 1.0 - entry_price };
        let base = self.config.emergency_stop_loss_pct;
        // If ESL is set very high (≥90%), treat it as disabled — don't override with tiers
        if base >= 0.90 {
            return base;
        }
        if our_cost < 0.30 {
            base.min(0.30)   // cheap entries: cap at 30%
        } else if our_cost < 0.40 {
            base.min(0.35)   // moderate: cap at 35%
        } else {
            base.min(0.45)   // normal: cap at 45%
        }
    }

    fn check_emergency_stop_loss(
        &self,
        position: &ArbPosition,
        current_price: f64,
        _dry_run: bool,
    ) -> Option<ExitAction> {
        // ESL retry cap: after 5 failed attempts, stop retrying and let
        // the position ride to settlement (avoids infinite ESL loop when
        // there's no liquidity or the market has closed).
        const MAX_ESL_RETRIES: u32 = 5;
        if position.esl_fail_count >= MAX_ESL_RETRIES {
            return None;
        }

        let (side, contracts, entry_price) = self.dominant_side(position)?;
        let esl_pct = self.effective_esl_pct(&side, entry_price);

        let loss_pct = if side == "yes" {
            let loss = entry_price - current_price;
            if entry_price > 0.0 { loss / entry_price } else { 0.0 }
        } else {
            let entry_no = 1.0 - entry_price;
            let current_no = 1.0 - current_price;
            let loss = entry_no - current_no;
            if entry_no > 0.0 { loss / entry_no } else { 0.0 }
        };

        if loss_pct >= esl_pct {
            let sell_price = if side == "yes" {
                (current_price * 100.0).floor() as i64
            } else {
                ((1.0 - current_price) * 100.0).floor() as i64
            };
            let unrealized_cents = if side == "yes" {
                -(loss_pct * entry_price * contracts * 100.0) as i64
            } else {
                let entry_no = 1.0 - entry_price;
                -(loss_pct * entry_no * contracts * 100.0) as i64
            };

            warn!(
                "[PosMgr] EMERGENCY STOP LOSS: {} | loss={:.1}% ({}¢) — tiered cap at {:.0}% (entry={}¢) | selling {} {} @{}¢",
                position.market_id,
                loss_pct * 100.0,
                unrealized_cents,
                esl_pct * 100.0,
                (if side == "yes" { entry_price } else { 1.0 - entry_price } * 100.0) as i64,
                contracts,
                side,
                sell_price
            );

            return Some(ExitAction {
                ticker: position.market_id.clone(),
                side: side.to_string(),
                contracts: contracts as i64,
                price_cents: sell_price.max(1),
                reason: ExitReason::EmergencyStopLoss { loss_pct },
                unrealized_pnl_cents: unrealized_cents,
                            ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
            });
        }

        None
    }

    // ─── Stop Loss ───────────────────────────────────────────────

    fn check_stop_loss(
        &self,
        position: &ArbPosition,
        current_price: f64,
        _dry_run: bool,
    ) -> Option<ExitAction> {
        let (side, contracts, entry_price) = self.dominant_side(position)?;

        let entry_cost = if side == "yes" { entry_price } else { 1.0 - entry_price };
        let our_current = if side == "yes" { current_price } else { 1.0 - current_price };
        let entry_cost_cents = (entry_cost * 100.0).round() as i64;

        // 90c+ entries: exempt from all stop-loss (only ESL catches catastrophic drops)
        if entry_cost_cents >= 90 {
            return None;
        }

        // Tiered absolute price floor (cross-validated 10c buckets)
        if let Some(floor_cents) = self.config.tiered_sl_floor_cents(entry_cost_cents) {
            let current_sell_cents = (our_current * 100.0).floor() as i64;
            if current_sell_cents <= floor_cents {
                let sell_price = current_sell_cents.max(1);
                let loss_cents = ((entry_cost - our_current) * contracts * 100.0) as i64;
                info!(
                    "[PosMgr] PRICE FLOOR SL: {} | floor={}¢ entry={}¢ current={}¢ | selling {} {} @{}¢",
                    position.market_id, floor_cents, entry_cost_cents, current_sell_cents,
                    contracts, side, sell_price,
                );
                return Some(ExitAction {
                    ticker: position.market_id.clone(),
                    side: side.to_string(),
                    contracts: contracts as i64,
                    price_cents: sell_price,
                    reason: ExitReason::PriceFloorStopLoss {
                        floor_cents,
                        entry_cents: entry_cost_cents,
                    },
                    unrealized_pnl_cents: -loss_cents,
                    ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
                });
            }
            return None;  // within tiered system, no percentage fallback needed
        }

        // Fallback for <50c entries: legacy percentage-based SL
        let loss_pct = if side == "yes" {
            let loss = entry_price - current_price;
            if entry_price > 0.0 { loss / entry_price } else { 0.0 }
        } else {
            let entry_no = 1.0 - entry_price;
            let current_no = 1.0 - current_price;
            let loss = entry_no - current_no;
            if entry_no > 0.0 { loss / entry_no } else { 0.0 }
        };

        let effective_sl = self.config.effective_stop_loss_pct(entry_cost, position.strike_distance);

        if loss_pct >= effective_sl {
            let sell_price = if side == "yes" {
                (current_price * 100.0).floor() as i64
            } else {
                ((1.0 - current_price) * 100.0).floor() as i64
            };
            let unrealized_cents = if side == "yes" {
                -(loss_pct * entry_price * contracts * 100.0) as i64
            } else {
                let entry_no = 1.0 - entry_price;
                -(loss_pct * entry_no * contracts * 100.0) as i64
            };

            info!(
                "[PosMgr] STOP LOSS: {} | loss={:.1}% ({}¢) | selling {} {} @{}¢",
                position.market_id,
                loss_pct * 100.0,
                unrealized_cents,
                contracts,
                side,
                sell_price
            );

            return Some(ExitAction {
                ticker: position.market_id.clone(),
                side: side.to_string(),
                contracts: contracts as i64,
                price_cents: sell_price.max(1),
                reason: ExitReason::StopLoss { loss_pct },
                unrealized_pnl_cents: unrealized_cents,
                ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
            });
        }

        None
    }

    // ─── Trailing Stop ───────────────────────────────────────────

    fn check_trailing_stop(
        &mut self,
        position: &ArbPosition,
        current_price: f64,
        _dry_run: bool,
        settlement_hours: Option<f64>,
    ) -> Option<ExitAction> {
        let (side, contracts, entry_price) = self.dominant_side(position)?;

        // The "favorable price" from our perspective
        let favorable_price = if side == "yes" {
            current_price // higher = better for YES
        } else {
            1.0 - current_price // lower YES price = better for NO
        };

        // Update high-water mark
        let hw = self.high_water
            .entry(position.market_id.clone())
            .or_insert(favorable_price);
        if favorable_price > *hw {
            *hw = favorable_price;
        }
        let high_water = *hw;

        // Check if we've moved up enough to activate trailing stop
        let gain_from_entry = if side == "yes" {
            (high_water - entry_price) / entry_price
        } else {
            let entry_no = 1.0 - entry_price;
            (high_water - entry_no) / entry_no
        };

        // Settlement-adaptive activation: scale proportionally from .env config.
        // Phase 1 (.env: 50%) → near=20%, mid=30%. Phase 3 (.env: 8%) → near=3%, mid=5%.
        // This ensures the code works correctly at EVERY phase without hardcoded overrides.
        let entry_cost_cents = if side == "yes" {
            entry_price * 100.0
        } else {
            (1.0 - entry_price) * 100.0
        };
        let base_activate = match settlement_hours {
            Some(h) if h <= 1.0 && h > 0.0 => self.config.trailing_activate_pct * 0.4,  // Near: 40% of base
            Some(h) if h <= 3.0 && h > 0.0 => self.config.trailing_activate_pct * 0.6,  // Mid: 60% of base
            _ => self.config.trailing_activate_pct,                                      // Normal: 100% of base
        };
        let effective_activate = self.config.ensure_min_ticks(base_activate, entry_cost_cents);

        if gain_from_entry < effective_activate {
            return None; // not enough gain to activate trailing
        }

        // Check if price has dropped from the high-water mark
        let drop_from_high = if high_water > 0.0 {
            (high_water - favorable_price) / high_water
        } else {
            0.0
        };

        // Settlement-adaptive drop tolerance: scale proportionally from .env config.
        // Phase 1 (.env: 15%) → near=9%, mid=12%. Phase 3 (.env: 10%) → near=6%, mid=8%.
        let base_drop = match settlement_hours {
            Some(h) if h <= 1.0 && h > 0.0 => self.config.trailing_drop_pct * 0.6,  // Near: 60% of base
            Some(h) if h <= 3.0 && h > 0.0 => self.config.trailing_drop_pct * 0.8,  // Mid: 80% of base
            _ => {
                // Normal tiered trailing: tighten as gain grows
                if gain_from_entry >= 0.50 { self.config.trailing_drop_pct * 0.5 }   // big winner: half base
                else if gain_from_entry >= 0.30 { self.config.trailing_drop_pct * 0.7 } // solid: 70% base
                else { self.config.trailing_drop_pct }                                  // default: 100% base
            }
        };
        // Apply tick floor to drop tolerance
        let drop_tolerance = self.config.ensure_min_ticks(base_drop, high_water * 100.0);

        if drop_from_high >= drop_tolerance {
            let sell_price = if side == "yes" {
                (current_price * 100.0).floor() as i64
            } else {
                ((1.0 - current_price) * 100.0).floor() as i64
            };
            // FIX: For NO positions, favorable_price is NO-scale but entry_price
            // is YES-reference. Use entry_no for correct P&L.
            let unrealized_cents = if side == "yes" {
                ((favorable_price - entry_price) * contracts * 100.0) as i64
            } else {
                let entry_no = 1.0 - entry_price;
                ((favorable_price - entry_no) * contracts * 100.0) as i64
            };

            let settle_label = match settlement_hours {
                Some(h) if h <= 1.0 && h > 0.0 => format!(" [NEAR-SETTLE {:.0}min]", h * 60.0),
                Some(h) if h <= 3.0 && h > 0.0 => format!(" [MID-SETTLE {:.0}min]", h * 60.0),
                Some(h) if h > 3.0 => format!(" [FAR-SETTLE {:.1}h]", h),
                _ => String::new(),
            };
            info!(
                "[PosMgr] TRAILING STOP{}: {} | high={:.0}¢ → now={:.0}¢ (drop={:.1}%, tol={:.0}%, gain={:.0}%) | selling {} {} @{}¢",
                settle_label,
                position.market_id,
                high_water * 100.0,
                favorable_price * 100.0,
                drop_from_high * 100.0,
                drop_tolerance * 100.0,
                gain_from_entry * 100.0,
                contracts,
                side,
                sell_price
            );

            // Reset high-water after exit
            self.high_water.remove(&position.market_id);

            return Some(ExitAction {
                ticker: position.market_id.clone(),
                side: side.to_string(),
                contracts: contracts as i64,
                price_cents: sell_price.max(1),
                reason: ExitReason::TrailingStop {
                    high_water,
                    current: favorable_price,
                },
                unrealized_pnl_cents: unrealized_cents,
                            ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
            });
        }

        None
    }

    // ─── Edge Recalibration ──────────────────────────────────────

    /// Generate ExitActions for positions where edge has evaporated.
    /// Called from main loop after DecisionEngine::recalculate_open_edges().
    pub fn build_edge_exit_actions(
        &self,
        updates: &[crate::decision_engine::EdgeUpdate],
        tracker: &PositionTracker,
    ) -> Vec<ExitAction> {
        // Edge evaporation disabled by default — no shadow data to validate its benefit
        if !self.config.enabled || !self.config.edge_evaporation_enabled {
            return Vec::new();
        }
        let mut actions = Vec::new();
        for update in updates {
            if !matches!(update.action, crate::decision_engine::EdgeAction::EarlyExit) {
                continue;
            }
            let Some(position) = tracker.get(&update.ticker) else { continue };
            if position.status != "open" { continue; }

            // Build exit action similar to stop-loss
            let Some((side, contracts, _entry_price)) = self.dominant_side(position) else { continue };

            // Use a conservative sell price (market order equivalent)
            let sell_price = 50; // will be overridden by actual market data in apply_exit_actions

            actions.push(ExitAction {
                ticker: update.ticker.clone(),
                side: side.to_string(),
                contracts: contracts as i64,
                price_cents: sell_price,
                reason: ExitReason::EdgeEvaporated {
                    entry_edge: update.entry_edge,
                    current_edge: update.new_edge,
                },
                unrealized_pnl_cents: 0,
                ws_fill: None, exit_signal_at: String::new(), ws_tick_count: 0, ws_mae_cents: 0, ws_mfe_cents: 0,
            });
        }
        actions
    }

    // ─── Helpers ─────────────────────────────────────────────────

    /// Returns (side, contracts, entry_price_as_yes_probability) for the dominant leg
    fn dominant_side(&self, position: &ArbPosition) -> Option<(&'static str, f64, f64)> {
        let yes_c = position.kalshi_yes.contracts;
        let no_c = position.kalshi_no.contracts;

        if yes_c > 0.0 && yes_c >= no_c {
            Some(("yes", yes_c, position.kalshi_yes.avg_price))
        } else if no_c > 0.0 {
            // For NO positions, entry_price is the NO cost, but we track
            // everything in terms of the YES price for consistency
            Some(("no", no_c, 1.0 - position.kalshi_no.avg_price))
        } else {
            None // no contracts
        }
    }

    fn is_old_enough(&self, position: &ArbPosition) -> bool {
        if let Ok(opened) = chrono::DateTime::parse_from_rfc3339(&position.opened_at) {
            let age = chrono::Utc::now().signed_duration_since(opened);
            age.num_seconds() as u64 >= self.config.min_hold_secs
        } else {
            true // if we can't parse the timestamp, allow exits
        }
    }

    fn extract_current_price(&self, status: &MarketStatus) -> f64 {
        // Use last_price, fallback to mid of bid/ask
        if let Some(lp) = status.last_price {
            if lp > 0 && lp < 100 {
                return lp as f64 / 100.0;
            }
        }
        if let (Some(bid), Some(ask)) = (status.yes_bid, status.yes_ask) {
            if bid > 0 || ask > 0 {
                return (bid + ask) as f64 / 200.0;
            }
        }
        0.0
    }

    /// Fetch single market status from Kalshi API
    async fn fetch_market_status(
        &self,
        kalshi: &KalshiApiClient,
        ticker: &str,
    ) -> Result<MarketStatus> {
        let url = format!("{}/markets/{}", crate::config::KALSHI_API_BASE, ticker);
        let resp = reqwest::Client::new()
            .get(&url)
            .header("KALSHI-ACCESS-KEY", &kalshi.config.api_key_id)
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Kalshi market status error {}: {}", status, body);
        }

        let data: MarketStatusResponse = resp.json().await?;
        let mut market = data.market;
        market.normalize_prices();
        Ok(market)
    }

    /// Clean up high-water marks for positions that no longer exist
    pub fn cleanup_closed(&mut self, tracker: &PositionTracker) {
        let open_tickers: std::collections::HashSet<&str> = tracker
            .open_positions()
            .iter()
            .map(|p| p.market_id.as_str())
            .collect();

        self.high_water.retain(|k, _| open_tickers.contains(k.as_str()));
    }
}

// ─── Startup Reconciliation ──────────────────────────────────────

/// Reconcile local tracked positions with Kalshi's actual portfolio state.
/// Detects manual exits (positions we track as "open" but Kalshi shows realized_pnl != 0,
/// or sell orders we didn't place) and closes them in our tracker.
///
/// Also detects settlements that happened while the bot was offline.
///
/// FIX: Instead of using Kalshi's CUMULATIVE realized_pnl (which includes
/// all historical trades on a ticker), we now fetch each market's status
/// to detect settlements and calculate PnL from our tracked entry cost.
/// For non-settlement closes, we infer PnL from the last known price.
pub async fn reconcile_with_kalshi(
    tracker: &Arc<RwLock<PositionTracker>>,
    kalshi: &KalshiApiClient,
) -> Vec<String> {
    let mut reconciled = Vec::new();

    // 1. Get Kalshi portfolio positions (includes realized_pnl & fees per ticker)
    let kalshi_positions = match kalshi.get_portfolio_positions().await {
        Ok(p) => p,
        Err(e) => {
            warn!("[Reconcile] Failed to fetch Kalshi portfolio positions: {}", e);
            return reconciled;
        }
    };

    // Build lookup: ticker → KalshiPortfolioPosition
    let mut kalshi_map: std::collections::HashMap<String, &crate::kalshi::KalshiPortfolioPosition> = std::collections::HashMap::new();
    for kp in &kalshi_positions {
        kalshi_map.insert(kp.ticker.clone(), kp);
    }

    // 2. Check each tracked open/exiting/parked position against Kalshi's actual holdings
    let guard = tracker.read().await;
    let open_positions: Vec<(String, f64, f64, f64)> = guard.positions_iter()
        .filter(|p| p.status == "open" || p.status == "exiting" || p.status == "parked")
        .map(|p| (
            p.market_id.clone(),
            p.total_cost(),
            p.kalshi_yes.contracts,
            p.kalshi_no.contracts,
        ))
        .collect();
    drop(guard);

    for (ticker, _cost, yes_contracts, no_contracts) in &open_positions {
        // Look up actual Kalshi holdings for this ticker
        let kalshi_pos = kalshi_map.get(ticker);

        // A position is truly closed on Kalshi when it has ZERO remaining contracts.
        // The `position` field: positive = YES contracts, negative = NO contracts, 0 = flat.
        let still_held_on_kalshi = match kalshi_pos {
            Some(kp) => kp.net_position() != 0,
            None => false, // Kalshi doesn't even list it → closed/settled
        };

        if still_held_on_kalshi {
            if let Some(kp) = kalshi_pos {
                debug!(
                    "[Reconcile] {} still held on Kalshi (position={}), skipping",
                    ticker, kp.net_position()
                );
            }
            continue;
        }

        // Position has 0 contracts on Kalshi — it settled or was manually exited.
        let (pnl_cents, fees_cents) = kalshi_pos
            .map(|kp| (kp.realized_pnl_cents(), kp.fees_paid_cents()))
            .unwrap_or((0, 0));

        // Only close if there's evidence of a trade (realized_pnl != 0 or fees_paid != 0)
        // OR if Kalshi doesn't list the ticker at all (settled and removed).
        if pnl_cents == 0 && fees_cents == 0 && kalshi_pos.is_some() {
            continue;
        }

        let fees_dollars = fees_cents as f64 / 100.0;

        // FIX: Instead of using Kalshi's cumulative realized_pnl (which includes
        // ALL historical trades on this ticker), fetch the market status to
        // determine if it settled and calculate PnL from our own tracked data.
        let market_status = {
            let url = format!("{}/markets/{}", crate::config::KALSHI_API_BASE, ticker);
            let result = reqwest::Client::new()
                .get(&url)
                .header("KALSHI-ACCESS-KEY", &kalshi.config.api_key_id)
                .timeout(std::time::Duration::from_secs(5))
                .send()
                .await;
            match result {
                Ok(resp) if resp.status().is_success() => {
                    resp.json::<MarketStatusResponse>().await.ok()
                }
                _ => None,
            }
        };

        let mut guard = tracker.write().await;
        if let Some(pos) = guard.positions_mut().get_mut(ticker) {
            if pos.status == "open" || pos.status == "exiting" || pos.status == "parked" {
                let cost = pos.total_cost();

                // Determine PnL based on market status
                let (pnl_dollars, close_type) = if let Some(ref ms) = market_status {
                    let status_str = ms.market.status.as_str();
                    let result = ms.market.result.as_deref();

                    if (status_str == "settled" || status_str == "closed" || status_str == "finalized") && (result == Some("yes") || result == Some("no")) {
                        // Settlement — calculate from our tracked data (most accurate)
                        let yes_won = result == Some("yes");
                        let payout = if yes_won {
                            *yes_contracts  // $1 per YES contract
                        } else {
                            *no_contracts   // $1 per NO contract
                        };
                        let pnl = payout - cost;
                        info!(
                            "[Reconcile] SETTLEMENT detected: {} → {} | payout=${:.2}, cost=${:.2}, P&L=${:.2}",
                            ticker, result.unwrap_or("?"), payout, cost, pnl,
                        );
                        (pnl, "settlement")
                    } else {
                        // Not confirmed settled — but check if close_time has passed
                        // and we can infer settlement from last_price.
                        // This handles the race where Kalshi clears contracts before
                        // updating market status to "settled".
                        let position_gone = kalshi_pos.is_none();
                        let close_str = ms.market.close_time.as_deref()
                            .or(ms.market.expected_expiration_time.as_deref());
                        // When position is gone from Kalshi portfolio entirely,
                        // it MUST have settled — use 0-minute buffer instead of 5.
                        let buffer_minutes = if position_gone { 0 } else { 5 };
                        let close_passed = close_str
                            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                            .map(|ct| chrono::Utc::now().signed_duration_since(ct).num_minutes() >= buffer_minutes)
                            .unwrap_or(false);

                        let inferred_result = if close_passed {
                            if let Some(lp) = ms.market.last_price {
                                if lp >= 90 { Some("yes") } else if lp <= 10 { Some("no") } else { None }
                            } else if let (Some(bid), Some(ask)) = (ms.market.yes_bid, ms.market.yes_ask) {
                                let mid = (bid + ask) / 2;
                                if mid >= 90 { Some("yes") } else if mid <= 10 { Some("no") } else { None }
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        if let Some(inferred) = inferred_result {
                            // Inferred settlement from close_time + last_price
                            let yes_won = inferred == "yes";
                            let payout = if yes_won { *yes_contracts } else { *no_contracts };
                            let pnl = payout - cost;
                            info!(
                                "[Reconcile] INFERRED SETTLEMENT: {} → {} (close_time passed, last_price={:?}) | payout=${:.2}, cost=${:.2}, P&L=${:.2}",
                                ticker, inferred.to_uppercase(), ms.market.last_price, payout, cost, pnl,
                            );
                            (pnl, "settlement_inferred")
                        } else if position_gone {
                            // Position has COMPLETELY DISAPPEARED from Kalshi portfolio
                            // but we can't determine the result yet. DON'T close with
                            // P&L=0 — wait for the next reconciliation cycle when the
                            // market status will have updated with a result.
                            info!(
                                "[Reconcile] {} gone from Kalshi but result unclear (status={}, last_price={:?}) — waiting for market status update",
                                ticker, ms.market.status, ms.market.last_price,
                            );
                            continue;
                        } else {
                            // Truly non-settlement: manual exit or early close.
                            // Use Kalshi's realized_pnl as a hint but cap it properly.
                            let raw_pnl = pnl_cents as f64 / 100.0;
                            let contracts = yes_contracts.max(*no_contracts);
                            let avg_price = cost / contracts.max(1.0);
                            let max_loss = -cost;
                            let max_gain = (1.0 - avg_price) * contracts;
                            let capped = raw_pnl.max(max_loss).min(max_gain);
                            info!(
                                "[Reconcile] Non-settlement close: {} | Kalshi P&L={}¢ (capped to ${:.2}), cost=${:.2}",
                                ticker, pnl_cents, capped, cost,
                            );
                            (capped, "manual_exit")
                        }
                    }
                } else {
                    // Couldn't fetch market status — fall back to capped Kalshi PnL
                    let raw_pnl = pnl_cents as f64 / 100.0;
                    let contracts = yes_contracts.max(*no_contracts);
                    let avg_price = cost / contracts.max(1.0);
                    let max_loss = -cost;
                    let max_gain = (1.0 - avg_price) * contracts;
                    let capped = raw_pnl.max(max_loss).min(max_gain);
                    warn!(
                        "[Reconcile] Could not fetch market status for {} — using capped Kalshi P&L: ${:.2}",
                        ticker, capped,
                    );
                    (capped, "unknown")
                };

                pos.status = "closed".to_string();
                pos.closed_at = Some(chrono::Utc::now().to_rfc3339());
                pos.realized_pnl = Some(pnl_dollars);
                pos.total_fees = fees_dollars;
                pos.exit_reason = close_type.to_string();
                let pos_alpha_run = pos.alpha_run.clone();
                reconciled.push(format!("{} ({}, P&L: ${:.2})", ticker, close_type, pnl_dollars));

                // Update aggregate P&L (only for current run)
                if guard.alpha_run.is_empty() || pos_alpha_run == guard.alpha_run {
                    guard.daily_realized_pnl += pnl_dollars;
                    guard.all_time_pnl += pnl_dollars;
                }
            }
        }
        // Archive resolved/closed positions out of the active map
        guard.gc_resolved();
        guard.save_sync(); // Critical PnL update — save synchronously
        drop(guard);
    }

    if !reconciled.is_empty() {
        info!("[Reconcile] Reconciled {} positions with Kalshi", reconciled.len());
    } else {
        debug!("[Reconcile] All tracked positions match Kalshi — no reconciliation needed");
    }

    reconciled
}

// ─── Apply Exit Actions ──────────────────────────────────────────

/// Process exit actions: update tracker, execute sells (if live), update portfolio.
/// Called from main loop after check_positions returns actions.
///
/// LIVE mode: places maker (GTC + post_only) sell orders instead of IOC.
/// The order manager tracks the pending sell and processes fills asynchronously.
pub async fn apply_exit_actions(
    actions: &[ExitAction],
    tracker: &Arc<RwLock<PositionTracker>>,
    kalshi: &KalshiApiClient,
    order_manager: &Arc<RwLock<OrderManager>>,
    portfolio: &mut PortfolioRisk,
    dry_run: bool,
    paper_fill: &crate::config::PaperFillConfig,
    exit_config: &ExitConfig,
    live_prices: &crate::ws_monitor::LivePriceCache,
    trade_ledger: &Arc<RwLock<crate::trade_ledger::TradeLedger>>,
) {
    for action in actions {
        match &action.reason {
            ExitReason::Settlement { result, pnl_cents: _ } => {
                // Auto-settled by Kalshi — just update our tracking
                let yes_won = result == "yes";
                let mut guard = tracker.write().await;
                if let Some((pnl, same_run)) = guard.resolve_position(&action.ticker, yes_won) {
                    let cost = guard.get(&action.ticker)
                        .map(|p| p.total_cost())
                        .unwrap_or(0.0);
                    if same_run {
                        portfolio.record_pnl(pnl, cost, &action.event_ticker(), &action.side);
                    }

                    // Record settlement in trade ledger
                    // FIX: exit_price is the YES-side market price at settlement
                    // (consistent with how TP exits record it).
                    // NOTE: action.side for Settlement is the result string, not position side,
                    // so the old check was always true → always exit_price=1.0.
                    let exit_price = if yes_won { 1.0 } else { 0.0 };
                    {
                        let mut ledger = trade_ledger.write().await;
                        ledger.apply_execution_telemetry(
                            &action.ticker, &action.exit_signal_at,
                            action.ws_tick_count, action.ws_mae_cents, action.ws_mfe_cents,
                        );
                        ledger.record_exit(
                            &action.ticker, "settlement", exit_price, 0.0, pnl, result,
                        );
                    }

                    info!(
                        "[PosMgr] Recorded settlement: {} → {} | P&L: ${:.2}",
                        action.ticker, result.to_uppercase(), pnl
                    );
                }
                guard.save_sync(); // Critical PnL update — save synchronously
            }

            ExitReason::Parked { our_price_cents } => {
                // Park the position — change status to free up a slot for new trades.
                // No selling happens. Position will be monitored for settlement or price drop.
                let mut guard = tracker.write().await;
                if let Some(pos) = guard.positions_mut().get_mut(&action.ticker) {
                    pos.status = "parked".to_string();
                    info!(
                        "[PosMgr] 🅿️ Parked {} | {} @{}¢ — slot freed, riding to settlement",
                        action.ticker, action.side, our_price_cents,
                    );
                }
                guard.save_async();
            }

            ExitReason::Unparked { our_price_cents } => {
                // Unpark — return position to "open" status for active WS monitoring.
                // No selling happens. Normal exit logic (emergency SL, settlement) will handle it.
                let mut guard = tracker.write().await;
                if let Some(pos) = guard.positions_mut().get_mut(&action.ticker) {
                    pos.status = "open".to_string();
                    info!(
                        "[PosMgr] 📤 Unparked {} | {} @{}¢ — returned to open for active monitoring",
                        action.ticker, action.side, our_price_cents,
                    );
                }
                guard.save_async();
            }

            ExitReason::TakeProfit { .. }
            | ExitReason::StopLoss { .. }
            | ExitReason::PriceFloorStopLoss { .. }
            | ExitReason::EmergencyStopLoss { .. }
            | ExitReason::TrailingStop { .. }
            | ExitReason::EdgeEvaporated { .. }
            | ExitReason::MaxValue { .. }
            | ExitReason::ObservationThreat { .. }
            | ExitReason::Beta3StopLoss { .. } => {
                if action.contracts <= 0 || action.price_cents <= 0 {
                    continue;
                }

                // Skip if position is already closed or has a pending sell
                // (prevents duplicate sells from Phase 0 + WS racing)
                {
                    let guard = tracker.read().await;
                    if let Some(pos) = guard.get(&action.ticker) {
                        if pos.status == "closed" || pos.status == "resolved" || pos.status == "exiting" {
                            debug!("[PosMgr] Skipping exit for {} (status={})", action.ticker, pos.status);
                            continue;
                        }
                    } else {
                        debug!("[PosMgr] Skipping exit for unknown position {}", action.ticker);
                        continue;
                    }
                }

                // Also check if OrderManager already has a pending sell
                {
                    let mgr = order_manager.read().await;
                    if mgr.has_pending_for(&action.ticker, "sell") {
                        debug!("[PosMgr] Skipping exit — already have pending sell for {}", action.ticker);
                        continue;
                    }
                }

                if dry_run {
                    // Simulate the sell
                    let raw_pnl = action.unrealized_pnl_cents as f64 / 100.0;
                    // Estimate exit fee — MaxValue = simulated settlement (no fees/slippage).
                    // Active exits (ESL, SL, trailing, edge_evaporated, observation_threat)
                    // assume TAKER because we need to sell immediately.
                    let is_max_value = matches!(&action.reason, ExitReason::MaxValue { .. });
                    let exit_reason_key = match &action.reason {
                        ExitReason::EmergencyStopLoss { .. } => "emergency_stop_loss",
                        ExitReason::StopLoss { .. } => "stop_loss",
                        ExitReason::TakeProfit { .. } => "take_profit",
                        ExitReason::TrailingStop { .. } => "trailing_stop",
                        ExitReason::EdgeEvaporated { .. } => "edge_evaporated",
                        ExitReason::MaxValue { .. } => "max_value",
                        ExitReason::ObservationThreat { .. } => "observation_threat",
                        ExitReason::PriceFloorStopLoss { .. } => "price_floor_sl",
                        ExitReason::Beta3StopLoss { .. } => "beta3_sl",
                        _ => "",
                    };
                    let exit_fee = if is_max_value {
                        0.0
                    } else {
                        // Use taker fee for forced exits (realistic: you cross the spread)
                        paper_fill.estimate_exit_taker_fee(
                            exit_reason_key,
                            action.contracts,
                            action.price_cents as f64,
                        )
                    };
                    let (slippage_cents, slip_label) = paper_fill.exit_slippage(
                        exit_reason_key, action.contracts,
                    );
                    let slippage_dollars = slippage_cents / 100.0;

                    // FIX: Subtract entry fees from PnL — raw_pnl is gross
                    // (exit_price - entry_price) * contracts, doesn't include fees.
                    // Settlement path correctly uses payout - total_cost() (includes fees),
                    // but this dry-run exit path was missing entry fees.
                    let entry_fees = {
                        let guard = tracker.read().await;
                        guard.get(&action.ticker)
                            .map(|p| p.total_fees)  // At this point, total_fees = entry fees only
                            .unwrap_or(0.0)
                    };
                    let pnl_dollars = raw_pnl - exit_fee - slippage_dollars - entry_fees;
                    info!(
                        "[PosMgr] [SIM EXIT] {} {} {} contracts @{}¢ | {} | P&L: ${:.2} (fee: ${:.2}, entry_fee: ${:.2}, slip: ${:.2}){}",
                        action.reason,
                        action.ticker,
                        action.contracts,
                        action.price_cents,
                        action.side,
                        pnl_dollars,
                        exit_fee,
                        entry_fees,
                        slippage_dollars,
                        slip_label,
                    );

                    // Update tracker and get cost (single write lock scope)
                    let (cost, same_run) = {
                        let mut guard = tracker.write().await;
                        let pos_alpha_run = if let Some(pos) = guard.positions_mut().get_mut(&action.ticker) {
                            pos.total_fees += exit_fee + slippage_dollars;
                            pos.realized_pnl = Some(pnl_dollars);
                            pos.status = "closed".to_string();
                            pos.closed_at = Some(chrono::Utc::now().to_rfc3339());
                            pos.exit_reason = exit_reason_key.to_string();
                            pos.alpha_run.clone()
                        } else { String::new() };
                        // Update aggregate P&L tracking (only for current run)
                        let same_run = guard.alpha_run.is_empty() || pos_alpha_run == guard.alpha_run;
                        if same_run {
                            guard.daily_realized_pnl += pnl_dollars;
                            guard.all_time_pnl += pnl_dollars;
                        }
                        let cost = guard.get(&action.ticker)
                            .map(|p| p.total_cost())
                            .unwrap_or(0.0);
                        guard.gc_resolved();
                        guard.save_sync(); // Critical PnL update
                        (cost, same_run)
                    }; // write lock dropped here

                    // Update portfolio (no lock held, only for current run)
                    if same_run {
                        portfolio.record_pnl(pnl_dollars, cost, &action.event_ticker(), &action.side);
                    }

                    // Record exit in trade ledger (dry-run exit)
                    {
                        let exit_price = action.price_cents as f64 / 100.0;
                        let mut ledger = trade_ledger.write().await;
                        ledger.apply_execution_telemetry(
                            &action.ticker, &action.exit_signal_at,
                            action.ws_tick_count, action.ws_mae_cents, action.ws_mfe_cents,
                        );
                        ledger.record_exit(
                            &action.ticker, exit_reason_key,
                            exit_price, exit_fee + slippage_dollars,
                            pnl_dollars, "",
                        );
                    }
                } else if matches!(&action.reason, ExitReason::MaxValue { .. }) {
                    // ── LIVE MaxValue: Market at ≥97¢ — let Kalshi settle it at $1.
                    // Don't place a sell order; just record the expected settlement.
                    let raw_pnl = action.unrealized_pnl_cents as f64 / 100.0;
                    info!(
                        "[PosMgr] [MAX VALUE] {} {} x{} — awaiting $1 settlement (expected P&L: ${:.2})",
                        action.ticker, action.side, action.contracts, raw_pnl,
                    );
                    // Don't close the position — settlement detection will handle it.
                    // The position stays open and will be resolved when Kalshi settles.
                } else {
                    // ── LIVE: Place exit sell order ──

                    // Mark position as "exiting" so no parallel sell can race us
                    {
                        let mut guard = tracker.write().await;
                        if let Some(pos) = guard.positions_mut().get_mut(&action.ticker) {
                            pos.status = "exiting".to_string();
                        }
                        guard.save_async();
                    }

                    // ── Fast WS exit: IOC sell was already fired by WsMonitor ──
                    if let Some(ref wf) = action.ws_fill {
                        if wf.filled_count > 0 {
                            let (entry_cost, raw_pnl) = {
                                let guard = tracker.read().await;
                                let entry_cost = guard.get(&action.ticker)
                                    .map(|p| p.total_cost())
                                    .unwrap_or(0.0);
                                let pnl = if wf.sell_revenue_cents > 0 {
                                    wf.sell_revenue_cents as f64 / 100.0 - entry_cost
                                } else {
                                    action.unrealized_pnl_cents as f64 / 100.0
                                };
                                (entry_cost, pnl)
                            };
                            let exit_fee = if wf.fees_cents > 0 {
                                wf.fees_cents as f64 / 100.0
                            } else {
                                crate::config::estimate_kalshi_fee(
                                    wf.filled_count as f64,
                                    action.price_cents as f64,
                                )
                            };
                            let pnl_dollars = raw_pnl - exit_fee;
                            info!(
                                "[PosMgr] [WS FAST EXIT FILL] {} {} | revenue={}¢ entry_cost=${:.2} pnl=${:.2} fee={}¢",
                                action.ticker, action.side, wf.sell_revenue_cents, entry_cost, pnl_dollars, wf.fees_cents,
                            );
                            let (cost, same_run) = {
                                let mut guard = tracker.write().await;
                                let pos_alpha_run = if let Some(pos) = guard.positions_mut().get_mut(&action.ticker) {
                                    pos.total_fees += exit_fee;
                                    pos.realized_pnl = Some(pnl_dollars);
                                    pos.status = "closed".to_string();
                                    pos.closed_at = Some(chrono::Utc::now().to_rfc3339());
                                    pos.exit_reason = match &action.reason {
                                        ExitReason::EmergencyStopLoss { .. } => "emergency_stop_loss",
                                        ExitReason::StopLoss { .. } => "stop_loss",
                                        ExitReason::TakeProfit { .. } => "take_profit",
                                        ExitReason::TrailingStop { .. } => "trailing_stop",
                                        ExitReason::EdgeEvaporated { .. } => "edge_evaporated",
                                        ExitReason::MaxValue { .. } => "max_value",
                                        ExitReason::ObservationThreat { .. } => "observation_threat",
                                        ExitReason::PriceFloorStopLoss { .. } => "price_floor_sl",
                                        ExitReason::Beta3StopLoss { .. } => "beta3_sl",
                                        _ => "ws_exit",
                                    }.to_string();
                                    pos.alpha_run.clone()
                                } else { String::new() };
                                let same_run = guard.alpha_run.is_empty() || pos_alpha_run == guard.alpha_run;
                                if same_run {
                                    guard.daily_realized_pnl += pnl_dollars;
                                    guard.all_time_pnl += pnl_dollars;
                                }
                                let cost = guard.get(&action.ticker)
                                    .map(|p| p.total_cost())
                                    .unwrap_or(0.0);
                                guard.save_sync();
                                (cost, same_run)
                            };
                            if same_run {
                                portfolio.record_pnl(pnl_dollars, cost, &action.event_ticker(), &action.side);
                            }

                            // Record exit in trade ledger (WS fast exit)
                            {
                                let exit_price = if wf.sell_revenue_cents > 0 && wf.filled_count > 0 {
                                    wf.sell_revenue_cents as f64 / (wf.filled_count as f64 * 100.0)
                                } else {
                                    action.price_cents as f64 / 100.0
                                };
                                let exit_reason_key = match &action.reason {
                                    ExitReason::EmergencyStopLoss { .. } => "emergency_stop_loss",
                                    ExitReason::StopLoss { .. } => "stop_loss",
                                    ExitReason::TakeProfit { .. } => "take_profit",
                                    ExitReason::TrailingStop { .. } => "trailing_stop",
                                    ExitReason::EdgeEvaporated { .. } => "edge_evaporated",
                                    ExitReason::MaxValue { .. } => "max_value",
                                    ExitReason::ObservationThreat { .. } => "observation_threat",
                                    ExitReason::PriceFloorStopLoss { .. } => "price_floor_sl",
                                    ExitReason::Beta3StopLoss { .. } => "beta3_sl",
                                    _ => "ws_exit",
                                };
                                let mut ledger = trade_ledger.write().await;
                                ledger.apply_execution_telemetry(
                                    &action.ticker, &action.exit_signal_at,
                                    action.ws_tick_count, action.ws_mae_cents, action.ws_mfe_cents,
                                );
                                ledger.record_exit(
                                    &action.ticker, exit_reason_key,
                                    exit_price, exit_fee,
                                    pnl_dollars, "",
                                );
                            }

                            {
                                let mut mgr = order_manager.write().await;
                                mgr.stats.total_taker_fees_cents += wf.fees_cents;
                                mgr.stats.ioc_fallbacks += 1;
                            }
                        } else {
                            let mut guard = tracker.write().await;
                            if let Some(pos) = guard.positions_mut().get_mut(&action.ticker) {
                                pos.esl_fail_count += 1;
                                warn!(
                                    "[PosMgr] WS fast exit filled 0 for {} — resetting to open (esl_fail {}/5)",
                                    action.ticker, pos.esl_fail_count,
                                );
                                if pos.status == "exiting" {
                                    pos.status = "open".to_string();
                                }
                            }
                            guard.save_async();
                        }
                        continue; // Skip normal sell path — WS already handled it
                    }

                    // For exits: ask at the current price (may need to be aggressive)
                    // Use the exit price from the action (based on current market)
                    let sell_price = action.price_cents;

                    // IOC-first mode: skip maker sell entirely to avoid "post only cross"
                    // failure chain. At alpha scale (1 contract, 5-min cycles), maker exits
                    // have 0% success rate because the price moves past our limit by the
                    // time the order is placed. IOC taker fills reliably with ~2¢ fee.
                    let mut need_ioc = exit_config.ioc_exits;

                    if !need_ioc {
                        // ── MAKER-FIRST: Try post_only GTC sell, fall back to IOC on failure ──
                        let result = kalshi.sell_maker(
                            &action.ticker,
                            &action.side,
                            sell_price,
                            action.contracts,
                        ).await;

                        match result {
                            Ok(resp) => {
                                let status = &resp.order.status;
                                let filled = resp.order.filled_count();
                                info!(
                                    "[PosMgr] [MAKER EXIT] {} {} @{}¢ x{} → status={} filled={}",
                                    action.reason, action.ticker,
                                    sell_price, action.contracts, status, filled,
                                );

                                // Track the pending sell order
                                let pending = OrderManager::pending_from_response(
                                    &resp,
                                    &action.ticker,
                                    "", // question not needed for exits
                                    "", // event_ticker not needed for exits
                                    0.0,
                                    0.0,
                                    true, // is_exit = true
                                    action.contracts as i64, // requested count
                                    0.0, // strike_distance not needed for exits
                                    sell_price, // fallback price in cents
                                );

                                {
                                    let mut mgr = order_manager.write().await;
                                    mgr.track_order(pending);
                                }

                                // If immediately filled (rare for maker), update position now
                                if filled > 0 && filled >= action.contracts {
                                    // Kalshi's taker_fill_cost reports the
                                    // counterparty's cost, NOT our revenue.
                                    // Our revenue = (contracts * 100) - fill_cost
                                    // for ALL sell orders (YES and NO).
                                    let raw_fill_cost = resp.order.total_fill_cost();
                                    let sell_revenue_cents = if raw_fill_cost > 0 {
                                        let r = (filled * 100) - raw_fill_cost;
                                        info!(
                                            "[PosMgr] Sell revenue: API fill_cost={}¢ (counterparty) → revenue={}¢ ({} side)",
                                            raw_fill_cost, r, action.side,
                                        );
                                        r.max(0)
                                    } else {
                                        0 // triggers fallback below
                                    };
                                    let (entry_cost, raw_pnl) = {
                                        let guard = tracker.read().await;
                                        let entry_cost = guard.get(&action.ticker)
                                            .map(|p| p.total_cost())
                                            .unwrap_or(0.0);
                                        let pnl = if sell_revenue_cents > 0 {
                                            let sell_revenue = sell_revenue_cents as f64 / 100.0;
                                            sell_revenue - entry_cost
                                        } else {
                                            // Fallback to estimate if API didn't return fill_cost
                                            warn!("[PosMgr] Maker exit fill_cost=0, falling back to estimate");
                                            action.unrealized_pnl_cents as f64 / 100.0
                                        };
                                        (entry_cost, pnl)
                                    };
                                    let exit_fee = {
                                        let api_fees = resp.order.total_fees_cents();
                                        if api_fees > 0 {
                                            api_fees as f64 / 100.0
                                        } else {
                                            0.0 // Maker fees typically zero
                                        }
                                    };
                                    let pnl_dollars = raw_pnl - exit_fee;
                                    info!(
                                        "[PosMgr] [MAKER EXIT FILL] {} {} | revenue={}\u{00a2} entry_cost=${:.2} pnl=${:.2} (est was {}\u{00a2})",
                                        action.ticker, action.side, sell_revenue_cents, entry_cost, pnl_dollars, action.unrealized_pnl_cents,
                                    );
                                    let (cost, same_run) = {
                                        let mut guard = tracker.write().await;
                                        let pos_alpha_run = if let Some(pos) = guard.positions_mut().get_mut(&action.ticker) {
                                            pos.total_fees += exit_fee;
                                            pos.realized_pnl = Some(pnl_dollars);
                                            pos.status = "closed".to_string();
                                            pos.closed_at = Some(chrono::Utc::now().to_rfc3339());
                                            pos.exit_reason = match &action.reason {
                                                ExitReason::EmergencyStopLoss { .. } => "emergency_stop_loss",
                                                ExitReason::StopLoss { .. } => "stop_loss",
                                                ExitReason::TakeProfit { .. } => "take_profit",
                                                ExitReason::TrailingStop { .. } => "trailing_stop",
                                                ExitReason::EdgeEvaporated { .. } => "edge_evaporated",
                                                ExitReason::MaxValue { .. } => "max_value",
                                                ExitReason::ObservationThreat { .. } => "observation_threat",
                                                ExitReason::PriceFloorStopLoss { .. } => "price_floor_sl",
                                                ExitReason::Beta3StopLoss { .. } => "beta3_sl",
                                                _ => "maker_exit",
                                            }.to_string();
                                            pos.alpha_run.clone()
                                        } else { String::new() };
                                        let same_run = guard.alpha_run.is_empty() || pos_alpha_run == guard.alpha_run;
                                        if same_run {
                                            guard.daily_realized_pnl += pnl_dollars;
                                            guard.all_time_pnl += pnl_dollars;
                                        }
                                        let cost = guard.get(&action.ticker)
                                            .map(|p| p.total_cost())
                                            .unwrap_or(0.0);
                                        guard.save_sync(); // Critical PnL update
                                        (cost, same_run)
                                    };
                                    if same_run {
                                        portfolio.record_pnl(pnl_dollars, cost, &action.event_ticker(), &action.side);
                                    }

                                    // Record exit in trade ledger (maker exit fill)
                                    {
                                        let exit_price = if sell_revenue_cents > 0 && filled > 0 {
                                            sell_revenue_cents as f64 / (filled as f64 * 100.0)
                                        } else {
                                            action.price_cents as f64 / 100.0
                                        };
                                        let exit_reason_key = match &action.reason {
                                            ExitReason::EmergencyStopLoss { .. } => "emergency_stop_loss",
                                            ExitReason::StopLoss { .. } => "stop_loss",
                                            ExitReason::TakeProfit { .. } => "take_profit",
                                            ExitReason::TrailingStop { .. } => "trailing_stop",
                                            ExitReason::EdgeEvaporated { .. } => "edge_evaporated",
                                            ExitReason::MaxValue { .. } => "max_value",
                                            ExitReason::ObservationThreat { .. } => "observation_threat",
                                            ExitReason::PriceFloorStopLoss { .. } => "price_floor_sl",
                                            ExitReason::Beta3StopLoss { .. } => "beta3_sl",
                                            _ => "maker_exit",
                                        };
                                        let mut ledger = trade_ledger.write().await;
                                        ledger.apply_execution_telemetry(
                                            &action.ticker, &action.exit_signal_at,
                                            action.ws_tick_count, action.ws_mae_cents, action.ws_mfe_cents,
                                        );
                                        ledger.record_exit(
                                            &action.ticker, exit_reason_key,
                                            exit_price, exit_fee,
                                            pnl_dollars, "",
                                        );
                                    }
                                }
                                // Otherwise, the fill will be processed later via WS fill events or polling
                            }
                            Err(e) => {
                                warn!("[PosMgr] Maker sell failed for {}: {} — falling back to IOC", action.ticker, e);
                                need_ioc = true;
                            }
                        }
                    } else {
                        info!(
                            "[PosMgr] [IOC EXIT] {} {} @{}¢ x{} — skipping maker (ioc_exits=true)",
                            action.reason, action.ticker, sell_price, action.contracts,
                        );
                    }

                    if need_ioc {
                        // Track IOC usage in stats
                        {
                            let mut mgr = order_manager.write().await;
                            mgr.stats.ioc_fallbacks += 1;
                        }
                        // IOC sell: use live WS bid as floor to prevent catastrophic fills.
                        // The limit is the MINIMUM acceptable price. Using 1¢ allowed fills
                        // 60¢+ below market (the S&P -$0.74 disaster). Instead, read the
                        // current best bid from the live WS price cache and set floor at
                        // bid - 3¢ to guarantee fill while preventing garbage prices.
                        let ioc_price = {
                            let cache = live_prices.read().await;
                            if let Some(lp) = cache.get(&action.ticker) {
                                // Get the bid on OUR side
                                let our_bid = if action.side == "yes" {
                                    lp.yes_bid.unwrap_or(1)
                                } else {
                                    // For NO side: our bid = 100 - yes_ask
                                    lp.yes_ask.map(|a| 100 - a).unwrap_or(1)
                                };
                                // Floor at bid - 1¢, minimum 1¢
                                (our_bid - 1).max(1)
                            } else {
                                // No live data — fall back to action's market estimate - 5¢
                                (action.price_cents - 5).max(1)
                            }
                        };
                        info!(
                            "[PosMgr] [IOC SELL] {} {} x{} — limit={}¢ (live bid floor) market_est={}¢",
                            action.ticker, action.side, action.contracts, ioc_price, action.price_cents,
                        );
                        match kalshi.sell_ioc(
                            &action.ticker,
                            &action.side,
                            ioc_price,
                            action.contracts,
                        ).await {
                            Ok(resp) => {
                                let raw_filled = resp.order.filled_count();
                                // Kalshi sometimes returns filled_count=0 on IOC
                                // even when the order executed. Use contracts if
                                // the API says "executed" but reports 0 filled.
                                let filled = if raw_filled == 0 && resp.order.status == "executed" {
                                    warn!("[PosMgr] IOC filled_count=0 but status=executed — using requested count {}", action.contracts);
                                    action.contracts
                                } else {
                                    raw_filled
                                };
                                if filled > 0 {
                                    // Kalshi's taker_fill_cost reports the
                                    // counterparty's cost, NOT our revenue.
                                    // Our revenue = (contracts * 100) - fill_cost
                                    // for ALL sell orders (YES and NO).
                                    let raw_fill_cost = resp.order.total_fill_cost();
                                    let sell_revenue_cents = if raw_fill_cost > 0 {
                                        let r = (filled * 100) - raw_fill_cost;
                                        info!(
                                            "[PosMgr] Sell revenue: API fill_cost={}¢ (counterparty) → revenue={}¢ ({} side)",
                                            raw_fill_cost, r, action.side,
                                        );
                                        r.max(0)
                                    } else {
                                        0 // triggers fallback below
                                    };
                                    let (entry_cost, raw_pnl) = {
                                        let guard = tracker.read().await;
                                        let entry_cost = guard.get(&action.ticker)
                                            .map(|p| p.total_cost())
                                            .unwrap_or(0.0);
                                        let pnl = if sell_revenue_cents > 0 {
                                            let sell_revenue = sell_revenue_cents as f64 / 100.0;
                                            sell_revenue - entry_cost
                                        } else {
                                            // Fallback to estimate if API didn't return fill_cost
                                            warn!("[PosMgr] IOC fill_cost=0, falling back to estimate");
                                            action.unrealized_pnl_cents as f64 / 100.0
                                        };
                                        (entry_cost, pnl)
                                    };
                                    let exit_fee = {
                                        let api_fees = resp.order.total_fees_cents();
                                        if api_fees > 0 {
                                            api_fees as f64 / 100.0
                                        } else {
                                            crate::config::estimate_kalshi_fee(
                                                filled as f64,
                                                action.price_cents as f64,
                                            )
                                        }
                                    };
                                    let pnl_dollars = raw_pnl - exit_fee;
                                    info!(
                                        "[PosMgr] [IOC EXIT FILL] {} {} | revenue={}\u{00a2} entry_cost=${:.2} pnl=${:.2} (est was {}\u{00a2})",
                                        action.ticker, action.side, sell_revenue_cents, entry_cost, pnl_dollars, action.unrealized_pnl_cents,
                                    );
                                    let (cost, same_run) = {
                                        let mut guard = tracker.write().await;
                                        let pos_alpha_run = if let Some(pos) = guard.positions_mut().get_mut(&action.ticker) {
                                            pos.total_fees += exit_fee;
                                            pos.realized_pnl = Some(pnl_dollars);
                                            pos.status = "closed".to_string();
                                            pos.closed_at = Some(chrono::Utc::now().to_rfc3339());
                                            pos.exit_reason = match &action.reason {
                                                ExitReason::EmergencyStopLoss { .. } => "emergency_stop_loss",
                                                ExitReason::StopLoss { .. } => "stop_loss",
                                                ExitReason::TakeProfit { .. } => "take_profit",
                                                ExitReason::TrailingStop { .. } => "trailing_stop",
                                                ExitReason::EdgeEvaporated { .. } => "edge_evaporated",
                                                ExitReason::MaxValue { .. } => "max_value",
                                                ExitReason::ObservationThreat { .. } => "observation_threat",
                                                ExitReason::PriceFloorStopLoss { .. } => "price_floor_sl",
                                                ExitReason::Beta3StopLoss { .. } => "beta3_sl",
                                                _ => "maker_exit",
                                            }.to_string();
                                            pos.alpha_run.clone()
                                        } else { String::new() };
                                        let same_run = guard.alpha_run.is_empty() || pos_alpha_run == guard.alpha_run;
                                        if same_run {
                                            guard.daily_realized_pnl += pnl_dollars;
                                            guard.all_time_pnl += pnl_dollars;
                                        }
                                        let cost = guard.get(&action.ticker)
                                            .map(|p| p.total_cost())
                                            .unwrap_or(0.0);
                                        guard.save_sync(); // Critical PnL update
                                        (cost, same_run)
                                    };
                                    if same_run {
                                        portfolio.record_pnl(pnl_dollars, cost, &action.event_ticker(), &action.side);
                                    }
                                    info!("[PosMgr] IOC exit filled {} contracts (taker fee: {}¢)", filled, resp.order.total_fees_cents());

                                    // Record exit in trade ledger (IOC exit fill)
                                    {
                                        let exit_price = if sell_revenue_cents > 0 && filled > 0 {
                                            sell_revenue_cents as f64 / (filled as f64 * 100.0)
                                        } else {
                                            action.price_cents as f64 / 100.0
                                        };
                                        let exit_reason_key = match &action.reason {
                                            ExitReason::EmergencyStopLoss { .. } => "emergency_stop_loss",
                                            ExitReason::StopLoss { .. } => "stop_loss",
                                            ExitReason::TakeProfit { .. } => "take_profit",
                                            ExitReason::TrailingStop { .. } => "trailing_stop",
                                            ExitReason::EdgeEvaporated { .. } => "edge_evaporated",
                                            ExitReason::MaxValue { .. } => "max_value",
                                            ExitReason::ObservationThreat { .. } => "observation_threat",
                                            ExitReason::PriceFloorStopLoss { .. } => "price_floor_sl",
                                            ExitReason::Beta3StopLoss { .. } => "beta3_sl",
                                            _ => "ioc_exit",
                                        };
                                        let mut ledger = trade_ledger.write().await;
                                        ledger.apply_execution_telemetry(
                                            &action.ticker, &action.exit_signal_at,
                                            action.ws_tick_count, action.ws_mae_cents, action.ws_mfe_cents,
                                        );
                                        ledger.record_exit(
                                            &action.ticker, exit_reason_key,
                                            exit_price, exit_fee,
                                            pnl_dollars, "",
                                        );
                                    }

                                    // Track taker fees
                                    {
                                        let mut mgr = order_manager.write().await;
                                        let fee_cents = resp.order.total_fees_cents();
                                        mgr.stats.total_taker_fees_cents += fee_cents;
                                    }
                                } else {
                                    // IOC returned OK but filled 0 contracts — no
                                    // liquidity on the book. Increment ESL fail count
                                    // and reset to "open" (capped at 5 retries).
                                    let mut guard = tracker.write().await;
                                    if let Some(pos) = guard.positions_mut().get_mut(&action.ticker) {
                                        pos.esl_fail_count += 1;
                                        warn!(
                                            "[PosMgr] IOC exit filled 0 for {} (status={}) — no liquidity, resetting to open (esl_fail {}/5)",
                                            action.ticker, resp.order.status, pos.esl_fail_count,
                                        );
                                        if pos.status == "exiting" {
                                            pos.status = "open".to_string();
                                        }
                                    }
                                    guard.save_async();
                                }
                            }
                            Err(e2) => {
                                let err_str = format!("{}", e2);
                                let is_market_closed = err_str.contains("market_closed") || err_str.contains("market closed");
                                let mut guard = tracker.write().await;
                                if let Some(pos) = guard.positions_mut().get_mut(&action.ticker) {
                                    if is_market_closed {
                                        // Market has closed — don't retry, let it settle
                                        warn!("[PosMgr] IOC sell failed for {} — market closed, will settle naturally", action.ticker);
                                        pos.esl_fail_count = 999; // prevent any further ESL retries
                                    } else {
                                        pos.esl_fail_count += 1;
                                        warn!(
                                            "[PosMgr] IOC sell failed for {}: {} — resetting to open (esl_fail {}/5)",
                                            action.ticker, e2, pos.esl_fail_count,
                                        );
                                    }
                                    if pos.status == "exiting" {
                                        pos.status = "open".to_string();
                                    }
                                }
                                guard.save_async();
                            }
                        }
                    }
                }
            }
        }
    }
}

// ─── Tests ───────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::position_tracker::ArbPosition;

    fn make_position(ticker: &str, yes_contracts: f64, yes_avg: f64) -> ArbPosition {
        let mut pos = ArbPosition::new(ticker, "Test market");
        pos.kalshi_yes.add(yes_contracts, yes_avg);
        pos
    }

    fn make_no_position(ticker: &str, no_contracts: f64, no_avg: f64) -> ArbPosition {
        let mut pos = ArbPosition::new(ticker, "Test market");
        pos.kalshi_no.add(no_contracts, no_avg);
        pos
    }

    #[test]
    fn test_settlement_yes_win() {
        let mgr = PositionManager::new(ExitConfig::from_env());
        let pos = make_position("TEST-YES", 100.0, 0.40);

        let status = MarketStatus {
            ticker: "TEST-YES".to_string(),
            status: "settled".to_string(),
            result: Some("yes".to_string()),
            last_price: None,
            yes_bid: None,
            yes_ask: None,
            close_time: None,
            expected_expiration_time: None,
        };

        let action = mgr.check_settlement(&pos, &status).unwrap();
        match &action.reason {
            ExitReason::Settlement { result, pnl_cents } => {
                assert_eq!(result, "yes");
                // 100 contracts * 100¢ payout - 100 * 40¢ cost = 6000¢ profit
                assert_eq!(*pnl_cents, 6000);
            }
            _ => panic!("Expected Settlement"),
        }
    }

    #[test]
    fn test_settlement_yes_loss() {
        let mgr = PositionManager::new(ExitConfig::from_env());
        let pos = make_position("TEST-LOSS", 100.0, 0.60);

        let status = MarketStatus {
            ticker: "TEST-LOSS".to_string(),
            status: "settled".to_string(),
            result: Some("no".to_string()),
            last_price: None,
            yes_bid: None,
            yes_ask: None,
            close_time: None,
            expected_expiration_time: None,
        };

        let action = mgr.check_settlement(&pos, &status).unwrap();
        match &action.reason {
            ExitReason::Settlement { result, pnl_cents } => {
                assert_eq!(result, "no");
                // 0 payout - 100 * 60¢ cost = -6000¢
                assert_eq!(*pnl_cents, -6000);
            }
            _ => panic!("Expected Settlement"),
        }
    }

    #[test]
    fn test_take_profit_yes() {
        let mgr = PositionManager::new(ExitConfig {
            take_profit_pct: 0.50,
            stop_loss_pct: 0.30,
            emergency_stop_loss_pct: 0.50,
            trailing_activate_pct: 0.25,
            trailing_drop_pct: 0.10,
            min_hold_secs: 0,
            enabled: true,
            high_cost_entry_threshold: 0.70,
            high_cost_stop_loss_pct: 0.10,
            stop_loss_enabled: true,
            take_profit_enabled: true,
            trailing_stop_enabled: true,
            sl_widen_distance: 0.03,
            sl_widen_pct: 0.25,
            sl_very_far_distance: 0.05,
            sl_very_far_pct: 0.35,
            hold_to_settlement_distance: 0.04,
            min_tick_room: 0.0,
            settlement_hold_hours: 0.0,
            ioc_exits: true,
            park_min_price: 0.0,
            park_max_hours: 0.0,
        });

        // Bought YES at 40¢. Max gain = 60¢. 50% of max gain = 30¢.
        // Current price = 73¢ → gain = 33¢ → 33/60 = 55% > 50% → trigger
        let pos = make_position("TEST-TP", 50.0, 0.40);
        let action = mgr.check_take_profit(&pos, 0.73, true);
        assert!(action.is_some(), "Should trigger take profit");
        assert!(matches!(action.unwrap().reason, ExitReason::TakeProfit { .. }));
    }

    #[test]
    fn test_take_profit_not_enough() {
        let mgr = PositionManager::new(ExitConfig {
            take_profit_pct: 0.50,
            stop_loss_pct: 0.30,
            emergency_stop_loss_pct: 0.50,
            trailing_activate_pct: 0.25,
            trailing_drop_pct: 0.10,
            min_hold_secs: 0,
            enabled: true,
            high_cost_entry_threshold: 0.70,
            high_cost_stop_loss_pct: 0.10,
            stop_loss_enabled: true,
            take_profit_enabled: true,
            trailing_stop_enabled: true,
            sl_widen_distance: 0.03,
            sl_widen_pct: 0.25,
            sl_very_far_distance: 0.05,
            sl_very_far_pct: 0.35,
            hold_to_settlement_distance: 0.04,
            min_tick_room: 0.0,
            settlement_hold_hours: 0.0,
            ioc_exits: true,
            park_min_price: 0.0,
            park_max_hours: 0.0,
        });

        // Bought YES at 40¢. Current = 55¢ → gain = 15¢ → 15/60 = 25% < 50%
        let pos = make_position("TEST-TP-NO", 50.0, 0.40);
        let action = mgr.check_take_profit(&pos, 0.55, true);
        assert!(action.is_none(), "Should not trigger take profit yet");
    }

    #[test]
    fn test_stop_loss_yes() {
        let mgr = PositionManager::new(ExitConfig {
            take_profit_pct: 0.50,
            stop_loss_pct: 0.30,
            emergency_stop_loss_pct: 0.50,
            trailing_activate_pct: 0.25,
            trailing_drop_pct: 0.10,
            min_hold_secs: 0,
            enabled: true,
            high_cost_entry_threshold: 0.70,
            high_cost_stop_loss_pct: 0.10,
            stop_loss_enabled: true,
            take_profit_enabled: true,
            trailing_stop_enabled: true,
            sl_widen_distance: 0.03,
            sl_widen_pct: 0.25,
            sl_very_far_distance: 0.05,
            sl_very_far_pct: 0.35,
            hold_to_settlement_distance: 0.04,
            min_tick_room: 0.0,
            settlement_hold_hours: 0.0,
            ioc_exits: true,
            park_min_price: 0.0,
            park_max_hours: 0.0,
        });

        // Bought YES at 50¢. Current = 33¢ → 50c is in 50-59c tier (5% SL, floor=47c).
        // Price 33¢ < 47¢ floor → triggers PriceFloorStopLoss
        let pos = make_position("TEST-SL", 100.0, 0.50);
        let action = mgr.check_stop_loss(&pos, 0.33, true);
        assert!(action.is_some(), "Should trigger price floor stop loss");
        assert!(matches!(action.unwrap().reason, ExitReason::PriceFloorStopLoss { .. }));
    }

    #[test]
    fn test_stop_loss_no_position() {
        let mgr = PositionManager::new(ExitConfig {
            take_profit_pct: 0.50,
            stop_loss_pct: 0.30,
            emergency_stop_loss_pct: 0.50,
            trailing_activate_pct: 0.25,
            trailing_drop_pct: 0.10,
            min_hold_secs: 0,
            enabled: true,
            high_cost_entry_threshold: 0.70,
            high_cost_stop_loss_pct: 0.10,
            stop_loss_enabled: true,
            take_profit_enabled: true,
            trailing_stop_enabled: true,
            sl_widen_distance: 0.03,
            sl_widen_pct: 0.25,
            sl_very_far_distance: 0.05,
            sl_very_far_pct: 0.35,
            hold_to_settlement_distance: 0.04,
            min_tick_room: 0.0,
            settlement_hold_hours: 0.0,
            ioc_exits: true,
            park_min_price: 0.0,
            park_max_hours: 0.0,
        });

        // Bought NO at 0.60 (= YES at 40¢ entry). Entry cost = 60c (60-69c tier, floor=10c).
        // Current YES = 0.60 → NO = 40c. 40c > 10c floor → does NOT trigger floor SL.
        let pos = make_no_position("TEST-SL-NO", 100.0, 0.60);
        let action = mgr.check_stop_loss(&pos, 0.60, true);
        assert!(action.is_none(), "Floor SL should not trigger — NO price 40c > 10c floor");

        // Now test with YES price = 0.92 → NO = 8c. 8c < 10c floor → triggers PriceFloorStopLoss
        let action2 = mgr.check_stop_loss(&pos, 0.92, true);
        assert!(action2.is_some(), "Price floor SL should trigger — NO price 8c < 10c floor");
        assert!(matches!(action2.unwrap().reason, ExitReason::PriceFloorStopLoss { .. }));
    }

    #[test]
    fn test_trailing_stop() {
        let mut mgr = PositionManager::new(ExitConfig {
            take_profit_pct: 0.90, // high, so take-profit won't fire
            stop_loss_pct: 0.90,   // high, so stop-loss won't fire
            emergency_stop_loss_pct: 0.95,
            trailing_activate_pct: 0.20,
            trailing_drop_pct: 0.10,
            min_hold_secs: 0,
            enabled: true,
            high_cost_entry_threshold: 0.70,
            high_cost_stop_loss_pct: 0.10,
            stop_loss_enabled: true,
            take_profit_enabled: true,
            trailing_stop_enabled: true,
            sl_widen_distance: 0.03,
            sl_widen_pct: 0.25,
            sl_very_far_distance: 0.05,
            sl_very_far_pct: 0.35,
            hold_to_settlement_distance: 0.04,
            min_tick_room: 0.0,
            settlement_hold_hours: 0.0,
            ioc_exits: true,
            park_min_price: 0.0,
            park_max_hours: 0.0,
        });

        // Bought YES at 50¢.
        let pos = make_position("TEST-TS", 100.0, 0.50);

        // Price rises to 75¢ (50% gain, activates trailing)
        let action = mgr.check_trailing_stop(&pos, 0.75, true, None);
        assert!(action.is_none(), "Should not trigger yet, just setting high water");
        assert_eq!(*mgr.high_water.get("TEST-TS").unwrap(), 0.75);

        // Price drops to 66¢ (12% drop from 75¢ high, > 10% threshold)
        let action = mgr.check_trailing_stop(&pos, 0.66, true, None);
        assert!(action.is_some(), "Should trigger trailing stop");
    }

    #[test]
    fn test_no_settlement_on_open_market() {
        let mgr = PositionManager::new(ExitConfig::from_env());
        let pos = make_position("OPEN-MKT", 100.0, 0.40);

        let status = MarketStatus {
            ticker: "OPEN-MKT".to_string(),
            status: "open".to_string(),
            result: None,
            last_price: Some(55),
            yes_bid: Some(53),
            yes_ask: Some(57),
            close_time: None,
            expected_expiration_time: None,
        };

        assert!(mgr.check_settlement(&pos, &status).is_none());
    }

    #[test]
    fn test_stop_loss_no_pnl_bounded() {
        // Regression test: P&L for NO stop-loss must be bounded by cost basis.
        // Bug: formula used entry_price (YES ref) instead of entry_no, inflating
        // the dollar loss by ~4x for cheap NO positions.
        let mgr = PositionManager::new(ExitConfig {
            take_profit_pct: 0.90,
            stop_loss_pct: 0.30,
            emergency_stop_loss_pct: 0.50,
            trailing_activate_pct: 0.90,
            trailing_drop_pct: 0.90,
            min_hold_secs: 0,
            enabled: true,
            high_cost_entry_threshold: 0.70,
            high_cost_stop_loss_pct: 0.10,
            stop_loss_enabled: true,
            take_profit_enabled: true,
            trailing_stop_enabled: true,
            sl_widen_distance: 0.03,
            sl_widen_pct: 0.25,
            sl_very_far_distance: 0.05,
            sl_very_far_pct: 0.35,
            hold_to_settlement_distance: 0.04,
            min_tick_room: 0.0,
            settlement_hold_hours: 0.0,
            ioc_exits: true,
            park_min_price: 0.0,
            park_max_hours: 0.0,
        });

        // Bought NO at 19¢ (2283 contracts, cost = $433.77)
        // YES price rises from 81¢ to ~89¢ → NO drops from 19¢ to 11¢
        // loss = (19-11)/19 = 42% > 30% threshold → triggers stop loss
        let pos = make_no_position("TEST-SL-NO-PNL", 2283.0, 0.19);
        let action = mgr.check_stop_loss(&pos, 0.89, true);
        assert!(action.is_some(), "Should trigger stop loss");

        let action = action.unwrap();
        let pnl_dollars = action.unrealized_pnl_cents as f64 / 100.0;
        // Max loss = cost_basis = 2283 * 0.19 = $433.77
        // The P&L must be negative but bounded by cost
        assert!(pnl_dollars < 0.0, "P&L should be negative");
        assert!(pnl_dollars > -434.0,
            "P&L ${:.2} exceeds max possible loss of $433.77 — regression!", pnl_dollars);
    }

    #[test]
    fn test_trailing_stop_no_pnl_correct() {
        // Regression test: trailing stop on NO must use NO-scale entry price.
        // Bug: (favorable_price_NO - entry_price_YES) gave wildly wrong results.
        let mut mgr = PositionManager::new(ExitConfig {
            take_profit_pct: 0.99,
            stop_loss_pct: 0.99,
            emergency_stop_loss_pct: 0.99,
            trailing_activate_pct: 0.25,
            trailing_drop_pct: 0.10,
            min_hold_secs: 0,
            enabled: true,
            high_cost_entry_threshold: 0.70,
            high_cost_stop_loss_pct: 0.10,
            stop_loss_enabled: true,
            take_profit_enabled: true,
            trailing_stop_enabled: true,
            sl_widen_distance: 0.03,
            sl_widen_pct: 0.25,
            sl_very_far_distance: 0.05,
            sl_very_far_pct: 0.35,
            hold_to_settlement_distance: 0.04,
            min_tick_room: 0.0,
            settlement_hold_hours: 0.0,
            ioc_exits: true,
            park_min_price: 0.0,
            park_max_hours: 0.0,
        });

        // Bought NO at 19¢ (2283 contracts, cost $433.77)
        // dominant_side returns entry_price = 1.0 - 0.19 = 0.81 (YES ref)
        let pos = make_no_position("TEST-TS-NO", 2283.0, 0.19);

        // NO price rises to 29¢ (YES drops to 71¢) → gain = (29-19)/19 = 52.6% ✓
        let _ = mgr.check_trailing_stop(&pos, 0.71, true, None);
        // high_water should be set to favorable_price = 1.0 - 0.71 = 0.29
        assert!((mgr.high_water["TEST-TS-NO"] - 0.29).abs() < 0.01);

        // NO drops to 24¢ (YES rises to 76¢) → drop = (29-24)/29 = 17% > 10% → fires
        let action = mgr.check_trailing_stop(&pos, 0.76, true, None);
        assert!(action.is_some(), "Should trigger trailing stop");

        let action = action.unwrap();
        let pnl_dollars = action.unrealized_pnl_cents as f64 / 100.0;
        // Correct P&L: (24¢ - 19¢) × 2283 = +$114.15 (still profitable!)
        let expected = (0.24 - 0.19) * 2283.0; // = $114.15
        assert!((pnl_dollars - expected).abs() < 1.0,
            "Trailing stop NO P&L: got ${:.2}, expected ~${:.2}", pnl_dollars, expected);
        assert!(pnl_dollars > 0.0, "Position should be profitable, not show impossible loss");
    }
}
