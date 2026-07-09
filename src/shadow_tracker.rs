//! shadow_tracker.rs
//!
//! Shadow trading system that runs alongside live alpha 15.
//!
//! For every market that the decision engine EVALUATES (not just those that
//! pass all filters), the shadow tracker:
//!
//! 1. Opens a simulated position with raw filter values logged
//! 2. Tracks multiple exit threshold crossings simultaneously per position
//! 3. Resolves positions at settlement or when all exit thresholds have been crossed
//! 4. Writes every event to a JSONL file for Python analysis
//!
//! The design captures ALL the data needed to reconstruct any filter/exit
//! combination retroactively — no tiers, no pre-judgment.

use chrono::{DateTime, Datelike, Timelike, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use tracing::{debug, info};

// ─── Shadow Candidate (emitted by decision engine) ───────────────

/// A candidate market evaluated by the decision engine.
/// Produced for EVERY market analyzed, including those that fail filters.
/// Contains raw filter values so Python can reconstruct any combination.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShadowCandidate {
    /// Market ticker
    pub ticker: String,
    /// Event ticker (parent)
    pub event_ticker: String,
    /// Market question/description
    pub question: String,
    /// YES or NO
    pub side: String,
    /// Model probability estimate
    pub prob: f64,
    /// Market price at evaluation time (0.0–1.0)
    pub market_price: f64,
    /// Confidence from model
    pub confidence: f64,
    /// Absolute edge (prob - market_price).abs()
    pub abs_edge: f64,
    /// Signed edge (prob - market_price) adjusted for direction
    pub signed_edge: f64,
    /// R-score
    pub r_score: f64,
    /// Z-score
    pub z_score: f64,
    /// Kelly fraction
    pub kelly: f64,
    /// Expected value
    pub expected_value: f64,
    /// Composite score
    pub score: f64,
    /// Whether stat model was used (vs LLM)
    pub stat_model: bool,
    /// Market category: "Crypto", "Weather", "Finance", "Sports", etc.
    pub category: String,
    /// 24h volume
    pub volume_24h: u64,

    // ── Raw filter values (the core of shadow logging) ────────
    /// Distance from spot to strike as fraction (0.0 for non-stat)
    pub strike_distance: f64,
    /// Deribit DVOL at evaluation time (None for non-crypto)
    pub dvol: Option<f64>,
    /// 4h momentum at evaluation time
    pub momentum_4h: Option<f64>,
    /// Momentum confidence penalty applied
    pub momentum_penalty: f64,
    /// Asset confidence penalty (ETH/SOL)
    pub asset_penalty: f64,
    /// Price in cents
    pub price_cents: i64,

    // ── Weather-specific fields ──────────────────────────────
    /// Forecast high °F (weather only)
    pub weather_forecast_f: Option<f64>,
    /// Ensemble std dev °F (weather only)
    pub weather_ensemble_std: Option<f64>,
    /// Nearest edge gap °F (weather only)
    pub weather_nearest_gap: Option<f64>,
    /// Whether forecast is inside bracket (weather only)
    pub weather_inside_bracket: Option<bool>,
    /// NWS forecast high °F (weather only)
    pub weather_nws_high: Option<f64>,
    /// Forecast source (weather only)
    pub weather_source: Option<String>,
    /// Whether this is a LOW temperature market (vs HIGH)
    #[serde(default)]
    pub weather_is_low: bool,
    /// Forecast low °F (for LOW markets)
    #[serde(default)]
    pub weather_forecast_low_f: Option<f64>,
    /// Number of ensemble members used
    #[serde(default)]
    pub weather_ensemble_members: u32,
    /// |Open-Meteo forecast - NWS forecast| in °F (weather only)
    #[serde(default)]
    pub weather_forecast_nws_disagree: Option<f64>,
    /// When the weather forecast was fetched (RFC3339 UTC)
    #[serde(default)]
    pub weather_forecast_fetched_at: Option<String>,
    /// NWS forecast low °F (weather only, for LOW markets)
    #[serde(default)]
    pub weather_nws_low: Option<f64>,

    // ── Which filter blocked this candidate (empty = passed all) ──
    /// If the candidate was blocked, which filter stopped it.
    /// Empty string means it passed everything and became a real signal.
    pub blocked_by: String,
    /// Whether this candidate would have been a real trade (passed all filters)
    pub passed_all_filters: bool,

    // ── Liquidation context at entry (shadow data collection) ───
    /// Per-asset liquidation volume in last 5m at evaluation (USD)
    #[serde(default)]
    pub liq_volume_5m: f64,
    /// Per-asset liquidation volume in last 15m at evaluation (USD)
    #[serde(default)]
    pub liq_volume_15m: f64,
    /// Per-asset liquidation volume in last 60m at evaluation (USD)
    #[serde(default)]
    pub liq_volume_60m: f64,
    /// Aggregate (all-asset) liquidation volume in last 5m (USD)
    #[serde(default)]
    pub liq_agg_volume_5m: f64,
    /// Whether a liquidation surge was active at evaluation
    #[serde(default)]
    pub liq_surge: bool,
    /// Net liquidation direction: >0 = longs liquidated (bearish)
    #[serde(default)]
    pub liq_net_direction: f64,

    /// Timestamp
    pub timestamp: String,

    // ── Expiry & temporal metadata ───────────────────────────
    /// Minutes remaining until settlement at entry time
    #[serde(default)]
    pub mins_to_expiry: Option<i64>,
    /// Expected settlement/close time (RFC3339 UTC)
    #[serde(default)]
    pub settlement_time_utc: Option<String>,
    /// Hour of day (0-23 UTC) when candidate was evaluated
    #[serde(default)]
    pub entry_hour_utc: u8,
    /// Day of week when candidate was evaluated (Mon, Tue, ..., Sun)
    #[serde(default)]
    pub entry_day_of_week: String,
}

// ─── ShadowCandidate builders ────────────────────────────────────

impl ShadowCandidate {
    /// Compact constructor with required fields; optional fields default to None/0.
    pub fn new(
        ticker: String, event_ticker: String, question: String,
        side: String, prob: f64, market_price: f64, confidence: f64,
        stat_model: bool, category: String, volume_24h: u64,
        strike_distance: f64, blocked_by: String,
    ) -> Self {
        // Compute our-side cost before moving `side` into the struct.
        // YES pays market_price, NO pays (1 - market_price).
        // with_price_cents() can override this later for signals with exact fill prices.
        let price_cents = if side == "NO" {
            ((1.0 - market_price) * 100.0).round() as i64
        } else {
            (market_price * 100.0).round() as i64
        };
        let now = Utc::now();
        Self {
            ticker, event_ticker, question, side,
            prob, market_price, confidence,
            abs_edge: (prob - market_price).abs(),
            signed_edge: prob - market_price,
            r_score: 0.0, z_score: 0.0, kelly: 0.0, expected_value: 0.0, score: 0.0,
            stat_model, category, volume_24h,
            strike_distance,
            dvol: None, momentum_4h: None, momentum_penalty: 0.0, asset_penalty: 0.0,
            price_cents,
            weather_forecast_f: None, weather_ensemble_std: None,
            weather_nearest_gap: None, weather_inside_bracket: None,
            weather_nws_high: None, weather_source: None,
            weather_is_low: false, weather_forecast_low_f: None,
            weather_ensemble_members: 0,
            weather_forecast_nws_disagree: None,
            weather_forecast_fetched_at: None,
            weather_nws_low: None,
            blocked_by,
            passed_all_filters: false,
            liq_volume_5m: 0.0,
            liq_volume_15m: 0.0,
            liq_volume_60m: 0.0,
            liq_agg_volume_5m: 0.0,
            liq_surge: false,
            liq_net_direction: 0.0,
            timestamp: now.to_rfc3339(),
            mins_to_expiry: None,
            settlement_time_utc: None,
            entry_hour_utc: now.hour() as u8,
            entry_day_of_week: now.format("%a").to_string(),
        }
    }

    /// Set risk metrics from a computed MarketRiskMetrics.
    pub fn with_risk(mut self, risk: &crate::risk_metrics::MarketRiskMetrics) -> Self {
        self.abs_edge = risk.abs_edge;
        self.signed_edge = risk.edge;
        self.r_score = risk.r_score;
        self.z_score = risk.z_score;
        self.kelly = risk.kelly_fraction;
        self.expected_value = risk.expected_value;
        self
    }

