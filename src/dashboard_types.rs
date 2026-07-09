//! Shared data types for the dashboard API (server ↔ GUI).
//!
//! These types are serialized as JSON over HTTP / WebSocket. Both the
//! Axum server (inside the bot binary) and the egui GUI client depend
//! on these definitions.

use serde::{Deserialize, Serialize};

// ═══════════════════════════════════════════════════════════════════
// Top-level dashboard snapshot (sent to GUI every tick)
// ═══════════════════════════════════════════════════════════════════

/// Complete snapshot of all data shown on the dashboard.
/// Sent from server → GUI on every refresh (1-5 s).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DashboardData {
    /// Server timestamp (RFC 3339)
    pub last_updated: String,
    /// Current alpha-run tag (e.g. "alpha9")
    pub run_tag: String,
    /// Resolved (closed/settled) positions
    pub resolved: Vec<ResolvedPosition>,
    /// Open positions with live prices
    pub open: Vec<OpenPosition>,
    /// Parked positions (riding to settlement)
    pub parked: Vec<OpenPosition>,
    /// Pending maker orders
    pub pending_orders: Vec<PendingOrderInfo>,
    /// Maker fill-rate stats
    pub fill_stats: FillStatsInfo,
    /// Run & all-time summary
    pub summary: RunSummary,
    /// Per-category performance breakdown (key = category name, e.g. "Crypto", "Weather")
    #[serde(default)]
    pub category_stats: std::collections::HashMap<String, CategoryStats>,
    /// Shadow trading system: open simulated positions
    #[serde(default)]
    pub shadow_open: Vec<ShadowOpenPositionDash>,
    /// Shadow trading system: resolved simulated positions (all, up to 5000)
    #[serde(default)]
    pub shadow_resolved: Vec<ShadowResolvedPositionDash>,
    /// Shadow trading system: aggregate summary
    #[serde(default)]
    pub shadow_summary: Option<ShadowSummaryDash>,
    /// Active bot configuration (filters + exits)
    #[serde(default)]
    pub bot_config: Option<BotConfigDash>,
}

// ═══════════════════════════════════════════════════════════════════
// Bot configuration summary (for dashboard display)
// ═══════════════════════════════════════════════════════════════════

/// Active configuration snapshot displayed on the Live Trades tab.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BotConfigDash {
    // ── General ──
    pub mode: String,           // "Paper Trade" or "LIVE"
    pub bankroll: f64,
    pub fixed_contracts: i32,   // 0 = dynamic sizing
    pub force_side: String,     // "YES", "NO", or "" (both)
    pub max_positions: usize,
    #[serde(default)]
    pub max_positions_weekly: usize,
        #[serde(default)]
    pub max_positions_daily: usize,
    #[serde(default)]
    pub max_positions_hourly: usize,
    #[serde(default)]
    pub max_positions_fifteenmin: usize,
    pub cycle_secs: u64,
    // ── Filters ──
    pub price_filter_low: f64,  // e.g. 0.50
    pub price_filter_high: f64, // e.g. 0.97
    pub max_entry_price: f64,   // e.g. 0.85 or 1.0 (no cap)
    pub dvol_max: f64,          // e.g. 0.60
    pub min_edge: f64,          // e.g. 0.05
    pub min_edge_stat: f64,     // e.g. 0.03
    pub edge_cap_stat: f64,
    pub edge_cap_weather: f64,
    pub edge_cap_llm: f64,
    // ── Exits ──
    pub exits_enabled: bool,
    pub stop_loss_enabled: bool,
    pub stop_loss_pct: f64,
    pub take_profit_enabled: bool,
    pub take_profit_pct: f64,
    pub trailing_enabled: bool,
    pub trailing_activate_pct: f64,
    pub trailing_drop_pct: f64,
    pub edge_evaporation_enabled: bool,
    pub emergency_sl_pct: f64,
    pub settlement_hold_hours: f64,
    pub ioc_exits: bool,
    pub park_min_price: f64,
    pub park_max_hours: f64,
}

