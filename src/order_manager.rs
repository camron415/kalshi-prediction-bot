//! order_manager.rs
//!
//! Manages the lifecycle of maker (GTC + post_only) orders:
//!
//! 1. **Place** — Submits GTC+post_only orders that rest on the book as maker
//! 2. **Track** — Keeps an in-memory registry of all pending orders
//! 3. **Fill detection** — Processes fill notifications from WebSocket `fill` channel
//! 4. **Poll fallback** — Periodically polls unfilled orders via REST as backup
//! 5. **Reprice** — Amends stale orders if the market has moved
//! 6. **Timeout** — Cancels orders that haven't filled within max_order_age
//! 7. **Cleanup** — Removes completed/canceled orders from the registry
//!
//! Architecture:
//! - The main loop calls `place_maker_buy()` / `place_maker_sell()` instead of IOC
//! - A background task calls `poll_and_maintain()` every N seconds
//! - The WS monitor sends fill events via `process_fill()`
//! - When an order fills, the callback updates position_tracker + portfolio

use crate::kalshi::{KalshiApiClient, KalshiOrderResponse};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tracing::{debug, info, warn};

// ─── Configuration ───────────────────────────────────────────────

/// How long a maker order is allowed to rest before being canceled (seconds).
const DEFAULT_MAX_ORDER_AGE_SECS: u64 = 360; // 6 min — slightly longer than cycle for fill time

/// Fill rate threshold below which we switch to aggressive (bid+1) pricing.
/// At 1-contract alpha scale, queue position matters more than fee savings.
/// Alpha 15: raised from 0.30 — with tighter filters, every fill counts more.
pub const AGGRESSIVE_FILL_RATE_THRESHOLD: f64 = 0.50;

/// Per-ticker cooldown (seconds) after a stale cancel on an unfilled entry.
/// Prevents re-entering the same illiquid ticker immediately.
/// Override with STALE_CANCEL_COOLDOWN_SECS env var.
const DEFAULT_STALE_CANCEL_COOLDOWN_SECS: u64 = 60; // 1 min — allow fast reattempt

/// After this many stale cancels on the same ticker in a session, apply extended cooldown.
/// Prevents chronically unfillable tickers (e.g. order placed at ceiling price) from
/// consuming "already pending" slots with a 60s spin-wait loop.
/// Override with STALE_CANCEL_STRIKE_THRESHOLD env var.
const DEFAULT_STALE_CANCEL_STRIKE_THRESHOLD: u32 = 3;

/// Extended cooldown duration (seconds) after exceeding the stale cancel threshold.
/// 30-minute freeze prevents a pathological ticker from dominating the session.
/// Override with STALE_CANCEL_ESCALATED_COOLDOWN_SECS env var.
const DEFAULT_STALE_CANCEL_ESCALATED_COOLDOWN_SECS: u64 = 1800;

/// How often the poll loop checks pending orders (seconds).
pub const POLL_INTERVAL_SECS: u64 = 15;

/// How far the market can move before we reprice a resting order (cents).
/// Alpha 11: lowered from 2 — reprice on ANY 1¢ move to stay competitive.
const REPRICE_THRESHOLD_CENTS: i64 = 1;

/// If a resting order hasn't been repriced in this many seconds, force a reprice
/// (nudge by +1¢ for buys, -1¢ for sells) to refresh queue position.
/// Alpha 11: avg fill time was 124s; 120s forces a nudge before timeout.
const TIME_BASED_REPRICE_SECS: u64 = 120;

// ─── Fill Escalation Configuration ───────────────────────────────

/// How often (seconds) to escalate entry order price by +1¢.
/// Faster than TIME_BASED_REPRICE — escalation is deliberate, not a nudge.
const DEFAULT_ESCALATION_INTERVAL_SECS: u64 = 30;

/// After this many seconds, unfilled maker entries switch to IOC taker.
/// IOC fills at ask price (within profitability ceiling).
const DEFAULT_MAKER_PATIENCE_SECS: u64 = 90;

/// Minimum expected profit (cents) to allow entry at escalated price.
/// max_entry_cents = floor(our_probability * 100) - MIN_PROFIT_BUFFER_CENTS
const DEFAULT_MIN_PROFIT_BUFFER_CENTS: i64 = 3;

// ─── Pending Order ───────────────────────────────────────────────

/// An order we've placed that may still be resting on the book.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingOrder {
    /// Kalshi order_id (from create response)
    pub order_id: String,
    /// Market ticker
    pub ticker: String,
    /// "buy" or "sell"
    pub action: String,
    /// "yes" or "no"
    pub side: String,
    /// Price we posted at (cents)
    pub price_cents: i64,
    /// Total contracts requested
    pub total_count: i64,
    /// How many have filled so far
    pub filled_count: i64,
    /// When this order was placed (Unix epoch secs)
    pub placed_at: u64,
    /// The question/title for position tracking
    pub question: String,
    /// Event ticker for portfolio risk tracking
    pub event_ticker: String,
    /// Expected edge (from signal) for logging
    pub expected_edge: f64,
    /// Score from signal
    pub score: f64,
    /// Whether this is an entry (buy) or exit (sell) order
    pub is_exit: bool,
    /// Current order status from Kalshi: "resting", "executed", "canceled"
    pub status: String,
    /// Distance from spot to strike at signal time (fraction, e.g. 0.03 = 3%)
    pub strike_distance: f64,
    /// Cumulative contracts reported by WebSocket fill events.
    /// Used to prevent double-counting: filled_count = max(ws_fill_total, api_fill_total)
    #[serde(default)]
    pub ws_fill_total: i64,
    // ─── Signal risk metrics (for accurate ledger on deferred fills) ───
    #[serde(default)]
    pub signal_research_prob: f64,
    #[serde(default)]
    pub signal_market_prob: f64,
    #[serde(default)]
    pub signal_confidence: f64,
    #[serde(default)]
    pub signal_z_score: f64,
    #[serde(default)]
    pub signal_r_score: f64,
    #[serde(default)]
    pub signal_kelly: f64,
    #[serde(default)]
    pub signal_ev: f64,
    #[serde(default)]
    pub signal_stat_model: bool,
    #[serde(default)]
    pub signal_reasoning: String,
    #[serde(default)]
    pub signal_volume_24h: u64,
    // ─── Fill escalation fields ───
    /// Maximum entry price (cents) that maintains profitability.
    /// Escalation and IOC fallback will never exceed this.
    #[serde(default)]
    pub max_entry_cents: i64,
    /// Number of escalation steps applied (each step is +1¢).
    #[serde(default)]
    pub escalation_step: u64,
    /// Epoch secs when the last escalation occurred.
    #[serde(default)]
    pub last_escalation_at: u64,
    /// Orderbook spread at signal time (yes_ask - yes_bid, cents).
    #[serde(default)]
    pub entry_spread_cents: i64,
    /// Best bid on our side at signal time (cents).
    #[serde(default)]
    pub entry_bid_cents: i64,
    /// Best ask on our side at signal time (cents).
    #[serde(default)]
    pub entry_ask_cents: i64,
}

impl PendingOrder {
    pub fn remaining(&self) -> i64 {
        self.total_count - self.filled_count
    }

    pub fn is_complete(&self) -> bool {
        self.status == "executed" || self.status == "canceled" || self.remaining() <= 0
    }

    pub fn age_secs(&self) -> u64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        now.saturating_sub(self.placed_at)
    }
}

// ─── Fill Event (from WebSocket) ─────────────────────────────────

/// A fill notification received from the WebSocket `fill` channel.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct FillEvent {
    pub order_id: String,
    pub ticker: String,
    pub side: String,
    pub action: String,
    pub count: i64,
    pub yes_price: Option<i64>,
    pub no_price: Option<i64>,
    pub taker_fees: Option<i64>,
    pub maker_fees: Option<i64>,
}

