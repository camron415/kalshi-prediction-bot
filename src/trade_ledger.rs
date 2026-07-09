//! Trade Ledger — comprehensive lifecycle data store for every position.
//!
//! Records the full journey of each trade: signal generation, entry fill,
//! price movement, exit reason, settlement outcome, and all associated
//! risk metrics. Designed for post-hoc analysis, pattern detection, and
//! performance attribution.
//!
//! Data is stored as a single JSONL (JSON Lines) file — one JSON object
//! per line, append-only, easy to parse with Python/jq. Completed records
//! are also kept in a Vec for in-memory queries during the run.
//!
//! File: `data/trade_ledger.jsonl`

use serde::{Deserialize, Serialize};

use tracing::{info, warn};

const LEDGER_FILE: &str = "data/trade_ledger.jsonl";

/// Minimum interval between price snapshots (seconds).
/// ~45s cycle × 7 ≈ 5 min between snapshots. Keeps JSONL lean.
const SNAPSHOT_INTERVAL_SECS: i64 = 300;

// ═══════════════════════════════════════════════════════════════════
// SCHEMA: one record per trade lifecycle
// ═══════════════════════════════════════════════════════════════════

/// Point-in-time snapshot of price and edge for trajectory analysis.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceSnapshot {
    /// When this snapshot was taken (RFC 3339)
    pub at: String,
    /// Our-side price at snapshot time
    pub price: f64,
    /// Current edge at snapshot time (0.0 if not yet recalculated)
    pub edge: f64,
    /// Unrealized P&L in cents at snapshot time
    pub unrealized_pnl_cents: i64,
}