    /// Set enrichment-derived fields (including liquidation context for shadow data).
    pub fn with_enrichment(mut self, dvol: Option<f64>, momentum_4h: Option<f64>,
                           momentum_penalty: f64, asset_penalty: f64,
                           enrichment: &crate::market_data::MarketEnrichment) -> Self {
        self.dvol = dvol;
        self.momentum_4h = momentum_4h;
        self.momentum_penalty = momentum_penalty;
        self.asset_penalty = asset_penalty;
        // Copy liquidation context (shadow data only — no trading impact)
        if let Some(ref liq) = enrichment.liquidation {
            self.liq_volume_5m = liq.liq_volume_5m_usd;
            self.liq_volume_15m = liq.liq_volume_15m_usd;
            self.liq_volume_60m = liq.liq_volume_60m_usd;
            self.liq_net_direction = liq.liq_net_direction_5m;
            if liq.is_surge { self.liq_surge = true; }
        }
        if let Some(ref agg) = enrichment.liquidation_aggregate {
            self.liq_agg_volume_5m = agg.liq_volume_5m_usd;
            if agg.is_surge { self.liq_surge = true; }
        }
        self
    }

    /// Set weather-specific fields.
    pub fn with_weather(mut self, forecast_f: Option<f64>, ensemble_std: Option<f64>,
                        nearest_gap: Option<f64>, inside_bracket: Option<bool>,
                        nws_high: Option<f64>, source: Option<String>) -> Self {
        self.weather_forecast_f = forecast_f;
        self.weather_ensemble_std = ensemble_std;
        self.weather_nearest_gap = nearest_gap;
        self.weather_inside_bracket = inside_bracket;
        self.weather_nws_high = nws_high;
        self.weather_source = source;
        self
    }

    /// Set whether this is a LOW temperature market and the low forecast.
    pub fn with_weather_low(mut self, is_low: bool, forecast_low_f: Option<f64>, ensemble_members: u32) -> Self {
        self.weather_is_low = is_low;
        self.weather_forecast_low_f = forecast_low_f;
        self.weather_ensemble_members = ensemble_members;
        self
    }

    /// Set weather forecast-NWS disagreement, forecast fetch time, and NWS low.
    pub fn with_weather_meta(mut self, nws_disagree: Option<f64>, fetched_at: Option<String>, nws_low: Option<f64>) -> Self {
        self.weather_forecast_nws_disagree = nws_disagree;
        self.weather_forecast_fetched_at = fetched_at;
        self.weather_nws_low = nws_low;
        self
    }

    pub fn with_score(mut self, score: f64) -> Self {
        self.score = score;
        self
    }

    pub fn with_price_cents(mut self, price_cents: i64) -> Self {
        self.price_cents = price_cents;
        self
    }

    /// Set expiry/settlement metadata.
    pub fn with_expiry_info(mut self, mins_to_expiry: Option<i64>, settlement_time_utc: Option<String>) -> Self {
        self.mins_to_expiry = mins_to_expiry;
        self.settlement_time_utc = settlement_time_utc;
        self
    }

    /// Set liquidation context from MarketEnrichment (shadow data only).
    /// Use this when `with_enrichment()` was not called (e.g. from_trade_signal).
    pub fn with_liquidation(mut self, enrichment: &crate::market_data::MarketEnrichment) -> Self {
        if let Some(ref liq) = enrichment.liquidation {
            self.liq_volume_5m = liq.liq_volume_5m_usd;
            self.liq_volume_15m = liq.liq_volume_15m_usd;
            self.liq_volume_60m = liq.liq_volume_60m_usd;
            self.liq_net_direction = liq.liq_net_direction_5m;
            self.liq_surge = liq.is_surge;
        }
        if let Some(ref agg) = enrichment.liquidation_aggregate {
            self.liq_agg_volume_5m = agg.liq_volume_5m_usd;
            // If aggregate shows surge but per-asset didn't, still flag it
            if agg.is_surge && !self.liq_surge {
                self.liq_surge = true;
            }
        }
        self
    }

    /// Mark as having passed all engine filters.
    pub fn as_passed(mut self) -> Self {
        self.passed_all_filters = true;
        self.blocked_by = String::new();
        self
    }

    /// Create from a TradeSignal (e.g. for post-engine filter in main.rs).
    pub fn from_trade_signal(
        signal: &crate::decision_engine::TradeSignal,
        blocked_by: &str,
    ) -> Self {
        let side = match signal.side {
            crate::decision_engine::TradeSide::Yes => "YES",
            crate::decision_engine::TradeSide::No => "NO",
        };
        let category = crate::event_manager::MarketCategory::from_context(
            &signal.ticker, &signal.question,
        ).to_string();

        // Compute expiry info from event ticker for shadow tracking
        let expiry = crate::decision_engine::parse_event_expiry_detail(&signal.event_ticker);
        let mins = expiry.as_ref().map(|(_, m)| *m);
        let settlement = mins.map(|m| (Utc::now() + chrono::Duration::minutes(m)).to_rfc3339());

        Self::new(
            signal.ticker.clone(), signal.event_ticker.clone(), signal.question.clone(),
            side.to_string(), signal.research.probability, signal.risk.market_prob,
            signal.research.confidence, signal.stat_model, category,
            signal.volume_24h, signal.strike_distance, blocked_by.to_string(),
        )
        .with_risk(&signal.risk)
        .with_enrichment(signal.entry_dvol, None, 0.0, 0.0, &crate::market_data::MarketEnrichment::empty())
        .with_score(signal.score)
        .with_price_cents(signal.price_cents)
        .with_expiry_info(mins, settlement)
    }
}

// ─── Shadow Position ─────────────────────────────────────────────