// ─── Fill-Rate Telemetry ─────────────────────────────────────────

/// Lightweight fill-rate statistics for data-driven tuning.
/// Persisted to data/fill_stats.json every scoreboard refresh.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FillRateStats {
    // ── Order counts ─────────────────────
    /// Total entry (buy) maker orders placed
    pub entry_orders_placed: u64,
    /// Total exit (sell) maker orders placed
    pub exit_orders_placed: u64,
    /// Entry orders that fully filled
    pub entry_orders_filled: u64,
    /// Exit orders that fully filled
    pub exit_orders_filled: u64,
    /// Orders that were canceled (timed out)
    pub orders_canceled: u64,
    /// Orders with partial fills at time of cancel
    pub partial_fill_cancels: u64,

    // ── Contract counts ──────────────────
    /// Total entry contracts requested
    pub entry_contracts_requested: u64,
    /// Total entry contracts actually filled
    pub entry_contracts_filled: u64,
    /// Total exit contracts requested
    pub exit_contracts_requested: u64,
    /// Total exit contracts actually filled
    pub exit_contracts_filled: u64,

    // ── Timing ───────────────────────────
    /// Sum of fill times (seconds) for completed orders (for computing average)
    pub total_fill_time_secs: u64,
    /// Count of fully-filled orders (for computing average)
    pub filled_order_count: u64,

    // ── Execution events ─────────────────
    /// Times an order was repriced
    pub reprices: u64,
    /// Fills detected via WebSocket (real-time)
    pub ws_fills: u64,
    /// Fills detected via REST poll (fallback)
    pub rest_fills: u64,
    /// Maker orders rejected (post_only violation)
    pub maker_rejections: u64,
    /// IOC fallback exits used (maker exit failed)
    pub ioc_fallbacks: u64,
    /// Intentional IOC entries (Strategy J: IOC-first for threshold ≤92c)
    #[serde(default)]
    pub ioc_entries: u64,
    /// IOC entries that failed spread guard (fell back to maker)
    #[serde(default)]
    pub ioc_spread_rejects: u64,

    // ── Spread telemetry ─────────────────
    /// Histogram of orderbook spreads on IOC spread rejects: spread_cents → count
    #[serde(default)]
    pub spread_reject_histogram: HashMap<String, u64>,
    /// Histogram of orderbook spreads on successful IOC fills: spread_cents → count
    #[serde(default)]
    pub spread_fill_histogram: HashMap<String, u64>,

    // ── Fee tracking ─────────────────────
    /// Total maker fees paid (cents, from API)
    pub total_maker_fees_cents: i64,
    /// Total taker fees paid on IOC fallbacks (cents)
    pub total_taker_fees_cents: i64,
}

impl FillRateStats {
    /// Fill rate for entry orders (0.0 – 1.0)
    pub fn entry_fill_rate(&self) -> f64 {
        if self.entry_orders_placed == 0 { return 0.0; }
        self.entry_orders_filled as f64 / self.entry_orders_placed as f64
    }

    /// Fill rate for exit orders (0.0 – 1.0)
    pub fn exit_fill_rate(&self) -> f64 {
        if self.exit_orders_placed == 0 { return 0.0; }
        self.exit_orders_filled as f64 / self.exit_orders_placed as f64
    }

    /// Contract fill rate for entries (0.0 – 1.0)
    pub fn entry_contract_fill_rate(&self) -> f64 {
        if self.entry_contracts_requested == 0 { return 0.0; }
        self.entry_contracts_filled as f64 / self.entry_contracts_requested as f64
    }

    /// Average time-to-fill in seconds, or None if no data
    pub fn avg_fill_time_secs(&self) -> Option<f64> {
        if self.filled_order_count == 0 { return None; }
        Some(self.total_fill_time_secs as f64 / self.filled_order_count as f64)
    }

    /// Total fees in dollars
    pub fn total_fees_dollars(&self) -> f64 {
        (self.total_maker_fees_cents + self.total_taker_fees_cents) as f64 / 100.0
    }