/// Complete record of a single trade from signal → fill → exit.
/// Every field is optional-ish via defaults so partial records (e.g.
/// we captured entry but bot crashed before exit) are still valid JSONL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradeRecord {
    // ── Identity ─────────────────────────────────────────────
    /// Unique trade ID: "{ticker}_{opened_at_epoch_ms}"
    pub trade_id: String,
    /// Market ticker (e.g. "KXBTCD-26FEB2217-T69499.99")
    pub ticker: String,
    /// Parent event ticker (e.g. "KXBTCD-26FEB2217")
    pub event_ticker: String,
    /// Human-readable question
    pub question: String,
    /// Alpha run tag (e.g. "alpha9")
    pub alpha_run: String,
    /// Market category (e.g. "Crypto", "Weather", "Economics")
    #[serde(default)]
    pub category: String,

    // ── Signal / Entry Intent ────────────────────────────────
    /// Side we took: "yes" or "no"
    pub side: String,
    /// Our probability estimate at signal time
    pub signal_prob: f64,
    /// Market price at signal time (YES side, 0.0–1.0)
    pub signal_market_price: f64,
    /// Signed edge: signal_prob - signal_market_price (positive = YES underpriced)
    pub signal_edge: f64,
    /// Absolute edge
    pub signal_abs_edge: f64,
    /// Confidence from model
    pub signal_confidence: f64,
    /// Z-score at entry
    pub signal_z_score: f64,
    /// R-score at entry
    pub signal_r_score: f64,
    /// Kelly fraction at entry
    pub signal_kelly: f64,
    /// Expected value per dollar at entry
    pub signal_ev: f64,
    /// Composite signal score
    pub signal_score: f64,
    /// Whether stat model was used (vs LLM)
    pub stat_model: bool,
    /// Distance from spot to strike at entry (fraction)
    pub strike_distance: f64,
    /// Model reasoning text
    #[serde(default)]
    pub signal_reasoning: String,

    // ── Fill / Entry Execution ───────────────────────────────
    /// Number of contracts filled
    pub contracts: i32,
    /// Actual entry price per contract (our side cost, dollars)
    pub entry_price: f64,
    /// Total entry cost (contracts × entry_price)
    pub entry_cost: f64,
    /// Entry fees (dollars)
    pub entry_fees: f64,
    /// When the position was opened (RFC 3339)
    pub opened_at: String,
    /// 24h volume at time of entry
    pub volume_24h: u64,
    /// How this order was filled: "ioc", "maker", "ioc_fallback", "post_only_cross_ioc"
    #[serde(default)]
    pub fill_route: String,
    /// Time from order placement to fill (milliseconds). 0 if not measured.
    #[serde(default)]
    pub fill_latency_ms: u64,
    /// Orderbook spread at signal time (yes_ask - yes_bid, cents). 0 if unknown.
    #[serde(default)]
    pub entry_spread_cents: i64,
    /// Best bid on our side at entry time (cents). 0 if unknown.
    #[serde(default)]
    pub entry_bid_cents: i64,
    /// Best ask on our side at entry time (cents). 0 if unknown.
    #[serde(default)]
    pub entry_ask_cents: i64,
    /// Market type: "15min", "hourly", "daily", "weekly", "unknown"
    #[serde(default)]
    pub market_type: String,

    // ── Execution Quality (MAE/MFE) ─────────────────────────
    /// Max Adverse Excursion: largest drawdown from entry in cents (positive = bad)
    #[serde(default)]
    pub mae_cents: i64,
    /// Max Favorable Excursion: largest unrealized profit from entry in cents
    #[serde(default)]
    pub mfe_cents: i64,
    /// Seconds from entry to MAE
    #[serde(default)]
    pub time_to_mae_secs: i64,
    /// Seconds from entry to MFE
    #[serde(default)]
    pub time_to_mfe_secs: i64,
    /// Number of WS price ticks observed during position lifetime
    #[serde(default)]
    pub tick_count: u32,

    // ── Exit Execution Quality ───────────────────────────────
    /// When the exit logic decided to exit (RFC 3339, ms precision)
    #[serde(default)]
    pub exit_signal_at: String,
    /// Time from exit signal → exit fill (milliseconds)
    #[serde(default)]
    pub exit_latency_ms: u64,
    /// Slippage: intended exit price minus actual fill price (cents, positive = worse)
    #[serde(default)]
    pub exit_slippage_cents: i64,
    /// Orderbook spread at exit time (cents)
    #[serde(default)]
    pub exit_spread_cents: i64,
    /// Implementation shortfall: signal price minus actual entry cost (cents, positive = worse)
    #[serde(default)]
    pub implementation_shortfall_cents: i64,

    // ── Price Movement (snapshots updated periodically) ──────
    /// Highest favorable price seen (our side)
    #[serde(default)]
    pub high_water_price: f64,
    /// Lowest favorable price seen (our side)
    #[serde(default)]
    pub low_water_price: f64,
    /// Last recalculated edge before exit (0.0 if never recalculated)
    #[serde(default)]
    pub last_recalc_edge: f64,
    /// Last recalculated probability
    #[serde(default)]
    pub last_recalc_prob: f64,
    /// Max favorable P&L seen during lifetime (cents)
    #[serde(default)]
    pub max_unrealized_pnl_cents: i64,
    /// Max adverse P&L seen during lifetime (cents, negative)
    #[serde(default)]
    pub min_unrealized_pnl_cents: i64,
    /// When the high water price was reached (RFC 3339)
    #[serde(default)]
    pub high_water_at: String,
    /// When the low water price was reached (RFC 3339)
    #[serde(default)]
    pub low_water_at: String,
    /// Periodic price+edge snapshots for trajectory analysis
    #[serde(default)]
    pub price_snapshots: Vec<PriceSnapshot>,

    // ── Exit / Close ─────────────────────────────────────────
    /// Whether the trade is still open
    #[serde(default)]
    pub is_open: bool,
    /// Exit reason category: "settlement", "take_profit", "stop_loss",
    /// "emergency_stop_loss", "trailing_stop", "edge_evaporated",
    /// "max_value", "manual", "reconciled"
    #[serde(default)]
    pub exit_reason: String,
    /// Exit price per contract (our side, dollars). 1.0 for winning settlement, 0.0 for losing.
    #[serde(default)]
    pub exit_price: f64,
    /// Exit fees (dollars)
    #[serde(default)]
    pub exit_fees: f64,
    /// When the position was closed (RFC 3339)
    #[serde(default)]
    pub closed_at: String,
    /// Settlement result: "yes", "no", or "" if not settled
    #[serde(default)]
    pub settlement_result: String,

    // ── P&L ──────────────────────────────────────────────────
    /// Realized P&L (dollars)
    #[serde(default)]
    pub realized_pnl: f64,
    /// P&L as percentage of entry cost
    #[serde(default)]
    pub pnl_pct: f64,
    /// Whether this was a win (pnl > 0)
    #[serde(default)]
    pub is_win: bool,
    /// Hold duration in seconds
    #[serde(default)]
    pub hold_duration_secs: i64,

    // ── Was the model correct? ───────────────────────────────
    /// Did the settlement agree with our directional bet?
    /// true = we bet the right direction, false = wrong, None = not yet settled
    #[serde(default)]
    pub direction_correct: Option<bool>,

    // ── Beta3 Diagnostic Fields ──────────────────────────────
    /// Combined bias at entry (from enrichment)
    #[serde(default)]
    pub entry_combined_bias: f64,
    /// Market regime at entry (Calm/Trending/Volatile/Crisis)
    #[serde(default)]
    pub entry_regime: String,
    /// Cross-asset consensus score at entry (-1.0 to 1.0)
    #[serde(default)]
    pub entry_consensus: f64,
    /// News sentiment score at entry
    #[serde(default)]
    pub entry_news_sentiment: f64,
    /// 4h momentum at entry
    #[serde(default)]
    pub entry_momentum_4h: Option<f64>,
    /// Bias + momentum edge adjustment applied at entry
    #[serde(default)]
    pub bias_edge_adjustment: f64,
    /// Loss diagnosis reasons (comma-separated, set at exit for losing trades)
    #[serde(default)]
    pub loss_diagnosis: String,
}