/// A simulated position opened by the shadow tracker.
/// Tracks multiple exit thresholds simultaneously.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShadowPosition {
    /// Market ticker
    pub ticker: String,
    /// Event ticker
    pub event_ticker: String,
    /// Question / description
    pub question: String,
    /// YES or NO
    pub side: String,
    /// Category
    pub category: String,
    /// Simulated entry price (0.0–1.0, our-side cost)
    pub entry_price: f64,
    /// Entry price in cents
    pub entry_price_cents: i64,
    /// Number of simulated contracts
    pub contracts: i32,
    /// Whether stat model was used
    pub stat_model: bool,

    // ── Snapshot of ALL raw filter values at entry ────────────
    pub entry_prob: f64,
    pub entry_market_price: f64,
    pub entry_edge: f64,
    pub entry_confidence: f64,
    pub entry_r_score: f64,
    pub entry_z_score: f64,
    pub entry_kelly: f64,
    pub entry_score: f64,
    pub entry_strike_distance: f64,
    pub entry_dvol: Option<f64>,
    pub entry_momentum_4h: Option<f64>,
    pub entry_momentum_penalty: f64,
    pub entry_asset_penalty: f64,
    pub entry_volume_24h: u64,

    // ── Weather-specific entry data ──────────────────────────
    pub weather_forecast_f: Option<f64>,
    pub weather_ensemble_std: Option<f64>,
    pub weather_nearest_gap: Option<f64>,
    pub weather_inside_bracket: Option<bool>,
    pub weather_nws_high: Option<f64>,
    pub weather_source: Option<String>,
    #[serde(default)]
    pub weather_is_low: bool,
    #[serde(default)]
    pub weather_forecast_low_f: Option<f64>,
    #[serde(default)]
    pub weather_ensemble_members: u32,
    /// |Open-Meteo forecast - NWS forecast| in °F
    #[serde(default)]
    pub weather_forecast_nws_disagree: Option<f64>,
    /// When the weather forecast was fetched (RFC3339 UTC)
    #[serde(default)]
    pub weather_forecast_fetched_at: Option<String>,
    /// NWS forecast low °F (for LOW markets)
    #[serde(default)]
    pub weather_nws_low: Option<f64>,
    /// Actual settlement temperature from METAR observation (°F)
    #[serde(default)]
    pub weather_settlement_temp_f: Option<f64>,

    /// Whether this also a real alpha trade?
    pub also_live_trade: bool,
    /// Which filter blocked the live version (empty if it was live)
    pub live_blocked_by: String,

    // ── Liquidation context at entry (shadow data collection) ───
    /// Per-asset liquidation volume in last 5m at entry (USD)
    #[serde(default)]
    pub entry_liq_volume_5m: f64,
    /// Per-asset liquidation volume in last 15m at entry (USD)
    #[serde(default)]
    pub entry_liq_volume_15m: f64,
    /// Per-asset liquidation volume in last 60m at entry (USD)
    #[serde(default)]
    pub entry_liq_volume_60m: f64,
    /// Aggregate (all-asset) liquidation volume in last 5m (USD)
    #[serde(default)]
    pub entry_liq_agg_volume_5m: f64,
    /// Whether a liquidation surge was active at entry
    #[serde(default)]
    pub entry_liq_surge: bool,
    /// Net liquidation direction at entry: >0 = longs liquidated (bearish)
    #[serde(default)]
    pub entry_liq_net_direction: f64,

    // ── Price tracking ───────────────────────────────────────
    /// Best price seen (our side, 0.0–1.0)
    pub high_water_mark: f64,
    /// When HWM was reached (RFC3339)
    #[serde(default)]
    pub hwm_at: String,
    /// Position age in seconds when HWM was reached
    #[serde(default)]
    pub hwm_age_secs: u64,
    /// Worst price seen (our side, 0.0–1.0)
    pub low_water_mark: f64,
    /// When LWM was reached (RFC3339)
    #[serde(default)]
    pub lwm_at: String,
    /// Position age in seconds when LWM was reached
    #[serde(default)]
    pub lwm_age_secs: u64,
    /// Current price (our side, 0.0–1.0)
    pub current_price: f64,
    /// Last price update time
    pub last_price_update: String,
    /// Total number of price updates received
    #[serde(default)]
    pub price_update_count: u64,

    // ── Volume tracking ──────────────────────────────────────
    /// Current 24h volume (updated each cycle from REST API)
    #[serde(default)]
    pub current_volume_24h: u64,
    /// Peak 24h volume seen during position lifetime
    #[serde(default)]
    pub peak_volume_24h: u64,

    // ── Multi-exit threshold tracking ────────────────────────
    /// For each exit config name, the simulated exit result.
    /// Populated as thresholds are crossed in real-time.
    pub exit_crossings: Vec<ExitCrossing>,

    // ── Lifecycle ────────────────────────────────────────────
    pub opened_at: String,
    pub closed_at: Option<String>,
    /// "open", "resolved" (settlement), "exited" (threshold exit)
    pub status: String,
    /// Settlement outcome: Some(true) = YES won, Some(false) = NO won
    pub settlement_result: Option<bool>,
    /// Realized P&L at settlement (contracts * (payout - entry_cost))
    pub settlement_pnl: Option<f64>,

    // ── Expiry & temporal metadata ───────────────────────────
    /// Minutes remaining until settlement at entry time
    #[serde(default)]
    pub mins_to_expiry: Option<i64>,
    /// Expected settlement/close time (RFC3339 UTC)
    #[serde(default)]
    pub settlement_time_utc: Option<String>,
    /// Hour of day (0-23 UTC) when position was opened
    #[serde(default)]
    pub entry_hour_utc: u8,
    /// Day of week when position was opened (Mon, Tue, ..., Sun)
    #[serde(default)]
    pub entry_day_of_week: String,

    // ── Edge recalibration tracking ──────────────────────────
    /// Number of edge recalibration updates applied
    #[serde(default)]
    pub edge_recalc_count: u32,
    /// Most recent recalculated probability from stat model
    #[serde(default)]
    pub last_recalc_prob: Option<f64>,
    /// Most recent recalculated edge (absolute)
    #[serde(default)]
    pub last_recalc_edge: Option<f64>,
    /// Whether last recalc showed edge is still favorable
    #[serde(default)]
    pub last_recalc_favorable: Option<bool>,
    /// Timestamp of first edge evaporation (model says exit)
    #[serde(default)]
    pub edge_evaporated_at: Option<String>,
    /// Price at first edge evaporation (our-side cost)
    #[serde(default)]
    pub edge_evaporated_price: Option<f64>,
    /// What the P&L would have been if we exited at edge evaporation
    #[serde(default)]
    pub edge_exit_simulated_pnl: Option<f64>,
    /// Count of cycles where edge was growing (favorable & > 1.5x entry)
    #[serde(default)]
    pub edge_growing_count: u32,
    /// Peak recalculated edge seen during position lifetime
    #[serde(default)]
    pub peak_recalc_edge: Option<f64>,
}

/// Record of a single exit-threshold crossing.
/// Multiple crossings can occur per position (one per exit config).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExitCrossing {
    /// Exit strategy name (e.g. "SL_15", "TP_18", "trailing_8_10", "ESL_25", "weather_93c")
    pub exit_name: String,
    /// When the threshold was crossed
    pub crossed_at: String,
    /// Price when crossed (our side, 0.0–1.0)
    pub price_at_crossing: f64,
    /// Simulated P&L if we had exited here
    pub simulated_pnl: f64,
    /// Simulated P&L percentage
    pub simulated_pnl_pct: f64,
    /// Age of position in seconds when crossed
    pub position_age_secs: u64,
}

// ─── Exit threshold definitions ──────────────────────────────────

/// An exit threshold to track simultaneously.
#[derive(Debug, Clone)]
pub struct ExitThreshold {
    /// Human-readable name (e.g. "SL_10", "TP_20", "trailing_5_8")
    pub name: String,
    /// Threshold type
    pub kind: ExitThresholdKind,
}

#[derive(Debug, Clone)]
pub enum ExitThresholdKind {
    /// Stop-loss: exit if our-side price drops by this fraction of entry
    StopLoss { pct: f64 },
    /// Take-profit: exit if our-side price rises by this fraction of max gain
    TakeProfit { pct: f64 },
    /// Trailing stop: activate after rising `activate_pct`, exit on `drop_pct` from peak
    TrailingStop { activate_pct: f64, drop_pct: f64 },
    /// Emergency stop-loss: hard absolute loss limit
    EmergencyStopLoss { pct: f64 },
    /// Weather-specific: exit when our-side >= this price
    WeatherTakeProfit { price_threshold: f64 },
    /// Time-based: record P&L snapshot after this many seconds
    TimedExit { after_secs: u64 },
}

/// State of a threshold being tracked for a specific position.
#[derive(Debug, Clone)]
struct ThresholdState {
    threshold: ExitThreshold,
    /// Has this threshold been crossed?
    crossed: bool,
    /// For trailing stop: is it activated?
    trailing_activated: bool,
    /// For trailing stop: the high-water mark since activation
    trailing_hwm: f64,
}

// ─── Shadow Tracker ──────────────────────────────────────────────

/// The main shadow tracking system.
/// Lives alongside the real position tracker, sharing the same live price feed.
/// Positions are keyed by `ticker:side` to allow YES and NO to coexist.
pub struct ShadowTracker {
    /// Open shadow positions keyed by "ticker:side" (e.g. "KXBTCD-...:YES")
    positions: HashMap<String, ShadowPosition>,
    /// Per-position threshold states: "ticker:side" -> Vec<ThresholdState>
    threshold_states: HashMap<String, Vec<ThresholdState>>,
    /// Resolved/closed shadow positions (kept for dashboard)
    resolved: Vec<ShadowPosition>,
    /// Exit threshold configurations to track simultaneously
    exit_configs: Vec<ExitThreshold>,
    /// JSONL writer for persistent logging
    jsonl_path: String,
    /// Total shadow trades opened
    pub total_opened: u64,
    /// Total shadow trades resolved
    pub total_resolved: u64,
}

impl ShadowTracker {
    pub fn new() -> Self {
        let exit_configs = Self::default_exit_configs();
        Self {
            positions: HashMap::new(),
            threshold_states: HashMap::new(),
            resolved: Vec::new(),
            exit_configs,
            jsonl_path: "data/shadow_trades.jsonl".to_string(),
            total_opened: 0,
            total_resolved: 0,
        }
    }

    /// Load existing shadow state from disk (if any).
    /// Positions still "open" are re-loaded; resolved are kept for dashboard.
    pub fn load() -> Self {
        let path = "data/shadow_positions.json";
        let mut tracker = Self::new();

        if let Ok(data) = std::fs::read_to_string(path) {
            if let Ok(saved) = serde_json::from_str::<SavedShadowState>(&data) {
                for pos in saved.open {
                    // Re-create threshold states for loaded positions
                    let key = Self::position_key(&pos.ticker, &pos.side);
                    let states = tracker.exit_configs.iter().map(|t| {
                        ThresholdState {
                            threshold: t.clone(),
                            crossed: false,
                            trailing_activated: false,
                            trailing_hwm: pos.entry_price,
                        }
                    }).collect();
                    tracker.threshold_states.insert(key.clone(), states);
                    tracker.positions.insert(key, pos);
                }
                tracker.resolved = saved.resolved;
                tracker.total_opened = saved.total_opened;
                tracker.total_resolved = saved.total_resolved;
                info!("[Shadow] Loaded {} open + {} resolved positions from disk",
                    tracker.positions.len(), tracker.resolved.len());
            }
        }
        tracker
    }