    /// Load from disk (or default if missing)
    pub fn load() -> Self {
        let path = "data/fill_stats.json";
        match std::fs::read_to_string(path) {
            Ok(data) => serde_json::from_str(&data).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// Save to disk
    pub fn save(&self) {
        let path = "data/fill_stats.json";
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }
}

// ─── Order Manager ───────────────────────────────────────────────

/// Manages all pending maker orders.
pub struct OrderManager {
    /// All pending orders keyed by order_id
    pub pending: HashMap<String, PendingOrder>,
    /// Max age before auto-cancel
    max_order_age_secs: u64,
    /// Fill-rate telemetry (persisted across restarts)
    pub stats: FillRateStats,
    /// Per-ticker cooldown after stale cancel: ticker → cooldown_expires (epoch secs)
    stale_cancel_cooldowns: HashMap<String, u64>,
    /// Configurable stale cancel cooldown duration
    stale_cancel_cooldown_secs: u64,
    /// Per-ticker stale cancel count this session (resets on bot restart).
    /// Used to detect chronically unfillable tickers and apply extended cooldown.
    stale_cancel_counts: HashMap<String, u32>,
    /// After this many stale cancels on the same ticker, escalate to extended cooldown.
    stale_cancel_strike_threshold: u32,
    /// Extended cooldown duration (seconds) when strike threshold is exceeded.
    stale_cancel_escalated_cooldown_secs: u64,
    /// How often to escalate entry price by +1¢
    pub escalation_interval_secs: u64,
    /// After this many seconds, switch unfilled maker entries to IOC
    pub maker_patience_secs: u64,
    /// Minimum profit buffer (cents) for escalation ceiling
    pub min_profit_buffer_cents: i64,
}

impl OrderManager {
    pub fn new() -> Self {
        let max_age = std::env::var("MAKER_ORDER_MAX_AGE_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_MAX_ORDER_AGE_SECS);

        let stale_cooldown = std::env::var("STALE_CANCEL_COOLDOWN_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_STALE_CANCEL_COOLDOWN_SECS);

        let strike_threshold = std::env::var("STALE_CANCEL_STRIKE_THRESHOLD")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_STALE_CANCEL_STRIKE_THRESHOLD);

        let escalated_cooldown = std::env::var("STALE_CANCEL_ESCALATED_COOLDOWN_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_STALE_CANCEL_ESCALATED_COOLDOWN_SECS);

        let escalation_interval = std::env::var("ESCALATION_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_ESCALATION_INTERVAL_SECS);

        let maker_patience = std::env::var("MAKER_PATIENCE_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_MAKER_PATIENCE_SECS);

        let min_profit_buffer = std::env::var("MIN_PROFIT_BUFFER_CENTS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_MIN_PROFIT_BUFFER_CENTS);

        info!("[OrderMgr] max_order_age={}s, stale_cooldown={}s (→{}s after {} strikes), escalation={}s, maker_patience={}s, profit_buffer={}¢",
            max_age, stale_cooldown, escalated_cooldown, strike_threshold, escalation_interval, maker_patience, min_profit_buffer);

        Self {
            pending: HashMap::new(),
            max_order_age_secs: max_age,
            stats: FillRateStats::load(),
            stale_cancel_cooldowns: HashMap::new(),
            stale_cancel_cooldown_secs: stale_cooldown,
            stale_cancel_counts: HashMap::new(),
            stale_cancel_strike_threshold: strike_threshold,
            stale_cancel_escalated_cooldown_secs: escalated_cooldown,
            escalation_interval_secs: escalation_interval,
            maker_patience_secs: maker_patience,
            min_profit_buffer_cents: min_profit_buffer,
        }
    }

    /// Register a newly-placed order in the pending registry.
    pub fn track_order(&mut self, order: PendingOrder) {
        info!(
            "[OrderMgr] Tracking {} {} {} @{}¢ x{} (order_id={})",
            order.action, order.side, order.ticker, order.price_cents,
            order.total_count, order.order_id,
        );
        // Telemetry: track order placement
        if order.is_exit {
            self.stats.exit_orders_placed += 1;
            self.stats.exit_contracts_requested += order.total_count as u64;
        } else {
            self.stats.entry_orders_placed += 1;
            self.stats.entry_contracts_requested += order.total_count as u64;
        }
        self.pending.insert(order.order_id.clone(), order);
    }

    /// Build a PendingOrder from a Kalshi order response + context.
    /// `requested_count` is the number of contracts we asked for — used as
    /// fallback when the API omits `place_count` (common on create).
    pub fn pending_from_response(
        resp: &KalshiOrderResponse,
        ticker: &str,
        question: &str,
        event_ticker: &str,
        expected_edge: f64,
        score: f64,
        is_exit: bool,
        requested_count: i64,
        strike_distance: f64,
        // Fallback price in cents (what we sent to the API), used when the API
        // response omits yes_price/no_price (Kalshi v2 dollar-string migration).
        sent_price_cents: i64,
    ) -> PendingOrder {
        let order = &resp.order;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        // Compute total_count reliably:
        //  1. place_count from the API (sometimes present)
        //  2. remaining_count + filled_count (always correct when both present)
        //  3. Fall back to our requested_count
        let filled = order.filled_count();
        let total = order.place_count
            .filter(|&c| c > 0)
            .or_else(|| order.remaining_count.map(|r| r + filled))
            .unwrap_or(requested_count);

        // For price tracking, use the price relevant to the side we're on.
        // NO-side orders: use no_price (what we pay), not yes_price.
        // Falls back to sent_price_cents if the API response omits both
        // (Kalshi v2 dollar-string migration).
        let price_cents = if order.side == "no" {
            order.no_price.or(order.yes_price.map(|y| 100 - y)).unwrap_or(sent_price_cents)
        } else {
            order.yes_price.or(order.no_price.map(|n| 100 - n)).unwrap_or(sent_price_cents)
        };
        if price_cents == 0 {
            tracing::warn!(
                "[OrderMgr] ⚠️ price_cents=0 for {} (side={}) — API response had no price, fallback also 0",
                ticker, order.side,
            );
        }

        PendingOrder {
            order_id: order.order_id.clone(),
            ticker: ticker.to_string(),
            action: order.action.clone(),
            side: order.side.clone(),
            price_cents,
            total_count: total,
            filled_count: filled,
            placed_at: now,
            question: question.to_string(),
            event_ticker: event_ticker.to_string(),
            expected_edge,
            score,
            is_exit,
            status: order.status.clone(),
            strike_distance,
            ws_fill_total: filled,
            signal_research_prob: 0.0,
            signal_market_prob: 0.0,
            signal_confidence: 0.0,
            signal_z_score: 0.0,
            signal_r_score: 0.0,
            signal_kelly: 0.0,
            signal_ev: 0.0,
            signal_stat_model: false,
            signal_reasoning: String::new(),
            signal_volume_24h: 0,
            max_entry_cents: 0,  // Caller should set via .max_entry_cents = ...
            escalation_step: 0,
            last_escalation_at: now,
            entry_spread_cents: 0,
            entry_bid_cents: 0,
            entry_ask_cents: 0,
        }
    }

    /// Process a fill event from the WebSocket.
    /// Returns Some(PendingOrder) if the order is now fully filled.
    pub fn process_fill(&mut self, fill: &FillEvent) -> Option<PendingOrder> {
        if let Some(order) = self.pending.get_mut(&fill.order_id) {
            // Guard: if order already completed, don't re-trigger position creation.
            let was_complete = order.filled_count >= order.total_count;

            // Track WS fills cumulatively (separate from REST absolute count).
            // filled_count = max(ws_cumulative, api_absolute) to prevent
            // double-counting when both paths report the same fills.
            order.ws_fill_total += fill.count;
            order.filled_count = order.ws_fill_total.max(order.filled_count);

            // Telemetry: count contracts filled + WS fill source
            self.stats.ws_fills += 1;
            if order.is_exit {
                self.stats.exit_contracts_filled += fill.count as u64;
            } else {
                self.stats.entry_contracts_filled += fill.count as u64;
            }
            if let Some(mf) = fill.maker_fees {
                self.stats.total_maker_fees_cents += mf;
            }
            if let Some(tf) = fill.taker_fees {
                self.stats.total_taker_fees_cents += tf;
            }

            info!(
                "[OrderMgr] 🔔 FILL: {} {} {} — {}/{} filled (ws_total={}, order_id={})",
                order.action, order.side, order.ticker,
                order.filled_count, order.total_count, order.ws_fill_total, order.order_id,
            );

            if order.filled_count >= order.total_count && !was_complete {
                order.status = "executed".to_string();
                // Telemetry: record fill completion + time
                if order.is_exit {
                    self.stats.exit_orders_filled += 1;
                } else {
                    self.stats.entry_orders_filled += 1;
                }
                self.stats.filled_order_count += 1;
                self.stats.total_fill_time_secs += order.age_secs();

                info!(
                    "[OrderMgr] ✅ FULLY FILLED: {} {} {} @{}¢ x{} (fill_time={}s)",
                    order.action, order.side, order.ticker,
                    order.price_cents, order.total_count, order.age_secs(),
                );
                return Some(order.clone());
            }
        } else {
            debug!("[OrderMgr] Fill for unknown order_id={}", fill.order_id);
        }
        None
    }

    /// Poll all pending orders via REST API and update their status.
    /// Returns a list of orders that have been fully filled since last poll.
    pub async fn poll_pending_orders(&mut self, kalshi: &KalshiApiClient) -> Vec<PendingOrder> {
        let mut newly_filled = Vec::new();
        let order_ids: Vec<String> = self.pending.keys().cloned().collect();

        for order_id in order_ids {
            let was_complete = self.pending.get(&order_id)
                .map(|o| o.is_complete())
                .unwrap_or(true);
            if was_complete {
                continue;
            }

            match kalshi.get_order(&order_id).await {
                Ok(resp) => {
                    if let Some(order) = self.pending.get_mut(&order_id) {
                        let old_filled = order.filled_count;
                        let api_filled = resp.order.filled_count();
                        // Kalshi sometimes returns taker/maker_fill_count as None
                        // even for fully executed orders. Fallback: if status is
                        // "executed" and API says 0 filled, use total_count.
                        order.filled_count = if api_filled == 0 && resp.order.status == "executed" {
                            order.total_count
                        } else if api_filled > 0 {
                            api_filled
                        } else {
                            // Still resting / unknown — use remaining_count if available
                            resp.order.remaining_count
                                .map(|r| order.total_count - r)
                                .unwrap_or(old_filled)
                        };
                        order.status = resp.order.status.clone();

                        if order.filled_count > old_filled {
                            info!(
                                "[OrderMgr] Poll update: {} {} {} — {}/{} filled (was {})",
                                order.action, order.side, order.ticker,
                                order.filled_count, order.total_count, old_filled,
                            );
                        }

                        if order.is_complete() && !was_complete {
                            info!(
                                "[OrderMgr] ✅ Order complete (via poll): {} {} {} status={}",
                                order.action, order.side, order.ticker, order.status,
                            );
                            newly_filled.push(order.clone());
                        }
                    }
                }
                Err(e) => {
                    warn!("[OrderMgr] Failed to poll order {}: {}", order_id, e);
                }
            }

            // Respect rate limit
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        }

        newly_filled
    }

    /// Cancel orders that have been resting too long.
    /// Returns the list of canceled orders (may have partial fills).
    pub async fn cancel_stale_orders(&mut self, kalshi: &KalshiApiClient) -> Vec<PendingOrder> {
        let mut to_cancel = Vec::new();

        for (order_id, order) in &self.pending {
            if order.is_complete() {
                continue;
            }
            if order.age_secs() >= self.max_order_age_secs {
                to_cancel.push(order_id.clone());
            }
        }

        let mut canceled = Vec::new();
        for order_id in to_cancel {
            match kalshi.cancel_order(&order_id).await {
                Ok(resp) => {
                    if let Some(order) = self.pending.get_mut(&order_id) {
                        order.filled_count = resp.order.filled_count();
                        order.status = "canceled".to_string();
                        // Telemetry: track cancels and partial fills
                        self.stats.orders_canceled += 1;
                        if order.filled_count > 0 {
                            self.stats.partial_fill_cancels += 1;
                            // Count whatever did fill
                            if order.is_exit {
                                self.stats.exit_contracts_filled += order.filled_count as u64;
                            } else {
                                self.stats.entry_contracts_filled += order.filled_count as u64;
                            }
                        }
                        info!(
                            "[OrderMgr] ⏰ STALE CANCEL: {} {} {} — filled {}/{} before cancel (age={}s)",
                            order.action, order.side, order.ticker,
                            order.filled_count, order.total_count, order.age_secs(),
                        );

                        // Per-ticker cooldown: block re-entry after unfilled stale cancel.
                        // Adaptive: after STALE_CANCEL_STRIKE_THRESHOLD cancels on the same
                        // ticker this session, switch to extended cooldown to stop spin-waiting
                        // on chronically unfillable tickers (e.g. order locked at ceiling price).
                        if !order.is_exit && order.filled_count == 0 {
                            let count = self.stale_cancel_counts
                                .entry(order.ticker.clone())
                                .or_insert(0);
                            *count += 1;
                            let cooldown = if *count >= self.stale_cancel_strike_threshold {
                                self.stale_cancel_escalated_cooldown_secs
                            } else {
                                self.stale_cancel_cooldown_secs
                            };
                            let now_epoch = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap()
                                .as_secs();
                            let expires = now_epoch + cooldown;
                            info!(
                                "[OrderMgr] 🧊 Stale cooldown: {} → {}s (strike {}/{}{})",
                                order.ticker, cooldown, *count,
                                self.stale_cancel_strike_threshold,
                                if *count >= self.stale_cancel_strike_threshold { " ⚡EXTENDED" } else { "" },
                            );
                            self.stale_cancel_cooldowns.insert(order.ticker.clone(), expires);
                        }

                        canceled.push(order.clone());
                    }
                }
                Err(e) => {
                    warn!("[OrderMgr] Failed to cancel stale order {}: {}", order_id, e);
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        }

        canceled
    }

    /// Reprice resting orders: entry orders use escalation, exit orders use market-move/time-nudge.
    /// `current_prices` maps ticker → current best price (in cents) for our side.
    /// Returns entry orders that need IOC fallback (e.g. escalation hit "post only cross").
    pub async fn reprice_orders(
        &mut self,
        kalshi: &KalshiApiClient,
        current_prices: &HashMap<String, i64>,
    ) -> Vec<PendingOrder> {
        let mut escalation_ioc_fallbacks: Vec<PendingOrder> = Vec::new();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let order_ids: Vec<String> = self.pending.keys().cloned().collect();

        for order_id in order_ids {
            let (ticker, price_cents, action, side, order_age, is_exit, max_entry, last_esc, esc_step) = {
                let order = match self.pending.get(&order_id) {
                    Some(o) if !o.is_complete() => o,
                    _ => continue,
                };
                (order.ticker.clone(), order.price_cents, order.action.clone(),
                 order.side.clone(), order.age_secs(), order.is_exit,
                 order.max_entry_cents, order.last_escalation_at, order.escalation_step)
            };

            // Current price is optional for entry orders (WS may not be subscribed
            // to pending-order tickers yet). Entry escalation is time-based and
            // doesn't strictly require live prices. Exit repricing does.
            let current = current_prices.get(&ticker).copied();

            // ═══════════════════════════════════════════════════
            // ENTRY ORDERS: use fill escalation (+1¢ every interval)
            // ═══════════════════════════════════════════════════
            if !is_exit && max_entry > 0 {
                let time_since_last_esc = now.saturating_sub(last_esc);
                let should_escalate = time_since_last_esc >= self.escalation_interval_secs;

                // Also follow market if it moved up (don't let our bid fall behind)
                let market_moved_up = current
                    .map(|c| action == "buy" && c > price_cents + REPRICE_THRESHOLD_CENTS)
                    .unwrap_or(false);

                if !should_escalate && !market_moved_up {
                    continue;
                }

                // Compute new price: either follow market or escalate +1¢
                let new_price = if market_moved_up && current.unwrap_or(0) > price_cents + 1 {
                    // Market moved significantly — jump to follow it
                    (current.unwrap_or(0) - 1).max(1).min(99)
                } else if should_escalate {
                    // Scheduled escalation: +1¢
                    (price_cents + 1).max(1).min(99)
                } else {
                    continue;
                };

                // Cap at profitability ceiling
                let capped_price = new_price.min(max_entry);

                if capped_price <= price_cents || capped_price == price_cents {
                    // Already at or past ceiling — skip (IOC fallback will handle if patience expired)
                    continue;
                }

                // ESCALATION: Cancel old order + place new one at escalated price.
                // We can't use amend_order because Kalshi returns the old order_id
                // with status="canceled", and poll_pending_orders then overrides our
                // tracking — killing escalation progress every cycle.
                
                // Step 1: Cancel the old resting order
                match kalshi.cancel_order(&order_id).await {
                    Ok(cancel_resp) => {
                        let cancel_filled = cancel_resp.order.filled_count();
                        if cancel_filled > 0 {
                            // Partial fill on cancel — handle like a fill, don't re-place
                            if let Some(mut order) = self.pending.get_mut(&order_id) {
                                order.filled_count = cancel_filled;
                                order.status = "executed".to_string();
                                info!(
                                    "[OrderMgr] 📈 ESCALATE cancel found {} filled for {} — keeping as filled",
                                    cancel_filled, ticker,
                                );
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                            continue;
                        }
                        
                        // Remove old order from tracking
                        let old_order = self.pending.remove(&order_id);
                        
                        // Step 2: Place new maker order at escalated price
                        match kalshi.buy_maker(&ticker, &side, capped_price, 
                            old_order.as_ref().map(|o| o.total_count).unwrap_or(1)).await 
                        {
                            Ok(new_resp) => {
                                let new_order_id = new_resp.order.order_id.clone();
                                let new_status = new_resp.order.status.clone();
                                let new_filled = new_resp.order.filled_count();
                                
                                if let Some(mut order) = old_order {
                                    let old_price = order.price_cents;
                                    order.price_cents = capped_price;
                                    order.filled_count = new_filled;
                                    order.status = new_status;
                                    order.order_id = new_order_id.clone();
                                    order.escalation_step = esc_step + 1;
                                    order.last_escalation_at = now;
                                    // Don't reset placed_at — age_secs() tracks total time for IOC fallback
                                    self.stats.reprices += 1;

                                    let at_ceiling = capped_price >= max_entry;
                                    info!(
                                        "[OrderMgr] 📈 ESCALATE: {} {} {} {}¢ → {}¢ (step={}, ceiling={}¢{}, age={}s, new_id={})",
                                        order.action, order.side, order.ticker,
                                        old_price, capped_price, order.escalation_step,
                                        max_entry, if at_ceiling { " ⚡HIT" } else { "" }, order_age,
                                        &new_order_id[..8],
                                    );

                                    self.pending.insert(new_order_id, order);
                                }
                            }
                            Err(e) => {
                                let err_str = format!("{}", e);
                                warn!("[OrderMgr] Escalation new order failed for {}: {} — order lost", ticker, err_str);
                                // "post only cross" means our escalated price would cross the ask —
                                // there IS a counterparty. Push to IOC fallback instead of giving up.
                                if let Some(mut order) = old_order {
                                    if !order.is_exit && err_str.contains("post only cross") {
                                        info!(
                                            "[OrderMgr] 🔀 ESCALATION→IOC: {} {} {} — post-only cross at {}¢, sending to IOC @ceiling={}¢",
                                            order.action, order.side, order.ticker,
                                            capped_price, order.max_entry_cents,
                                        );
                                        order.status = "canceled".to_string();
                                        self.stats.ioc_fallbacks += 1;
                                        escalation_ioc_fallbacks.push(order);
                                    } else if !order.is_exit {
                                        // Non-cross error: set stale cooldown to avoid infinite loop
                                        let now_epoch = std::time::SystemTime::now()
                                            .duration_since(std::time::UNIX_EPOCH)
                                            .unwrap()
                                            .as_secs();
                                        let expires = now_epoch + self.stale_cancel_cooldown_secs;
                                        warn!(
                                            "[OrderMgr] 🧊 Escalation-lost cooldown set for {} ({}s)",
                                            order.ticker, self.stale_cancel_cooldown_secs,
                                        );
                                        self.stale_cancel_cooldowns.insert(order.ticker.clone(), expires);
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        warn!("[OrderMgr] Escalation cancel failed for {}: {}", order_id, e);
                    }
                }

                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                continue;
            }

            // ═══════════════════════════════════════════════════
            // EXIT ORDERS: use existing market-move / time-nudge logic
            // ═══════════════════════════════════════════════════
            // Exit repricing requires a current price to detect market moves.
            let current = match current {
                Some(c) => c,
                None => continue,
            };

            let price_moved = if action == "buy" {
                current > price_cents + REPRICE_THRESHOLD_CENTS
            } else {
                current < price_cents - REPRICE_THRESHOLD_CENTS
            };

            let time_based = order_age >= TIME_BASED_REPRICE_SECS;

            if !price_moved && !time_based {
                continue;
            }

            let new_price = if price_moved {
                if action == "buy" {
                    (current - 1).max(1).min(99)
                } else {
                    (current + 1).max(1).min(99)
                }
            } else {
                if action == "buy" {
                    (price_cents + 1).max(1).min(99)
                } else {
                    (price_cents - 1).max(1).min(99)
                }
            };

            if new_price == price_cents {
                continue;
            }

            match kalshi.amend_order(&order_id, &ticker, &side, &action, Some(new_price), None).await {
                Ok(resp) => {
                    let new_order_id = resp.order.order_id.clone();
                    if let Some(mut order) = self.pending.remove(&order_id) {
                        order.price_cents = new_price;
                        order.filled_count = resp.order.filled_count();
                        // FIX: Same amend status bug — Kalshi returns "canceled" for old order
                        if resp.order.status == "canceled" {
                            order.status = "resting".to_string();
                        } else {
                            order.status = resp.order.status.clone();
                        }
                        self.stats.reprices += 1;
                        if new_order_id != order_id {
                            let reason = if time_based && !price_moved { "TIME-NUDGE" } else { "MARKET-MOVE" };
                            info!(
                                "[OrderMgr] 🔄 REPRICED [{}]: {} {} {} {}¢ → {}¢ (market={}¢, age={}s) [new order_id={}]",
                                reason,
                                order.action, order.side, order.ticker,
                                price_cents, new_price, current, order_age, &new_order_id,
                            );
                            order.order_id = new_order_id.clone();
                            order.placed_at = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap()
                                .as_secs();
                        } else {
                            let reason = if time_based && !price_moved { "TIME-NUDGE" } else { "MARKET-MOVE" };
                            info!(
                                "[OrderMgr] 🔄 REPRICED [{}]: {} {} {} {}¢ → {}¢ (market={}¢, age={}s)",
                                reason,
                                order.action, order.side, order.ticker,
                                price_cents, new_price, current, order_age,
                            );
                        }
                        self.pending.insert(new_order_id, order);
                    }
                }
                Err(e) => {
                    warn!("[OrderMgr] Reprice failed for order {}: {}", order_id, e);
                }
            }

            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        }
        escalation_ioc_fallbacks
    }

    /// Remove completed (filled/canceled) orders from the registry.
    /// Returns the removed orders for final processing.
    pub fn cleanup_completed(&mut self) -> Vec<PendingOrder> {
        let completed_ids: Vec<String> = self.pending.iter()
            .filter(|(_, o)| o.is_complete())
            .map(|(id, _)| id.clone())
            .collect();

        let mut removed = Vec::new();
        for id in completed_ids {
            if let Some(order) = self.pending.remove(&id) {
                removed.push(order);
            }
        }
        removed
    }

    /// Full maintenance cycle: poll → reprice → cancel stale → cleanup.
    /// Called periodically from the background task.
    pub async fn maintain(
        &mut self,
        kalshi: &KalshiApiClient,
        current_prices: &HashMap<String, i64>,
        held_event_counts: &HashMap<String, usize>,
        max_positions_per_event: usize,
    ) -> MaintenanceResult {
        let mut result = MaintenanceResult::default();

        if self.pending.is_empty() {
            return result;
        }

        debug!("[OrderMgr] Maintenance: {} pending orders", self.pending.len());

        // 0. Cancel pending ENTRY orders whose event already hit the per-event cap.
        //    This prevents escalation from filling orders that would exceed the cap.
        {
            let overcap_ids: Vec<String> = self.pending.iter()
                .filter(|(_, o)| !o.is_exit && !o.is_complete() && o.filled_count == 0)
                .filter(|(_, o)| {
                    let event = match o.ticker.rfind('-') {
                        Some(pos) if pos > 0 => &o.ticker[..pos],
                        _ => &o.ticker,
                    };
                    let held = held_event_counts.get(event).copied().unwrap_or(0);
                    held >= max_positions_per_event
                })
                .map(|(id, _)| id.clone())
                .collect();
            for order_id in overcap_ids {
                if let Some(order) = self.pending.get(&order_id) {
                    let event = match order.ticker.rfind('-') {
                        Some(pos) if pos > 0 => order.ticker[..pos].to_string(),
                        _ => order.ticker.clone(),
                    };
                    let held = held_event_counts.get(&event).copied().unwrap_or(0);
                    info!(
                        "[OrderMgr] 🚫 PER-EVENT CAP: canceling pending {} {} {} — event {} already has {}/{} filled positions",
                        order.action, order.side, order.ticker, event, held, max_positions_per_event,
                    );
                }
                match kalshi.cancel_order(&order_id).await {
                    Ok(_) => {
                        if let Some(mut order) = self.pending.remove(&order_id) {
                            order.status = "canceled".to_string();
                            result.canceled.push(order);
                        }
                    }
                    Err(e) => warn!("[OrderMgr] Failed to cancel overcap order {}: {}", order_id, e),
                }
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            }
        }

        // 1. Poll for fill updates
        let newly_filled = self.poll_pending_orders(kalshi).await;
        // Telemetry: count REST-detected fills
        for filled in &newly_filled {
            self.stats.rest_fills += 1;
            if filled.is_exit {
                self.stats.exit_orders_filled += 1;
                self.stats.exit_contracts_filled += filled.filled_count as u64;
            } else {
                self.stats.entry_orders_filled += 1;
                self.stats.entry_contracts_filled += filled.filled_count as u64;
            }
            self.stats.filled_order_count += 1;
            self.stats.total_fill_time_secs += filled.age_secs();
        }
        result.newly_filled = newly_filled;

        // 2. Reprice orders that are far from market (includes escalation for entries)
        let esc_ioc = self.reprice_orders(kalshi, current_prices).await;
        result.ioc_fallback.extend(esc_ioc);

        // 2b. Identify entry orders ready for IOC fallback:
        //     - Age exceeds maker_patience_secs
        //     - Price is at or near max_entry_cents ceiling
        //     - Still unfilled
        //     - IOC entry must be enabled (otherwise maker-only mode)
        let ioc_entry_enabled: bool = std::env::var("IOC_ENTRY_ENABLED")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(true);
        let patience = self.maker_patience_secs;
        let ioc_candidates: Vec<String> = if ioc_entry_enabled {
            self.pending.iter()
                .filter(|(_, o)| {
                    !o.is_complete()
                    && !o.is_exit
                    && o.max_entry_cents > 0
                    && o.age_secs() >= patience
                    && o.filled_count == 0
                })
                .map(|(id, _)| id.clone())
                .collect()
        } else {
            Vec::new() // Maker-only mode: no IOC fallback
        };

        for order_id in ioc_candidates {
            // Cancel the resting maker order, then return it for IOC placement in main.rs
            match kalshi.cancel_order(&order_id).await {
                Ok(_) => {
                    if let Some(mut order) = self.pending.remove(&order_id) {
                        info!(
                            "[OrderMgr] 🔀 IOC FALLBACK: {} {} {} — maker unfilled after {}s, escalated to step={}, ceiling={}¢",
                            order.action, order.side, order.ticker,
                            order.age_secs(), order.escalation_step, order.max_entry_cents,
                        );
                        order.status = "canceled".to_string();
                        self.stats.ioc_fallbacks += 1;
                        result.ioc_fallback.push(order);
                    }
                }
                Err(e) => {
                    warn!("[OrderMgr] Failed to cancel order {} for IOC fallback: {}", order_id, e);
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        }

        // 3. Cancel stale orders
        let canceled = self.cancel_stale_orders(kalshi).await;
        result.canceled = canceled;

        // 4. Cleanup completed
        let cleaned = self.cleanup_completed();
        result.cleaned_up = cleaned.len();

        // 5. Persist fill stats to disk
        self.stats.save();

        if result.newly_filled.len() > 0 || result.canceled.len() > 0 {
            info!(
                "[OrderMgr] Maintenance complete: {} fills, {} cancels, {} cleaned, {} still pending",
                result.newly_filled.len(), result.canceled.len(),
                result.cleaned_up, self.pending.len(),
            );
        }

        result
    }

    /// Get count of pending (non-complete) orders.
    pub fn pending_count(&self) -> usize {
        self.pending.values().filter(|o| !o.is_complete()).count()
    }

    /// Get count of pending entry (buy) orders.
    #[allow(dead_code)]
    pub fn pending_entry_count(&self) -> usize {
        self.pending.values()
            .filter(|o| !o.is_complete() && !o.is_exit)
            .count()
    }

    /// Get count of pending exit (sell) orders.
    #[allow(dead_code)]
    pub fn pending_exit_count(&self) -> usize {
        self.pending.values()
            .filter(|o| !o.is_complete() && o.is_exit)
            .count()
    }

    /// Check if we already have a pending order for a given ticker+action.
    pub fn has_pending_for(&self, ticker: &str, action: &str) -> bool {
        self.pending.values().any(|o| {
            !o.is_complete() && o.ticker == ticker && o.action == action
        })
    }

    /// Check if a ticker is on stale-cancel cooldown.
    /// Returns true if we should NOT enter this ticker right now.
    pub fn is_stale_cooldown(&self, ticker: &str) -> bool {
        if let Some(&expires) = self.stale_cancel_cooldowns.get(ticker) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            now < expires
        } else {
            false
        }
    }

    /// Get the configured stale order timeout.
    pub fn max_order_age_secs(&self) -> u64 {
        self.max_order_age_secs
    }

    /// Cancel ALL resting orders (used on shutdown or emergency).
    #[allow(dead_code)]
    pub async fn cancel_all(&mut self, kalshi: &KalshiApiClient) {
        let active_ids: Vec<String> = self.pending.iter()
            .filter(|(_, o)| !o.is_complete())
            .map(|(id, _)| id.clone())
            .collect();

        if active_ids.is_empty() {
            return;
        }

        info!("[OrderMgr] 🚨 Canceling ALL {} pending orders", active_ids.len());
        for id in active_ids {
            match kalshi.cancel_order(&id).await {
                Ok(resp) => {
                    if let Some(order) = self.pending.get_mut(&id) {
                        order.filled_count = resp.order.filled_count();
                        order.status = "canceled".to_string();
                    }
                }
                Err(e) => warn!("[OrderMgr] Cancel failed for {}: {}", id, e),
            }
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        }
    }
}

// ─── Maintenance Result ──────────────────────────────────────────

/// Result of a maintenance cycle.
#[derive(Default)]
pub struct MaintenanceResult {
    /// Orders that became fully filled during this cycle
    pub newly_filled: Vec<PendingOrder>,
    /// Orders that were canceled (stale timeout)
    pub canceled: Vec<PendingOrder>,
    /// Number of completed orders cleaned from registry
    pub cleaned_up: usize,
    /// Entry orders that exhausted maker patience and need IOC fallback.
    /// The caller (main.rs) should place IOC orders for these.
    pub ioc_fallback: Vec<PendingOrder>,
}

// ─── Maker Price Strategy ────────────────────────────────────────

/// Compute the optimal maker entry price.
///
/// When `aggressive` is true (low fill rate), bid at `bid+1` (jump queue)
/// instead of `bid` (join queue). Still stays below `ask` to remain maker.
///
/// For a BUY YES order:
///   - Normal:     post at `yes_bid` (join queue)
///   - Aggressive: post at `yes_bid + 1` (jump ahead) — must be < `yes_ask`
///
/// For a SELL YES order (exit):
///   - We ask at `yes_ask` or `yes_ask - 1` to jump ahead.
///
/// `bid_offset` controls how many cents above the bid for aggressive entries (default 1, Strategy J uses 2).
///
/// Returns the price in cents to post, or None if no valid maker price exists.
pub fn compute_maker_entry_price(
    side: &str,
    action: &str,
    yes_bid: Option<i64>,
    yes_ask: Option<i64>,
    signal_price_cents: i64,
    aggressive: bool,
) -> Option<i64> {
    compute_maker_entry_price_offset(side, action, yes_bid, yes_ask, signal_price_cents, aggressive, 1)
}

/// Like `compute_maker_entry_price` but with an explicit bid offset (e.g. 2 for bid+2).
pub fn compute_maker_entry_price_offset(
    side: &str,
    action: &str,
    yes_bid: Option<i64>,
    yes_ask: Option<i64>,
    signal_price_cents: i64,
    aggressive: bool,
    bid_offset: i64,
) -> Option<i64> {
    match (action, side) {
        ("buy", "yes") => {
            // Bid to get filled: aggressive = bid+N (jump queue), normal = bid (join queue)
            // MUST be below yes_ask to remain maker
            let bid = yes_bid.unwrap_or(signal_price_cents.saturating_sub(1));
            let ask = yes_ask.unwrap_or(99);
            let price = if aggressive {
                (bid + bid_offset).min(ask - 1)  // jump ahead but stay below ask
            } else {
                bid.min(ask - 1)        // join queue
            };
            if price >= 1 && price <= 99 {
                Some(price)
            } else {
                None
            }
        }
        ("buy", "no") => {
            // Buying NO = selling YES from the other side's perspective
            // no_bid = 100 - yes_ask, no_ask = 100 - yes_bid
            let no_bid = yes_ask.map(|a| 100 - a);
            let no_ask = yes_bid.map(|b| 100 - b);
            let bid = no_bid.unwrap_or(signal_price_cents.saturating_sub(1));
            let ask = no_ask.unwrap_or(99);
            let price = if aggressive {
                (bid + bid_offset).min(ask - 1)
            } else {
                bid.min(ask - 1)
            };
            if price >= 1 && price <= 99 {
                Some(price)
            } else {
                None
            }
        }
        ("sell", "yes") => {
            // Ask at yes_ask (join queue) or yes_ask-1 (jump ahead)
            // Must be above yes_bid to remain maker
            let ask = yes_ask.unwrap_or(signal_price_cents.saturating_add(1));
            let bid = yes_bid.unwrap_or(1);
            let price = if aggressive {
                (ask - 1).max(bid + 1)  // jump ahead but stay above bid
            } else {
                ask.max(bid + 1)        // join queue
            };
            if price >= 1 && price <= 99 {
                Some(price)
            } else {
                None
            }
        }
        ("sell", "no") => {
            let no_ask = yes_bid.map(|b| 100 - b);
            let no_bid = yes_ask.map(|a| 100 - a);
            let ask = no_ask.unwrap_or(signal_price_cents.saturating_add(1));
            let bid = no_bid.unwrap_or(1);
            let price = if aggressive {
                (ask - 1).max(bid + 1)
            } else {
                ask.max(bid + 1)
            };
            if price >= 1 && price <= 99 {
                Some(price)
            } else {
                None
            }
        }
        _ => None,
    }
}

// ─── Tests ───────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kalshi::KalshiOrderDetails;

    #[test]
    fn test_pending_order_lifecycle() {
        let mut mgr = OrderManager::new();
        assert_eq!(mgr.pending_count(), 0);

        let order = PendingOrder {
            order_id: "test-001".to_string(),
            ticker: "BTC-100K".to_string(),
            action: "buy".to_string(),
            side: "yes".to_string(),
            price_cents: 45,
            total_count: 100,
            filled_count: 0,
            placed_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
            question: "Will BTC hit 100K?".to_string(),
            event_ticker: "BTC-100K-EVENT".to_string(),
            expected_edge: 0.05,
            score: 7.5,
            is_exit: false,
            status: "resting".to_string(),
            strike_distance: 0.0,
            ws_fill_total: 0,
        };

        mgr.track_order(order);
        assert_eq!(mgr.pending_count(), 1);
        assert_eq!(mgr.pending_entry_count(), 1);
        assert_eq!(mgr.pending_exit_count(), 0);
        assert!(mgr.has_pending_for("BTC-100K", "buy"));
        assert!(!mgr.has_pending_for("BTC-100K", "sell"));
    }

    #[test]
    fn test_fill_processing() {
        let mut mgr = OrderManager::new();

        let order = PendingOrder {
            order_id: "test-002".to_string(),
            ticker: "ETH-5K".to_string(),
            action: "buy".to_string(),
            side: "yes".to_string(),
            price_cents: 30,
            total_count: 50,
            filled_count: 0,
            placed_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
            question: "ETH above 5K?".to_string(),
            event_ticker: "ETH-5K-EVENT".to_string(),
            expected_edge: 0.04,
            score: 6.0,
            is_exit: false,
            status: "resting".to_string(),
            strike_distance: 0.0,
            ws_fill_total: 0,
        };
        mgr.track_order(order);

        // Partial fill
        let fill1 = FillEvent {
            order_id: "test-002".to_string(),
            ticker: "ETH-5K".to_string(),
            side: "yes".to_string(),
            action: "buy".to_string(),
            count: 20,
            yes_price: Some(30),
            no_price: None,
            taker_fees: None,
            maker_fees: Some(0),
        };
        let result = mgr.process_fill(&fill1);
        assert!(result.is_none(), "Should not be complete yet");
        assert_eq!(mgr.pending.get("test-002").unwrap().filled_count, 20);

        // Complete fill
        let fill2 = FillEvent {
            order_id: "test-002".to_string(),
            ticker: "ETH-5K".to_string(),
            side: "yes".to_string(),
            action: "buy".to_string(),
            count: 30,
            yes_price: Some(30),
            no_price: None,
            taker_fees: None,
            maker_fees: Some(0),
        };
        let result = mgr.process_fill(&fill2);
        assert!(result.is_some(), "Should be fully filled now");
        let filled_order = result.unwrap();
        assert_eq!(filled_order.filled_count, 50);
        assert_eq!(filled_order.status, "executed");
    }

    #[test]
    fn test_cleanup_completed() {
        let mut mgr = OrderManager::new();

        // Add a completed order
        let order = PendingOrder {
            order_id: "done-001".to_string(),
            ticker: "X".to_string(),
            action: "buy".to_string(),
            side: "yes".to_string(),
            price_cents: 50,
            total_count: 10,
            filled_count: 10,
            placed_at: 0,
            question: "".to_string(),
            event_ticker: "".to_string(),
            expected_edge: 0.0,
            score: 0.0,
            is_exit: false,
            status: "executed".to_string(),
            strike_distance: 0.0,
            ws_fill_total: 10,
        };
        mgr.track_order(order);

        // Add a still-pending order
        let order2 = PendingOrder {
            order_id: "pending-001".to_string(),
            ticker: "Y".to_string(),
            action: "buy".to_string(),
            side: "yes".to_string(),
            price_cents: 40,
            total_count: 10,
            filled_count: 0,
            placed_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
            question: "".to_string(),
            event_ticker: "".to_string(),
            expected_edge: 0.0,
            score: 0.0,
            is_exit: false,
            status: "resting".to_string(),
            strike_distance: 0.0,
            ws_fill_total: 0,
        };
        mgr.track_order(order2);

        let cleaned = mgr.cleanup_completed();
        assert_eq!(cleaned.len(), 1);
        assert_eq!(cleaned[0].order_id, "done-001");
        assert_eq!(mgr.pending_count(), 1);
        assert!(mgr.pending.contains_key("pending-001"));
    }

    #[test]
    fn test_maker_price_buy_yes() {
        // Normal spread: bid=40, ask=45
        let price = compute_maker_entry_price("yes", "buy", Some(40), Some(45), 42, false);
        assert_eq!(price, Some(40)); // bid at the bid

        // Tight spread: bid=44, ask=45
        let price = compute_maker_entry_price("yes", "buy", Some(44), Some(45), 44, false);
        assert_eq!(price, Some(44)); // min(44, 44) = 44

        // No spread info: use signal - 1
        let price = compute_maker_entry_price("yes", "buy", None, None, 50, false);
        assert_eq!(price, Some(49)); // min(49, 98)

        // Aggressive: bid+1 = 41, ask-1 = 44 → min(41, 44) = 41
        let price = compute_maker_entry_price("yes", "buy", Some(40), Some(45), 42, true);
        assert_eq!(price, Some(41)); // bid+1 jumps queue
    }

    #[test]
    fn test_maker_price_sell_yes() {
        // Normal spread: bid=40, ask=45
        let price = compute_maker_entry_price("yes", "sell", Some(40), Some(45), 43, false);
        assert_eq!(price, Some(45)); // ask at the ask

        // Must be above bid
        let price = compute_maker_entry_price("yes", "sell", Some(44), Some(43), 43, false);
        assert_eq!(price, Some(45)); // max(43, 45)
    }

    #[test]
    fn test_has_pending_for() {
        let mut mgr = OrderManager::new();
        assert!(!mgr.has_pending_for("X", "buy"));

        let order = PendingOrder {
            order_id: "o1".to_string(),
            ticker: "X".to_string(),
            action: "buy".to_string(),
            side: "yes".to_string(),
            price_cents: 50,
            total_count: 10,
            filled_count: 10,
            placed_at: 0,
            question: "".to_string(),
            event_ticker: "".to_string(),
            expected_edge: 0.0,
            score: 0.0,
            is_exit: false,
            status: "executed".to_string(),
            strike_distance: 0.0,
            ws_fill_total: 10,
        };
        mgr.track_order(order);
        // Completed orders don't count
        assert!(!mgr.has_pending_for("X", "buy"));

        let order2 = PendingOrder {
            order_id: "o2".to_string(),
            ticker: "X".to_string(),
            action: "sell".to_string(),
            side: "yes".to_string(),
            price_cents: 60,
            total_count: 10,
            filled_count: 0,
            placed_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
            question: "".to_string(),
            event_ticker: "".to_string(),
            expected_edge: 0.0,
            score: 0.0,
            is_exit: true,
            status: "resting".to_string(),
            strike_distance: 0.0,
            ws_fill_total: 0,
        };
        mgr.track_order(order2);
        assert!(mgr.has_pending_for("X", "sell"));
        assert!(!mgr.has_pending_for("X", "buy"));
    }

    #[test]
    fn test_fill_rate_stats_tracking() {
        let mut mgr = OrderManager::new();
        // Reset stats so test doesn't depend on persisted data/fill_stats.json
        mgr.stats = FillRateStats::default();
        assert_eq!(mgr.stats.entry_orders_placed, 0);
        assert_eq!(mgr.stats.entry_fill_rate(), 0.0);

        // Place an entry order
        let order = PendingOrder {
            order_id: "stats-001".to_string(),
            ticker: "BTC-80K".to_string(),
            action: "buy".to_string(),
            side: "yes".to_string(),
            price_cents: 55,
            total_count: 100,
            filled_count: 0,
            placed_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
            question: "BTC above 80K?".to_string(),
            event_ticker: "BTC-80K-EVENT".to_string(),
            expected_edge: 0.06,
            score: 8.0,
            is_exit: false,
            status: "resting".to_string(),
            strike_distance: 0.0,
            ws_fill_total: 0,
        };
        mgr.track_order(order);
        assert_eq!(mgr.stats.entry_orders_placed, 1);
        assert_eq!(mgr.stats.entry_contracts_requested, 100);

        // Process a full fill via WS
        let fill = FillEvent {
            order_id: "stats-001".to_string(),
            ticker: "BTC-80K".to_string(),
            side: "yes".to_string(),
            action: "buy".to_string(),
            count: 100,
            yes_price: Some(55),
            no_price: None,
            taker_fees: None,
            maker_fees: Some(0),
        };
        let result = mgr.process_fill(&fill);
        assert!(result.is_some());

        // Verify stats
        assert_eq!(mgr.stats.entry_orders_filled, 1);
        assert_eq!(mgr.stats.entry_contracts_filled, 100);
        assert_eq!(mgr.stats.ws_fills, 1);
        assert_eq!(mgr.stats.filled_order_count, 1);
        assert!((mgr.stats.entry_fill_rate() - 1.0).abs() < 0.001);
        assert!((mgr.stats.entry_contract_fill_rate() - 1.0).abs() < 0.001);
        assert!(mgr.stats.avg_fill_time_secs().is_some());
    }

    #[test]
    fn test_fill_rate_stats_default() {
        let stats = FillRateStats::default();
        assert_eq!(stats.entry_fill_rate(), 0.0);
        assert_eq!(stats.exit_fill_rate(), 0.0);
        assert_eq!(stats.entry_contract_fill_rate(), 0.0);
        assert!(stats.avg_fill_time_secs().is_none());
        assert_eq!(stats.total_fees_dollars(), 0.0);
    }

    #[test]
    fn test_pending_from_response_no_price_is_no_cost() {
        // Simulate Kalshi response for a "buy no" order:
        // We placed at no_price=39 → Kalshi returns yes=61, no=39
        let resp = KalshiOrderResponse {
            order: KalshiOrderDetails {
                order_id: "test-no-001".to_string(),
                ticker: "KXBTCD-T66249".to_string(),
                status: "executed".to_string(),
                remaining_count: Some(0),
                queue_position: None,
                action: "buy".to_string(),
                side: "no".to_string(),
                order_type: "limit".to_string(),
                yes_price: Some(61),
                no_price: Some(39),
                created_time: None,
                taker_fill_count: Some(0),
                maker_fill_count: Some(1),
                place_count: Some(1),
                taker_fill_cost: None,
                maker_fill_cost: Some(39),
                taker_fees: None,
                maker_fees: Some(0),
                yes_price_dollars: None,
                no_price_dollars: None,
                taker_fill_cost_dollars: None,
                maker_fill_cost_dollars: None,
                taker_fees_dollars: None,
                maker_fees_dollars: None,
            },
        };

        let pending = OrderManager::pending_from_response(
            &resp, "KXBTCD-T66249", "BTC above 66249?", "KXBTCD-EV", 0.05, 7.0, false, 1, 0.0, 39,
        );

        // price_cents should be the NO cost (39), NOT the YES price (61)
        assert_eq!(pending.price_cents, 39, "NO order price_cents should be the NO cost, not YES price");
        assert_eq!(pending.side, "no");

        // Verify: when we use this price_cents to create a position,
        // we should store it directly (price_cents / 100.0), NOT (100 - price_cents) / 100.0
        let entry_price = pending.price_cents as f64 / 100.0;
        assert!((entry_price - 0.39).abs() < 0.001, "NO entry price should be 0.39, got {}", entry_price);
    }

    #[test]
    fn test_pending_from_response_yes_price_is_yes_cost() {
        // Simulate Kalshi response for a "buy yes" order at yes=40
        let resp = KalshiOrderResponse {
            order: KalshiOrderDetails {
                order_id: "test-yes-001".to_string(),
                ticker: "KXINXU-T6799".to_string(),
                status: "executed".to_string(),
                remaining_count: Some(0),
                queue_position: None,
                action: "buy".to_string(),
                side: "yes".to_string(),
                order_type: "limit".to_string(),
                yes_price: Some(40),
                no_price: Some(60),
                created_time: None,
                taker_fill_count: Some(0),
                maker_fill_count: Some(1),
                place_count: Some(1),
                taker_fill_cost: None,
                maker_fill_cost: Some(40),
                taker_fees: None,
                maker_fees: Some(0),
                yes_price_dollars: None,
                no_price_dollars: None,
                taker_fill_cost_dollars: None,
                maker_fill_cost_dollars: None,
                taker_fees_dollars: None,
                maker_fees_dollars: None,
            },
        };

        let pending = OrderManager::pending_from_response(
            &resp, "KXINXU-T6799", "SP500 above 6799?", "KXINXU-EV", 0.04, 6.0, false, 1, 0.0, 40,
        );

        assert_eq!(pending.price_cents, 40, "YES order price_cents should be the YES cost");
        assert_eq!(pending.side, "yes");

        let entry_price = pending.price_cents as f64 / 100.0;
        assert!((entry_price - 0.40).abs() < 0.001, "YES entry price should be 0.40, got {}", entry_price);
    }

    #[test]
    fn test_maker_entry_price_no_side_returns_no_cents() {
        // For "buy no" with yes_bid=25, yes_ask=30:
        // no_bid = 100 - 30 = 70, no_ask = 100 - 25 = 75
        // price = min(70, 75-1) = min(70, 74) = 70
        let price = compute_maker_entry_price("no", "buy", Some(25), Some(30), 70, false);
        assert_eq!(price, Some(70), "buy NO should return a NO price in cents");

        // This NO price should be stored directly as the entry cost:
        // entry_price = 70 / 100 = 0.70  (NOT (100-70)/100 = 0.30)
        let entry = price.unwrap() as f64 / 100.0;
        assert!((entry - 0.70).abs() < 0.001);
    }
}