impl TradeRecord {
    /// Create a new record at entry time, capturing all signal data.
    pub fn from_entry(
        ticker: &str,
        event_ticker: &str,
        question: &str,
        alpha_run: &str,
        side: &str,
        signal_prob: f64,
        signal_market_price: f64,
        signal_edge: f64,
        signal_abs_edge: f64,
        signal_confidence: f64,
        signal_z_score: f64,
        signal_r_score: f64,
        signal_kelly: f64,
        signal_ev: f64,
        signal_score: f64,
        stat_model: bool,
        strike_distance: f64,
        signal_reasoning: &str,
        contracts: i32,
        entry_price: f64,
        entry_fees: f64,
        volume_24h: u64,
    ) -> Self {
        let now = chrono::Utc::now();
        let trade_id = format!("{}_{}", ticker, now.timestamp_millis());
        let entry_cost = contracts as f64 * entry_price;

        Self {
            trade_id,
            ticker: ticker.to_string(),
            event_ticker: event_ticker.to_string(),
            question: question.to_string(),
            alpha_run: alpha_run.to_string(),
            category: crate::event_manager::MarketCategory::from_context(ticker, question).to_string(),
            side: side.to_string(),
            signal_prob,
            signal_market_price,
            signal_edge,
            signal_abs_edge,
            signal_confidence,
            signal_z_score,
            signal_r_score,
            signal_kelly,
            signal_ev,
            signal_score,
            stat_model,
            strike_distance,
            signal_reasoning: signal_reasoning.to_string(),
            contracts,
            entry_price,
            entry_cost,
            entry_fees,
            opened_at: now.to_rfc3339(),
            volume_24h,
            fill_route: String::new(),
            fill_latency_ms: 0,
            entry_spread_cents: 0,
            entry_bid_cents: 0,
            entry_ask_cents: 0,
            market_type: String::new(),
            // Execution quality — updated on each tick
            mae_cents: 0,
            mfe_cents: 0,
            time_to_mae_secs: 0,
            time_to_mfe_secs: 0,
            tick_count: 0,
            // Exit execution — set at close time
            exit_signal_at: String::new(),
            exit_latency_ms: 0,
            exit_slippage_cents: 0,
            exit_spread_cents: 0,
            implementation_shortfall_cents: 0,
            // Movement — will be updated
            high_water_price: entry_price,
            low_water_price: entry_price,
            last_recalc_edge: 0.0,
            last_recalc_prob: 0.0,
            max_unrealized_pnl_cents: 0,
            min_unrealized_pnl_cents: 0,
            high_water_at: now.to_rfc3339(),
            low_water_at: now.to_rfc3339(),
            price_snapshots: vec![PriceSnapshot {
                at: now.to_rfc3339(),
                price: entry_price,
                edge: signal_edge,
                unrealized_pnl_cents: 0,
            }],
            // Exit — not yet
            is_open: true,
            exit_reason: String::new(),
            exit_price: 0.0,
            exit_fees: 0.0,
            closed_at: String::new(),
            settlement_result: String::new(),
            realized_pnl: 0.0,
            pnl_pct: 0.0,
            is_win: false,
            hold_duration_secs: 0,
            direction_correct: None,
            // Beta3 diagnostic — default, stamped after creation
            entry_combined_bias: 0.0,
            entry_regime: String::new(),
            entry_consensus: 0.0,
            entry_news_sentiment: 0.0,
            entry_momentum_4h: None,
            bias_edge_adjustment: 0.0,
            loss_diagnosis: String::new(),
        }
    }