    /// Save current state to disk.
    /// Keeps the most recent 50000 resolved positions in the state file
    /// to preserve exit crossing data for analysis (~19 days at current volume).
    pub fn save(&self) {
        // Cap resolved to last 50000 for state file (JSONL has complete history)
        let resolved_cap: Vec<ShadowPosition> = if self.resolved.len() > 50000 {
            self.resolved[self.resolved.len() - 50000..].to_vec()
        } else {
            self.resolved.clone()
        };
        let state = SavedShadowState {
            open: self.positions.values().cloned().collect(),
            resolved: resolved_cap,
            total_opened: self.total_opened,
            total_resolved: self.total_resolved,
        };
        if let Ok(json) = serde_json::to_string_pretty(&state) {
            let _ = std::fs::write("data/shadow_positions.json", json);
        }
    }

    /// Trim the in-memory resolved list if it exceeds 25000 entries.
    /// Call periodically (e.g. every cycle) to bound memory usage.
    pub fn trim_resolved(&mut self) {
        if self.resolved.len() > 55000 {
            let drain_count = self.resolved.len() - 50000;
            self.resolved.drain(..drain_count);
            debug!("[Shadow] Trimmed resolved list to {} entries", self.resolved.len());
        }
    }

    /// Generate the default set of exit thresholds to track.
    /// These span a wide range so the Python analyzer can find the optimum.
    fn default_exit_configs() -> Vec<ExitThreshold> {
        let mut configs = Vec::new();

        // Stop-loss variants: 3%, 5%, 8%, 10%, 12%, 15%, 20%, 25%, 30%, 35%
        for sl in &[0.03, 0.05, 0.08, 0.10, 0.12, 0.15, 0.20, 0.25, 0.30, 0.35] {
            configs.push(ExitThreshold {
                name: format!("SL_{}", (*sl * 100.0) as u32),
                kind: ExitThresholdKind::StopLoss { pct: *sl },
            });
        }

        // Take-profit variants: 3%, 5%, 8%, 10%, 15%, 18%, 20%, 25%, 30%, 40%, 50%
        for tp in &[0.03, 0.05, 0.08, 0.10, 0.15, 0.18, 0.20, 0.25, 0.30, 0.40, 0.50] {
            configs.push(ExitThreshold {
                name: format!("TP_{}", (*tp * 100.0) as u32),
                kind: ExitThresholdKind::TakeProfit { pct: *tp },
            });
        }

        // Emergency stop-loss variants: 20%, 25%, 30%, 35%
        for esl in &[0.20, 0.25, 0.30, 0.35] {
            configs.push(ExitThreshold {
                name: format!("ESL_{}", (*esl * 100.0) as u32),
                kind: ExitThresholdKind::EmergencyStopLoss { pct: *esl },
            });
        }

        // Trailing stop variants: (activate%, drop%)
        for (act, drop) in &[(0.03, 0.03), (0.05, 0.05), (0.05, 0.06), (0.08, 0.10), (0.10, 0.08), (0.12, 0.10), (0.15, 0.12), (0.20, 0.15)] {
            configs.push(ExitThreshold {
                name: format!("trail_{}_{}", (*act * 100.0) as u32, (*drop * 100.0) as u32),
                kind: ExitThresholdKind::TrailingStop { activate_pct: *act, drop_pct: *drop },
            });
        }

        // Time-based exits: snapshot P&L at 15m, 30m, 1h, 2h, 4h, 6h, 8h, 12h
        for mins in &[15u64, 30, 60, 120, 240, 360, 480, 720] {
            configs.push(ExitThreshold {
                name: format!("time_{}m", mins),
                kind: ExitThresholdKind::TimedExit { after_secs: mins * 60 },
            });
        }

        // Weather take-profit: 90¢, 93¢, 95¢
        for wp in &[0.90, 0.93, 0.95] {
            configs.push(ExitThreshold {
                name: format!("weather_{}c", (*wp * 100.0) as u32),
                kind: ExitThresholdKind::WeatherTakeProfit { price_threshold: *wp },
            });
        }

        // Hold-to-settlement (no exit) is implicitly tracked by the settlement outcome.
        configs
    }

    /// Build the composite key used for the positions HashMap.
    fn position_key(ticker: &str, side: &str) -> String {
        format!("{}:{}", ticker, side)
    }

    /// Fee deducted per contract on entry (maker assumption).
    /// Configurable via SHADOW_ENTRY_FEE env var. Default 0.01 (1¢).
    /// Kalshi makers typically pay 0¢ fee, but we model a small fee
    /// to account for occasional taker fills or partial fills.
    fn shadow_entry_fee() -> f64 {
        std::env::var("SHADOW_ENTRY_FEE")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(0.01)
    }

    /// Fee deducted per contract on early exit (taker assumption).
    /// Configurable via SHADOW_EXIT_FEE env var. Default 0.02 (2¢).
    /// Early exits typically cross the spread and pay taker fees.
    fn shadow_exit_fee() -> f64 {
        std::env::var("SHADOW_EXIT_FEE")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(0.02)
    }

    /// Open a shadow position from a candidate.

    /// Detect hourly crypto/index events (mirrors main.rs logic).
    /// Robust 4-tier market classification matching main.rs logic.
    /// Returns "fifteenmin", "hourly", "daily", or "weekly".
    fn classify_market(ticker: &str) -> &'static str {
        // 15-minute markets: KXBTC15M, KXETH15M, KXSOL15M, etc.
        if ticker.contains("15M") {
            return "fifteenmin";
        }
        if ticker.starts_with("KXHIGH") || ticker.starts_with("KXLOW") {
            return "daily";
        }
        let parts: Vec<&str> = ticker.split('-').collect();
        if parts.len() < 2 { return "daily"; }
        let event = parts[1];

        // Index format: Hxxxx → daily
        if let Some(h_pos) = event.rfind('H') {
            let after_h = &event[h_pos + 1..];
            if after_h.len() == 4 && after_h.chars().all(|c| c.is_ascii_digit()) {
                return "daily";
            }
        }