// ═══════════════════════════════════════════════════════════════════
// Position types
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ResolvedPosition {
    pub ticker: String,
    pub pnl: f64,
    pub pnl_pct: f64,
    pub fees: f64,
    pub closed_at: String,
    pub is_win: bool,
    /// true if this position belongs to the current alpha run
    pub in_current_run: bool,
    /// Market category (e.g. "Crypto", "Weather", "Economics")
    #[serde(default)]
    pub category: String,
    /// Number of contracts
    #[serde(default)]
    pub qty: f64,
    /// Exit reason: "settlement", "stop_loss", "take_profit", etc.
    #[serde(default)]
    pub exit_reason: String,
    /// When the position was opened
    #[serde(default)]
    pub opened_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenPosition {
    pub ticker: String,
    /// "YES" or "NO"
    pub side: String,
    pub qty: f64,
    /// Entry price in cents
    pub entry_cents: f64,
    /// Current YES price in cents (0 if stale/unknown)
    pub yes_cents: f64,
    /// Current NO price in cents (0 if stale/unknown)
    pub no_cents: f64,
    /// Unrealized P&L in dollars
    pub pnl: f64,
    /// Unrealized P&L as percentage
    pub pnl_pct: f64,
    /// "green", "red", "neutral", "stale", "pending"
    pub status_color: String,
    /// Has live price data
    pub has_live_data: bool,
    /// Market category (e.g. "Crypto", "Weather", "Economics")
    #[serde(default)]
    pub category: String,
    /// When the position was opened (RFC 3339)
    #[serde(default)]
    pub opened_at: String,
    /// When the pending order was placed
    #[serde(default)]
    pub pending_at: String,
    /// When the fill was confirmed
    #[serde(default)]
    pub filled_at: String,
    /// Market type: "daily" or "hourly"
    #[serde(default)]
    pub market_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PendingOrderInfo {
    pub ticker: String,
    pub action: String,
    pub side: String,
    pub price_cents: i64,
    pub total_count: i64,
    pub filled_count: i64,
    pub fill_pct: f64,
    pub age_str: String,
    pub status: String,
    /// When the order was placed (formatted time)
    #[serde(default)]
    pub placed_at: String,
    /// Market type: "daily" or "hourly"
    #[serde(default)]
    pub market_type: String,
}

// ═══════════════════════════════════════════════════════════════════
// Fill-rate stats
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FillStatsInfo {
    pub entry_placed: u64,
    pub entry_filled: u64,
    pub entry_fill_rate_pct: f64,
    pub entry_contracts_filled: u64,
    pub entry_contracts_requested: u64,
    pub entry_contract_fill_rate_pct: f64,
    pub exit_placed: u64,
    pub exit_filled: u64,
    pub exit_fill_rate_pct: f64,
    pub ioc_fallbacks: u64,
    pub ioc_entries: u64,
    pub ioc_spread_rejects: u64,
    pub orders_canceled: u64,
    pub partial_fill_cancels: u64,
    pub reprices: u64,
    pub avg_fill_time: String,
    pub ws_fills: u64,
    pub rest_fills: u64,
    pub maker_rejections: u64,
    pub total_fees: f64,
}

// ═══════════════════════════════════════════════════════════════════
// Summary stats
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RunSummary {
    // Current run stats
    pub run_tag: String,
    pub run_trades: u32,
    pub run_wins: u32,
    pub run_losses: u32,
    pub run_win_rate: f64,
    pub run_pnl: f64,
    // All-run stats
    pub all_trades: u32,
    pub all_wins: u32,
    pub all_losses: u32,
    pub all_win_rate: f64,
    pub all_pnl: f64,
    // Portfolio
    pub open_cost: f64,
    pub open_count: usize,
    pub unrealized_pnl: f64,
    pub has_unrealized: bool,
    pub total_fees: f64,
    pub all_time_pnl: f64,
    pub daily_pnl: f64,
    pub trading_date: String,
    /// Live portfolio value from Kalshi: cash balance + open position market value (dollars)
    #[serde(default)]
    pub portfolio_value: f64,
}

// ═══════════════════════════════════════════════════════════════════
// Per-category performance stats
// ═══════════════════════════════════════════════════════════════════

/// Performance stats for a single market category (e.g. Crypto, Weather)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CategoryStats {
    /// Category name
    pub category: String,
    /// Total resolved trades
    pub trades: u32,
    /// Wins
    pub wins: u32,
    /// Losses
    pub losses: u32,
    /// Win rate (0.0–1.0)
    pub win_rate: f64,
    /// Total realized P&L
    pub pnl: f64,
    /// Average P&L per trade
    pub avg_pnl: f64,
    /// Total fees paid
    pub fees: f64,
    /// Number of currently open positions
    pub open_count: u32,
    /// Unrealized P&L on open positions
    pub unrealized_pnl: f64,
}

// ═══════════════════════════════════════════════════════════════════
// Alpha run history (for the History tab)
// ═══════════════════════════════════════════════════════════════════

/// Category stats within a historical alpha run
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HistoryCategoryStats {
    pub trades: u32,
    pub wins: u32,
    pub losses: u32,
    pub pnl: f64,
    pub win_rate: f64,
}

/// Summary of a single completed alpha run
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AlphaRunSummary {
    pub run_tag: String,
    pub label: String,
    pub start_date: String,
    pub end_date: String,
    pub trades: u32,
    pub wins: u32,
    pub losses: u32,
    pub win_rate: f64,
    pub pnl: f64,
    pub fees: f64,
    pub avg_pnl: f64,
    pub avg_win: f64,
    pub avg_loss: f64,
    pub fill_rate: f64,
    pub entry_orders_placed: u32,
    pub entry_orders_filled: u32,
    pub notes: String,
    pub categories: std::collections::HashMap<String, HistoryCategoryStats>,
}

/// Top-level history container
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AlphaHistory {
    pub runs: Vec<AlphaRunSummary>,
}

// ═══════════════════════════════════════════════════════════════════
// Commands (GUI → server)
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardCommand {
    pub command: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandResponse {
    pub success: bool,
    pub message: String,
}

// ═══════════════════════════════════════════════════════════════════
// Shadow trading system types (for A/B testing filters & exits)
// ═══════════════════════════════════════════════════════════════════

/// Shadow open position for dashboard display.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ShadowOpenPositionDash {
    pub ticker: String,
    pub side: String,
    pub category: String,
    pub entry_cents: i64,
    pub current_cents: i64,
    pub pnl: f64,
    pub pnl_pct: f64,
    pub edge: f64,
    /// Which filter blocked the live version (empty = also live)
    pub blocked_by: String,
    /// true if this shadow position is also a real live trade
    pub is_also_live: bool,
    /// Number of exit thresholds crossed so far
    pub exit_crossings_count: u32,
    pub stat_model: bool,
}

/// Shadow resolved position for dashboard display.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ShadowResolvedPositionDash {
    pub ticker: String,
    pub side: String,
    pub category: String,
    pub entry_cents: i64,
    pub pnl: f64,
    pub is_win: bool,
    pub was_also_live: bool,
    pub blocked_by: String,
    /// Summary of exit crossings (e.g. "SL_15@42¢=$-0.08")
    pub exit_crossings: Vec<String>,
    pub closed_at: String,
}

/// Shadow system aggregate summary for dashboard.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ShadowSummaryDash {
    pub open_count: u32,
    pub total_opened: u64,
    pub total_resolved: u64,
    pub wins: u32,
    pub losses: u32,
    pub win_rate: f64,
    pub settlement_pnl: f64,
    /// Best-performing exit strategy so far
    pub best_exit_strategy: String,
    /// P&L by exit strategy name
    pub exit_strategy_pnl: std::collections::HashMap<String, f64>,
}