    /// Update price movement tracking. Called periodically with current price data.
    pub fn update_price(&mut self, our_side_price: f64, unrealized_pnl_cents: i64) {
        let now = chrono::Utc::now();
        let now_str = now.to_rfc3339();

        if our_side_price > self.high_water_price {
            self.high_water_price = our_side_price;
            self.high_water_at = now_str.clone();
        }
        if our_side_price < self.low_water_price || self.low_water_price == 0.0 {
            self.low_water_price = our_side_price;
            self.low_water_at = now_str.clone();
        }
        if unrealized_pnl_cents > self.max_unrealized_pnl_cents {
            self.max_unrealized_pnl_cents = unrealized_pnl_cents;
            // Also update MFE (max favorable excursion in per-contract cents)
            let mfe = (our_side_price * 100.0).round() as i64
                - (self.entry_price * 100.0).round() as i64;
            if mfe > self.mfe_cents {
                self.mfe_cents = mfe;
                if let Ok(opened) = chrono::DateTime::parse_from_rfc3339(&self.opened_at) {
                    self.time_to_mfe_secs = now.signed_duration_since(opened).num_seconds();
                }
            }
        }
        if unrealized_pnl_cents < self.min_unrealized_pnl_cents {
            self.min_unrealized_pnl_cents = unrealized_pnl_cents;
            // Also update MAE (max adverse excursion in per-contract cents)
            let mae = (self.entry_price * 100.0).round() as i64
                - (our_side_price * 100.0).round() as i64;
            if mae > self.mae_cents {
                self.mae_cents = mae;
                if let Ok(opened) = chrono::DateTime::parse_from_rfc3339(&self.opened_at) {
                    self.time_to_mae_secs = now.signed_duration_since(opened).num_seconds();
                }
            }
        }

        // Append a snapshot if enough time has elapsed since the last one
        let should_snapshot = match self.price_snapshots.last() {
            None => true, // first snapshot always recorded
            Some(last) => {
                if let Ok(last_time) = chrono::DateTime::parse_from_rfc3339(&last.at) {
                    now.signed_duration_since(last_time).num_seconds() >= SNAPSHOT_INTERVAL_SECS
                } else {
                    true
                }
            }
        };
        if should_snapshot {
            self.price_snapshots.push(PriceSnapshot {
                at: now_str,
                price: our_side_price,
                edge: self.last_recalc_edge,
                unrealized_pnl_cents,
            });
        }
    }