        // Crypto: parse DDHH after month name
        let months = ["JAN","FEB","MAR","APR","MAY","JUN",
                      "JUL","AUG","SEP","OCT","NOV","DEC"];
        let mut mp_pos: Option<usize> = None;
        for m in &months {
            if let Some(p) = event.find(m) { mp_pos = Some(p); break; }
        }
        if let Some(mpos) = mp_pos {
            let rest = &event[mpos + 3..];
            if rest.len() >= 4 {
                if let (Ok(sd), Ok(sh)) = (rest[..2].parse::<u32>(), rest[2..4].parse::<u32>()) {
                    if sh == 17 {
                        let now_day = chrono::Utc::now().day();
                        let days_away = if sd >= now_day { sd - now_day } else { sd + 31 - now_day };
                        if days_away > 1 { return "weekly"; }
                        return "daily";
                    }
                    return "hourly";
                }
            }
        }
        "daily"
    }

    /// Helper: is this an hourly-like market? (for backward-compat with vol/sd filters)
    /// Returns true for both "hourly" and "fifteenmin" markets.
    fn is_hourly_event(event_ticker: &str) -> bool {
        let t = Self::classify_market(event_ticker);
        t == "hourly" || t == "fifteenmin"
    }

    /// Multiple positions per ticker are allowed (one per side).
    /// Both YES and NO can coexist, each running to settlement independently.
    pub fn open_position(&mut self, candidate: &ShadowCandidate) {
        let key = Self::position_key(&candidate.ticker, &candidate.side);
        // Don't double-open same ticker+side
        if self.positions.contains_key(&key) {
            return;
        }

        // Volume floor: skip markets with no liquidity — they would never fill
        // in live trading and pollute shadow data with unrealistic phantom trades.
        // EXCEPTION: candidates that passed ALL live engine filters (`.as_passed()`)
        // bypass this check — they've already been validated by the full pipeline
        // and must be in shadow for the shadow gate to allow live entry.
        let shadow_min_vol: u64 = std::env::var("SHADOW_MIN_VOLUME")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        if shadow_min_vol > 0 && candidate.volume_24h < shadow_min_vol && !candidate.passed_all_filters {
            debug!("Shadow skip {} {} — vol {} < {} min",
                candidate.ticker, candidate.side, candidate.volume_24h, shadow_min_vol);
            return;
        }

        // price_cents is already side-adjusted (our-side cost):
        // - ShadowCandidate::new() computes it from side + market_price
        // - with_price_cents() overrides it for later-stage candidates
        let entry_price_cents = candidate.price_cents;
        let entry_price = entry_price_cents as f64 / 100.0;

        let pos = ShadowPosition {
            ticker: candidate.ticker.clone(),
            event_ticker: candidate.event_ticker.clone(),
            question: candidate.question.clone(),
            side: candidate.side.clone(),
            category: candidate.category.clone(),
            entry_price,
            entry_price_cents,
            contracts: 1, // Shadow always uses 1 contract for normalization
            stat_model: candidate.stat_model,
            entry_prob: candidate.prob,
            entry_market_price: candidate.market_price,
            entry_edge: candidate.abs_edge,
            entry_confidence: candidate.confidence,
            entry_r_score: candidate.r_score,
            entry_z_score: candidate.z_score,
            entry_kelly: candidate.kelly,
            entry_score: candidate.score,
            entry_strike_distance: candidate.strike_distance,
            entry_dvol: candidate.dvol,
            entry_momentum_4h: candidate.momentum_4h,
            entry_momentum_penalty: candidate.momentum_penalty,
            entry_asset_penalty: candidate.asset_penalty,
            entry_volume_24h: candidate.volume_24h,
            weather_forecast_f: candidate.weather_forecast_f,
            weather_ensemble_std: candidate.weather_ensemble_std,
            weather_nearest_gap: candidate.weather_nearest_gap,
            weather_inside_bracket: candidate.weather_inside_bracket,
            weather_nws_high: candidate.weather_nws_high,
            weather_source: candidate.weather_source.clone(),
            weather_is_low: candidate.weather_is_low,
            weather_forecast_low_f: candidate.weather_forecast_low_f,
            weather_ensemble_members: candidate.weather_ensemble_members,
            weather_forecast_nws_disagree: candidate.weather_forecast_nws_disagree,
            weather_forecast_fetched_at: candidate.weather_forecast_fetched_at.clone(),
            weather_nws_low: candidate.weather_nws_low,
            weather_settlement_temp_f: None, // populated at settlement time
            also_live_trade: {
                // Mirror the live execution pipeline's volume & strike-distance gates.
                // Hourly markets (freshly created each hour) legitimately have vol=0
                // and near-money strikes — use relaxed thresholds from env vars.
                let is_hourly = Self::is_hourly_event(&candidate.event_ticker);
                let min_vol: u64 = if is_hourly {
                    std::env::var("HOURLY_MIN_LIVE_VOLUME")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(0)
                } else {
                    std::env::var("MIN_LIVE_VOLUME")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(1)
                };
                let min_sd: f64 = if is_hourly {
                    std::env::var("HOURLY_MIN_LIVE_STRIKE_DISTANCE")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(0.005)
                } else {
                    std::env::var("MIN_LIVE_STRIKE_DISTANCE")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(0.005)
                };
                candidate.passed_all_filters
                    && entry_price_cents >= 50
                    && entry_price_cents <= 97
                    && candidate.volume_24h >= min_vol
                    && (candidate.strike_distance < 0.0 || candidate.strike_distance >= min_sd)
            },
            live_blocked_by: candidate.blocked_by.clone(),
            entry_liq_volume_5m: candidate.liq_volume_5m,
            entry_liq_volume_15m: candidate.liq_volume_15m,
            entry_liq_volume_60m: candidate.liq_volume_60m,
            entry_liq_agg_volume_5m: candidate.liq_agg_volume_5m,
            entry_liq_surge: candidate.liq_surge,
            entry_liq_net_direction: candidate.liq_net_direction,
            high_water_mark: entry_price,
            hwm_at: Utc::now().to_rfc3339(),
            hwm_age_secs: 0,
            low_water_mark: entry_price,
            lwm_at: Utc::now().to_rfc3339(),
            lwm_age_secs: 0,
            current_price: entry_price,
            // Edge recalibration tracking
            edge_recalc_count: 0,
            last_recalc_prob: None,
            last_recalc_edge: None,
            last_recalc_favorable: None,
            edge_evaporated_at: None,
            edge_evaporated_price: None,
            edge_exit_simulated_pnl: None,
            edge_growing_count: 0,
            peak_recalc_edge: None,
            last_price_update: Utc::now().to_rfc3339(),
            price_update_count: 0,
            current_volume_24h: candidate.volume_24h,
            peak_volume_24h: candidate.volume_24h,
            exit_crossings: Vec::new(),
            opened_at: Utc::now().to_rfc3339(),
            closed_at: None,
            status: "open".to_string(),
            settlement_result: None,
            settlement_pnl: None,
            mins_to_expiry: candidate.mins_to_expiry,
            settlement_time_utc: candidate.settlement_time_utc.clone(),
            entry_hour_utc: candidate.entry_hour_utc,
            entry_day_of_week: candidate.entry_day_of_week.clone(),
        };

        // Initialize threshold states
        let states: Vec<ThresholdState> = self.exit_configs.iter().map(|t| {
            ThresholdState {
                threshold: t.clone(),
                crossed: false,
                trailing_activated: false,
                trailing_hwm: entry_price,
            }
        }).collect();

        self.threshold_states.insert(key.clone(), states);
        self.log_event("open", &pos);
        self.positions.insert(key, pos);
        self.total_opened += 1;

        debug!("[Shadow] Opened {} {} @{}¢ | edge={:.1}% blocked_by={}",
            candidate.side, candidate.ticker, candidate.price_cents,
            candidate.abs_edge * 100.0,
            if candidate.blocked_by.is_empty() { "none(live)" } else { &candidate.blocked_by },
        );
    }

    /// Update all shadow positions with latest live prices and volumes.
    /// Called each cycle with the WS price cache snapshot and a volume map
    /// built from REST API market data.
    pub fn update_prices(
        &mut self,
        live_prices: &HashMap<String, crate::ws_monitor::LivePrice>,
        volumes: &HashMap<String, u64>,
    ) {
        let keys: Vec<String> = self.positions.keys().cloned().collect();

        for key in keys {
            // Look up live price by the underlying ticker (not the composite key)
            let pos_ticker = self.positions[&key].ticker.clone();
            let live = match live_prices.get(&pos_ticker) {
                Some(lp) => lp,
                None => continue, // No price data yet
            };

            // Calculate our-side price
            let our_price = {
                let pos = &self.positions[&key];
                if pos.side == "YES" {
                    live.yes_price
                } else {
                    1.0 - live.yes_price
                }
            };

            if our_price <= 0.0 || our_price >= 1.0 {
                continue; // Invalid price
            }

            // Update position price + volume tracking
            {
                let pos = self.positions.get_mut(&key).unwrap();
                pos.current_price = our_price;
                pos.last_price_update = Utc::now().to_rfc3339();
                pos.price_update_count += 1;
                // Volume tracking
                if let Some(&vol) = volumes.get(&pos_ticker) {
                    pos.current_volume_24h = vol;
                    if vol > pos.peak_volume_24h {
                        pos.peak_volume_24h = vol;
                    }
                }
                if our_price > pos.high_water_mark {
                    pos.high_water_mark = our_price;
                    pos.hwm_at = Utc::now().to_rfc3339();
                    pos.hwm_age_secs = Self::age_secs(&pos.opened_at);
                }
                if our_price < pos.low_water_mark {
                    pos.low_water_mark = our_price;
                    pos.lwm_at = Utc::now().to_rfc3339();
                    pos.lwm_age_secs = Self::age_secs(&pos.opened_at);
                }
            }

            // Check all exit thresholds
            self.check_thresholds(&key, our_price);
        }
    }

    /// Check all exit thresholds for a position at the current price.
    fn check_thresholds(&mut self, ticker: &str, our_price: f64) {
        let pos = match self.positions.get(ticker) {
            Some(p) => p,
            None => return,
        };
        let entry = pos.entry_price;
        let category = pos.category.clone();
        let is_weather = category == "Weather";
        let opened_at = pos.opened_at.clone();

        let states = match self.threshold_states.get_mut(ticker) {
            Some(s) => s,
            None => return,
        };

        let mut new_crossings: Vec<ExitCrossing> = Vec::new();

        for state in states.iter_mut() {
            if state.crossed {
                continue; // Already crossed
            }

            let crossed = match &state.threshold.kind {
                ExitThresholdKind::StopLoss { pct } => {
                    // Loss = entry - current (for our side)
                    let loss_pct = (entry - our_price) / entry;
                    loss_pct >= *pct
                }
                ExitThresholdKind::TakeProfit { pct } => {
                    // ROI-based: gain as % of invested capital (matches live bot)
                    // This ensures shadow TP data reflects what the live bot
                    // would actually do — e.g. 40% TP at 90¢ entry needs 126¢
                    // (impossible), not 94¢ (trivial).
                    if entry <= 0.0 { false } else {
                        let gain = our_price - entry;
                        gain / entry >= *pct
                    }
                }
                ExitThresholdKind::EmergencyStopLoss { pct } => {
                    let loss_pct = (entry - our_price) / entry;
                    loss_pct >= *pct
                }
                ExitThresholdKind::TrailingStop { activate_pct, drop_pct } => {
                    let gain_from_entry = (our_price - entry) / entry;
                    if !state.trailing_activated {
                        if gain_from_entry >= *activate_pct {
                            state.trailing_activated = true;
                            state.trailing_hwm = our_price;
                        }
                        false
                    } else {
                        // Update trailing HWM
                        if our_price > state.trailing_hwm {
                            state.trailing_hwm = our_price;
                        }
                        // Check drop from HWM
                        let drop_from_hwm = (state.trailing_hwm - our_price) / state.trailing_hwm;
                        drop_from_hwm >= *drop_pct
                    }
                }
                ExitThresholdKind::WeatherTakeProfit { price_threshold } => {
                    // Only applies to weather positions
                    is_weather && our_price >= *price_threshold
                }
                ExitThresholdKind::TimedExit { after_secs } => {
                    // Snapshot P&L after a fixed time window
                    let age = Self::age_secs(&opened_at);
                    age >= *after_secs
                }
            };

            if crossed {
                state.crossed = true;
                // Deduct round-trip fee: exit crossings assume taker exit (crossing spread)
                let exit_fee = Self::shadow_exit_fee();
                let pnl = (our_price - entry - exit_fee) * 1.0; // 1 contract
                let pnl_pct = if entry > 0.0 { pnl / entry * 100.0 } else { 0.0 };
                let age_secs = Self::age_secs(&opened_at);

                new_crossings.push(ExitCrossing {
                    exit_name: state.threshold.name.clone(),
                    crossed_at: Utc::now().to_rfc3339(),
                    price_at_crossing: our_price,
                    simulated_pnl: pnl,
                    simulated_pnl_pct: pnl_pct,
                    position_age_secs: age_secs,
                });

                debug!("[Shadow] {} crossed {} @{:.0}¢ (pnl=${:.3}, {:.1}%, age={}s)",
                    ticker, state.threshold.name, our_price * 100.0,
                    pnl, pnl_pct, age_secs);
            }
        }

        // Append crossings to position — log first, then mutate
        if !new_crossings.is_empty() {
            // Log before mutating positions (avoids borrow conflict)
            for crossing in &new_crossings {
                let entry = serde_json::json!({
                    "event": "exit_crossing",
                    "timestamp": Utc::now().to_rfc3339(),
                    "data": {
                        "ticker": ticker,
                        "category": &category,
                        "exit_name": crossing.exit_name,
                        "price": crossing.price_at_crossing,
                        "pnl": crossing.simulated_pnl,
                        "pnl_pct": crossing.simulated_pnl_pct,
                        "age_secs": crossing.position_age_secs,
                    }
                });
                self.append_jsonl(&entry);
            }
            if let Some(pos) = self.positions.get_mut(ticker) {
                pos.exit_crossings.extend(new_crossings);
            }
        }
    }

    /// Resolve ALL shadow positions for a given ticker at settlement.
    /// Both YES and NO sides (if present) are resolved independently.
    /// Called when the market settles (YES wins or NO wins).
    pub fn resolve_settlement(&mut self, ticker: &str, yes_won: bool) {
        // Find all composite keys for this ticker (could be "ticker:YES" and "ticker:NO")
        let keys_to_resolve: Vec<String> = self.positions.iter()
            .filter(|(_, p)| p.ticker == ticker && p.status == "open")
            .map(|(k, _)| k.clone())
            .collect();

        for key in keys_to_resolve {
            let pos = self.positions.get_mut(&key).unwrap();

            let payout = if (pos.side == "YES" && yes_won) || (pos.side == "NO" && !yes_won) {
                1.0 // Won: full payout
            } else {
                0.0 // Lost: zero payout
            };

            // Deduct entry fee: assume maker entry (minimal fee, configurable)
            let entry_fee = Self::shadow_entry_fee();
            let pnl = (payout - pos.entry_price - entry_fee) * pos.contracts as f64;
            pos.settlement_result = Some(yes_won);
            pos.settlement_pnl = Some(pnl);
            pos.status = "resolved".to_string();
            pos.closed_at = Some(Utc::now().to_rfc3339());

            info!("[Shadow] Settled {} → {} (side={}, pnl=${:.3})",
                ticker,
                if yes_won { "YES" } else { "NO" },
                pos.side,
                pnl,
            );

            self.total_resolved += 1;

            let pos = self.positions.remove(&key).unwrap();
            self.threshold_states.remove(&key);
            self.log_event("settlement", &pos);
            self.resolved.push(pos);
        }
    }

    /// Set settlement temperature on recently resolved weather positions.
    /// Called after resolution when METAR data is available.
    pub fn set_settlement_temps(&mut self, city_temps: &std::collections::HashMap<String, f64>) {
        for pos in self.resolved.iter_mut().rev() {
            // Only enrich weather positions that don't already have a settlement temp
            if pos.category != "Weather" || pos.weather_settlement_temp_f.is_some() {
                continue;
            }
            // Only enrich recently resolved (closed_at within last 10 min)
            if let Some(ref closed) = pos.closed_at {
                if let Ok(closed_dt) = chrono::DateTime::parse_from_rfc3339(closed) {
                    let age_secs = (Utc::now() - closed_dt.with_timezone(&Utc)).num_seconds();
                    if age_secs > 600 { continue; }
                }
            }
            // Extract city from ticker
            let city_code = crate::weather::identify_weather_market(&pos.ticker, &pos.question);
            if let Some(city) = city_code {
                // Strip _LOW suffix for station lookup
                let base_city = city.trim_end_matches("_LOW");
                if let Some(&temp) = city_temps.get(base_city) {
                    pos.weather_settlement_temp_f = Some(temp);
                    info!("[Shadow] Set settlement temp for {} → {:.1}°F", pos.ticker, temp);
                }
            }
        }
    }

    /// Return city codes for recently resolved weather positions that need settlement temps.
    pub fn recently_resolved_weather_cities(&self) -> Vec<String> {
        let mut cities = std::collections::HashSet::new();
        for pos in self.resolved.iter().rev() {
            if pos.category != "Weather" || pos.weather_settlement_temp_f.is_some() {
                continue;
            }
            if let Some(ref closed) = pos.closed_at {
                if let Ok(closed_dt) = chrono::DateTime::parse_from_rfc3339(closed) {
                    let age_secs = (Utc::now() - closed_dt.with_timezone(&Utc)).num_seconds();
                    if age_secs > 600 { continue; }
                }
            }
            if let Some(city) = crate::weather::identify_weather_market(&pos.ticker, &pos.question) {
                let base = city.trim_end_matches("_LOW").to_string();
                cities.insert(base);
            }
        }
        cities.into_iter().collect()
    }

    /// Return the set of unique tickers for open positions that have vanished
    /// from the live API market list and are old enough to be settled.
    /// Used by main.rs to batch-query the Kalshi API for settlement results
    /// before calling resolve_missing_markets.
    pub fn get_missing_tickers(
        &self,
        live_tickers: &std::collections::HashSet<String>,
        _min_age_secs: u64, // ignored — uses internal 30-min threshold
    ) -> Vec<String> {
        let min_age_secs: u64 = 30 * 60; // 30 min — matches resolve_missing_markets
        let mut seen = std::collections::HashSet::new();
        self.positions.iter()
            .filter(|(_, p)| {
                p.status == "open"
                    && Self::age_secs(&p.opened_at) >= min_age_secs
                    && !live_tickers.contains(&p.ticker)
            })
            .filter_map(|(_, p)| {
                if seen.insert(p.ticker.clone()) {
                    Some(p.ticker.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    /// Detect shadow positions whose markets have settled by checking if
    /// the ticker has vanished from the API market list.
    ///
    /// Primary: uses `settlement_results` map (ticker → "yes"/"no") from
    /// Kalshi API lookups performed by the caller.
    /// Fallback: infers from last known price if API lookup wasn't available.
    ///
    /// Min age is 30 min (was 4h). Hourly crypto markets settle every hour,
    /// so 4h meant they NEVER resolved — they'd expire at 48h instead.
    /// With API settlement lookups the risk of false positives is minimal.
    pub fn resolve_missing_markets(
        &mut self,
        live_tickers: &std::collections::HashSet<String>,
        settlement_results: &std::collections::HashMap<String, String>,
    ) {
        let min_age_secs: u64 = 30 * 60; // 30 min — safe with API settlement confirmation

        // Collect unique tickers that are missing from live markets
        let tickers_to_check: Vec<String> = {
            let mut seen = std::collections::HashSet::new();
            self.positions.iter()
                .filter(|(_, p)| {
                    p.status == "open"
                        && Self::age_secs(&p.opened_at) >= min_age_secs
                        && !live_tickers.contains(&p.ticker)
                })
                .filter_map(|(_, p)| {
                    if seen.insert(p.ticker.clone()) {
                        Some(p.ticker.clone())
                    } else {
                        None
                    }
                })
                .collect()
        };

        for ticker in tickers_to_check {
            // Primary: use API settlement result if available
            if let Some(result) = settlement_results.get(&ticker) {
                let yes_won = result == "yes";
                info!("[Shadow] Detected settlement via API: {} → {} won",
                    ticker, if yes_won { "YES" } else { "NO" });
                self.resolve_settlement(&ticker, yes_won);
                continue;
            }

            // Fallback: infer from last known price (relaxed threshold)
            // Get any open position for this ticker to read the price
            let yes_price = match self.positions.values()
                .find(|p| p.ticker == ticker && (p.status == "open" || p.status == "parked"))
            {
                Some(pos) => {
                    if pos.side == "YES" { pos.current_price } else { 1.0 - pos.current_price }
                }
                None => continue,
            };

            // Relaxed threshold: if market vanished from API and position is old,
            // use 60/40 split for price inference (was 85/15, too strict)
            let yes_won = if yes_price >= 0.60 {
                Some(true)
            } else if yes_price <= 0.40 {
                Some(false)
            } else {
                // Still ambiguous — log but skip; API lookup should catch these
                info!("[Shadow] {} missing from API, no API result, price {:.0}¢ ambiguous — skipping",
                    ticker, yes_price * 100.0);
                None
            };

            if let Some(yes_won) = yes_won {
                info!("[Shadow] Detected settlement via price: {} vanished from API, last YES={:.0}¢ → {}",
                    ticker, yes_price * 100.0, if yes_won { "YES won" } else { "NO won" });
                self.resolve_settlement(&ticker, yes_won);
            }
        }
    }

    // ── Edge Recalibration Tracking ─────────────────────────────

    /// Apply edge recalibration result to a shadow position.
    /// Called from the main loop after running the stat model on current spot prices.
    /// `new_prob` and `new_edge` come from the same recalculation used on live positions.
    /// `favorable` means the edge is still in the same direction as our trade.
    pub fn apply_edge_recalc(
        &mut self,
        ticker: &str,
        side: &str,
        new_prob: f64,
        new_edge: f64,
        favorable: bool,
    ) {
        let key = Self::position_key(ticker, side);
        if let Some(pos) = self.positions.get_mut(&key) {
            pos.edge_recalc_count += 1;
            pos.last_recalc_prob = Some(new_prob);
            pos.last_recalc_edge = Some(new_edge);
            pos.last_recalc_favorable = Some(favorable);

            // Track peak edge
            if pos.peak_recalc_edge.map_or(true, |peak| new_edge > peak) {
                pos.peak_recalc_edge = Some(new_edge);
            }

            if favorable {
                // Edge is growing if > 1.5x the entry edge
                let entry_edge = pos.entry_edge;
                if entry_edge > 0.0 && new_edge > entry_edge * 1.5 {
                    pos.edge_growing_count += 1;
                }
            } else {
                // Edge evaporated — record the first time this happens
                if pos.edge_evaporated_at.is_none() {
                    let now_str = Utc::now().to_rfc3339();
                    pos.edge_evaporated_at = Some(now_str);
                    pos.edge_evaporated_price = Some(pos.current_price);
                    // Simulate P&L if we had exited now
                    // For YES side: pnl = current_price - entry_price
                    // For NO side:  pnl = entry_price - current_price  (we bought NO = shorted YES)
                    let entry_price = pos.entry_market_price;
                    let exit_price = pos.current_price;
                    let simulated_pnl = if pos.side == "YES" {
                        exit_price - entry_price
                    } else {
                        entry_price - exit_price
                    };
                    pos.edge_exit_simulated_pnl = Some(simulated_pnl);
                    info!("[Shadow EdgeRecalc] {} {} — edge evaporated at {:.1}¢, simulated exit P&L: {:.1}¢",
                        pos.ticker, pos.side, exit_price * 100.0, simulated_pnl * 100.0);
                }
            }
        }
    }

    /// Get a snapshot of open shadow positions for edge recalibration.
    /// Returns (ticker, event_ticker, side, entry_market_price, entry_prob, entry_edge) tuples.
    pub fn positions_for_recalc(&self) -> Vec<(String, String, String, f64, f64, f64)> {
        self.positions.values()
            .map(|p| (
                p.ticker.clone(),
                p.event_ticker.clone(),
                p.side.clone(),
                p.entry_market_price,
                p.entry_prob,
                p.entry_edge,
            ))
            .collect()
    }

    /// Remove stale positions that have been open too long without settling.
    /// Markets that expire and never settle get cleaned up after 48h.
    pub fn cleanup_stale(&mut self, max_age_hours: f64) {
        let stale: Vec<String> = self.positions.iter()
            .filter(|(_, p)| {
                let age = Self::age_secs(&p.opened_at) as f64 / 3600.0;
                age > max_age_hours
            })
            .map(|(k, _)| k.clone())
            .collect();

        for key in stale {
            if let Some(mut pos) = self.positions.remove(&key) {
                pos.status = "expired".to_string();
                pos.closed_at = Some(Utc::now().to_rfc3339());
                self.log_event("expired", &pos);
                self.threshold_states.remove(&key);
                self.resolved.push(pos);
                self.total_resolved += 1;
                debug!("[Shadow] Expired stale position: {}", key);
            }
        }
    }

    // ── Accessors ────────────────────────────────────────────────

    #[allow(dead_code)]
    pub fn open_positions(&self) -> Vec<&ShadowPosition> {
        self.positions.values().collect()
    }

    #[allow(dead_code)]
    pub fn resolved_positions(&self) -> &[ShadowPosition] {
        &self.resolved
    }

    pub fn open_count(&self) -> usize {
        self.positions.len()
    }

    pub fn resolved_count(&self) -> usize {
        self.resolved.len()
    }

    /// Check if a given ticker+side combo is already tracked as a shadow position.
    pub fn has_position(&self, ticker: &str, side: &str) -> bool {
        let key = Self::position_key(ticker, side);
        self.positions.contains_key(&key)
    }

    /// Get the side (YES/NO) of an existing open shadow position for a ticker.
    /// Used by the side-lock mechanism to ensure live trades match shadow conviction.
    /// Returns None if no open position exists for the ticker.
    pub fn get_side_for_ticker(&self, ticker: &str) -> Option<&str> {
        let yes_key = Self::position_key(ticker, "YES");
        if self.positions.contains_key(&yes_key) {
            return Some("YES");
        }
        let no_key = Self::position_key(ticker, "NO");
        if self.positions.contains_key(&no_key) {
            return Some("NO");
        }
        None
    }

    /// Check if a qualifying shadow position exists (also_live_trade=true).
    /// Used by the shadow gate to ensure only shadow-approved trades go live.
    pub fn has_qualifying_position(&self, ticker: &str, side: &str) -> bool {
        let key = Self::position_key(ticker, side);
        self.positions.get(&key).map_or(false, |p| p.also_live_trade)
    }

    /// Upgrade a shadow position that was initially blocked to also_live_trade=true.
    /// This fixes stale metadata: when the engine first evaluates a market it may
    /// fail a filter (e.g. edge too low). The shadow records blocked_by and
    /// also_live_trade=false. In a later cycle the same market passes all filters
    /// and becomes a live TradeSignal, but the shadow still shows the old blocked
    /// status. This method corrects it.
    pub fn upgrade_live_status(&mut self, ticker: &str, side: &str) {
        let key = Self::position_key(ticker, side);
        if let Some(pos) = self.positions.get_mut(&key) {
            if !pos.also_live_trade {
                // Only upgrade if position meets strategy criteria
                // (hourly markets get relaxed vol/sd thresholds)
                let is_hourly = Self::is_hourly_event(&pos.event_ticker);
                let min_vol: u64 = if is_hourly {
                    std::env::var("HOURLY_MIN_LIVE_VOLUME")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(0)
                } else {
                    std::env::var("MIN_LIVE_VOLUME")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(1)
                };
                let min_sd: f64 = if is_hourly {
                    std::env::var("HOURLY_MIN_LIVE_STRIKE_DISTANCE")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(0.005)
                } else {
                    std::env::var("MIN_LIVE_STRIKE_DISTANCE")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(0.005)
                };
                if pos.entry_price_cents >= 50 && pos.entry_price_cents <= 97
                    && pos.entry_volume_24h >= min_vol
                    && (pos.entry_strike_distance < 0.0 || pos.entry_strike_distance >= min_sd)
                {
                    info!("[Shadow] Upgrading {} {} also_live_trade: false -> true (was blocked_by: {})",
                        ticker, side, pos.live_blocked_by);
                    pos.also_live_trade = true;
                    pos.live_blocked_by = String::new();
                } else {
                    debug!("[Shadow] Cannot upgrade {} {} — fails strategy criteria (price={}c vol={} sd={:.3}%)",
                        ticker, side, pos.entry_price_cents, pos.entry_volume_24h,
                        pos.entry_strike_distance * 100.0);
                }
            }
        }
    }

    /// Minimum price updates required for a position to be considered "mature"
    /// and included in analysis summaries. Positions with fewer updates were
    /// too short-lived to produce meaningful exit-threshold data.
    const MIN_MATURE_UPDATES: u64 = 5;

    /// Returns true if a resolved position has enough data to be useful
    /// for analysis (sufficient price updates, not an immature flip).
    fn is_mature(pos: &ShadowPosition) -> bool {
        pos.price_update_count >= Self::MIN_MATURE_UPDATES
    }

    /// Build a summary for the dashboard.
    /// Only "mature" resolved positions (≥5 price updates) contribute to
    /// win/loss/PnL stats — immature flips and stale cleanup are excluded.
    pub fn build_summary(&self) -> ShadowSummary {
        let resolved = &self.resolved;

        let mut wins = 0u32;
        let mut losses = 0u32;
        let mut settlement_pnl = 0.0f64;
        let mut best_exit_pnl: HashMap<String, f64> = HashMap::new();

        for pos in resolved {
            // Skip immature positions — not enough data to be meaningful
            if !Self::is_mature(pos) {
                continue;
            }
            if let Some(pnl) = pos.settlement_pnl {
                settlement_pnl += pnl;
                if pnl >= 0.0 { wins += 1; } else { losses += 1; }
            }

            // Track P&L for each exit strategy by name
            for crossing in &pos.exit_crossings {
                *best_exit_pnl.entry(crossing.exit_name.clone()).or_insert(0.0)
                    += crossing.simulated_pnl;
            }
        }

        let total = wins + losses;
        let win_rate = if total > 0 { wins as f64 / total as f64 } else { 0.0 };

        // Find the best-performing exit strategy
        let best_exit = best_exit_pnl.iter()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(name, pnl)| format!("{} (${:.2})", name, pnl))
            .unwrap_or_else(|| "none yet".to_string());

        ShadowSummary {
            open_count: self.positions.len() as u32,
            total_opened: self.total_opened,
            total_resolved: self.total_resolved,
            wins,
            losses,
            win_rate,
            settlement_pnl,
            best_exit_strategy: best_exit,
            exit_strategy_pnl: best_exit_pnl,
        }
    }

    /// Build open positions for dashboard display.
    pub fn build_dashboard_open(&self, live_prices: &HashMap<String, crate::ws_monitor::LivePrice>) -> Vec<ShadowOpenPosition> {
        self.positions.values().map(|pos| {
            let our_price = if let Some(lp) = live_prices.get(&pos.ticker) {
                if pos.side == "YES" { lp.yes_price } else { 1.0 - lp.yes_price }
            } else {
                pos.current_price
            };
            let pnl = (our_price - pos.entry_price) * pos.contracts as f64;
            let pnl_pct = if pos.entry_price > 0.0 { pnl / pos.entry_price * 100.0 } else { 0.0 };
            let crossings_count = pos.exit_crossings.len();

            ShadowOpenPosition {
                ticker: pos.ticker.clone(),
                side: pos.side.clone(),
                category: pos.category.clone(),
                entry_cents: (pos.entry_price * 100.0).round() as i64,
                current_cents: (our_price * 100.0).round() as i64,
                pnl,
                pnl_pct,
                edge: pos.entry_edge,
                blocked_by: pos.live_blocked_by.clone(),
                is_also_live: pos.also_live_trade,
                exit_crossings_count: crossings_count as u32,
                stat_model: pos.stat_model,
            }
        }).collect()
    }

    /// Build resolved positions for dashboard display.
    pub fn build_dashboard_resolved(&self) -> Vec<ShadowResolvedPosition> {
        // Show all resolved (capped at 5000 for performance)
        self.resolved.iter().rev().take(5000).map(|pos| {
            let pnl = pos.settlement_pnl.unwrap_or(0.0);
            let is_win = pnl >= 0.0;

            ShadowResolvedPosition {
                ticker: pos.ticker.clone(),
                side: pos.side.clone(),
                category: pos.category.clone(),
                entry_cents: (pos.entry_price * 100.0).round() as i64,
                pnl,
                is_win,
                was_also_live: pos.also_live_trade,
                blocked_by: pos.live_blocked_by.clone(),
                exit_crossings: pos.exit_crossings.iter().map(|c| {
                    format!("{}@{:.0}¢=${:.3}", c.exit_name, c.price_at_crossing * 100.0, c.simulated_pnl)
                }).collect(),
                closed_at: pos.closed_at.clone().unwrap_or_default(),
            }
        }).collect()
    }

    // ── JSONL logging ────────────────────────────────────────────

    fn log_event(&self, event_type: &str, pos: &ShadowPosition) {
        let entry = serde_json::json!({
            "event": event_type,
            "timestamp": Utc::now().to_rfc3339(),
            "position": pos,
        });
        self.append_jsonl(&entry);
    }

    #[allow(dead_code)]
    fn log_event_raw(&self, event_type: &str, data: &serde_json::Value) {
        let entry = serde_json::json!({
            "event": event_type,
            "timestamp": Utc::now().to_rfc3339(),
            "data": data,
        });
        self.append_jsonl(&entry);
    }

    /// Log a shadow candidate (whether or not it became a position).
    pub fn log_candidate(&self, candidate: &ShadowCandidate) {
        let entry = serde_json::json!({
            "event": "candidate",
            "timestamp": Utc::now().to_rfc3339(),
            "candidate": candidate,
        });
        self.append_jsonl(&entry);
    }

    fn append_jsonl(&self, value: &serde_json::Value) {
        if let Ok(line) = serde_json::to_string(value) {
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.jsonl_path)
            {
                let _ = writeln!(f, "{}", line);
            }
        }
    }

    fn age_secs(opened_at: &str) -> u64 {
        if let Ok(dt) = DateTime::parse_from_rfc3339(opened_at) {
            let age = Utc::now().signed_duration_since(dt.with_timezone(&Utc));
            age.num_seconds().max(0) as u64
        } else {
            0
        }
    }
}

// ─── Dashboard types for shadow ──────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ShadowSummary {
    pub open_count: u32,
    pub total_opened: u64,
    pub total_resolved: u64,
    pub wins: u32,
    pub losses: u32,
    pub win_rate: f64,
    pub settlement_pnl: f64,
    pub best_exit_strategy: String,
    pub exit_strategy_pnl: HashMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ShadowOpenPosition {
    pub ticker: String,
    pub side: String,
    pub category: String,
    pub entry_cents: i64,
    pub current_cents: i64,
    pub pnl: f64,
    pub pnl_pct: f64,
    pub edge: f64,
    pub blocked_by: String,
    pub is_also_live: bool,
    pub exit_crossings_count: u32,
    pub stat_model: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ShadowResolvedPosition {
    pub ticker: String,
    pub side: String,
    pub category: String,
    pub entry_cents: i64,
    pub pnl: f64,
    pub is_win: bool,
    pub was_also_live: bool,
    pub blocked_by: String,
    pub exit_crossings: Vec<String>,
    pub closed_at: String,
}

// ─── Persistence ─────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
struct SavedShadowState {
    open: Vec<ShadowPosition>,
    resolved: Vec<ShadowPosition>,
    total_opened: u64,
    total_resolved: u64,
}