    /// Update edge recalculation data.
    pub fn update_edge(&mut self, new_edge: f64, new_prob: f64) {
        self.last_recalc_edge = new_edge;
        self.last_recalc_prob = new_prob;
    }

    /// Set orderbook state captured at entry time.
    pub fn set_orderbook_at_entry(&mut self, bid_cents: i64, ask_cents: i64) {
        self.entry_bid_cents = bid_cents;
        self.entry_ask_cents = ask_cents;
    }

    /// Set the market type ("15min", "hourly", "daily", "weekly").
    pub fn set_market_type(&mut self, market_type: &str) {
        self.market_type = market_type.to_string();
    }

    /// Record exit execution quality metrics.
    pub fn set_exit_timing(
        &mut self,
        signal_at: &str,
        latency_ms: u64,
        slippage_cents: i64,
        spread_cents: i64,
    ) {
        self.exit_signal_at = signal_at.to_string();
        self.exit_latency_ms = latency_ms;
        self.exit_slippage_cents = slippage_cents;
        self.exit_spread_cents = spread_cents;
    }

    /// Increment the WS price tick counter.
    pub fn increment_tick_count(&mut self) {
        self.tick_count += 1;
    }

    /// Compute and store implementation shortfall (signal price vs fill price).
    pub fn set_implementation_shortfall(&mut self, signal_price_cents: i64) {
        let fill_price_cents = (self.entry_price * 100.0).round() as i64;
        // Positive = paid more than signal suggested (worse execution)
        self.implementation_shortfall_cents = fill_price_cents - signal_price_cents;
    }

    /// Close the record with exit data.
    pub fn close(
        &mut self,
        exit_reason: &str,
        exit_price: f64,
        exit_fees: f64,
        realized_pnl: f64,
        settlement_result: &str,
    ) {
        let now = chrono::Utc::now();
        self.is_open = false;
        self.exit_reason = exit_reason.to_string();
        self.exit_price = exit_price;
        self.exit_fees = exit_fees;
        self.closed_at = now.to_rfc3339();
        self.settlement_result = settlement_result.to_string();
        self.realized_pnl = realized_pnl;
        self.pnl_pct = if self.entry_cost > 0.0 {
            realized_pnl / self.entry_cost * 100.0
        } else {
            0.0
        };
        self.is_win = realized_pnl > 0.0;

        // Calculate hold duration
        if let Ok(opened) = chrono::DateTime::parse_from_rfc3339(&self.opened_at) {
            self.hold_duration_secs = now.signed_duration_since(opened).num_seconds();
        }

        // Determine directional correctness for settlements
        if !settlement_result.is_empty() {
            self.direction_correct = Some(
                (self.side == "yes" && settlement_result == "yes")
                    || (self.side == "no" && settlement_result == "no"),
            );
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// LEDGER MANAGER
// ═══════════════════════════════════════════════════════════════════

/// Manages the trade ledger: in-memory index + append-only JSONL file.
pub struct TradeLedger {
    /// In-memory index of open trades: ticker → TradeRecord
    open_trades: std::collections::HashMap<String, TradeRecord>,
    /// Path to the JSONL file
    file_path: String,
}

impl TradeLedger {
    /// Create a new ledger, loading any existing open trades from the JSONL file.
    pub fn load() -> Self {
        Self::load_from(LEDGER_FILE)
    }

    pub fn load_from(path: &str) -> Self {
        let mut ledger = Self {
            open_trades: std::collections::HashMap::new(),
            file_path: path.to_string(),
        };

        // Read existing JSONL file and rebuild open trades index.
        // IMPORTANT: Process records in order so that close records (is_open=false)
        // properly remove entries added by earlier open records. This prevents
        // "zombie" open trades that were already closed from reappearing after restart.
        if let Ok(contents) = std::fs::read_to_string(path) {
            let mut total = 0u32;
            let mut open = 0u32;
            let mut closed = 0u32;
            for line in contents.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                match serde_json::from_str::<TradeRecord>(line) {
                    Ok(record) => {
                        total += 1;
                        if record.is_open {
                            open += 1;
                            ledger
                                .open_trades
                                .insert(record.ticker.clone(), record);
                        } else {
                            // Close record: remove from open index so we don't
                            // resurrect already-closed trades after a restart.
                            closed += 1;
                            ledger.open_trades.remove(&record.ticker);
                        }
                    }
                    Err(e) => {
                        warn!("[Ledger] Failed to parse line: {} — {}", &line[..line.len().min(80)], e);
                    }
                }
            }
            let final_open = ledger.open_trades.len();
            info!(
                "[Ledger] Loaded {} records ({} open, {} closed, {} still open) from {}",
                total, open, closed, final_open, path,
            );
        } else {
            info!("[Ledger] No existing ledger at {} — starting fresh", path);
        }

        ledger
    }

    /// Record a new entry (trade opened). Appends to JSONL and indexes in memory.
    pub fn record_entry(&mut self, record: TradeRecord) {
        info!(
            "[Ledger] 📥 ENTRY: {} {} x{} @{:.0}¢ | edge={:.1}% Z={:.2} R={:.3} score={:.2}",
            record.side,
            record.ticker,
            record.contracts,
            record.entry_price * 100.0,
            record.signal_abs_edge * 100.0,
            record.signal_z_score,
            record.signal_r_score,
            record.signal_score,
        );
        self.append_jsonl(&record);
        self.open_trades.insert(record.ticker.clone(), record);
    }

    /// Update price movement data for an open trade.
    pub fn update_price(&mut self, ticker: &str, our_side_price: f64, unrealized_pnl_cents: i64) {
        if let Some(record) = self.open_trades.get_mut(ticker) {
            record.update_price(our_side_price, unrealized_pnl_cents);
        }
    }

    /// Update edge recalculation data for an open trade.
    pub fn update_edge(&mut self, ticker: &str, new_edge: f64, new_prob: f64) {
        if let Some(record) = self.open_trades.get_mut(ticker) {
            record.update_edge(new_edge, new_prob);
        }
    }

    /// Set orderbook bid/ask at entry for an open trade.
    pub fn set_orderbook_at_entry(&mut self, ticker: &str, bid_cents: i64, ask_cents: i64) {
        if let Some(record) = self.open_trades.get_mut(ticker) {
            record.set_orderbook_at_entry(bid_cents, ask_cents);
        }
    }

    /// Set market type for an open trade.
    pub fn set_market_type(&mut self, ticker: &str, market_type: &str) {
        if let Some(record) = self.open_trades.get_mut(ticker) {
            record.set_market_type(market_type);
        }
    }

    /// Record exit execution timing for an open trade (call before record_exit).
    pub fn set_exit_timing(
        &mut self,
        ticker: &str,
        signal_at: &str,
        latency_ms: u64,
        slippage_cents: i64,
        spread_cents: i64,
    ) {
        if let Some(record) = self.open_trades.get_mut(ticker) {
            record.set_exit_timing(signal_at, latency_ms, slippage_cents, spread_cents);
        }
    }

    /// Increment tick count for an open trade (called on each WS price update).
    pub fn increment_tick_count(&mut self, ticker: &str) {
        if let Some(record) = self.open_trades.get_mut(ticker) {
            record.increment_tick_count();
        }
    }

    /// Store implementation shortfall for an open trade.
    pub fn set_implementation_shortfall(&mut self, ticker: &str, signal_price_cents: i64) {
        if let Some(record) = self.open_trades.get_mut(ticker) {
            record.set_implementation_shortfall(signal_price_cents);
        }
    }

    /// Apply WS execution telemetry to an open trade before closing.
    /// Should be called before record_exit() to capture tick-level data.
    pub fn apply_execution_telemetry(
        &mut self,
        ticker: &str,
        exit_signal_at: &str,
        ws_tick_count: u32,
        ws_mae_cents: i64,
        ws_mfe_cents: i64,
    ) {
        if let Some(record) = self.open_trades.get_mut(ticker) {
            if !exit_signal_at.is_empty() {
                record.exit_signal_at = exit_signal_at.to_string();
            }
            // Use WS tick-level MAE/MFE if they exceed the periodic-update values
            if ws_tick_count > record.tick_count {
                record.tick_count = ws_tick_count;
            }
            if ws_mae_cents > record.mae_cents {
                record.mae_cents = ws_mae_cents;
            }
            if ws_mfe_cents > record.mfe_cents {
                record.mfe_cents = ws_mfe_cents;
            }
        }
    }

    /// Close an open trade with exit data. Writes the final record to JSONL
    /// and removes from the open index.
    pub fn record_exit(
        &mut self,
        ticker: &str,
        exit_reason: &str,
        exit_price: f64,
        exit_fees: f64,
        realized_pnl: f64,
        settlement_result: &str,
    ) {
        if let Some(mut record) = self.open_trades.remove(ticker) {
            record.close(exit_reason, exit_price, exit_fees, realized_pnl, settlement_result);
            info!(
                "[Ledger] 📤 EXIT: {} {} | {} | P&L: ${:.2} ({:+.1}%) | held {}s | direction={}",
                record.side,
                record.ticker,
                record.exit_reason,
                record.realized_pnl,
                record.pnl_pct,
                record.hold_duration_secs,
                record.direction_correct.map(|b| if b { "✓" } else { "✗" }).unwrap_or("?"),
            );
            self.append_jsonl(&record);
        } else {
            // Trade wasn't in our open index — this is a duplicate close or
            // a trade that was already handled. Log and skip to avoid creating
            // ghost records with zeroed-out entry data.
            warn!(
                "[Ledger] Exit for {} not in open index — skipping (already closed or never tracked). P&L=${:.2}, reason={}",
                ticker, realized_pnl, exit_reason,
            );
            // Do NOT create a close-only record here. The original close record
            // (from the first record_exit call) already captured the correct data.
            // Writing a second record with empty entry fields corrupts the ledger.
        }
    }

    /// Check if we have an open record for this ticker.
    pub fn has_open(&self, ticker: &str) -> bool {
        self.open_trades.contains_key(ticker)
    }

    /// Get an open record (immutable).
    #[allow(dead_code)]
    pub fn get_open(&self, ticker: &str) -> Option<&TradeRecord> {
        self.open_trades.get(ticker)
    }

    /// Number of open trades in the ledger.
    #[allow(dead_code)]
    pub fn open_count(&self) -> usize {
        self.open_trades.len()
    }

    /// Flush all open trades to JSONL (for graceful shutdown or periodic save).
    /// This overwrites the entire file with all historical records + current open state.
    pub fn flush_open_trades(&self) {
        // We don't rewrite the whole file — just append updated open records
        // The analysis tool will use the LAST record per trade_id
        for record in self.open_trades.values() {
            self.append_jsonl(record);
        }
    }

    /// Append a single record as one JSON line to the JSONL file.
    fn append_jsonl(&self, record: &TradeRecord) {
        match serde_json::to_string(record) {
            Ok(json) => {
                use std::io::Write;
                match std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.file_path)
                {
                    Ok(mut file) => {
                        if let Err(e) = writeln!(file, "{}", json) {
                            eprintln!("[Ledger] Failed to append to {}: {}", self.file_path, e);
                        }
                    }
                    Err(e) => {
                        eprintln!("[Ledger] Failed to open {}: {}", self.file_path, e);
                    }
                }
            }
            Err(e) => {
                eprintln!("[Ledger] Failed to serialize record: {}", e);
            }
        }
    }
}
