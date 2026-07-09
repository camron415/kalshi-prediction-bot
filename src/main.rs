//! Kalshi Predictive Trading Bot
//!
//! AI-powered prediction market trading bot using:
//! - xAI (Grok) for probability estimation
//! - NewsAPI for real-time context
//! - Event-based market grouping for smart analysis
//! - Statistical risk metrics (R-score, Z-score, Kelly criterion)
//! - Full audit trail with CSV logging

mod kalshi;
mod predictor;
mod position_tracker;
mod position_manager;
mod circuit_breaker;
mod config;
mod event_manager;
mod risk_metrics;
mod decision_engine;
mod audit;
mod ws_monitor;
mod order_manager;
mod market_data;
mod trade_ledger;
mod weather;
pub mod dashboard_types;
mod api_server;
mod shadow_tracker;
mod log_buffer;

use chrono::{Datelike, Timelike};
use anyhow::Result;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;
use time::{Date, Duration as TimeDuration, OffsetDateTime};
use tokio::sync::RwLock;
use tracing::{debug, error, info, warn};

use crate::audit::AuditTrail;
use crate::circuit_breaker::{CircuitBreaker, RegimeDetector, AdaptiveFloor, MarketRegime, DynamicConfig, TradeOutcome};
use crate::decision_engine::{DecisionEngine, NewsProvider, TradeSide};
use crate::kalshi::{KalshiApiClient, KalshiConfig};
use crate::order_manager::OrderManager;
use crate::position_manager::{ExitConfig, ExitReason, PositionManager};
use crate::position_tracker::PositionTracker;
use crate::predictor::{LlmBackend, Predictor};
use crate::risk_metrics::{PortfolioRisk, RiskConfig};
use crate::ws_monitor::{WsMonitor, PositionSnapshot};

/// Extract the parent event from a ticker by stripping the last `-SUFFIX`.
/// E.g. "KXBTCD-26FEB1417-T70249.99" → "KXBTCD-26FEB1417"
fn extract_event_from_ticker(ticker: &str) -> String {
    match ticker.rfind('-') {
        Some(pos) if pos > 0 => ticker[..pos].to_string(),
        _ => ticker.to_string(),
    }
}

// ---- NewsAPI Provider ------------------------------------------------

struct NewsApiProvider {
    cache: RwLock<HashMap<String, (String, OffsetDateTime)>>,
    calls_today: AtomicU32,
    last_reset: RwLock<Date>,
    api_key: String,
}

impl NewsApiProvider {
    fn new() -> Self {
        Self {
            cache: RwLock::new(HashMap::new()),
            calls_today: AtomicU32::new(0),
            last_reset: RwLock::new(OffsetDateTime::now_utc().date()),
            api_key: std::env::var("NEWSAPI_KEY")
                .unwrap_or_else(|_| String::new()),
        }
    }

    /// Extract all cached headline lines for regime sentiment analysis
    async fn cached_headlines(&self) -> Vec<String> {
        let cache = self.cache.read().await;
        let now = OffsetDateTime::now_utc();
        let mut out = Vec::new();
        for (_ticker, (ctx, expiry)) in cache.iter() {
            if *expiry > now {
                for line in ctx.lines() {
                    let line = line.trim();
                    if line.starts_with("- ") {
                        // Extract just the title part (before ": description")
                        let title = &line[2..];
                        if let Some(colon_pos) = title.find(": ") {
                            out.push(title[..colon_pos].to_string());
                        } else {
                            out.push(title.to_string());
                        }
                    }
                }
            }
        }
        out
    }
}

#[async_trait::async_trait]
impl NewsProvider for NewsApiProvider {
    async fn get_context(&self, ticker: &str, question: &str) -> String {
        if self.api_key.is_empty() {
            return String::new();
        }

        // Reset daily counter if needed
        let today = OffsetDateTime::now_utc().date();
        {
            let mut last_reset = self.last_reset.write().await;
            if *last_reset != today {
                self.calls_today.store(0, Ordering::Relaxed);
                *last_reset = today;
            }
        }
        if self.calls_today.load(Ordering::Relaxed) >= 90 {
            return String::new();
        }

        // Check cache
        {
            let cache = self.cache.read().await;
            if let Some((ctx, expiry)) = cache.get(ticker) {
                if *expiry > OffsetDateTime::now_utc() {
                    return ctx.clone();
                }
            }
        }

        // Fetch from NewsAPI
        self.calls_today.fetch_add(1, Ordering::Relaxed);
        let keywords = if !question.is_empty() { question } else { ticker };
        let url = format!(
            "https://newsapi.org/v2/everything?q={}&pageSize=5&sortBy=publishedAt&apiKey={}",
            urlencoding::encode(keywords),
            self.api_key
        );

        let ctx = match reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
            .get(&url)
            .send()
            .await
        {
            Ok(resp) => match resp.json::<serde_json::Value>().await {
                Ok(json) => {
                    let mut context = String::new();
                    if let Some(articles) = json["articles"].as_array() {
                        for article in articles {
                            if let Some(title) = article["title"].as_str() {
                                context.push_str("- ");
                                context.push_str(title);
                            }
                            if let Some(desc) = article["description"].as_str() {
                                context.push_str(": ");
                                context.push_str(desc);
                            }
                            context.push('\n');
                        }
                    }
                    context
                }
                Err(_) => String::new(),
            },
            Err(_) => String::new(),
        };

        // Cache for 1 hour
        let expiry = OffsetDateTime::now_utc() + TimeDuration::seconds(3600);
        let mut cache = self.cache.write().await;
        cache.insert(ticker.to_string(), (ctx.clone(), expiry));

        ctx
    }
}

// ---- Live Scoreboard ------------------------------------------------

/// Build a rich scoreboard that includes real-time price data from the WebSocket.
fn build_live_scoreboard(
    tracker: &PositionTracker,
    live_prices: &std::collections::HashMap<String, ws_monitor::LivePrice>,
    pending_orders: &[order_manager::PendingOrder],
    fill_stats: &order_manager::FillRateStats,
) -> String {
    let mut lines = Vec::new();
    let current_run = &tracker.alpha_run;
    let run_label = if current_run.is_empty() { "all".to_string() } else { current_run.clone() };

    lines.push("╔══════════════════════════════════════════════════════════════════════════════════════════════╗".to_string());
    lines.push(format!("║                    📊 MAKER MODE P&L REPORT  [run: {:<20}]                          ║", run_label));
    lines.push("╠══════════════════════════════════════════════════════════════════════════════════════════════╣".to_string());

    // Resolved positions — sort by closed_at (oldest→newest), fallback to opened_at
    let mut resolved: Vec<&crate::position_tracker::ArbPosition> = tracker.positions_iter()
        .filter(|p| p.status == "resolved" || p.status == "closed")
        .collect();
    resolved.sort_by(|a, b| {
        let a_time = a.closed_at.as_deref().unwrap_or(&a.opened_at);
        let b_time = b.closed_at.as_deref().unwrap_or(&b.opened_at);
        a_time.cmp(b_time)
    });

    // Stats accumulators — ALL resolved (for display) and RUN-filtered (for summary)
    let mut total_realized = 0.0f64;
    let mut wins = 0u32;
    let mut losses = 0u32;
    let mut run_realized = 0.0f64;
    let mut run_wins = 0u32;
    let mut run_losses = 0u32;

    if !resolved.is_empty() {
        lines.push("║ RESOLVED POSITIONS:                                                                          ║".to_string());
        lines.push("║  St Ticker                                       P&L          %     Fees    Closed             ║".to_string());
        lines.push("║  ────────────────────────────────────────────────────────────────────────────────────────────── ║".to_string());
        for pos in &resolved {
            let pnl = pos.realized_pnl.unwrap_or(0.0);
            let cost = pos.total_cost();
            total_realized += pnl;
            let emoji = if pnl >= 0.0 { "✅" } else { "❌" };
            let pnl_pct = if cost > 0.0 { (pnl / cost) * 100.0 } else { 0.0 };
            if pnl >= 0.0 { wins += 1; } else { losses += 1; }

            // Track run-filtered stats
            let in_current_run = current_run.is_empty() || pos.alpha_run == *current_run;
            if in_current_run {
                run_realized += pnl;
                if pnl >= 0.0 { run_wins += 1; } else { run_losses += 1; }
            }

            // Format close time (show date+time, compact)
            let close_str = match &pos.closed_at {
                Some(ts) => {
                    // Parse RFC3339 and format as "Feb18 03:25"
                    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(ts) {
                        dt.format("%b%d %H:%M").to_string()
                    } else {
                        ts[..16].to_string()
                    }
                }
                None => "     --    ".to_string(),
            };

            let run_marker = if !current_run.is_empty() && pos.alpha_run != *current_run { "·" } else { " " };

            lines.push(format!(
                "║ {}{} {:<40} ${:>8.2} ({:>+6.1}%)  ${:.2}  {}  ║",
                run_marker, emoji, truncate_str(&pos.market_id, 40), pnl, pnl_pct, pos.total_fees, close_str,
            ));
        }
        lines.push("║                                                                                              ║".to_string());
    }

    // Open positions with LIVE prices
    let open: Vec<&crate::position_tracker::ArbPosition> = tracker.positions_iter()
        .filter(|p| p.status == "open")
        .collect();

    let mut total_open_cost = 0.0f64;
    let mut total_unrealized = 0.0f64;
    let mut total_fees = 0.0f64;

    if !open.is_empty() {
        lines.push("║ OPEN POSITIONS (live):                                                                       ║".to_string());
        lines.push("║  Ticker                           Pos  Qty    Entry   YES    NO     P&L      %               ║".to_string());
        lines.push("║  ────────────────────────────────────────────────────────────────────────────────────────────── ║".to_string());

        for pos in &open {
            let cost = pos.total_cost();
            total_open_cost += cost;
            total_fees += pos.total_fees;

            let (side, contracts, entry_price) = if pos.kalshi_yes.contracts > pos.kalshi_no.contracts {
                ("YES", pos.kalshi_yes.contracts, pos.kalshi_yes.avg_price)
            } else {
                ("NO", pos.kalshi_no.contracts, pos.kalshi_no.avg_price)
            };

            // Look up live price
            let (yes_str, no_str, pnl_str, pct_str, status_emoji) = if let Some(live) = live_prices.get(&pos.market_id) {
                let current_yes = live.yes_price;
                let current_no = 1.0 - current_yes;
                let age_secs = (chrono::Utc::now() - live.updated_at).num_seconds();
                let stale = age_secs > 120;

                // Calculate unrealized P&L using consistent reference frames
                let unrealized_dollars = if side == "YES" {
                    (current_yes - entry_price) * contracts
                } else {
                    (current_no - entry_price) * contracts
                };

                total_unrealized += unrealized_dollars;

                let pnl_pct = if cost > 0.0 { (unrealized_dollars / cost) * 100.0 } else { 0.0 };

                let emoji = if stale {
                    "⏸"
                } else if unrealized_dollars > 0.01 {
                    "🟢"
                } else if unrealized_dollars < -0.01 {
                    "🔴"
                } else {
                    "⚪"
                };

                (
                    format!("{:>4.0}¢", current_yes * 100.0),
                    format!("{:>4.0}¢", current_no * 100.0),
                    format!("${:>+7.2}", unrealized_dollars),
                    format!("{:>+5.1}%", pnl_pct),
                    emoji.to_string(),
                )
            } else {
                ("  --".to_string(), "  --".to_string(), "    --  ".to_string(), "   -- ".to_string(), "⏳".to_string())
            };

            lines.push(format!(
                "║  {} {:<30}  {:>3} {:>5.0}  {:>4.0}¢  {}  {}  {}  {}                ║",
                status_emoji,
                truncate_str(&pos.market_id, 30),
                side,
                contracts,
                entry_price * 100.0,
                yes_str,
                no_str,
                pnl_str,
                pct_str,
            ));
        }
        lines.push("║                                                                                              ║".to_string());
    }

    // Parked positions (slotted-out, riding to settlement)
    let parked: Vec<&crate::position_tracker::ArbPosition> = tracker.positions_iter()
        .filter(|p| p.status == "parked")
        .collect();

    let mut total_parked_unrealized = 0.0f64;
    if !parked.is_empty() {
        lines.push("╠══════════════════════════════════════════════════════════════════════════════════════════════╣".to_string());
        lines.push("║ PARKED POSITIONS (riding to settlement):                                                     ║".to_string());
        lines.push("║  Ticker                           Pos  Qty    Entry   YES    NO     P&L      %               ║".to_string());
        lines.push("║  ────────────────────────────────────────────────────────────────────────────────────────────── ║".to_string());

        for pos in &parked {
            let cost = pos.total_cost();

            let (side, contracts, entry_price) = if pos.kalshi_yes.contracts > pos.kalshi_no.contracts {
                ("YES", pos.kalshi_yes.contracts, pos.kalshi_yes.avg_price)
            } else {
                ("NO", pos.kalshi_no.contracts, pos.kalshi_no.avg_price)
            };

            let (yes_str, no_str, pnl_str, pct_str, park_emoji) = if let Some(live) = live_prices.get(&pos.market_id) {
                let age_secs = (chrono::Utc::now() - live.updated_at).num_seconds();
                let current_yes = live.yes_price;
                let current_no = 1.0 - current_yes;

                // Detect stale prices (>5 min): market has likely closed.
                // Show expected $1 settlement payout instead of meaningless stale WS price.
                if age_secs > 300 {
                    let expected_payout = 1.0 - entry_price; // $1 payout - entry cost
                    let pnl_pct = if cost > 0.0 { (expected_payout / cost) * 100.0 } else { 0.0 };
                    total_parked_unrealized += expected_payout * contracts;
                    (
                        " settling".to_string(),
                        "".to_string(),
                        format!("${:>+7.2}", expected_payout),
                        format!("{:>+5.1}%", pnl_pct),
                        "🔜",
                    )
                } else {
                    let unrealized_dollars = if side == "YES" {
                        (current_yes - entry_price) * contracts
                    } else {
                        (current_no - entry_price) * contracts
                    };
                    total_parked_unrealized += unrealized_dollars;

                    let pnl_pct = if cost > 0.0 { (unrealized_dollars / cost) * 100.0 } else { 0.0 };

                    (
                        format!("{:>4.0}¢", current_yes * 100.0),
                        format!("{:>4.0}¢", current_no * 100.0),
                        format!("${:>+7.2}", unrealized_dollars),
                        format!("{:>+5.1}%", pnl_pct),
                        "🅿",
                    )
                }
            } else {
                ("  --".to_string(), "  --".to_string(), "    --  ".to_string(), "   -- ".to_string(), "🅿")
            };

            lines.push(format!(
                "║  {} {:<30}  {:>3} {:>5.0}  {:>4.0}¢  {}  {}  {}  {}                ║",
                park_emoji,
                truncate_str(&pos.market_id, 30),
                side,
                contracts,
                entry_price * 100.0,
                yes_str,
                no_str,
                pnl_str,
                pct_str,
            ));
        }
        lines.push("║                                                                                              ║".to_string());
    }
    // Include parked unrealized in total
    total_unrealized += total_parked_unrealized;

    // Also sum fees from closed positions
    for pos in tracker.positions_iter().filter(|p| p.status == "closed" || p.status == "resolved") {
        total_fees += pos.total_fees;
    }

    // Pending maker orders
    let active_pending: Vec<&order_manager::PendingOrder> = pending_orders.iter()
        .filter(|o| !o.is_complete())
        .collect();
    if !active_pending.is_empty() {
        lines.push("╠══════════════════════════════════════════════════════════════════════════════════════════════╣".to_string());
        lines.push("║ PENDING MAKER ORDERS:                                                                        ║".to_string());
        lines.push("║  Ticker                           Act  Side  Price  Qty   Fill  Age   Status                  ║".to_string());
        lines.push("║  ────────────────────────────────────────────────────────────────────────────────────────────── ║".to_string());
        for po in &active_pending {
            let fill_pct = if po.total_count > 0 {
                (po.filled_count as f64 / po.total_count as f64) * 100.0
            } else { 0.0 };
            let age = po.age_secs();
            let age_str = if age >= 60 {
                format!("{}m{:02}s", age / 60, age % 60)
            } else {
                format!("{}s", age)
            };
            lines.push(format!(
                "║  ⏳ {:<30}  {:>3}  {:>3}   {:>3}¢  {:>5}  {:>3.0}%  {:>5}  {}                ║",
                truncate_str(&po.ticker, 30),
                po.action.to_uppercase(),
                po.side.to_uppercase(),
                po.price_cents,
                po.total_count,
                fill_pct,
                age_str,
                po.status,
            ));
        }
        lines.push("║                                                                                              ║".to_string());
    }

    // Fill-rate telemetry
    if fill_stats.entry_orders_placed > 0 || fill_stats.exit_orders_placed > 0 {
        lines.push("╠══════════════════════════════════════════════════════════════════════════════════════════════╣".to_string());
        lines.push("║ FILL-RATE STATS (cumulative):                                                              ║".to_string());
        lines.push(format!(
            "║  Entries: {:>3} placed → {:>3} filled ({:>5.1}%)  | IOC entries: {:>3}  | spread rejects: {:>3}          ║",
            fill_stats.entry_orders_placed, fill_stats.entry_orders_filled,
            fill_stats.entry_fill_rate() * 100.0,
            fill_stats.ioc_entries, fill_stats.ioc_spread_rejects,
        ));
        lines.push(format!(
            "║  Exits:   {:>3} placed → {:>3} filled ({:>5.1}%)  | IOC fallbacks: {:>3}                                 ║",
            fill_stats.exit_orders_placed, fill_stats.exit_orders_filled,
            fill_stats.exit_fill_rate() * 100.0,
            fill_stats.ioc_fallbacks,
        ));
        let avg_fill = fill_stats.avg_fill_time_secs()
            .map(|s| format!("{:.0}s", s))
            .unwrap_or_else(|| "--".to_string());
        lines.push(format!(
            "║  Canceled: {:>3} (partial: {:>3})  | Reprices: {:>3}  | Avg fill time: {:>5}                             ║",
            fill_stats.orders_canceled, fill_stats.partial_fill_cancels,
            fill_stats.reprices, avg_fill,
        ));
        lines.push(format!(
            "║  Fill src: WS {:>3} / REST {:>3}  | Rejections: {:>3}  | Fees: ${:>7.2}                                 ║",
            fill_stats.ws_fills, fill_stats.rest_fills,
            fill_stats.maker_rejections,
            fill_stats.total_fees_dollars(),
        ));
        lines.push("║                                                                                              ║".to_string());
    }

    // Summary — use run-filtered stats when ALPHA_RUN is set
    lines.push("╠══════════════════════════════════════════════════════════════════════════════════════════════╣".to_string());
    let run_total = run_wins + run_losses;
    let run_win_rate = if run_total > 0 { (run_wins as f64 / run_total as f64) * 100.0 } else { 0.0 };
    if !current_run.is_empty() {
        lines.push(format!("║  Run [{:<12}]: {:>3} trades ({} W / {} L, {:.0}% win rate)  P&L: ${:>+8.2}                      ║",
            current_run, run_total, run_wins, run_losses, run_win_rate, run_realized));
    }
    let total = resolved.len() as u32;
    let win_rate = if total > 0 { (wins as f64 / total as f64) * 100.0 } else { 0.0 };
    lines.push(format!("║  All-runs:        {:>3} trades ({} W / {} L, {:.0}% win rate)  P&L: ${:>+8.2}                      ║",
        total, wins, losses, win_rate, total_realized));
    lines.push(format!("║  Open cost:     ${:>10.2}  ({} positions)                                                       ║",
        total_open_cost, open.len()));
    if !live_prices.is_empty() {
        let emoji = if total_unrealized > 0.01 { "🟢" } else if total_unrealized < -0.01 { "🔴" } else { "⚪" };
        lines.push(format!("║  Unrealized:    ${:>+10.2}  {} (live WebSocket data)                                             ║",
            total_unrealized, emoji));
    }
    lines.push(format!("║  Total fees:    ${:>10.2}  (est. Kalshi maker fees)                                             ║", total_fees));
    lines.push(format!("║  All-time P&L:  ${:>+10.2}                                                                      ║", tracker.all_time_pnl()));
    lines.push(format!("║  Daily P&L:     ${:>+10.2}  (today: {})                                                        ║",
        tracker.daily_pnl(), tracker.trading_date()));
    lines.push("╚══════════════════════════════════════════════════════════════════════════════════════════════╝".to_string());

    lines.join("\n")
}

// ── Dashboard Data Builder (for the API server / GUI) ────────────

/// Build a snapshot of the active bot configuration from env vars.
fn build_bot_config() -> dashboard_types::BotConfigDash {
    let env_f64 = |key: &str, default: f64| -> f64 {
        std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
    };
    let env_bool = |key: &str, default: bool| -> bool {
        std::env::var(key).map(|v| v == "1" || v == "true").unwrap_or(default)
    };
    let dry_run = env_bool("DRY_RUN", true);
    let mode = if dry_run { "Paper Trade".to_string() } else { "LIVE".to_string() };
    dashboard_types::BotConfigDash {
        mode,
        bankroll: env_f64("BANKROLL", 10000.0),
        fixed_contracts: std::env::var("FIXED_CONTRACTS")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(0),
        force_side: std::env::var("FORCE_SIDE").unwrap_or_default().to_uppercase(),
        max_positions: std::env::var("MAX_POSITIONS")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(20),
        max_positions_weekly: std::env::var("MAX_POSITIONS_WEEKLY")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(15),        max_positions_daily: std::env::var("MAX_POSITIONS_DAILY")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(30),
        max_positions_fifteenmin: std::env::var("MAX_POSITIONS_FIFTEENMIN")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(0),
        max_positions_hourly: std::env::var("MAX_POSITIONS_HOURLY")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(20),
        cycle_secs: std::env::var("CYCLE_SECS")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(60),
        price_filter_low: env_f64("PRICE_FILTER_LOW", 0.22),
        price_filter_high: env_f64("PRICE_FILTER_HIGH", 0.97),
        max_entry_price: env_f64("MAX_ENTRY_PRICE", 1.0),
        dvol_max: env_f64("DVOL_MAX_ENTRY", 0.60),
        min_edge: env_f64("MIN_EDGE", 0.05),
        min_edge_stat: env_f64("MIN_EDGE_STAT", 0.03),
        edge_cap_stat: env_f64("EDGE_CAP_STAT", 0.40),
        edge_cap_weather: env_f64("EDGE_CAP_WEATHER", 0.25),
        edge_cap_llm: env_f64("EDGE_CAP_LLM", 0.30),
        exits_enabled: env_bool("EXIT_ENABLED", true),
        stop_loss_enabled: env_bool("EXIT_STOP_LOSS_ENABLED", true),
        stop_loss_pct: env_f64("EXIT_STOP_LOSS_PCT", 0.15),
        take_profit_enabled: env_bool("EXIT_TAKE_PROFIT_ENABLED", true),
        take_profit_pct: env_f64("EXIT_TAKE_PROFIT_PCT", 0.18),
        trailing_enabled: env_bool("EXIT_TRAILING_ENABLED", true),
        trailing_activate_pct: env_f64("EXIT_TRAILING_ACTIVATE_PCT", 0.08),
        trailing_drop_pct: env_f64("EXIT_TRAILING_DROP_PCT", 0.10),
        edge_evaporation_enabled: env_bool("EXIT_EDGE_EVAPORATION_ENABLED", false),
        emergency_sl_pct: env_f64("EXIT_EMERGENCY_STOP_LOSS_PCT", 0.25),
        settlement_hold_hours: env_f64("EXIT_SETTLEMENT_HOLD_HOURS", 3.0),
        ioc_exits: env_bool("EXIT_IOC_EXITS", true),
        park_min_price: env_f64("EXIT_PARK_MIN_PRICE", 0.85),
        park_max_hours: env_f64("EXIT_PARK_MAX_HOURS", 6.0),
    }
}

/// Build a `DashboardData` snapshot from the same state used by the
/// text scoreboard.  This is the data the GUI receives via the API.
fn build_dashboard_data(
    tracker: &PositionTracker,
    live_prices: &std::collections::HashMap<String, ws_monitor::LivePrice>,
    pending_orders: &[order_manager::PendingOrder],
    fill_stats: &order_manager::FillRateStats,
    kalshi_balance_cents: i64,
) -> dashboard_types::DashboardData {
    use dashboard_types::*;

    let current_run = &tracker.alpha_run;

    // ── Helper: determine market type from ticker ───────────────
    // Hourly: KXBTC-26MAR0317 (crypto bracket, every few hours)
    // Daily:  KXBTCD (BTC daily), KXETHD (ETH daily), KXSOLD (SOL daily),
    //         KXNASDAQ100U-26MAR03H1600 (H = close time), weather daily high/low
    fn market_type_from_ticker(ticker: &str) -> &'static str {
        classify_market(ticker)
    }

    /// Robust 4-tier market classification based on ticker structure.
    ///
    /// Classification rules:
    ///   - 15-minute markets (ticker contains "15M") → "fifteenmin"
    ///   - Weather (KXHIGH/KXLOW) → "daily"
    ///   - Index/finance with Hxxxx time format (H1000..H1600) → "daily"
    ///   - Crypto settling at hour 17, >1 calendar day away → "weekly"
    ///   - Crypto settling at hour 17, today or tomorrow → "daily"
    ///   - Crypto settling at any other hour → "hourly"
    ///   - Unknown/fallback → "daily"
    fn classify_market(ticker: &str) -> &'static str {
        // 15-minute markets: KXBTC15M, KXETH15M, KXSOL15M, etc.
        if ticker.contains("15M") {
            return "fifteenmin";
        }
        // Weather → always daily
        if ticker.starts_with("KXHIGH") || ticker.starts_with("KXLOW") {
            return "daily";
        }

        let parts: Vec<&str> = ticker.split('-').collect();
        if parts.len() < 2 {
            return "daily";
        }
        let event = parts[1];

        // Index/finance format: YYMMMDDHhhmm  (e.g. 26MAR23H1600)
        // The 'H' followed by exactly 4 digits indicates an index time-of-day market.
        // H1600 = 4pm EST daily close for index/finance markets -> daily.
        // Other hours (H1000, H1100, H1200, H1300) -> hourly.
        if let Some(h_pos) = event.rfind('H') {
            let after_h = &event[h_pos + 1..];
            if after_h.len() == 4 && after_h.chars().all(|c| c.is_ascii_digit()) {
                if after_h == "1600" {
                    return "daily";
                }
                return "hourly";
            }
        }

        // Crypto format: YYMMMDDHR  (e.g. 26MAR2317 = March 23, hour 17)
        // Find month abbreviation and extract day + hour
        let month_names = ["JAN","FEB","MAR","APR","MAY","JUN",
                           "JUL","AUG","SEP","OCT","NOV","DEC"];
        let mut month_pos: Option<usize> = None;
        for name in &month_names {
            if let Some(p) = event.find(name) {
                month_pos = Some(p);
                break;
            }
        }
        if let Some(mp) = month_pos {
            let after_month = &event[mp + 3..]; // e.g. "2317" or "2717"
            if after_month.len() >= 4 {
                if let (Ok(settle_day), Ok(settle_hour)) = (
                    after_month[..2].parse::<u32>(),
                    after_month[2..4].parse::<u32>(),
                ) {
                    if settle_hour == 17 {
                        // Crypto daily close — but is it actually weekly?
                        let now = chrono::Utc::now();
                        let current_day = now.day();
                        let days_away = if settle_day >= current_day {
                            settle_day - current_day
                        } else {
                            // Month wrap: settle in next month
                            settle_day + 31 - current_day
                        };
                        if days_away > 1 {
                            return "weekly";
                        }
                        return "daily";
                    }
                    // Non-17 hour → hourly crypto
                    return "hourly";
                }
            }
        }

        "daily" // fallback
    }

    fn format_time_short(ts: &str) -> String {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(ts) {
            dt.format("%H:%M").to_string()
        } else if ts.len() >= 16 {
            ts[11..16].to_string()
        } else {
            ts.to_string()
        }
    }

    // ── Resolved positions ──────────────────────────────────────
    let mut resolved_src: Vec<&crate::position_tracker::ArbPosition> = tracker
        .positions_iter()
        .filter(|p| p.status == "resolved" || p.status == "closed")
        .collect();
    resolved_src.sort_by(|a, b| {
        let a_t = a.closed_at.as_deref().unwrap_or(&a.opened_at);
        let b_t = b.closed_at.as_deref().unwrap_or(&b.opened_at);
        a_t.cmp(b_t)
    });

    let mut all_wins = 0u32;
    let mut all_losses = 0u32;
    let mut all_realized = 0.0f64;
    let mut run_wins = 0u32;
    let mut run_losses = 0u32;
    let mut run_realized = 0.0f64;

    let resolved: Vec<ResolvedPosition> = resolved_src
        .iter()
        .map(|pos| {
            let pnl = pos.realized_pnl.unwrap_or(0.0);
            let cost = pos.total_cost();
            let pnl_pct = if cost > 0.0 { (pnl / cost) * 100.0 } else { 0.0 };
            let is_win = pnl >= 0.0;
            let in_current_run = current_run.is_empty() || pos.alpha_run == *current_run;

            all_realized += pnl;
            if is_win { all_wins += 1; } else { all_losses += 1; }
            if in_current_run {
                run_realized += pnl;
                if is_win { run_wins += 1; } else { run_losses += 1; }
            }

            let closed_at = match &pos.closed_at {
                Some(ts) => {
                    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(ts) {
                        dt.format("%b%d %H:%M").to_string()
                    } else {
                        ts[..ts.len().min(16)].to_string()
                    }
                }
                None => "--".to_string(),
            };

            let contracts = if pos.kalshi_yes.contracts > pos.kalshi_no.contracts {
                pos.kalshi_yes.contracts
            } else {
                pos.kalshi_no.contracts
            };

            ResolvedPosition {
                ticker: pos.market_id.clone(),
                pnl,
                pnl_pct,
                fees: pos.total_fees,
                closed_at,
                is_win,
                in_current_run,
                category: if pos.category.is_empty() {
                    crate::event_manager::MarketCategory::from_context(&pos.market_id, &pos.description).to_string()
                } else {
                    pos.category.clone()
                },
                qty: contracts,
                exit_reason: if pos.exit_reason.is_empty() { "settlement".to_string() } else { pos.exit_reason.clone() },
                opened_at: format_time_short(&pos.opened_at),
            }
        })
        .collect();

    // ── Open positions ──────────────────────────────────────────
    let mut total_open_cost = 0.0f64;
    let mut total_unrealized = 0.0f64;
    let mut total_fees = 0.0f64;

    let open_src: Vec<&crate::position_tracker::ArbPosition> = tracker
        .active_positions_iter()
        .filter(|p| p.status == "open")
        .collect();

    let open: Vec<OpenPosition> = open_src
        .iter()
        .map(|pos| {
            let cost = pos.total_cost();
            total_open_cost += cost;
            total_fees += pos.total_fees;

            let (side, contracts, entry_price) = if pos.kalshi_yes.contracts > pos.kalshi_no.contracts {
                ("YES", pos.kalshi_yes.contracts, pos.kalshi_yes.avg_price)
            } else {
                ("NO", pos.kalshi_no.contracts, pos.kalshi_no.avg_price)
            };

            // Only use live price if it's a real value (not 0¢ or 100¢ from an empty book).
            // A zero-price cache entry makes every YES position look like −100% loss.
            let usable_live = live_prices.get(&pos.market_id)
                .filter(|lp| lp.yes_price > 0.0 && lp.yes_price < 1.0);

            if let Some(live) = usable_live {
                let current_yes = live.yes_price;
                let current_no = 1.0 - current_yes;
                let age_secs = (chrono::Utc::now() - live.updated_at).num_seconds();
                let stale = age_secs > 120;

                let unrealized = if side == "YES" {
                    (current_yes - entry_price) * contracts
                } else {
                    (current_no - entry_price) * contracts
                };
                total_unrealized += unrealized;

                let pnl_pct = if cost > 0.0 { (unrealized / cost) * 100.0 } else { 0.0 };

                let status_color = if stale {
                    "stale"
                } else if unrealized > 0.01 {
                    "green"
                } else if unrealized < -0.01 {
                    "red"
                } else {
                    "neutral"
                };

                OpenPosition {
                    ticker: pos.market_id.clone(),
                    side: side.to_string(),
                    qty: contracts,
                    entry_cents: (entry_price * 100.0).round(),
                    yes_cents: (current_yes * 100.0).round(),
                    no_cents: (current_no * 100.0).round(),
                    pnl: unrealized,
                    pnl_pct,
                    status_color: status_color.to_string(),
                    has_live_data: true,
                    category: if pos.category.is_empty() {
                        crate::event_manager::MarketCategory::from_context(&pos.market_id, &pos.description).to_string()
                    } else {
                        pos.category.clone()
                    },
                    opened_at: format_time_short(&pos.opened_at),
                    pending_at: pos.pending_at.as_deref().map(format_time_short).unwrap_or_default(),
                    filled_at: pos.filled_at.as_deref().map(format_time_short).unwrap_or_default(),
                    market_type: market_type_from_ticker(&pos.market_id).to_string(),
                }
            } else {
                OpenPosition {
                    ticker: pos.market_id.clone(),
                    side: side.to_string(),
                    qty: contracts,
                    entry_cents: (entry_price * 100.0).round(),
                    status_color: "pending".to_string(),
                    category: if pos.category.is_empty() {
                        crate::event_manager::MarketCategory::from_context(&pos.market_id, &pos.description).to_string()
                    } else {
                        pos.category.clone()
                    },
                    opened_at: format_time_short(&pos.opened_at),
                    pending_at: pos.pending_at.as_deref().map(format_time_short).unwrap_or_default(),
                    filled_at: pos.filled_at.as_deref().map(format_time_short).unwrap_or_default(),
                    market_type: market_type_from_ticker(&pos.market_id).to_string(),
                    ..Default::default()
                }
            }
        })
        .collect();

    // ── Parked positions ────────────────────────────────────────
    let parked: Vec<OpenPosition> = tracker
        .active_positions_iter()
        .filter(|p| p.status == "parked")
        .map(|pos| {
            let cost = pos.total_cost();
            let (side, contracts, entry_price) = if pos.kalshi_yes.contracts > pos.kalshi_no.contracts {
                ("YES", pos.kalshi_yes.contracts, pos.kalshi_yes.avg_price)
            } else {
                ("NO", pos.kalshi_no.contracts, pos.kalshi_no.avg_price)
            };

            let usable_live = live_prices.get(&pos.market_id)
                .filter(|lp| lp.yes_price > 0.0 && lp.yes_price < 1.0);

            if let Some(live) = usable_live {
                let current_yes = live.yes_price;
                let current_no = 1.0 - current_yes;
                let unrealized = if side == "YES" {
                    (current_yes - entry_price) * contracts
                } else {
                    (current_no - entry_price) * contracts
                };
                let pnl_pct = if cost > 0.0 { (unrealized / cost) * 100.0 } else { 0.0 };
                total_unrealized += unrealized;

                OpenPosition {
                    ticker: pos.market_id.clone(),
                    side: side.to_string(),
                    qty: contracts,
                    entry_cents: (entry_price * 100.0).round(),
                    yes_cents: (current_yes * 100.0).round(),
                    no_cents: (current_no * 100.0).round(),
                    pnl: unrealized,
                    pnl_pct,
                    status_color: "neutral".to_string(),
                    has_live_data: true,
                    category: if pos.category.is_empty() {
                        crate::event_manager::MarketCategory::from_context(&pos.market_id, &pos.description).to_string()
                    } else {
                        pos.category.clone()
                    },
                    opened_at: format_time_short(&pos.opened_at),
                    pending_at: pos.pending_at.as_deref().map(format_time_short).unwrap_or_default(),
                    filled_at: pos.filled_at.as_deref().map(format_time_short).unwrap_or_default(),
                    market_type: market_type_from_ticker(&pos.market_id).to_string(),
                }
            } else {
                OpenPosition {
                    ticker: pos.market_id.clone(),
                    side: side.to_string(),
                    qty: contracts,
                    entry_cents: (entry_price * 100.0).round(),
                    category: if pos.category.is_empty() {
                        crate::event_manager::MarketCategory::from_context(&pos.market_id, &pos.description).to_string()
                    } else {
                        pos.category.clone()
                    },
                    opened_at: format_time_short(&pos.opened_at),
                    pending_at: pos.pending_at.as_deref().map(format_time_short).unwrap_or_default(),
                    filled_at: pos.filled_at.as_deref().map(format_time_short).unwrap_or_default(),
                    market_type: market_type_from_ticker(&pos.market_id).to_string(),
                    ..Default::default()
                }
            }
        })
        .collect();

    // ── Pending orders ──────────────────────────────────────────
    let pending_info: Vec<PendingOrderInfo> = pending_orders
        .iter()
        .filter(|o| !o.is_complete())
        .map(|po| {
            let fill_pct = if po.total_count > 0 {
                (po.filled_count as f64 / po.total_count as f64) * 100.0
            } else {
                0.0
            };
            let age = po.age_secs();
            let age_str = if age >= 60 {
                format!("{}m{:02}s", age / 60, age % 60)
            } else {
                format!("{}s", age)
            };
            PendingOrderInfo {
                ticker: po.ticker.clone(),
                action: po.action.clone(),
                side: po.side.clone(),
                price_cents: po.price_cents,
                total_count: po.total_count,
                filled_count: po.filled_count,
                fill_pct,
                age_str,
                status: po.status.clone(),
                placed_at: {
                    // Convert epoch secs to HH:MM
                    let secs = po.placed_at;
                    if secs > 0 {
                        let dt = chrono::DateTime::from_timestamp(secs as i64, 0)
                            .unwrap_or_default();
                        dt.format("%H:%M").to_string()
                    } else {
                        String::new()
                    }
                },
                market_type: market_type_from_ticker(&po.ticker).to_string(),
            }
        })
        .collect();

    // ── Fill stats ──────────────────────────────────────────────
    let avg_fill = fill_stats
        .avg_fill_time_secs()
        .map(|s| format!("{:.0}s", s))
        .unwrap_or_else(|| "--".to_string());

    let fill_info = FillStatsInfo {
        entry_placed: fill_stats.entry_orders_placed,
        entry_filled: fill_stats.entry_orders_filled,
        entry_fill_rate_pct: fill_stats.entry_fill_rate() * 100.0,
        entry_contracts_filled: fill_stats.entry_contracts_filled,
        entry_contracts_requested: fill_stats.entry_contracts_requested,
        entry_contract_fill_rate_pct: fill_stats.entry_contract_fill_rate() * 100.0,
        exit_placed: fill_stats.exit_orders_placed,
        exit_filled: fill_stats.exit_orders_filled,
        exit_fill_rate_pct: fill_stats.exit_fill_rate() * 100.0,
        ioc_fallbacks: fill_stats.ioc_fallbacks,
        ioc_entries: fill_stats.ioc_entries,
        ioc_spread_rejects: fill_stats.ioc_spread_rejects,
        orders_canceled: fill_stats.orders_canceled,
        partial_fill_cancels: fill_stats.partial_fill_cancels,
        reprices: fill_stats.reprices,
        avg_fill_time: avg_fill,
        ws_fills: fill_stats.ws_fills,
        rest_fills: fill_stats.rest_fills,
        maker_rejections: fill_stats.maker_rejections,
        total_fees: fill_stats.total_fees_dollars(),
    };

    // Sum fees from closed positions too
    for pos in tracker.positions_iter().filter(|p| p.status == "closed" || p.status == "resolved") {
        total_fees += pos.total_fees;
    }

    // ── Summary ─────────────────────────────────────────────────
    let all_total = all_wins + all_losses;
    let all_win_rate = if all_total > 0 { (all_wins as f64 / all_total as f64) * 100.0 } else { 0.0 };
    let run_total = run_wins + run_losses;
    let run_win_rate = if run_total > 0 { (run_wins as f64 / run_total as f64) * 100.0 } else { 0.0 };

    let summary = RunSummary {
        run_tag: current_run.clone(),
        run_trades: run_total,
        run_wins,
        run_losses,
        run_win_rate,
        run_pnl: run_realized,
        all_trades: all_total,
        all_wins,
        all_losses,
        all_win_rate,
        all_pnl: all_realized,
        open_cost: total_open_cost,
        open_count: open.len(),
        unrealized_pnl: total_unrealized,
        has_unrealized: !live_prices.is_empty(),
        total_fees,
        all_time_pnl: tracker.all_time_pnl(),
        daily_pnl: tracker.daily_pnl(),
        trading_date: tracker.trading_date().to_string(),
        portfolio_value: {
            // Cash balance from Kalshi (dollars) + market value of open+parked positions
            let cash_dollars = kalshi_balance_cents as f64 / 100.0;
            // Open position market value: for each position, value = qty * current_price_on_our_side
            let mut position_value = 0.0;
            for pos in tracker.active_positions_iter().filter(|p| p.status == "open" || p.status == "parked" || p.status == "exiting") {
                let dom = if pos.kalshi_yes.contracts > 0.0 && pos.kalshi_yes.contracts >= pos.kalshi_no.contracts {
                    Some(("yes", pos.kalshi_yes.contracts))
                } else if pos.kalshi_no.contracts > 0.0 {
                    Some(("no", pos.kalshi_no.contracts))
                } else {
                    None
                };
                if let Some((side, contracts)) = dom {
                    if let Some(lp) = live_prices.get(&pos.market_id) {
                        let current = if side == "yes" { lp.yes_price } else { 1.0 - lp.yes_price };
                        position_value += contracts * current;
                    } else {
                        // No live price: use entry cost as conservative estimate
                        position_value += pos.total_cost();
                    }
                } else {
                    position_value += pos.total_cost();
                }
            }
            if kalshi_balance_cents > 0 {
                cash_dollars + position_value
            } else {
                0.0 // Balance not yet fetched
            }
        },
    };

    // ── Per-category stats ────────────────────────────────────────
    let mut cat_map: std::collections::HashMap<String, CategoryStats> = std::collections::HashMap::new();

    // Accumulate from resolved positions
    for rp in &resolved {
        let cat_key = if rp.category.is_empty() { "Other".to_string() } else { rp.category.clone() };
        let entry = cat_map.entry(cat_key.clone()).or_insert_with(|| CategoryStats {
            category: cat_key,
            ..Default::default()
        });
        entry.trades += 1;
        if rp.is_win { entry.wins += 1; } else { entry.losses += 1; }
        entry.pnl += rp.pnl;
        entry.fees += rp.fees;
    }

    // Accumulate from open positions
    for op in &open {
        let cat_key = if op.category.is_empty() { "Other".to_string() } else { op.category.clone() };
        let entry = cat_map.entry(cat_key.clone()).or_insert_with(|| CategoryStats {
            category: cat_key,
            ..Default::default()
        });
        entry.open_count += 1;
        entry.unrealized_pnl += op.pnl;
    }

    // Compute derived fields
    for stats in cat_map.values_mut() {
        if stats.trades > 0 {
            stats.win_rate = stats.wins as f64 / stats.trades as f64;
            stats.avg_pnl = stats.pnl / stats.trades as f64;
        }
    }

    DashboardData {
        last_updated: chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        run_tag: current_run.clone(),
        resolved,
        open,
        parked,
        pending_orders: pending_info,
        fill_stats: fill_info,
        summary,
        category_stats: cat_map,
        shadow_open: Vec::new(),
        shadow_resolved: Vec::new(),
        shadow_summary: None,
        bot_config: Some(build_bot_config()),
    }
}

/// Helper: truncate a string to max len, append ".." if truncated
/// Re-fetch an order from Kalshi to verify the actual fill price.
/// Returns Some((avg_price_dollars, verified_count, total_fees_cents)) on success.
/// This is the ground-truth for IOC entry prices — the create_order response
/// may report the limit price, not the actual fill price.
async fn verify_fill_from_kalshi(
    kalshi: &crate::kalshi::KalshiApiClient,
    order_id: &str,
    ticker: &str,
    expected_count: i64,
) -> Option<(f64, i64, i64)> {
    match kalshi.get_order(order_id).await {
        Ok(resp) => {
            let cost = resp.order.total_fill_cost();
            let count = resp.order.filled_count();
            let fees = resp.order.total_fees_cents();
            if cost > 0 && count > 0 {
                let avg_price = cost as f64 / (count as f64 * 100.0);
                if count != expected_count {
                    warn!("🔍 [VERIFY] {} fill count mismatch: expected={} kalshi={}", ticker, expected_count, count);
                }
                info!("🔍 [VERIFY] {} confirmed by Kalshi: {:.0}¢ avg × {} contracts (fees={}¢)",
                    ticker, avg_price * 100.0, count, fees);
                Some((avg_price, count, fees))
            } else {
                warn!("⚠ [VERIFY] {} re-fetch inconclusive: cost={} count={}", ticker, cost, count);
                None
            }
        }
        Err(e) => {
            warn!("⚠ [VERIFY] {} failed to re-fetch order {}: {}", ticker, order_id, e);
            None
        }
    }
}

fn truncate_str(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        format!("{}..", &s[..max.saturating_sub(2)])
    }
}

// ── Session State Archiver ───────────────────────────────────────

/// On each startup, archive the current positions.json and scoreboard.txt
/// to data/archive/<timestamp>/ so we can track growth across iterations.
async fn archive_session_state() {
    let timestamp = chrono::Utc::now().format("%Y-%m-%dT%H-%M-%S").to_string();
    let archive_dir = format!("data/archive/{}", timestamp);

    // Only archive if there's something to archive
    let has_positions = std::path::Path::new("data/positions.json").exists();
    let has_scoreboard = std::path::Path::new("data/scoreboard.txt").exists();

    if !has_positions && !has_scoreboard {
        return;
    }

    if let Err(e) = tokio::fs::create_dir_all(&archive_dir).await {
        warn!("[Archive] Failed to create archive dir: {}", e);
        return;
    }

    if has_positions {
        if let Err(e) = tokio::fs::copy(
            "data/positions.json",
            format!("{}/positions.json", archive_dir),
        ).await {
            warn!("[Archive] Failed to archive positions.json: {}", e);
        }
    }

    if has_scoreboard {
        if let Err(e) = tokio::fs::copy(
            "data/scoreboard.txt",
            format!("{}/scoreboard.txt", archive_dir),
        ).await {
            warn!("[Archive] Failed to archive scoreboard.txt: {}", e);
        }
    }

    info!("[Archive] 📁 Session state archived to {}", archive_dir);
}

// ---- Helpers ---------------------------------------------------------

/// Classify a market ticker into one of: "fifteenmin", "hourly", "daily", "weekly".
fn classify_market_type(ticker: &str) -> &'static str {
    if ticker.contains("15M") {
        return "fifteenmin";
    }
    if ticker.starts_with("KXHIGH") || ticker.starts_with("KXLOW") {
        return "daily";
    }
    let parts: Vec<&str> = ticker.split('-').collect();
    if parts.len() < 2 { return "daily"; }
    let event = parts[1];
    if let Some(h_pos) = event.rfind('H') {
        let after_h = &event[h_pos + 1..];
        if after_h.len() == 4 && after_h.chars().all(|c| c.is_ascii_digit()) {
            if after_h == "1600" {
                return "daily";
            }
            return "hourly";
        }
    }
    let months = ["JAN","FEB","MAR","APR","MAY","JUN",
                  "JUL","AUG","SEP","OCT","NOV","DEC"];
    let mut mp: Option<usize> = None;
    for m in &months {
        if let Some(p) = event.find(m) { mp = Some(p); break; }
    }
    if let Some(mpos) = mp {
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

// ---- Main ------------------------------------------------------------

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();

    // Quick --scoreboard mode: print P&L report and exit (no API calls)
    let args: Vec<String> = std::env::args().collect();
    let is_diagnose = args.iter().any(|a| a == "--diagnose" || a == "--calibrate");
    if args.iter().any(|a| a == "--scoreboard" || a == "--pnl" || a == "--report") {
        let tracker = PositionTracker::load();
        println!("\n{}", tracker.pnl_report());
        return Ok(());
    }

    // Set up tracing with an in-memory log buffer for the dashboard terminal tab
    let log_buf = log_buffer::LogBuffer::new(2000);
    {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;

        let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
        let fmt_layer = tracing_subscriber::fmt::layer();
        let buf_layer = log_buffer::BufferLayer::new(log_buf.clone());

        tracing_subscriber::registry()
            .with(env_filter)
            .with(fmt_layer)
            .with(buf_layer)
            .init();
    }

    info!("================================================================");
    info!("  Kalshi Predictive Trading Bot v1.0");
    info!("================================================================");

    // -- Configuration ---------------------------------------------------
    let dry_run = std::env::var("DRY_RUN")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(true);

    // SIMULATE_LLM: skip real LLM calls (cheap test mode). Default false when DRY_RUN,
    // meaning DRY_RUN alone = paper trade with real LLM calls but no orders.
    let simulate_llm = std::env::var("SIMULATE_LLM")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);

    let bankroll: f64 = std::env::var("BANKROLL")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10000.0);

    let cycle_secs: u64 = std::env::var("CYCLE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);

    let risk_preset = std::env::var("RISK_PRESET").unwrap_or_else(|_| "default".to_string());
    let risk_config = match risk_preset.as_str() {
        "conservative" => RiskConfig::conservative(),
        "aggressive" => RiskConfig::aggressive(),
        _ => RiskConfig::default(),
    };

    if dry_run && simulate_llm {
        info!("  Mode:     SIMULATE (fake LLM + no orders, free)");
    } else if dry_run {
        info!("  Mode:     PAPER TRADE (real LLM + no orders, costs API credits)");
    } else {
        warn!("  Mode:     ⚡ LIVE EXECUTION (real LLM + real orders)");
    }
    info!("  Bankroll: ${:.2}", bankroll);
    info!("  Risk:     {} (min_edge={:.0}%, min_R={:.2}, min_Z={:.1})",
        risk_preset, risk_config.min_edge * 100.0, risk_config.min_r_score, risk_config.min_z_score);
    info!("  Cycle:    {}s", cycle_secs);
    info!("================================================================");

    // -- Initialize Components -------------------------------------------
    let kalshi_config = KalshiConfig::from_env()?;
    let circuit_breaker = Arc::new(CircuitBreaker::from_env());

    // ── Regime Detection: track recent trade outcomes ──
    let mut regime_detector = RegimeDetector::new();
    let mut adaptive_floor = AdaptiveFloor::new();

    // ── BETA3: Market Regime Engine + Dynamic Config ──
    let mut market_regime = MarketRegime::new();
    let mut dynamic_config = DynamicConfig::from_regime(&market_regime);

    {
        let cb = Arc::clone(&circuit_breaker);
        tokio::spawn(async move {
            loop {
                cb.check_cooldown().await;
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }

    let kalshi_api = Arc::new(KalshiApiClient::new(
        kalshi_config.clone(),
        Arc::clone(&circuit_breaker),
    ));

    let predictor = Arc::new(Predictor::new(
        LlmBackend::grok_from_env().expect("XAI_API_KEY must be set"),
    ));

    let news_provider = Arc::new(NewsApiProvider::new());
    let position_tracker = Arc::new(RwLock::new(PositionTracker::load()));

    // ── Shadow tracker for A/B testing filters & exits ─────────
    let shadow_tracker = Arc::new(RwLock::new(shadow_tracker::ShadowTracker::load()));
    {
        let st = shadow_tracker.read().await;
        info!("  Shadow:   {} open, {} resolved (filter/exit A/B testing)",
            st.open_count(), st.resolved_count());
    }

    // ── Reset any "exiting" positions back to "open" ───────────
    // On startup, resting sell orders from a previous session are lost
    // (OrderManager starts empty). Any position stuck in "exiting" would
    // never get its stale-cancel reset, so we do it here.
    {
        let mut guard = position_tracker.write().await;
        let exiting: Vec<String> = guard
            .positions_iter()
            .filter(|p| p.status == "exiting")
            .map(|p| p.market_id.clone())
            .collect();
        for ticker in &exiting {
            if let Some(pos) = guard.positions_mut().get_mut(ticker) {
                info!(
                    "[Startup] ♻ Resetting {} from exiting → open (no tracked order from previous session)",
                    ticker,
                );
                pos.status = "open".to_string();
            }
        }
        if !exiting.is_empty() {
            guard.save_async();
        }
    }

    // ── Archive state from previous session ────────────────────
    archive_session_state().await;

    // ── Seed regime detector from recent closed positions ──
    {
        let guard = position_tracker.read().await;
        let closed = guard.closed_positions();
        let recent_pnl: Vec<f64> = closed.iter()
            .filter_map(|p| p.realized_pnl)
            .collect();
        regime_detector.seed_from_history(&recent_pnl);
        adaptive_floor.seed_from_history(&recent_pnl);
    }

    // ── Seed circuit breaker with actual realized PnL from saved state ──
    {
        let guard = position_tracker.read().await;
        let daily_pnl_cents = (guard.daily_pnl() * 100.0) as i64;
        circuit_breaker.seed_daily_pnl(daily_pnl_cents);
    }

    // Print startup P&L report if we have any positions
    {
        let guard = position_tracker.read().await;
        if guard.len() > 0 {
            for line in guard.pnl_report().lines() {
                info!("{}", line);
            }
        }
    }

    let audit = Arc::new(AuditTrail::new("data/audit"));
    let trade_ledger = Arc::new(RwLock::new(trade_ledger::TradeLedger::load()));
    let mut portfolio = PortfolioRisk::new(risk_config.clone(), bankroll);
    let market_data_hub = Arc::new(market_data::MarketDataHub::new());
    // Load calibration history from past trades
    market_data_hub.calibration.load_from_audit("data/audit/signals.csv").await;
    market_data_hub.log_status();
    let engine = DecisionEngine::new(
        Arc::clone(&predictor),
        risk_config,
        bankroll,
        simulate_llm,
        Arc::clone(&market_data_hub),
    );

    let exit_config = ExitConfig::from_env();
    let mut position_mgr = PositionManager::new(exit_config.clone());
    let paper_fill = crate::config::PaperFillConfig::from_env();
    if dry_run && paper_fill.enabled {
        paper_fill.log_summary();
    }

    // ── WebSocket real-time position monitor ───────────────────
    let live_prices = ws_monitor::new_live_price_cache();
    let ws_kalshi_api = if dry_run { None } else { Some(Arc::clone(&kalshi_api)) };
    let ws_monitor = WsMonitor::new(
        kalshi_config.clone(),
        exit_config.clone(),
        Arc::clone(&live_prices),
        ws_kalshi_api,
    );
    let (ws_positions, mut ws_exit_rx, mut ws_fill_rx) = ws_monitor.spawn();
    info!("  WS:       Real-time position monitor spawned (ticker + fill channels)");

    // ── Order Manager for maker orders ─────────────────────────
    let order_manager = Arc::new(RwLock::new(OrderManager::new()));

    // Emergency pause flag — set via dashboard, prevents new entries
    let trading_paused = Arc::new(AtomicBool::new(false));

    // ── Startup: cancel any orphaned resting orders from previous runs ──
    if !dry_run {
        match kalshi_api.get_resting_orders(None).await {
            Ok(resting) if !resting.is_empty() => {
                warn!(
                    "[Startup] Found {} orphaned resting order(s) from a previous run — cancelling",
                    resting.len(),
                );
                let ids: Vec<String> = resting.iter().map(|o| o.order_id.clone()).collect();
                match kalshi_api.batch_cancel_orders(&ids).await {
                    Ok(cancelled) => info!(
                        "[Startup] Cancelled {} orphaned orders",
                        cancelled.len(),
                    ),
                    Err(e) => warn!("[Startup] Failed to cancel orphaned orders: {}", e),
                }
            }
            Ok(_) => info!("[Startup] No orphaned orders found"),
            Err(e) => warn!("[Startup] Could not check for orphaned orders: {}", e),
        }

        // ── Startup: reconcile positions with Kalshi (detect manual exits, offline settlements) ──
        info!("[Startup] Reconciling tracked positions with Kalshi portfolio...");
        let reconciled = crate::position_manager::reconcile_with_kalshi(
            &position_tracker,
            &kalshi_api,
        ).await;
        if !reconciled.is_empty() {
            info!("[Startup] Reconciled {} position(s):", reconciled.len());
            for desc in &reconciled {
                info!("  📋 {}", desc);
            }
        }
    }

    // ── Spawn background scoreboard writer (updates every 5s) ─────
    {
        let sb_tracker = Arc::clone(&position_tracker);
        let sb_prices = Arc::clone(&live_prices);
        let sb_orders = Arc::clone(&order_manager);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(5));
            loop {
                interval.tick().await;
                // Use timeout on lock acquisition to detect contention
                // ⚠ DEADLOCK FIX: Acquire all locks with timeouts, and collect
                // data from each lock scope independently. Never hold one lock
                // while waiting for another — this prevents the transitive
                // blocking chain (maintenance holds order_manager.write →
                // scoreboard holds position_tracker.read + waits for
                // order_manager.read → main loop blocked on position_tracker.write).
                let (pending, stats) = match tokio::time::timeout(
                    Duration::from_secs(5),
                    sb_orders.read(),
                ).await {
                    Ok(mgr) => {
                        let p: Vec<order_manager::PendingOrder> = mgr.pending.values().cloned().collect();
                        let s = mgr.stats.clone();
                        (p, s)
                    }
                    Err(_) => {
                        warn!("[Scoreboard] ⚠ Lock contention: order_manager.read() took >5s, skipping update");
                        continue;
                    }
                };
                let guard = match tokio::time::timeout(
                    Duration::from_secs(10),
                    sb_tracker.read(),
                ).await {
                    Ok(g) => g,
                    Err(_) => {
                        warn!("[Scoreboard] ⚠ Lock contention: position_tracker.read() took >10s, skipping update");
                        continue;
                    }
                };
                let price_snap = match tokio::time::timeout(
                    Duration::from_secs(5),
                    sb_prices.read(),
                ).await {
                    Ok(p) => p,
                    Err(_) => {
                        warn!("[Scoreboard] ⚠ Lock contention: live_prices.read() took >5s, skipping update");
                        continue;
                    }
                };
                let report = build_live_scoreboard(&*guard, &price_snap, &pending, &stats);
                drop(price_snap);
                drop(guard);
                let scoreboard = format!(
                    "Last updated: {} (live)

{}",
                    chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC"),
                    report,
                );
                let _ = std::fs::write("data/scoreboard.txt", &scoreboard);
            }
        });
    }
    info!("  Scoreboard: live updates every 5s → data/scoreboard.txt");

    // ── Spawn API dashboard server (Axum on port 9090) ────────────
    let api_port: u16 = std::env::var("DASHBOARD_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(9090);
    let (dashboard_state, mut cmd_rx) = api_server::spawn_api_server(api_port, log_buf.clone());

    // Background task: update dashboard state in lockstep with the scoreboard
    {
        let ds_tracker = Arc::clone(&position_tracker);
        let ds_prices = Arc::clone(&live_prices);
        let ds_orders = Arc::clone(&order_manager);
        let ds_state = Arc::clone(&dashboard_state);
        let ds_shadow = Arc::clone(&shadow_tracker);
        let ds_kalshi = Arc::clone(&kalshi_api);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            let mut cached_balance_cents: i64 = 0;
            let mut balance_tick: u32 = 0;
            loop {
                interval.tick().await;

                // Refresh Kalshi balance every ~30s (every 15 ticks at 2s interval)
                if balance_tick % 15 == 0 {
                    match ds_kalshi.get_balance().await {
                        Ok(b) => { cached_balance_cents = b; }
                        Err(e) => { debug!("[Dashboard] Balance fetch failed: {}", e); }
                    }
                }
                balance_tick = balance_tick.wrapping_add(1);
                // Use timeout on lock acquisition to detect contention
                // ⚠ DEADLOCK FIX: Same pattern as scoreboard — collect order
                // data first (separate lock scope) to prevent holding
                // position_tracker.read while blocked on order_manager.read.
                let (pending, stats) = match tokio::time::timeout(
                    Duration::from_secs(5),
                    ds_orders.read(),
                ).await {
                    Ok(mgr) => {
                        let p: Vec<order_manager::PendingOrder> =
                            mgr.pending.values().cloned().collect();
                        let s = mgr.stats.clone();
                        (p, s)
                    }
                    Err(_) => {
                        warn!("[Dashboard] ⚠ Lock contention: order_manager.read() took >5s, skipping update");
                        continue;
                    }
                };
                let guard = match tokio::time::timeout(
                    Duration::from_secs(10),
                    ds_tracker.read(),
                ).await {
                    Ok(g) => g,
                    Err(_) => {
                        warn!("[Dashboard] ⚠ Lock contention: position_tracker.read() took >10s, skipping update");
                        continue;
                    }
                };
                let price_snap = match tokio::time::timeout(
                    Duration::from_secs(5),
                    ds_prices.read(),
                ).await {
                    Ok(p) => p,
                    Err(_) => {
                        warn!("[Dashboard] ⚠ Lock contention: live_prices.read() took >5s, skipping update");
                        continue;
                    }
                };
                let mut data = build_dashboard_data(&*guard, &price_snap, &pending, &stats, cached_balance_cents);

                // Populate shadow data in dashboard
                let shadow_read = tokio::time::timeout(
                    Duration::from_secs(5),
                    ds_shadow.read(),
                ).await;
                if let Ok(shadow) = shadow_read {
                    let shadow_open = shadow.build_dashboard_open(&price_snap);
                    let shadow_resolved = shadow.build_dashboard_resolved();
                    let shadow_summary = shadow.build_summary();
                    data.shadow_open = shadow_open.into_iter().map(|s| {
                        dashboard_types::ShadowOpenPositionDash {
                            ticker: s.ticker, side: s.side, category: s.category,
                            entry_cents: s.entry_cents, current_cents: s.current_cents,
                            pnl: s.pnl, pnl_pct: s.pnl_pct, edge: s.edge,
                            blocked_by: s.blocked_by, is_also_live: s.is_also_live,
                            exit_crossings_count: s.exit_crossings_count, stat_model: s.stat_model,
                        }
                    }).collect();
                    data.shadow_resolved = shadow_resolved.into_iter().map(|s| {
                        dashboard_types::ShadowResolvedPositionDash {
                            ticker: s.ticker, side: s.side, category: s.category,
                            entry_cents: s.entry_cents, pnl: s.pnl, is_win: s.is_win,
                            was_also_live: s.was_also_live, blocked_by: s.blocked_by,
                            exit_crossings: s.exit_crossings, closed_at: s.closed_at,
                        }
                    }).collect();
                    data.shadow_summary = Some(dashboard_types::ShadowSummaryDash {
                        open_count: shadow_summary.open_count,
                        total_opened: shadow_summary.total_opened,
                        total_resolved: shadow_summary.total_resolved,
                        wins: shadow_summary.wins,
                        losses: shadow_summary.losses,
                        win_rate: shadow_summary.win_rate,
                        settlement_pnl: shadow_summary.settlement_pnl,
                        best_exit_strategy: shadow_summary.best_exit_strategy,
                        exit_strategy_pnl: shadow_summary.exit_strategy_pnl,
                    });
                } else {
                    debug!("[Dashboard] Shadow tracker read timed out, skipping shadow data this cycle");
                }

                drop(price_snap);
                drop(guard);
                *ds_state.write().await = data;
            }
        });
    }
    info!("  Dashboard: API server on http://0.0.0.0:{}", api_port);

    // Background task: handle commands from the GUI
    {
        let cmd_tracker = Arc::clone(&position_tracker);
        let cmd_kalshi = Arc::clone(&kalshi_api);
        let cmd_orders = Arc::clone(&order_manager);
        let cmd_paused = Arc::clone(&trading_paused);
        tokio::spawn(async move {
            use dashboard_types::CommandResponse;
            while let Some((cmd, resp_tx)) = cmd_rx.recv().await {
                let response = match cmd.command.as_str() {
                    "status" => CommandResponse {
                        success: true,
                        message: {
                            let guard = cmd_tracker.read().await;
                            let open = guard.open_positions().len();
                            let parked = guard.parked_positions().len();
                            format!(
                                "Bot running. {} open, {} parked. All-time P&L: ${:+.2}",
                                open,
                                parked,
                                guard.all_time_pnl()
                            )
                        },
                    },
                    "help" => CommandResponse {
                        success: true,
                        message: "Commands: status, help, list_open, list_resolved, emergency_cancel, pause, resume".to_string(),
                    },
                    "list_open" => CommandResponse {
                        success: true,
                        message: {
                            let guard = cmd_tracker.read().await;
                            let tickers: Vec<String> = guard
                                .open_positions()
                                .iter()
                                .map(|p| p.market_id.clone())
                                .collect();
                            if tickers.is_empty() {
                                "No open positions".to_string()
                            } else {
                                tickers.join(", ")
                            }
                        },
                    },
                    "list_resolved" => CommandResponse {
                        success: true,
                        message: {
                            let guard = cmd_tracker.read().await;
                            let count = guard
                                .positions_iter()
                                .filter(|p| p.status == "resolved" || p.status == "closed")
                                .count();
                            format!("{} resolved positions", count)
                        },
                    },
                    "emergency_cancel" => {
                        info!("[Dashboard] 🚨 EMERGENCY CANCEL triggered from dashboard!");
                        cmd_paused.store(true, Ordering::SeqCst);
                        // Cancel all resting orders on Kalshi
                        let mut cancelled = 0usize;
                        let mut failed = 0usize;
                        match cmd_kalshi.get_resting_orders(None).await {
                            Ok(orders) => {
                                info!("[Dashboard] 🚨 Found {} resting orders to cancel", orders.len());
                                for order in &orders {
                                    match cmd_kalshi.cancel_order(&order.order_id).await {
                                        Ok(_) => cancelled += 1,
                                        Err(e) => {
                                            warn!("[Dashboard] Cancel failed for {}: {}", order.order_id, e);
                                            failed += 1;
                                        }
                                    }
                                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                                }
                            }
                            Err(e) => {
                                warn!("[Dashboard] Failed to fetch resting orders: {}", e);
                                failed += 100; // flag the fetch error
                            }
                        };
                        // Also cancel tracked pending orders in OrderManager
                        {
                            let mut mgr = cmd_orders.write().await;
                            mgr.cancel_all(&cmd_kalshi).await;
                        }
                        CommandResponse {
                            success: true,
                            message: format!("🚨 EMERGENCY STOP: Cancelled {} orders ({} failed). Bot PAUSED — no new entries. Use 'resume' to restart trading.", cancelled, failed),
                        }
                    },
                    "resume" => {
                        cmd_paused.store(false, Ordering::SeqCst);
                        info!("[Dashboard] ▶ Trading RESUMED from dashboard");
                        CommandResponse {
                            success: true,
                            message: "▶ Trading resumed. Bot will enter new positions again.".to_string(),
                        }
                    },
                    "pause" => {
                        cmd_paused.store(true, Ordering::SeqCst);
                        info!("[Dashboard] ⏸ Trading PAUSED from dashboard (no cancel)");
                        CommandResponse {
                            success: true,
                            message: "⏸ Trading paused. No new entries. Existing orders untouched. Use 'resume' to restart.".to_string(),
                        }
                    },
                    other => CommandResponse {
                        success: false,
                        message: format!("Unknown command: '{}'. Type 'help' for available commands.", other),
                    },
                };
                let _ = resp_tx.send(response).await;
            }
        });
    }

    // ── Spawn background Kalshi reconciliation (every 60s) ────────
    // Detects manual exits & settlements that happen outside the bot
    if !dry_run {
        let recon_tracker = Arc::clone(&position_tracker);
        let recon_kalshi = Arc::clone(&kalshi_api);
        tokio::spawn(async move {
            // Wait a bit before first reconciliation to let startup finish
            tokio::time::sleep(Duration::from_secs(30)).await;
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                let reconciled = crate::position_manager::reconcile_with_kalshi(
                    &recon_tracker,
                    &recon_kalshi,
                ).await;
                if !reconciled.is_empty() {
                    info!("[Reconcile] Background sync closed {} position(s):", reconciled.len());
                    for desc in &reconciled {
                        info!("  📋 {}", desc);
                    }
                }
            }
        });
        info!("  Reconcile: background Kalshi sync every 60s");
    }

    // ── Background task: order maintenance (poll, reprice, cancel stale) ───
    {
        let maint_orders = Arc::clone(&order_manager);
        let maint_kalshi = Arc::clone(&kalshi_api);
        let maint_prices = Arc::clone(&live_prices);
        let maint_tracker = Arc::clone(&position_tracker);
        let maint_ledger = Arc::clone(&trade_ledger);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(
                order_manager::POLL_INTERVAL_SECS,
            ));
            loop {
                interval.tick().await;

                // ── Orphaned "exiting" check ──────────────────────────
                // If a position is "exiting" but the OrderManager has no
                // pending exit order for it, the sell was lost (e.g. via a
                // reprice that changed the order_id, or a restart).
                // Before resetting to "open", verify on Kalshi that we still
                // hold the position. If Kalshi shows 0 contracts, the IOC
                // fallback sold it — leave it for the reconciler to close
                // with correct P&L.
                //
                // ⚠ DEADLOCK FIX: Use read-only lock on order_manager for the
                // orphan scan, then drop ALL locks before acquiring
                // position_tracker.write(). This prevents the three-way deadlock
                // where: (1) this task holds order_manager.write + waits for
                // position_tracker.write, (2) scoreboard/dashboard hold
                // position_tracker.read + wait for order_manager.read, (3) main
                // loop waits for position_tracker.write.
                let orphaned: Vec<String> = {
                    let mgr_res = tokio::time::timeout(Duration::from_secs(10), maint_orders.read()).await;
                    let guard_res = tokio::time::timeout(Duration::from_secs(10), maint_tracker.read()).await;
                    match (mgr_res, guard_res) {
                        (Ok(mgr), Ok(guard)) => {
                            guard
                                .positions_iter()
                                .filter(|p| p.status == "exiting")
                                .filter(|p| !mgr.has_pending_for(&p.market_id, "sell"))
                                .map(|p| p.market_id.clone())
                                .collect()
                        }
                        _ => {
                            warn!("[OrderMaint] ⚠ Lock timeout during orphan scan — skipping this cycle");
                            continue;
                        }
                    }
                };

                if !orphaned.is_empty() {
                    // Check Kalshi portfolio with NO locks held — avoids blocking
                    // other tasks during the HTTP round-trip
                    let kalshi_positions = maint_kalshi.get_portfolio_positions().await;
                    let kalshi_map: std::collections::HashMap<String, i32> = match &kalshi_positions {
                        Ok(positions) => positions.iter().map(|kp| (kp.ticker.clone(), kp.net_position())).collect(),
                        Err(e) => {
                            warn!("[OrderMaint] Could not verify orphans with Kalshi: {} — skipping reset", e);
                            std::collections::HashMap::new()
                        }
                    };

                    // Acquire ONLY position_tracker.write (not order_manager)
                    // to fix orphaned positions. This respects the lock ordering:
                    // never hold order_manager while acquiring position_tracker.
                    let mut guard = match tokio::time::timeout(
                        Duration::from_secs(15),
                        maint_tracker.write(),
                    ).await {
                        Ok(g) => g,
                        Err(_) => {
                            warn!("[OrderMaint] ⚠ Lock timeout on position_tracker.write() for orphan fix — skipping");
                            continue;
                        }
                    };
                    for ticker in &orphaned {
                        // If Kalshi shows 0 contracts, the exit DID fill (via IOC)
                        // — don't reset to "open", let the reconciler handle it
                        let still_held = kalshi_map.get(ticker).map(|&pos| pos != 0).unwrap_or(false);
                        if !still_held && kalshi_positions.is_ok() {
                            info!(
                                "[OrderMaint] {} is exiting with no tracked order, but Kalshi shows 0 contracts — IOC likely filled, leaving for reconciler",
                                ticker,
                            );
                            continue;
                        }
                        if let Some(pos) = guard.positions_mut().get_mut(ticker) {
                            if pos.status == "exiting" {
                                info!(
                                    "[OrderMaint] ♻ Resetting {} from exiting → open (no tracked exit order, still held on Kalshi — orphan recovery)",
                                    ticker,
                                );
                                pos.status = "open".to_string();
                            }
                        }
                    }
                    guard.save_async();
                }

                // Now acquire order_manager.write for the actual maintenance work
                let mut mgr = match tokio::time::timeout(
                    Duration::from_secs(15),
                    maint_orders.write(),
                ).await {
                    Ok(m) => m,
                    Err(_) => {
                        warn!("[OrderMaint] ⚠ Lock timeout on order_manager.write() — skipping maintenance cycle");
                        continue;
                    }
                };

                if mgr.pending_count() == 0 {
                    drop(mgr);
                    continue;
                }

                // Build current price map from live WS cache
                let current_prices: HashMap<String, i64> = {
                    let prices = maint_prices.read().await;
                    prices.iter().map(|(t, p)| {
                        // Use yes_bid as the reference price (cents)
                        let cents = p.yes_bid.unwrap_or((p.yes_price * 100.0) as i64);
                        (t.clone(), cents)
                    }).collect()
                };

                // Compute per-event held position counts for overcap cancellation
                let (held_event_counts, max_positions_per_event) = {
                    let guard = maint_tracker.read().await;
                    let mut counts: HashMap<String, usize> = HashMap::new();
                    for p in guard.positions_iter() {
                        let event = extract_event_from_ticker(&p.market_id);
                        *counts.entry(event).or_insert(0) += 1;
                    }
                    let max_per_event: usize = std::env::var("MAX_POSITIONS_PER_EVENT")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(2);
                    (counts, max_per_event)
                };

                let result = mgr.maintain(&maint_kalshi, &current_prices, &held_event_counts, max_positions_per_event).await;

                // ⚠ CRITICAL: Drop order_manager write lock BEFORE acquiring
                // position_tracker write lock. Otherwise we deadlock with the
                // scoreboard task which acquires them in the opposite order
                // (position_tracker.read → order_manager.read).
                drop(mgr);

                // Create positions from REST-detected fills.
                // This fixes the race: WS fill events arrive AFTER maintenance
                // has already polled + cleaned the order from `pending`, so
                // Phase 0c's process_fill() returns None and no position is created.
                // Now the maintenance task itself creates positions for REST fills.
                let all_fills: Vec<_> = result.newly_filled.iter()
                    .chain(result.canceled.iter().filter(|o| o.filled_count > 0))
                    .collect();

                for filled in &all_fills {
                    if !filled.is_exit {
                        let mut guard = maint_tracker.write().await;
                        let pos = guard.get_or_create(&filled.ticker, &filled.question);
                        // Belt-and-suspenders: if position already has contracts,
                        // ADD the new contracts (don't skip) so tracking matches Kalshi.
                        let already_has = if filled.side == "yes" {
                            pos.kalshi_yes.contracts > 0.0
                        } else {
                            pos.kalshi_no.contracts > 0.0
                        };
                        if already_has {
                            let true_count = filled.total_count.min(filled.filled_count);
                            let entry_price = filled.price_cents as f64 / 100.0;
                            warn!(
                                "[OrderMaint] ⚠️ FILL → POSITION: {} {} {} — already has {:.0} contracts, ADDING {} more (duplicate order fill)",
                                filled.action, filled.ticker, filled.side,
                                if filled.side == "yes" { pos.kalshi_yes.contracts } else { pos.kalshi_no.contracts },
                                true_count,
                            );
                            if filled.side == "yes" {
                                pos.kalshi_yes.add(true_count as f64, entry_price);
                            } else {
                                pos.kalshi_no.add(true_count as f64, entry_price);
                            }
                            guard.save_async();
                            continue;
                        }
                        // price_cents already holds the correct side cost
                        // (NO cost for NO orders, YES cost for YES orders)
                        let entry_price = filled.price_cents as f64 / 100.0;
                        // Use total_count (not filled_count which may include over-count)
                        let true_count = filled.total_count.min(filled.filled_count);
                        if filled.side == "yes" {
                            pos.kalshi_yes.add(
                                true_count as f64,
                                entry_price,
                            );
                        } else {
                            pos.kalshi_no.add(
                                true_count as f64,
                                entry_price,
                            );
                        }
                        if pos.event_ticker.is_empty() {
                            pos.event_ticker = filled.event_ticker.clone();
                        }
                        // Store strike distance from the original signal
                        if filled.strike_distance > 0.0 && pos.strike_distance == 0.0 {
                            pos.strike_distance = filled.strike_distance;
                        }
                        guard.save_async();

                        // Record entry in trade ledger (maintenance-detected fill)
                        {
                            let entry_price = filled.price_cents as f64 / 100.0;
                            let fill_age_ms = filled.age_secs() * 1000;
                            let mut record = crate::trade_ledger::TradeRecord::from_entry(
                                &filled.ticker,
                                &filled.event_ticker,
                                &filled.question,
                                &std::env::var("ALPHA_RUN").unwrap_or_default(),
                                &filled.side,
                                filled.signal_research_prob,
                                filled.signal_market_prob,
                                filled.expected_edge,
                                filled.expected_edge.abs(),
                                filled.signal_confidence,
                                filled.signal_z_score,
                                filled.signal_r_score,
                                filled.signal_kelly,
                                filled.signal_ev,
                                filled.score,
                                filled.signal_stat_model,
                                filled.strike_distance,
                                &filled.signal_reasoning,
                                true_count as i32, entry_price, 0.0,
                                filled.signal_volume_24h,
                            );
                            record.fill_route = "maker".to_string();
                            record.fill_latency_ms = fill_age_ms;
                            record.entry_spread_cents = filled.entry_spread_cents;
                            record.entry_bid_cents = filled.entry_bid_cents;
                            record.entry_ask_cents = filled.entry_ask_cents;
                            record.market_type = classify_market_type(&filled.ticker).to_string();
                            let mut ledger = maint_ledger.write().await;
                            if !ledger.has_open(&filled.ticker) {
                                ledger.record_entry(record);
                            }
                        }

                        info!(
                            "[OrderMaint] ✅ FILL → POSITION: {} {} {} x{} @{}¢ — position opened",
                            filled.action, filled.side, filled.ticker,
                            true_count, filled.price_cents,
                        );
                    } else {
                        // Exit fill via poll: close position with P&L from tracked entry cost
                        let sell_price = filled.price_cents as f64 / 100.0;
                        let mut guard = maint_tracker.write().await;
                        let current_alpha = guard.alpha_run.clone();
                        if let Some(pos) = guard.positions_mut().get_mut(&filled.ticker) {
                            let entry_cost = pos.total_cost();
                            let pnl = sell_price * filled.filled_count as f64 - entry_cost;
                            pos.realized_pnl = Some(pnl);
                            pos.status = "closed".to_string();
                            pos.closed_at = Some(chrono::Utc::now().to_rfc3339());
                            let same_run = current_alpha.is_empty() || pos.alpha_run == current_alpha;
                            if same_run {
                                guard.daily_realized_pnl += pnl;
                                guard.all_time_pnl += pnl;
                            }
                            guard.save_sync(); // Critical PnL update

                            // Record exit in trade ledger
                            {
                                let mut ledger = maint_ledger.write().await;
                                ledger.record_exit(
                                    &filled.ticker, "exit_fill_poll",
                                    sell_price, 0.0, pnl, "",
                                );
                            }

                            info!(
                                "[OrderMaint] ✅ Exit fill (poll): {} {} {} x{} @{}¢ — P&L: ${:.2} (entry cost: ${:.2})",
                                filled.action, filled.side, filled.ticker,
                                filled.filled_count, filled.price_cents,
                                pnl, entry_cost,
                            );
                        } else {
                            info!(
                                "[OrderMaint] ✅ Exit fill (poll): {} {} {} x{} @{}¢ (position not found)",
                                filled.action, filled.side, filled.ticker,
                                filled.filled_count, filled.price_cents,
                            );
                        }
                    }
                }

                // Log partial fills from cancelled orders (position already created above)
                for canceled in &result.canceled {
                    if canceled.filled_count > 0 {
                        info!(
                            "[OrderMaint] ⚠ Partial fill on stale cancel: {} {} {} — {}/{} filled",
                            canceled.action, canceled.side, canceled.ticker,
                            canceled.filled_count, canceled.total_count,
                        );
                    }
                    // If a stale-cancelled exit order filled 0, reset position to "open"
                    // so the next cycle can retry the exit
                    if canceled.is_exit && canceled.filled_count == 0 {
                        let mut guard = maint_tracker.write().await;
                        if let Some(pos) = guard.positions_mut().get_mut(&canceled.ticker) {
                            if pos.status == "exiting" {
                                info!(
                                    "[OrderMaint] ♻ Resetting {} from exiting → open (unfilled stale exit cancelled)",
                                    canceled.ticker,
                                );
                                pos.status = "open".to_string();
                                guard.save_async();
                            }
                        }
                    }
                }

                // ── IOC Fallback: place IOC orders for maker entries that exhausted patience ──
                for fb_order in &result.ioc_fallback {
                    // Use max_entry_cents as the IOC price (profitability ceiling)
                    let ioc_price = fb_order.max_entry_cents;
                    if ioc_price <= 0 || ioc_price >= 100 {
                        warn!(
                            "[OrderMaint] ⚠ IOC fallback for {} — invalid ceiling {}¢, skipping",
                            fb_order.ticker, ioc_price,
                        );
                        continue;
                    }

                    info!(
                        "[OrderMaint] 🔀 IOC FALLBACK: {} {} {} @{}¢ (was maker @{}¢, {}s old)",
                        fb_order.action, fb_order.side, fb_order.ticker,
                        ioc_price, fb_order.price_cents, fb_order.age_secs(),
                    );

                    match maint_kalshi.buy_ioc(
                        &fb_order.ticker,
                        &fb_order.side,
                        ioc_price,
                        fb_order.total_count,
                    ).await {
                        Ok(ioc_resp) => {
                            let ioc_status = &ioc_resp.order.status;
                            let raw_filled = ioc_resp.order.filled_count();
                            let ioc_filled = if raw_filled == 0 && ioc_status == "executed" {
                                warn!(
                                    "[OrderMaint] ⚠ IOC fallback {} status=executed but filled_count=0 — assuming full fill",
                                    fb_order.ticker,
                                );
                                fb_order.total_count
                            } else {
                                raw_filled
                            };

                            if ioc_filled > 0 {
                                info!(
                                    "[OrderMaint] ✅ IOC FALLBACK FILLED: {} {} {} @{}¢ x{} (escalation steps={})",
                                    fb_order.action, fb_order.side, fb_order.ticker,
                                    ioc_price, ioc_filled, fb_order.escalation_step,
                                );

                                // Verify actual fill price by re-fetching order from Kalshi
                                let (entry_price, entry_fee) = {
                                    let verified = verify_fill_from_kalshi(
                                        &maint_kalshi, &ioc_resp.order.order_id, &fb_order.ticker, ioc_filled
                                    ).await;
                                    match verified {
                                        Some((v_price, _v_count, v_fees)) => {
                                            let fee = if v_fees > 0 { v_fees as f64 / 100.0 } else {
                                                crate::config::estimate_kalshi_fee(ioc_filled as f64, v_price * 100.0)
                                            };
                                            (v_price, fee)
                                        }
                                        None => {
                                            let actual_fill_cost = ioc_resp.order.total_fill_cost();
                                            let price = if actual_fill_cost > 0 && ioc_filled > 0 {
                                                let avg = actual_fill_cost as f64 / (ioc_filled as f64 * 100.0);
                                                info!("[OrderMaint] 💰 {} create-resp fill: {}¢ avg (limit was {}¢)", fb_order.ticker, (avg * 100.0).round(), ioc_price);
                                                avg
                                            } else {
                                                warn!("[OrderMaint] ⚠ {} — no fill data, using limit price {}¢", fb_order.ticker, ioc_price);
                                                ioc_price as f64 / 100.0
                                            };
                                            let fee = {
                                                let api_fees = ioc_resp.order.total_fees_cents();
                                                if api_fees > 0 { api_fees as f64 / 100.0 } else {
                                                    let fee_price = if actual_fill_cost > 0 && ioc_filled > 0 {
                                                        actual_fill_cost as f64 / ioc_filled as f64
                                                    } else { ioc_price as f64 };
                                                    crate::config::estimate_kalshi_fee(ioc_filled as f64, fee_price)
                                                }
                                            };
                                            (price, fee)
                                        }
                                    }
                                };
                                {
                                    let mut guard = maint_tracker.write().await;
                                    let pos = guard.get_or_create(&fb_order.ticker, &fb_order.question);
                                    if fb_order.side == "yes" {
                                        pos.kalshi_yes.add(ioc_filled as f64, entry_price);
                                    } else {
                                        pos.kalshi_no.add(ioc_filled as f64, entry_price);
                                    }
                                    pos.total_fees += entry_fee;
                                    pos.event_ticker = fb_order.event_ticker.clone();
                                    pos.entry_edge = fb_order.expected_edge.abs();
                                    pos.entry_prob = fb_order.signal_research_prob;
                                    pos.entry_market_price = fb_order.signal_market_prob;
                                    pos.stat_model = fb_order.signal_stat_model;
                                    pos.strike_distance = fb_order.strike_distance;
                                    guard.save_async();
                                }

                                // Record in trade ledger
                                {
                                    let fb_age_ms = fb_order.age_secs() * 1000;
                                    let mut record = crate::trade_ledger::TradeRecord::from_entry(
                                        &fb_order.ticker,
                                        &fb_order.event_ticker,
                                        &fb_order.question,
                                        &std::env::var("ALPHA_RUN").unwrap_or_default(),
                                        &fb_order.side,
                                        fb_order.signal_research_prob,
                                        fb_order.signal_market_prob,
                                        fb_order.expected_edge,
                                        fb_order.expected_edge.abs(),
                                        fb_order.signal_confidence,
                                        fb_order.signal_z_score,
                                        fb_order.signal_r_score,
                                        fb_order.signal_kelly,
                                        fb_order.signal_ev,
                                        fb_order.score,
                                        fb_order.signal_stat_model,
                                        fb_order.strike_distance,
                                        &fb_order.signal_reasoning,
                                        ioc_filled as i32, entry_price, 0.0,
                                        fb_order.signal_volume_24h,
                                    );
                                    record.fill_route = "ioc_fallback".to_string();
                                    record.fill_latency_ms = fb_age_ms;
                                    record.entry_spread_cents = fb_order.entry_spread_cents;
                                    record.entry_bid_cents = fb_order.entry_bid_cents;
                                    record.entry_ask_cents = fb_order.entry_ask_cents;
                                    record.market_type = classify_market_type(&fb_order.ticker).to_string();
                                    let mut ledger = maint_ledger.write().await;
                                    if !ledger.has_open(&fb_order.ticker) {
                                        ledger.record_entry(record);
                                    }
                                }
                            } else {
                                info!(
                                    "[OrderMaint] ⚠ IOC FALLBACK UNFILLED: {} {} {} @{}¢ — no taker fill available",
                                    fb_order.action, fb_order.side, fb_order.ticker, ioc_price,
                                );
                            }
                        }
                        Err(e) => {
                            warn!(
                                "[OrderMaint] ⚠ IOC fallback failed for {}: {}",
                                fb_order.ticker, e,
                            );
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                }
            }
        });
    }
    info!("  Orders:   Maker order manager with {}s maintenance cycle, {}s stale timeout",
        order_manager::POLL_INTERVAL_SECS,
        {
            let mgr = order_manager.read().await;
            mgr.max_order_age_secs()
        },
    );
    {
        let mgr = order_manager.read().await;
        info!("  Escalate: bid+1 → +1¢/{}s → IOC@ceiling after {}s (buffer={}¢)",
            mgr.escalation_interval_secs, mgr.maker_patience_secs, mgr.min_profit_buffer_cents);
    }
    info!("  Pricing:  Strategy J — IOC≤{}¢ (spread≤{}¢) | maker bid+1→escalate | bucket YES {}–{}¢, NO {}–{}¢ (stale cooldown {}s)",
        std::env::var("IOC_MAX_ENTRY_CENTS").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(92),
        std::env::var("IOC_MAX_SPREAD_CENTS").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(3),
        std::env::var("BUCKET_YES_MIN_CENTS").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(65),
        std::env::var("BUCKET_YES_MAX_CENTS").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(74),
        std::env::var("BUCKET_MIN_ENTRY_CENTS").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(55),
        std::env::var("BUCKET_MAX_ENTRY_CENTS").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(95),
        600, // STALE_CANCEL_COOLDOWN_SECS
    );

    info!("  Audit:    {}", audit.file_path().display());
    info!("  Exits:    {} (SL={}{:.0}%, TP={}{:.0}%, trail={}{:.0}%/{:.0}%, hold≥{}s, tick_floor={}, settle_hold={}h, ioc_exits={})",
        if exit_config.enabled { "ON" } else { "OFF" },
        if exit_config.stop_loss_enabled { "✓" } else { "✗" },
        exit_config.stop_loss_pct * 100.0,
        if exit_config.take_profit_enabled { "✓" } else { "✗" },
        exit_config.take_profit_pct * 100.0,
        if exit_config.trailing_stop_enabled { "✓" } else { "✗" },
        exit_config.trailing_activate_pct * 100.0,
        exit_config.trailing_drop_pct * 100.0,
        exit_config.min_hold_secs,
        if exit_config.min_tick_room > 0.0 { format!("{:.0}¢", exit_config.min_tick_room) } else { "OFF".to_string() },
        if exit_config.settlement_hold_hours > 0.0 { format!("{:.0}", exit_config.settlement_hold_hours) } else { "OFF".to_string() },
        exit_config.ioc_exits,
    );
    info!("  Zones:    FAR(>{}h)=hold | MID(1-{}h)=normal | NEAR(<1h)=trail {:.0}%/{:.0}% (proportional)",
        exit_config.settlement_hold_hours,
        exit_config.settlement_hold_hours,
        exit_config.trailing_activate_pct * 0.4 * 100.0,
        exit_config.trailing_drop_pct * 0.6 * 100.0,
    );
    if exit_config.park_min_price > 0.0 {
        info!("  Parking:  ON (≥{:.0}¢, within {:.0}h of settlement — winning positions free up slots)",
            exit_config.park_min_price * 100.0, exit_config.park_max_hours);
    }
    info!("  LLM calls today: {}",
        predictor.cache.calls_today.load(Ordering::Relaxed));
    if std::env::var("COINGECKO_API_KEY").map(|k| k.is_empty()).unwrap_or(true) {
        warn!("  ⚠ COINGECKO_API_KEY not set — stat model will use market-inferred spot prices (less accurate)");
    }
    info!("  Re-entry: max {} entries per ticker per session", MAX_SESSION_ENTRIES_PER_TICKER);
    {
        let alpha_run = std::env::var("ALPHA_RUN").unwrap_or_default();
        if !alpha_run.is_empty() {
            info!("  Run tag:  {} (scoreboard stats filtered to this run)", alpha_run);
        }
    }
    info!("================================================================");

    // ── --diagnose / --calibrate: one-shot calibration check ──
    if is_diagnose {
        info!("Running calibration check (stat model vs market prices)...");
        let markets = kalshi_api.fetch_all_open_markets().await?;
        info!("Fetched {} markets for calibration", markets.len());
        let n = engine.run_calibration_check(markets).await;
        if n == 0 {
            info!("No threshold markets could be evaluated. Check COINGECKO_API_KEY or market availability.");
        }
        return Ok(());
    }

    let mut cycle = 0u64;

    // Track how many times each ticker has been entered TODAY
    // to prevent excessive re-entry churn (resets daily at midnight UTC)
    let mut session_entry_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut entry_counts_date: Date = OffsetDateTime::now_utc().date();
    const MAX_SESSION_ENTRIES_PER_TICKER: usize = 3; // max fills per ticker per session

    // After a stop-loss exit, block re-entry to that ticker AND event for N seconds.
    // Persisted to data/cooldowns.json so they survive restarts.
    // Values are Unix timestamps (seconds) when the cooldown expires.
    let mut stop_loss_cooldowns: std::collections::HashMap<String, u64> = {
        let path = std::path::Path::new("data/cooldowns.json");
        if path.exists() {
            match std::fs::read_to_string(path) {
                Ok(content) => {
                    let now_secs = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
                    let mut loaded: std::collections::HashMap<String, u64> =
                        serde_json::from_str(&content).unwrap_or_default();
                    // Prune already-expired cooldowns on load
                    loaded.retain(|_, &mut exp| exp > now_secs);
                    if !loaded.is_empty() {
                        info!("  Loaded {} active cooldowns from data/cooldowns.json", loaded.len());
                    }
                    loaded
                }
                Err(e) => {
                    warn!("  Failed to load cooldowns: {} — starting fresh", e);
                    std::collections::HashMap::new()
                }
            }
        } else {
            std::collections::HashMap::new()
        }
    };
    // Cooldown duration in seconds (always 60 min)
    const COOLDOWN_DURATION_SECS: u64 = 3600;

    // Win-rate pause tracking: prevent infinite 1-hour pause loops.
    // After MAX consecutive pauses without the rate improving, resume trading.
    let mut consecutive_wr_pauses: u32 = 0;
    const MAX_WR_PAUSES: u32 = 2; // pause at most 2h, then resume

    // Far-strike reserve counters: track across cycles, reset daily/hourly.
    // These MUST live outside the cycle loop so they accumulate properly.
    let mut far_strike_daily_used: usize = 0;
    let mut far_strike_hourly_used: usize = 0;
    let mut far_strike_daily_reset_date: Date = OffsetDateTime::now_utc().date();
    let mut far_strike_hourly_reset_hour: u8 = OffsetDateTime::now_utc().hour();

    // -- Main Trading Loop -----------------------------------------------
    loop {
        cycle += 1;
        let cycle_start = std::time::Instant::now();
        info!("--- Cycle {} -------------------------------------------{}", cycle,
            if trading_paused.load(Ordering::Relaxed) { " [PAUSED]" } else { "" });

        if circuit_breaker.is_halted() {
            let halt_sleep = cycle_secs * 5; // sleep 5x longer when halted
            warn!("[Cycle {}] ⛔ Circuit breaker HALTED — sleeping {}s (5x normal cycle)", cycle, halt_sleep);
            tokio::time::sleep(Duration::from_secs(halt_sleep)).await;
            continue;
        }

        // Collect tickers exited this cycle to prevent immediate re-entry
        let mut exited_this_cycle: std::collections::HashSet<String> = std::collections::HashSet::new();

        // Reset daily entry counts at midnight UTC
        let today_utc = OffsetDateTime::now_utc().date();
        if today_utc != entry_counts_date {
            info!("📅 New day ({}) — resetting per-ticker entry counts (was {} tickers tracked)",
                today_utc, session_entry_counts.len());
            session_entry_counts.clear();
            entry_counts_date = today_utc;

            // Reset circuit breaker daily PnL so yesterday's losses don't carry over
            circuit_breaker.reset_daily().await;

            // Reset position tracker daily PnL for the new trading day
            {
                let mut guard = position_tracker.write().await;
                guard.check_day_rollover();
            }
        }

        // Reset far-strike reserve counters on day/hour boundaries
        if today_utc != far_strike_daily_reset_date {
            info!("📅 Far-strike daily reserve reset (was {}/day used)", far_strike_daily_used);
            far_strike_daily_used = 0;
            far_strike_daily_reset_date = today_utc;
        }
        let current_hour = OffsetDateTime::now_utc().hour();
        if current_hour != far_strike_hourly_reset_hour {
            if far_strike_hourly_used > 0 {
                info!("⏰ Far-strike hourly reserve reset (was {}/hr used)", far_strike_hourly_used);
            }
            far_strike_hourly_used = 0;
            far_strike_hourly_reset_hour = current_hour;
        }

        // Prune expired stop-loss cooldowns to prevent unbounded growth on long runs
        {
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            let before = stop_loss_cooldowns.len();
            stop_loss_cooldowns.retain(|_, &mut expires| expires > now_secs);
            let pruned = before - stop_loss_cooldowns.len();
            if pruned > 0 {
                debug!("[Cycle {}] 🧹 Pruned {} expired SL cooldowns ({} remaining)",
                    cycle, pruned, stop_loss_cooldowns.len());
                // Save updated cooldowns to disk after pruning
                if let Ok(json) = serde_json::to_string_pretty(&stop_loss_cooldowns) {
                    let _ = std::fs::write("data/cooldowns.json", json);
                }
            }
        }

        // ── Phase 0: Check existing positions ──────────────────
        {
            // Read WS exit-pending tickers to prevent double-sell race condition.
            // The WS monitor fires fast IOC exits between cycles and sets exit_pending=true
            // on its snapshots. Phase 0 must skip those tickers to avoid selling again.
            let ws_exit_pending: std::collections::HashSet<String> = {
                let ws_guard = ws_positions.read().await;
                ws_guard.iter()
                    .filter(|s| s.exit_pending)
                    .map(|s| s.market_id.clone())
                    .collect()
            };
            if !ws_exit_pending.is_empty() {
                info!("[Cycle {}] 🛡 WS exit-pending tickers (skipping Phase 0): {:?}", cycle, ws_exit_pending);
            }

            let tracker_guard = position_tracker.read().await;
            let open_count = tracker_guard.open_positions().len();
            let parked_count = tracker_guard.parked_positions().len();
            drop(tracker_guard);

            if open_count > 0 || parked_count > 0 {
                info!("[Cycle {}] Checking {} open + {} parked positions for exits...", cycle, open_count, parked_count);
                let exit_actions = {
                    let guard = position_tracker.read().await;
                    position_mgr.check_positions(&*guard, &kalshi_api, &market_data_hub.weather, dry_run).await
                };

                // Filter out tickers already being exited by WS fast-exit
                let exit_actions: Vec<_> = exit_actions.into_iter()
                    .filter(|a| {
                        if ws_exit_pending.contains(&a.ticker) {
                            info!("[Cycle {}] 🛡 Suppressing Phase 0 exit for {} — WS fast exit already pending", cycle, a.ticker);
                            false
                        } else {
                            true
                        }
                    })
                    .collect();

                if !exit_actions.is_empty() {
                    info!("[Cycle {}] Processing {} exit actions", cycle, exit_actions.len());
                    for action in &exit_actions {
                        exited_this_cycle.insert(action.ticker.clone());
                        // Record cooldown for stop-loss, MaxValue, AND observation threat exits
                        if matches!(&action.reason, ExitReason::StopLoss { .. } | ExitReason::EmergencyStopLoss { .. } | ExitReason::MaxValue { .. } | ExitReason::ObservationThreat { .. } | ExitReason::PriceFloorStopLoss { .. } | ExitReason::Beta3StopLoss { .. }) {
                            let now_secs = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
                            let cooldown_until = now_secs + COOLDOWN_DURATION_SECS;
                            let event = extract_event_from_ticker(&action.ticker);
                            let reason_label = if matches!(&action.reason, ExitReason::MaxValue { .. }) { "max-value" }
                                else if matches!(&action.reason, ExitReason::ObservationThreat { .. }) { "observation-threat" }
                                else if matches!(&action.reason, ExitReason::PriceFloorStopLoss { .. }) { "price-floor-sl" }
                                else if matches!(&action.reason, ExitReason::Beta3StopLoss { .. }) { "beta3-sl" }
                                else { "stop-loss" };
                            info!("  ⚠ {} {} cooldown: blocked for {}s (event: {})",
                                action.ticker, reason_label, COOLDOWN_DURATION_SECS, event);
                            stop_loss_cooldowns.insert(action.ticker.clone(), cooldown_until);
                            stop_loss_cooldowns.insert(event, cooldown_until);
                            // Persist cooldowns to disk
                            if let Ok(json) = serde_json::to_string_pretty(&stop_loss_cooldowns) {
                                let _ = std::fs::write("data/cooldowns.json", json);
                            }
                        }
                    }
                    crate::position_manager::apply_exit_actions(
                        &exit_actions,
                        &position_tracker,
                        &kalshi_api,
                        &order_manager,
                        &mut portfolio,
                        dry_run,
                        &paper_fill,
                        &exit_config,
                        &live_prices,
                        &trade_ledger,
                    ).await;

                    // Log exit summary
                    for action in &exit_actions {
                        let emoji = match &action.reason {
                            ExitReason::Settlement { .. } => "🏁",
                            ExitReason::TakeProfit { .. } => "💰",
                            ExitReason::StopLoss { .. } => "🛑",
                            ExitReason::EmergencyStopLoss { .. } => "🚨",
                            ExitReason::TrailingStop { .. } => "📉",
                            ExitReason::EdgeEvaporated { .. } => "🔻",
                            ExitReason::MaxValue { .. } => "🏆",
                            ExitReason::Parked { .. } => "🅿️",
                            ExitReason::Unparked { .. } => "📤",
                            ExitReason::ObservationThreat { .. } => "🌡️",
                            ExitReason::PriceFloorStopLoss { .. } => "🛑",
                            ExitReason::Beta3StopLoss { .. } => "🛑",
                        };
                        info!("  {} {} {}", emoji, action.ticker, action.reason);

                        // Shadow: resolve settlement for shadow positions
                        if let ExitReason::Settlement { result, .. } = &action.reason {
                            let yes_won = result.to_lowercase() == "yes";
                            let mut shadow = shadow_tracker.write().await;
                            shadow.resolve_settlement(&action.ticker, yes_won);
                            shadow.save();
                        }
                    }

                    // ── Regime Detection + Adaptive Floor: record outcomes BEFORE cleanup ──
                    // gc_resolved() removes positions from the active map, so we must
                    // extract PnL from the ExitAction itself (not the position tracker).
                    {
                        let guard = position_tracker.read().await;
                        for action in &exit_actions {
                            let pnl_cents = match &action.reason {
                                ExitReason::Settlement { pnl_cents, .. } => Some(*pnl_cents),
                                ExitReason::Parked { .. } | ExitReason::Unparked { .. } => None,
                                _ => Some(action.unrealized_pnl_cents),
                            };
                            if let Some(cents) = pnl_cents {
                                let pnl = cents as f64 / 100.0;
                                regime_detector.record_outcome(pnl);
                                adaptive_floor.record_outcome(pnl);

                                // Beta3: record rich outcome for diagnostics
                                if let Some(pos) = guard.get(&action.ticker) {
                                    let exit_reason_str = format!("{}", action.reason);
                                    let outcome = TradeOutcome {
                                        ticker: action.ticker.clone(),
                                        category: pos.category.clone(),
                                        side: action.side.clone(),
                                        pnl_dollars: pnl,
                                        is_win: pnl > 0.0,
                                        entry_edge: pos.entry_edge,
                                        entry_confidence: 0.0,
                                        momentum_4h: pos.entry_momentum_4h,
                                        combined_bias: pos.entry_combined_bias,
                                        regime_at_entry: pos.entry_regime.clone(),
                                        news_sentiment_at_entry: pos.entry_news_sentiment,
                                        consensus_at_entry: pos.entry_consensus,
                                        dvol_at_entry: pos.entry_dvol,
                                        exit_reason: exit_reason_str.clone(),
                                        loss_reason: String::new(),
                                        closed_at: chrono::Utc::now().to_rfc3339(),
                                    };
                                    if pnl < 0.0 {
                                        let diagnosis = market_regime.diagnose_loss(&outcome);
                                        if diagnosis != "UNDIAGNOSED" {
                                            info!("  🔍 LOSS DIAGNOSIS {}: {}", action.ticker, diagnosis);
                                        }
                                    }
                                    market_regime.record_outcome(outcome);
                                }
                            }
                        }
                    }

                    // Clean up high-water marks
                    let guard = position_tracker.read().await;
                    position_mgr.cleanup_closed(&*guard);
                }
            }
        }

        // ── Phase 0a: Edge recalibration on open stat-model positions ──
        {
            let guard = position_tracker.read().await;
            let open = guard.open_positions();
            let stat_positions: Vec<_> = open.iter()
                .filter(|p| !p.event_ticker.is_empty())
                .cloned()
                .cloned()
                .collect();
            drop(guard);

            if !stat_positions.is_empty() {
                let edge_updates = engine.recalculate_open_edges(&stat_positions).await;

                // Apply WidenTakeProfit and current_edge updates to positions
                {
                    debug!("[Cycle {}] Phase 0a: acquiring position_tracker.write...", cycle);
                    let mut guard = match tokio::time::timeout(
                        Duration::from_secs(30),
                        position_tracker.write(),
                    ).await {
                        Ok(g) => g,
                        Err(_) => {
                            warn!("[Cycle {}] ⚠ TIMEOUT: position_tracker.write() took >30s in Phase 0a — skipping EdgeRecalc update", cycle);
                            // Skip the edge update but continue the cycle
                            continue;
                        }
                    };
                    let mut ledger = match tokio::time::timeout(
                        Duration::from_secs(10),
                        trade_ledger.write(),
                    ).await {
                        Ok(l) => l,
                        Err(_) => {
                            warn!("[Cycle {}] ⚠ TIMEOUT: trade_ledger.write() took >10s in Phase 0a — skipping EdgeRecalc update", cycle);
                            continue;
                        }
                    };
                    for update in &edge_updates {
                        if let Some(pos) = guard.positions_mut().get_mut(&update.ticker) {
                            pos.current_edge = update.new_edge;
                            match &update.action {
                                crate::decision_engine::EdgeAction::WidenTakeProfit(new_tp) => {
                                    pos.dynamic_take_profit = *new_tp;
                                    pos.evaporation_count = 0; // edge growing → reset
                                }
                                crate::decision_engine::EdgeAction::EarlyExit => {
                                    pos.evaporation_count += 1;
                                    if pos.evaporation_count < 2 {
                                        info!(
                                            "[EdgeRecalc] {} evaporation signal {}/2 — holding for confirmation",
                                            update.ticker, pos.evaporation_count,
                                        );
                                    } else {
                                        info!(
                                            "[EdgeRecalc] {} evaporation CONFIRMED ({} consecutive) — triggering exit",
                                            update.ticker, pos.evaporation_count,
                                        );
                                    }
                                }
                                crate::decision_engine::EdgeAction::Hold => {
                                    if pos.evaporation_count > 0 {
                                        info!(
                                            "[EdgeRecalc] {} edge recovered — resetting evaporation count from {}",
                                            update.ticker, pos.evaporation_count,
                                        );
                                        pos.evaporation_count = 0; // edge recovered → reset
                                    }
                                }
                            }
                        }
                        // Update edge in trade ledger
                        ledger.update_edge(&update.ticker, update.new_edge, update.new_prob);
                    }
                    guard.save_async();
                }

                // Generate and execute exit actions for edge-evaporated positions
                // Only include positions with evaporation_count >= 2 (2-check confirmation)
                let confirmed_updates: Vec<_> = {
                    let guard = position_tracker.read().await;
                    edge_updates.iter()
                        .filter(|u| {
                            if !matches!(u.action, crate::decision_engine::EdgeAction::EarlyExit) {
                                return false;
                            }
                            guard.get(&u.ticker)
                                .map(|p| p.evaporation_count >= 2)
                                .unwrap_or(false)
                        })
                        .cloned()
                        .collect()
                };
                let edge_exits = {
                    let guard = position_tracker.read().await;
                    position_mgr.build_edge_exit_actions(&confirmed_updates, &*guard)
                };

                if !edge_exits.is_empty() {
                    info!("[Cycle {}] 🔻 {} edge-evaporated exits", cycle, edge_exits.len());
                    for action in &edge_exits {
                        exited_this_cycle.insert(action.ticker.clone());
                    }
                    crate::position_manager::apply_exit_actions(
                        &edge_exits,
                        &position_tracker,
                        &kalshi_api,
                        &order_manager,
                        &mut portfolio,
                        dry_run,
                        &paper_fill,
                        &exit_config,
                        &live_prices,
                        &trade_ledger,
                    ).await;
                    for action in &edge_exits {
                        info!("  🔻 {} {}", action.ticker, action.reason);
                    }
                }
            }
        }

        // ── Phase 0a-shadow: Edge recalibration on shadow positions ──
        // This doesn't affect live trading — it purely tracks edge evolution
        // in shadow positions so we can evaluate if edge recalibration is a
        // useful strategy tool (comparing "would have exited" vs settlement P&L).
        {
            let shadow_positions = {
                let shadow = shadow_tracker.read().await;
                shadow.positions_for_recalc()
            };
            if !shadow_positions.is_empty() {
                let shadow_recalcs = engine.recalculate_shadow_edges(&shadow_positions).await;
                if !shadow_recalcs.is_empty() {
                    let mut shadow = shadow_tracker.write().await;
                    for (ticker, side, new_prob, new_edge, favorable) in &shadow_recalcs {
                        shadow.apply_edge_recalc(ticker, side, *new_prob, *new_edge, *favorable);
                    }
                    shadow.save();
                }
            }
        }

        // ── Phase 0a+: Update trade ledger price snapshots from live WS data ──
        {
            debug!("[Cycle {}] Phase 0a+: updating trade ledger price snapshots", cycle);
            let guard_res = tokio::time::timeout(Duration::from_secs(10), position_tracker.read()).await;
            let price_res = tokio::time::timeout(Duration::from_secs(5), live_prices.read()).await;
            let ledger_res = tokio::time::timeout(Duration::from_secs(10), trade_ledger.write()).await;
            match (guard_res, price_res, ledger_res) {
                (Ok(guard), Ok(price_snap), Ok(mut ledger)) => {
                    for pos in guard.open_positions() {
                        if let Some(live) = price_snap.get(&pos.market_id) {
                            let is_yes = pos.kalshi_yes.contracts > 0.0;
                            let current_price = if is_yes {
                                live.yes_price
                            } else {
                                1.0 - live.yes_price
                            };
                            let entry_price = if is_yes {
                                pos.kalshi_yes.avg_price
                            } else {
                                pos.kalshi_no.avg_price
                            };
                            let contracts = if is_yes { pos.kalshi_yes.contracts } else { pos.kalshi_no.contracts };
                            let unrealized_pnl_cents = ((current_price - entry_price) * contracts * 100.0) as i64;
                            ledger.update_price(&pos.market_id, current_price, unrealized_pnl_cents);
                        }
                    }
                }
                (Err(_), _, _) => {
                    warn!("[Cycle {}] ⚠ TIMEOUT: position_tracker.read() in Phase 0a+ — skipping price snapshot", cycle);
                }
                (_, Err(_), _) => {
                    warn!("[Cycle {}] ⚠ TIMEOUT: live_prices.read() in Phase 0a+ — skipping price snapshot", cycle);
                }
                (_, _, Err(_)) => {
                    warn!("[Cycle {}] ⚠ TIMEOUT: trade_ledger.write() in Phase 0a+ — skipping price snapshot", cycle);
                }
            }
        }

        // ── Phase 0b: Drain WebSocket real-time exit signals ────
        {
            let mut ws_exits: Vec<crate::position_manager::ExitAction> = Vec::new();
            while let Ok(action) = ws_exit_rx.try_recv() {
                ws_exits.push(action);
            }
            // Deduplicate: keep only the last signal per ticker
            // (prevents the same position being "exited" multiple times)
            {
                let mut last_by_ticker: std::collections::HashMap<String, crate::position_manager::ExitAction> =
                    std::collections::HashMap::new();
                for action in ws_exits {
                    last_by_ticker.insert(action.ticker.clone(), action);
                }
                ws_exits = last_by_ticker.into_values().collect();
            }
            // Drop WS signals for tickers Phase 0 already handled this cycle
            // (prevents double-sell race between polling and WS)
            ws_exits.retain(|a| {
                if exited_this_cycle.contains(&a.ticker) {
                    info!("[Cycle {}] Dropping duplicate WS exit for {} — already exited by Phase 0", cycle, a.ticker);
                    return false;
                }
                // Settlement hold: block WS TP/trailing exits for positions in FAR zone
                // (mirrors the gate in position_manager::check_positions)
                if matches!(&a.reason, ExitReason::TakeProfit { .. } | ExitReason::TrailingStop { .. }) {
                    if exit_config.settlement_hold_hours > 0.0 {
                        if let Some(ct) = position_mgr.cached_close_time(&a.ticker) {
                            if let Ok(close) = chrono::DateTime::parse_from_rfc3339(ct) {
                                let hours = close.signed_duration_since(chrono::Utc::now()).num_minutes() as f64 / 60.0;
                                if hours > exit_config.settlement_hold_hours {
                                    info!(
                                        "[Cycle {}] 🛡 SETTLEMENT HOLD: dropping WS {} for {} ({:.1}h to settlement > {:.0}h threshold)",
                                        cycle,
                                        match &a.reason { ExitReason::TakeProfit { .. } => "TP", _ => "trailing" },
                                        a.ticker, hours, exit_config.settlement_hold_hours,
                                    );
                                    return false;
                                }
                            }
                        }
                    }
                }
                true
            });
            if !ws_exits.is_empty() {
                info!("[Cycle {}] 🔔 {} real-time exit signals from WebSocket", cycle, ws_exits.len());
                for action in &ws_exits {
                    exited_this_cycle.insert(action.ticker.clone());
                    // Record cooldown for stop-loss AND MaxValue exits (ticker + parent event)
                    if matches!(&action.reason, ExitReason::StopLoss { .. } | ExitReason::EmergencyStopLoss { .. } | ExitReason::MaxValue { .. } | ExitReason::ObservationThreat { .. } | ExitReason::PriceFloorStopLoss { .. } | ExitReason::Beta3StopLoss { .. }) {
                        let now_secs = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
                        let cooldown_until = now_secs + COOLDOWN_DURATION_SECS;
                        let event = extract_event_from_ticker(&action.ticker);
                        let reason_label = if matches!(&action.reason, ExitReason::MaxValue { .. }) { "max-value" }
                            else if matches!(&action.reason, ExitReason::ObservationThreat { .. }) { "observation-threat" }
                            else if matches!(&action.reason, ExitReason::PriceFloorStopLoss { .. }) { "price-floor-sl" }
                            else if matches!(&action.reason, ExitReason::Beta3StopLoss { .. }) { "beta3-sl" }
                            else { "stop-loss" };
                        info!("  ⚠ {} {} cooldown: blocked for {}s (event: {})",
                            action.ticker, reason_label, COOLDOWN_DURATION_SECS, event);
                        stop_loss_cooldowns.insert(action.ticker.clone(), cooldown_until);
                        stop_loss_cooldowns.insert(event, cooldown_until);
                        // Persist cooldowns to disk
                        if let Ok(json) = serde_json::to_string_pretty(&stop_loss_cooldowns) {
                            let _ = std::fs::write("data/cooldowns.json", json);
                        }
                    }
                }
                crate::position_manager::apply_exit_actions(
                    &ws_exits,
                    &position_tracker,
                    &kalshi_api,
                    &order_manager,
                    &mut portfolio,
                    dry_run,
                    &paper_fill,
                    &exit_config,
                    &live_prices,
                    &trade_ledger,
                ).await;
                for action in &ws_exits {
                    let emoji = match &action.reason {
                        ExitReason::Settlement { .. } => "🏁",
                        ExitReason::TakeProfit { .. } => "💰",
                        ExitReason::StopLoss { .. } => "🛑",
                        ExitReason::EmergencyStopLoss { .. } => "🚨",
                        ExitReason::TrailingStop { .. } => "📉",
                        ExitReason::EdgeEvaporated { .. } => "🔻",
                        ExitReason::MaxValue { .. } => "🏆",
                        ExitReason::Parked { .. } => "🅿️",
                        ExitReason::Unparked { .. } => "📤",
                        ExitReason::ObservationThreat { .. } => "🌡️",
                        ExitReason::PriceFloorStopLoss { .. } => "🛑",
                        ExitReason::Beta3StopLoss { .. } => "🛑",
                    };
                    info!("  {} [WS] {} {}", emoji, action.ticker, action.reason);

                    // Shadow: resolve settlement for shadow positions (WS path)
                    if let ExitReason::Settlement { result, .. } = &action.reason {
                        let yes_won = result.to_lowercase() == "yes";
                        let mut shadow = shadow_tracker.write().await;
                        shadow.resolve_settlement(&action.ticker, yes_won);
                        shadow.save();
                    }
                }
                // ── Regime Detection + Adaptive Floor: record outcomes BEFORE cleanup ──
                {
                    let guard = position_tracker.read().await;
                    for action in &ws_exits {
                        let pnl_cents = match &action.reason {
                            ExitReason::Settlement { pnl_cents, .. } => Some(*pnl_cents),
                            ExitReason::Parked { .. } | ExitReason::Unparked { .. } => None,
                            _ => Some(action.unrealized_pnl_cents),
                        };
                        if let Some(cents) = pnl_cents {
                            let pnl = cents as f64 / 100.0;
                            regime_detector.record_outcome(pnl);
                            adaptive_floor.record_outcome(pnl);

                            // Beta3: record rich outcome for diagnostics
                            if let Some(pos) = guard.get(&action.ticker) {
                                let exit_reason_str = format!("{}", action.reason);
                                let outcome = TradeOutcome {
                                    ticker: action.ticker.clone(),
                                    category: pos.category.clone(),
                                    side: action.side.clone(),
                                    pnl_dollars: pnl,
                                    is_win: pnl > 0.0,
                                    entry_edge: pos.entry_edge,
                                    entry_confidence: 0.0,
                                    momentum_4h: pos.entry_momentum_4h,
                                    combined_bias: pos.entry_combined_bias,
                                    regime_at_entry: pos.entry_regime.clone(),
                                    news_sentiment_at_entry: pos.entry_news_sentiment,
                                    consensus_at_entry: pos.entry_consensus,
                                    dvol_at_entry: pos.entry_dvol,
                                    exit_reason: exit_reason_str.clone(),
                                    loss_reason: String::new(),
                                    closed_at: chrono::Utc::now().to_rfc3339(),
                                };
                                if pnl < 0.0 {
                                    let diagnosis = market_regime.diagnose_loss(&outcome);
                                    if diagnosis != "UNDIAGNOSED" {
                                        info!("  🔍 LOSS DIAGNOSIS [WS] {}: {}", action.ticker, diagnosis);
                                    }
                                }
                                market_regime.record_outcome(outcome);
                            }
                        }
                    }
                }

                let guard = position_tracker.read().await;
                position_mgr.cleanup_closed(&*guard);
            }
        }

        // ── Phase 0c: Drain WebSocket fill events (maker orders) ───
        {
            let mut fills: Vec<crate::order_manager::FillEvent> = Vec::new();
            while let Ok(fill) = ws_fill_rx.try_recv() {
                fills.push(fill);
            }
            if !fills.is_empty() {
                info!("[Cycle {}] 🔔 {} fill events from WebSocket", cycle, fills.len());
                let mut mgr = order_manager.write().await;
                for fill in &fills {
                    if let Some(completed) = mgr.process_fill(fill) {
                        // A maker order is fully filled — update position tracker
                        if !completed.is_exit {
                            // Entry fill: create/update position
                            // price_cents already holds the correct side cost
                            // (NO cost for NO orders, YES cost for YES orders)
                            let entry_price = completed.price_cents as f64 / 100.0;
                            let mut guard = position_tracker.write().await;
                            let pos = guard.get_or_create(&completed.ticker, &completed.question);
                            // Belt-and-suspenders: skip if position already has
                            // contracts on this side (maintenance may have created it first)
                            let already_has = if completed.side == "yes" {
                                pos.kalshi_yes.contracts > 0.0
                            } else {
                                pos.kalshi_no.contracts > 0.0
                            };
                            if already_has {
                                // FIX: Instead of skipping, ADD the extra contracts so
                                // tracking matches Kalshi. This handles the case where a
                                // duplicate order slipped through the race guard.
                                let true_count = completed.total_count.min(completed.filled_count);
                                warn!(
                                    "  ⚠️ [MAKER FILL] {} {} {} — position already has {:.0} contracts, ADDING {} more (duplicate order fill)",
                                    completed.action, completed.ticker, completed.side,
                                    if completed.side == "yes" { pos.kalshi_yes.contracts } else { pos.kalshi_no.contracts },
                                    true_count,
                                );
                                if completed.side == "yes" {
                                    pos.kalshi_yes.add(true_count as f64, entry_price);
                                } else {
                                    pos.kalshi_no.add(true_count as f64, entry_price);
                                }
                                // Backfill metadata if missing (duplicate fill path)
                                if pos.entry_market_price == 0.0 && completed.signal_market_prob > 0.0 {
                                    pos.entry_market_price = completed.signal_market_prob;
                                }
                                if pos.entry_edge == 0.0 && completed.expected_edge.abs() > 0.0 {
                                    pos.entry_edge = completed.expected_edge.abs();
                                }
                                if pos.entry_prob == 0.0 && completed.signal_research_prob > 0.0 {
                                    pos.entry_prob = completed.signal_research_prob;
                                }
                                guard.save_async();
                            } else {
                            // Use total_count (not filled_count which may include WS over-count)
                            let true_count = completed.total_count.min(completed.filled_count);
                            if completed.side == "yes" {
                                pos.kalshi_yes.add(
                                    true_count as f64,
                                    entry_price,
                                );
                            } else {
                                pos.kalshi_no.add(
                                    true_count as f64,
                                    entry_price,
                                );
                            }
                            // Store event ticker for edge recalibration
                            if pos.event_ticker.is_empty() {
                                pos.event_ticker = completed.event_ticker.clone();
                            }
                            // Store strike distance from the original signal
                            if completed.strike_distance > 0.0 && pos.strike_distance == 0.0 {
                                pos.strike_distance = completed.strike_distance;
                            }
                            // Store signal metadata so dashboard shows correct entry info
                            if pos.entry_market_price == 0.0 && completed.signal_market_prob > 0.0 {
                                pos.entry_market_price = completed.signal_market_prob;
                            }
                            if pos.entry_edge == 0.0 && completed.expected_edge.abs() > 0.0 {
                                pos.entry_edge = completed.expected_edge.abs();
                            }
                            if pos.entry_prob == 0.0 && completed.signal_research_prob > 0.0 {
                                pos.entry_prob = completed.signal_research_prob;
                            }
                            if !pos.stat_model && completed.signal_stat_model {
                                pos.stat_model = completed.signal_stat_model;
                            }
                            // Maker fees are typically 0 but record whatever Kalshi reports
                            guard.save_async();

                            let amount = true_count as f64 * completed.price_cents as f64 / 100.0;
                            portfolio.record_open(amount, &completed.event_ticker, &completed.side);
                            *session_entry_counts.entry(completed.ticker.clone()).or_insert(0) += 1;

                            // Record entry in trade ledger (WS-detected fill)
                            {
                                let mut ledger = trade_ledger.write().await;
                                if !ledger.has_open(&completed.ticker) {
                                    let ws_fill_age_ms = completed.age_secs() * 1000;
                                    let mut record = crate::trade_ledger::TradeRecord::from_entry(
                                        &completed.ticker,
                                        &completed.event_ticker,
                                        &completed.question,
                                        &std::env::var("ALPHA_RUN").unwrap_or_default(),
                                        &completed.side,
                                        completed.signal_research_prob,
                                        completed.signal_market_prob,
                                        completed.expected_edge,
                                        completed.expected_edge.abs(),
                                        completed.signal_confidence,
                                        completed.signal_z_score,
                                        completed.signal_r_score,
                                        completed.signal_kelly,
                                        completed.signal_ev,
                                        completed.score,
                                        completed.signal_stat_model,
                                        completed.strike_distance,
                                        &completed.signal_reasoning,
                                        true_count as i32, entry_price, 0.0,
                                        completed.signal_volume_24h,
                                    );
                                    record.fill_route = "maker".to_string();
                                    record.fill_latency_ms = ws_fill_age_ms;
                                    record.entry_spread_cents = completed.entry_spread_cents;
                                    record.entry_bid_cents = completed.entry_bid_cents;
                                    record.entry_ask_cents = completed.entry_ask_cents;
                                    record.market_type = classify_market_type(&completed.ticker).to_string();
                                    ledger.record_entry(record);
                                }
                            }

                            info!(
                                "  ✅ [MAKER FILL] {} {} {} x{} @{}¢ — position opened",
                                completed.action, completed.side, completed.ticker,
                                true_count, completed.price_cents,
                            );
                            } // end else !already_has
                        } else {
                            // Exit fill: close position and calculate P&L from tracked entry cost
                            let sell_price = completed.price_cents as f64 / 100.0;
                            let mut guard = position_tracker.write().await;
                            // Use a block to limit the mutable borrow of pos
                            let exit_info: Option<(f64, f64, String, String, bool)> = {
                                let current_alpha = guard.alpha_run.clone();
                                if let Some(pos) = guard.positions_mut().get_mut(&completed.ticker) {
                                    let entry_cost = pos.total_cost();
                                    let pnl = sell_price * completed.filled_count as f64 - entry_cost;
                                    pos.realized_pnl = Some(pnl);
                                    pos.status = "closed".to_string();
                                    pos.closed_at = Some(chrono::Utc::now().to_rfc3339());
                                    let same_run = current_alpha.is_empty() || pos.alpha_run == current_alpha;
                                    Some((pnl, entry_cost, pos.event_ticker.clone(), completed.side.clone(), same_run))
                                } else {
                                    None
                                }
                            };
                            // pos borrow is now dropped, safe to access guard fields
                            if let Some((pnl, cost, event_ticker, side, same_run)) = exit_info {
                                if same_run {
                                    guard.daily_realized_pnl += pnl;
                                    guard.all_time_pnl += pnl;
                                }
                                guard.gc_resolved();
                                guard.save_sync(); // Critical PnL update
                                drop(guard);
                                if same_run {
                                    portfolio.record_pnl(pnl, cost, &event_ticker, &side);
                                }

                                // Record exit in trade ledger (WS-detected exit fill)
                                {
                                    let mut ledger = trade_ledger.write().await;
                                    ledger.record_exit(
                                        &completed.ticker, "exit_fill_ws",
                                        sell_price, 0.0, pnl, "",
                                    );
                                }

                                info!(
                                    "  ✅ [MAKER EXIT FILL] {} {} {} x{} @{}¢ — P&L: ${:.2} (entry cost: ${:.2})",
                                    completed.action, completed.side, completed.ticker,
                                    completed.filled_count, completed.price_cents,
                                    pnl, cost,
                                );
                            } else {
                                drop(guard);
                                info!(
                                    "  ✅ [MAKER EXIT FILL] {} {} {} x{} @{}¢ (position not found in tracker)",
                                    completed.action, completed.side, completed.ticker,
                                    completed.filled_count, completed.price_cents,
                                );
                            }
                        }
                    }
                }
            }
        }

        // ── Phase 1: Market discovery & signal generation ──────
        let markets = match kalshi_api.fetch_all_open_markets().await {
            Ok(m) => m,
            Err(e) => {
                warn!("[Cycle {}] Failed to fetch markets: {}. Retrying...", cycle, e);
                circuit_breaker.record_error();
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };

        info!("[Cycle {}] Fetched {} markets", cycle, markets.len());
        circuit_breaker.reset_errors(); // successful fetch → clear error streak

        // Collect tickers we already hold positions in (prevent re-buying)
        // Also include tickers exited THIS cycle to prevent immediate re-entry
        // (re-entry at stale book prices causes phantom gains and trailing stop loops)
        // IMPORTANT: include parked positions too — otherwise the bot re-enters
        // parked tickers every cycle, stacking contracts (15x bug).
        let held_tickers: std::collections::HashSet<String> = {
            let guard = position_tracker.read().await;
            let mut tickers: std::collections::HashSet<String> =
                guard.open_positions().iter().map(|p| p.market_id.clone()).collect();
            // Include parked positions to prevent re-entry stacking
            tickers.extend(guard.parked_positions().iter().map(|p| p.market_id.clone()));
            tickers.extend(exited_this_cycle.iter().cloned());
            if !exited_this_cycle.is_empty() {
                info!("[Cycle {}] Cooldown: blocking re-entry for {} recently exited ticker(s)",
                    cycle, exited_this_cycle.len());
            }
            tickers
        };

        // Collect event tickers we already hold positions in — count per event_ticker
        // so the decision engine can do exact-match per-event position limits.
        // Derive event from market_id: everything except the last "-SUFFIX" segment
        // e.g. KXBTCD-26MAR1217-T67999.99 → KXBTCD-26MAR1217
        let held_event_counts: std::collections::HashMap<String, usize> = {
            let guard = position_tracker.read().await;
            let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
            for p in guard.open_positions().iter().chain(guard.parked_positions().iter()) {
                let parts: Vec<&str> = p.market_id.rsplitn(2, '-').collect();
                if parts.len() == 2 {
                    *counts.entry(parts[1].to_string()).or_insert(0) += 1;
                }
            }
            for ticker in &exited_this_cycle {
                let parts: Vec<&str> = ticker.rsplitn(2, '-').collect();
                if parts.len() == 2 {
                    *counts.entry(parts[1].to_string()).or_insert(0) += 1;
                }
            }
            info!("[Cycle {}] held_event_counts: {:?}", cycle, counts);
            counts
        };

        // Track events where we already hold a YES bucket position.
        // The decision engine will limit to 1 YES bucket per cryptocurrency
        // (crypto events dedup by series like KXBTC; non-crypto still per-event).
        let held_yes_bucket_events: std::collections::HashSet<String> = {
            let guard = position_tracker.read().await;
            let mut events = std::collections::HashSet::new();
            for p in guard.open_positions().iter().chain(guard.parked_positions().iter()) {
                // YES bucket = ticker contains "-B" AND yes side has contracts
                if p.market_id.contains("-B") && p.kalshi_yes.contracts > p.kalshi_no.contracts {
                    let parts: Vec<&str> = p.market_id.rsplitn(2, '-').collect();
                    if parts.len() == 2 {
                        events.insert(crate::decision_engine::yes_bucket_dedup_key(parts[1]));
                    }
                }
            }
            if !events.is_empty() {
                info!("[Cycle {}] held_yes_bucket_events: {:?}", cycle, events);
            }
            events
        };

        // Build event→side map for portfolio coherence (same-event side lock).
        // If we hold NO on KXBTCD-26FEB2217-T66999, this records KXBTCD-26FEB2217 → NO.
        // The decision engine will then block YES signals on the same event.
        // If we hold both YES and NO on the same event (legacy), take the majority side.
        let held_event_sides: std::collections::HashMap<String, crate::decision_engine::TradeSide> = {
            let guard = position_tracker.read().await;
            let mut side_counts: std::collections::HashMap<String, (usize, usize)> = std::collections::HashMap::new();
            for p in guard.open_positions().iter().chain(guard.parked_positions().iter()) {
                let parts: Vec<&str> = p.market_id.rsplitn(2, '-').collect();
                if parts.len() == 2 {
                    let event = parts[1].to_string();
                    let entry = side_counts.entry(event).or_insert((0, 0));
                    if p.kalshi_yes.contracts > p.kalshi_no.contracts {
                        entry.0 += 1; // YES count
                    } else {
                        entry.1 += 1; // NO count
                    }
                }
            }
            side_counts.into_iter().map(|(event, (yes_count, no_count))| {
                let side = if yes_count > no_count {
                    crate::decision_engine::TradeSide::Yes
                } else {
                    crate::decision_engine::TradeSide::No
                };
                (event, side)
            }).collect()
        };

        // ── Compute side-adaptive stats from shadow resolved ──────
        let side_stats = {
            let window: usize = std::env::var("SIDE_ADAPTIVE_WINDOW")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(20);
            let shadow_read = shadow_tracker.read().await;
            crate::decision_engine::SideAdaptiveStats::from_resolved(
                shadow_read.resolved_positions(),
                window,
            )
        };
        if let (Some(yes_wr), Some(no_wr)) = (side_stats.yes_wr, side_stats.no_wr) {
            debug!("[Main] Side adaptive: YES WR={:.1}% (n={}) | NO WR={:.1}% (n={})",
                yes_wr * 100.0, side_stats.yes_n, no_wr * 100.0, side_stats.no_n);
        }

        let markets_for_shadow = markets.clone();
        let (signals, shadow_candidates) = match tokio::time::timeout(
            Duration::from_secs(120),
            engine.evaluate_markets(
                markets,
                &portfolio,
                news_provider.as_ref(),
                &held_tickers,
                &held_event_counts,
                &held_event_sides,
                &held_yes_bucket_events,
                &side_stats,
            ),
        ).await {
            Ok(result) => result,
            Err(_) => {
                error!("[Cycle {}] evaluate_markets() timed out after 120s — skipping cycle", cycle);
                continue;
            }
        };

        // ── Feed shadow candidates to shadow tracker ──────────────
        // Optionally exclude categories that are just noise (e.g. Sports).
        // Set SHADOW_EXCLUDE_CATEGORIES=Sports,Culture in .env to skip them.
        let shadow_exclude: std::collections::HashSet<String> = std::env::var("SHADOW_EXCLUDE_CATEGORIES")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        // Build live tickers set before locking shadow tracker
        let live_tickers: std::collections::HashSet<String> = markets_for_shadow.iter()
            .map(|m| m.ticker.clone())
            .collect();

        // Query Kalshi API for settlement results of markets that have vanished.
        // This is done outside the shadow write-lock to avoid holding it during I/O.
        let settlement_results: std::collections::HashMap<String, String> = {
            let lookup_fut = async {
                let shadow_read = shadow_tracker.read().await;
                let missing = shadow_read.get_missing_tickers(&live_tickers, 4 * 3600);
                drop(shadow_read);

                let mut results = std::collections::HashMap::new();
                // Cap at 50 per cycle to avoid API rate limits; remainder handled next cycle
                let batch_size = missing.len().min(50);
                for ticker in missing.iter().take(batch_size) {
                    match kalshi_api.get_market(ticker).await {
                        Ok(market) => {
                            if let Some(ref result) = market.result {
                                if !result.is_empty() {
                                    results.insert(ticker.clone(), result.clone());
                                }
                            }
                        }
                        Err(e) => {
                            debug!("[Shadow] Failed to look up market {}: {}", ticker, e);
                        }
                    }
                }
                if missing.len() > batch_size {
                    info!("[Shadow] Looked up {}/{} missing markets (capped per cycle)",
                        batch_size, missing.len());
                } else if !results.is_empty() {
                    info!("[Shadow] Got {} settlement results from API", results.len());
                }
                results
            };
            match tokio::time::timeout(Duration::from_secs(60), lookup_fut).await {
                Ok(results) => results,
                Err(_) => {
                    warn!("[Shadow] Settlement lookups timed out after 60s — skipping this cycle");
                    std::collections::HashMap::new()
                }
            }
        };

        {
            let mut shadow = shadow_tracker.write().await;
            for candidate in &shadow_candidates {
                if shadow_exclude.contains(&candidate.category) {
                    continue;
                }
                shadow.log_candidate(candidate);
                // Only open shadow positions for candidates that were fully analyzed
                // (have a side determined). Pre-filter blocked candidates without a
                // side are noise — no probability, no edge, no directional bet.
                // They're still logged to the JSONL for offline analysis.
                if candidate.side.is_empty() {
                    continue;
                }
                // Multi-position model: one shadow per ticker+side.
                // YES and NO for the same ticker coexist independently,
                // both running to settlement for full lifecycle data.
                if !shadow.has_position(&candidate.ticker, &candidate.side) {
                    shadow.open_position(candidate);
                } else if candidate.passed_all_filters {
                    // Upgrade: a later evaluation passed all filters for a
                    // position that may have been recorded as blocked in an
                    // earlier cycle.  Fix the stale metadata so shadow
                    // accurately reflects that live also took this trade.
                    shadow.upgrade_live_status(&candidate.ticker, &candidate.side);
                }
            }
            // Update all shadow positions with latest live prices.
            // WS cache only has tickers for real open positions, so
            // supplement with REST API market data for shadow-only tickers.
            let price_snap = live_prices.read().await;
            let mut merged_prices: std::collections::HashMap<String, crate::ws_monitor::LivePrice> =
                price_snap.clone();
            drop(price_snap);
            for m in &markets_for_shadow {
                if !merged_prices.contains_key(&m.ticker) {
                    // Use the same price extraction logic as extract_market_price()
                    // in decision_engine.rs: last_price first, then bid/ask mid.
                    // This ensures entry price and update price use the same methodology.
                    let yes_price = if let Some(lp) = m.last_price {
                        if lp > 0 && lp < 100 { lp as f64 / 100.0 } else { 0.0 }
                    } else if let (Some(b), Some(a)) = (m.yes_bid, m.yes_ask) {
                        if b > 0 || a > 0 { (b + a) as f64 / 200.0 } else { 0.0 }
                    } else {
                        0.0
                    };
                    if yes_price > 0.0 {
                        merged_prices.insert(m.ticker.clone(), crate::ws_monitor::LivePrice {
                            ticker: m.ticker.clone(),
                            yes_bid: m.yes_bid,
                            yes_ask: m.yes_ask,
                            last_price: m.last_price,
                            yes_price,
                            updated_at: chrono::Utc::now(),
                        });
                    }
                }
            }
            // Build volume map from REST API market data
            let volume_map: std::collections::HashMap<String, u64> = markets_for_shadow.iter()
                .filter_map(|m| m.volume_24h.map(|v| (m.ticker.clone(), v)))
                .collect();
            shadow.update_prices(&merged_prices, &volume_map);
            // Detect shadow positions whose markets have settled (vanished from API)
            // Uses settlement results from Kalshi API lookups done above
            shadow.resolve_missing_markets(&live_tickers, &settlement_results);
            // Enrich recently resolved weather positions with settlement temperature
            {
                let wx_cities = shadow.recently_resolved_weather_cities();
                if !wx_cities.is_empty() {
                    let mut city_temps = std::collections::HashMap::new();
                    for city in &wx_cities {
                        let obs = market_data_hub.weather.fetch_metar(city).await;
                        if let Some(primary) = obs.iter().find(|o| o.is_primary) {
                            city_temps.insert(city.clone(), primary.temp_f);
                        }
                    }
                    if !city_temps.is_empty() {
                        shadow.set_settlement_temps(&city_temps);
                    }
                }
            }
            // Cleanup stale positions (>48h)
            shadow.cleanup_stale(48.0);
            // Trim resolved list to bound memory
            shadow.trim_resolved();
            shadow.save();
        }

        info!("[Cycle {}] Generated {} trade signals, {} shadow candidates", cycle, signals.len(), shadow_candidates.len());

        // ── BETA3: Update Market Regime + Dynamic Config ──────────
        // Collect cross-asset momentum from shadow candidates (enrichment data)
        {
            let mut asset_momentum: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
            for sc in &shadow_candidates {
                if let Some(m4h) = sc.momentum_4h {
                    if m4h != 0.0 && !sc.category.is_empty() {
                        let asset = sc.event_ticker.split('-').next().unwrap_or("").to_string();
                        if !asset.is_empty() {
                            asset_momentum.entry(asset).or_insert(m4h);
                        }
                    }
                }
            }
            if !asset_momentum.is_empty() {
                market_regime.update_consensus(asset_momentum);
            }

            // Collect news headlines for sentiment analysis from NewsAPI cache
            let headlines = news_provider.cached_headlines().await;
            if !headlines.is_empty() {
                market_regime.update_news_sentiment(&headlines);
            }

            // Update VIX from TwelveData cache (if available), fall back to FRED VIXCLS
            let mut got_vix = false;
            if market_data_hub.twelvedata.is_available() {
                // Ensure cache is populated — refresh_all() skips if already fresh
                market_data_hub.twelvedata.refresh_all().await;
                if let Some(vix) = market_data_hub.twelvedata.get_cached_price("VIX").await {
                    market_regime.update_vix(vix);
                    got_vix = true;
                }
            }
            if !got_vix {
                // Fallback: FRED VIXCLS (daily, delayed but better than N/A)
                if let Some(vix) = market_data_hub.fred.fetch_vix().await {
                    market_regime.update_vix(vix);
                }
            }

            market_regime.compute_regime();
            dynamic_config = DynamicConfig::from_regime(&market_regime);
            dynamic_config.log_summary();
        }

        // Stamp each signal with regime context
        let mut signals: Vec<_> = signals.into_iter().map(|mut s| {
            s.entry_regime = market_regime.state.to_string();
            s.entry_consensus = market_regime.consensus.consensus_score;
            s.entry_news_sentiment = market_regime.news.score;
            s
        }).collect();

        // ── Priority sort: strike_distance primary (data shows 6.8x PnL/trade at 4-5% vs 0.2-0.5%) ──
        // When multiple signals compete for limited cap slots (per-event, per-category,
        // per-hour), signals closer to the strike (higher strike_distance) should get
        // priority. This is the #1 predictor of trade quality from shadow analysis.
        signals.sort_by(|a, b| {
            // Primary: higher strike_distance first (closer to strike = better)
            let sd_cmp = b.strike_distance.partial_cmp(&a.strike_distance)
                .unwrap_or(std::cmp::Ordering::Equal);
            if sd_cmp != std::cmp::Ordering::Equal {
                return sd_cmp;
            }
            // Tiebreaker: higher composite score
            b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal)
        });
        if signals.len() > 1 {
            info!("[Cycle {}] Signals sorted by strike_dist: top={:.2}%/{:.2} bottom={:.2}%/{:.2} ({}→{})",
                cycle,
                signals.first().map(|s| s.strike_distance * 100.0).unwrap_or(0.0),
                signals.first().map(|s| s.score).unwrap_or(0.0),
                signals.last().map(|s| s.strike_distance * 100.0).unwrap_or(0.0),
                signals.last().map(|s| s.score).unwrap_or(0.0),
                signals.first().map(|s| s.ticker.as_str()).unwrap_or(""),
                signals.last().map(|s| s.ticker.as_str()).unwrap_or(""));
        }

        // ── In-cycle cap counters: track orders placed THIS cycle ──
        // Position tracker counts only reflect pre-cycle state. These counters
        // increment as we place orders within the cycle, so subsequent signals
        // see the updated counts and respect caps even in the same batch.
        let mut cycle_placed_hourly: usize = 0;
        let mut cycle_placed_hourly_crypto: usize = 0;
        let mut cycle_placed_hourly_finance: usize = 0;
        let mut cycle_placed_daily: usize = 0;
        let mut cycle_placed_daily_crypto: usize = 0;
        let mut cycle_placed_daily_finance: usize = 0;
        let mut cycle_placed_daily_commodities: usize = 0;
        let mut cycle_placed_weekly: usize = 0;
        let mut cycle_placed_fifteenmin: usize = 0;
        let mut cycle_placed_events: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

        // Far-strike reserve: dedicated slots that bypass normal caps.
        // High-SD trades (≥2%) are 17× more profitable per trade but get
        // crowded out by close strikes consuming all cap slots first.
        // Counters (far_strike_daily_used, far_strike_hourly_used) live outside
        // the cycle loop and reset on day/hour boundaries.
        let far_strike_min_sd: f64 = std::env::var("FAR_STRIKE_MIN_SD")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(0.02); // 2%
        let far_strike_daily_reserve: usize = std::env::var("FAR_STRIKE_DAILY_RESERVE")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(3);
        let far_strike_hourly_reserve: usize = std::env::var("FAR_STRIKE_HOURLY_RESERVE")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(1);

        let mut executed = 0;
        let signal_count = signals.len();
        for signal in &mut signals {
            // Emergency pause check — dashboard kill switch
            if trading_paused.load(Ordering::SeqCst) {
                warn!("[Cycle {}] ⏸ Trading PAUSED — skipping all new entries", cycle);
                break;
            }
            if circuit_breaker.is_halted() {
                warn!("Circuit breaker halted during execution");
                break;
            }
            if let Some(reason) = circuit_breaker.check_and_trip().await {
                warn!("Circuit breaker tripped: {:?}", reason);
                break;
            }

            // ── Regime Detection: log regime state but do NOT block entries ──
            // (Data shows regime gating destroys value — shadow-only trades outperform)
            if regime_detector.is_cautious() {
                info!("  ℹ {}: REGIME CAUTIOUS ({}/{} recent losses) — proceeding anyway (gate disabled)",
                    signal.ticker, regime_detector.recent_losses(), regime_detector.window_size());
            }

            // Beta3: regime engine toggle (read once per signal, used multiple places)
            let regime_enabled = std::env::var("REGIME_ENGINE_ENABLED")
                .unwrap_or_else(|_| "true".to_string()) == "true";

            // Beta3: DynamicConfig edge gate — DISABLED (regime tracks but doesn't gate)
            // Base MIN_EDGE_STAT from .env still applies upstream in decision_engine
            if regime_enabled && signal.stat_model && signal.risk.abs_edge < dynamic_config.min_edge_stat {
                info!("  ℹ {}: edge {:.1}% < regime min {:.1}% ({:?}) — proceeding anyway (gate disabled)",
                    signal.ticker, signal.risk.abs_edge * 100.0,
                    dynamic_config.min_edge_stat * 100.0,
                    market_regime.current_state());
                // continue;  // Disabled: let base .env filter handle this
            }

            // Global position ceiling — log only, per-type limits do the gating
            // (so hourly can still trade even if daily/weekly are maxed out)
            {
                let guard = position_tracker.read().await;
                let total = guard.open_positions().len() + guard.parked_positions().len();
                if total >= portfolio.config.max_positions {
                    info!("Total positions ({}/{}) at/above cap — per-type limits apply",
                        total, portfolio.config.max_positions);
                }
            }

            // ── Per-type position limits: daily (per-category) vs hourly ──
            let max_weekly: usize = std::env::var("MAX_POSITIONS_WEEKLY")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(15);
            let max_daily: usize = std::env::var("MAX_POSITIONS_DAILY")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(100);
            let max_hourly: usize = std::env::var("MAX_POSITIONS_HOURLY")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(20);
            let max_fifteenmin: usize = std::env::var("MAX_POSITIONS_FIFTEENMIN")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(0);

            // Beta3: Regime position multiplier — DISABLED (always use raw .env caps)
            // Regime still computes in circuit_breaker for logging/shadow tracking
            if regime_enabled {
                let m = dynamic_config.position_size_multiplier;
                if m < 1.0 {
                    info!("  ℹ Regime multiplier {:.2}x ({:?}) — ignored, using raw caps",
                        m, market_regime.current_state());
                }
            }
            let (max_weekly, max_daily, max_hourly, max_fifteenmin) =
                (max_weekly, max_daily, max_hourly, max_fifteenmin);

            // Per-category daily caps (within the overall daily cap)
            let max_daily_crypto: usize = std::env::var("MAX_DAILY_CRYPTO")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(max_daily);
            let max_daily_finance: usize = std::env::var("MAX_DAILY_FINANCE")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(max_daily);
            let max_daily_commodities: usize = std::env::var("MAX_DAILY_COMMODITIES")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(20);

            // Per-category hourly caps (within the overall hourly cap)
            let max_hourly_crypto: usize = std::env::var("MAX_HOURLY_CRYPTO")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(max_hourly);
            let max_hourly_finance: usize = std::env::var("MAX_HOURLY_FINANCE")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(max_hourly);

            let signal_type = classify_market_type(&signal.ticker);
            let signal_cat = crate::event_manager::MarketCategory::from_context(&signal.ticker, &signal.question);
            let signal_cat_str = signal_cat.to_string();

            let (weekly_count, daily_count, hourly_count, fifteenmin_count, daily_crypto, daily_finance, daily_commodities, hourly_crypto, hourly_finance) = {
                let guard = position_tracker.read().await;
                let mut wk = 0usize;
                let mut dy = 0usize;
                let mut hr = 0usize;
                let mut fm = 0usize;
                let mut dy_crypto = 0usize;
                let mut dy_finance = 0usize;
                let mut dy_commodities = 0usize;
                let mut hr_crypto = 0usize;
                let mut hr_finance = 0usize;
                for p in guard.open_positions().into_iter().chain(guard.parked_positions().into_iter()) {
                    let mt = classify_market_type(&p.market_id);
                    match mt {
                        "weekly" => wk += 1,
                        "fifteenmin" => fm += 1,
                        "hourly" => {
                            hr += 1;
                            // Count per-category for hourly positions
                            let p_cat = crate::event_manager::MarketCategory::from_context(&p.market_id, "");
                            match p_cat {
                                crate::event_manager::MarketCategory::Crypto => hr_crypto += 1,
                                crate::event_manager::MarketCategory::Finance => hr_finance += 1,
                                _ => {},
                            }
                        },
                        _ => {
                            dy += 1;
                            // Count per-category for daily positions
                            let p_cat = crate::event_manager::MarketCategory::from_context(&p.market_id, "");
                            match p_cat {
                                crate::event_manager::MarketCategory::Crypto => dy_crypto += 1,
                                crate::event_manager::MarketCategory::Finance => dy_finance += 1,
                                crate::event_manager::MarketCategory::Commodities => dy_commodities += 1,
                                _ => {},
                            }
                        },
                    }
                }
                (wk, dy, hr, fm, dy_crypto, dy_finance, dy_commodities, hr_crypto, hr_finance)
            };

            // Add in-cycle placements to position tracker counts for accurate cap enforcement
            let weekly_count = weekly_count + cycle_placed_weekly;
            let daily_count = daily_count + cycle_placed_daily;
            let hourly_count = hourly_count + cycle_placed_hourly;
            let fifteenmin_count = fifteenmin_count + cycle_placed_fifteenmin;
            let daily_crypto = daily_crypto + cycle_placed_daily_crypto;
            let daily_finance = daily_finance + cycle_placed_daily_finance;
            let daily_commodities = daily_commodities + cycle_placed_daily_commodities;
            let hourly_crypto = hourly_crypto + cycle_placed_hourly_crypto;
            let hourly_finance = hourly_finance + cycle_placed_hourly_finance;

            // Per-event in-cycle count: add to held_event_counts snapshot
            let event_key_for_cap = {
                let parts: Vec<&str> = signal.ticker.rsplitn(2, '-').collect();
                if parts.len() == 2 { parts[1].to_string() } else { signal.ticker.clone() }
            };
            let cycle_event_placed = cycle_placed_events.get(&event_key_for_cap).copied().unwrap_or(0);

            if signal_type == "weekly" && weekly_count >= max_weekly {
                info!("  ⚠ {}: WEEKLY slot limit reached ({}/{}), skipping",
                    signal.ticker, weekly_count, max_weekly);
                continue;
            }
            // Far-strike reserve: allow high-SD signals to bypass normal caps
            let is_far_strike = signal.stat_model && signal.strike_distance >= far_strike_min_sd;

            if signal_type == "daily" && daily_count >= max_daily {
                // Check if this qualifies for far-strike reserve
                if is_far_strike && far_strike_daily_used < far_strike_daily_reserve {
                    info!("  ✦ {}: DAILY cap full ({}/{}) but using FAR-STRIKE reserve ({}/{}, SD={:.2}%)",
                        signal.ticker, daily_count, max_daily,
                        far_strike_daily_used + 1, far_strike_daily_reserve,
                        signal.strike_distance * 100.0);
                    // Don't skip — let it through on far-strike reserve
                } else {
                    info!("  ⚠ {}: DAILY slot limit reached ({}/{}), skipping",
                        signal.ticker, daily_count, max_daily);
                    continue;
                }
            }
            // Per-category daily caps
            if signal_type == "daily" {
                let (cat_count, cat_cap) = match signal_cat {
                    crate::event_manager::MarketCategory::Crypto => (daily_crypto, max_daily_crypto),
                    crate::event_manager::MarketCategory::Finance => (daily_finance, max_daily_finance),
                    crate::event_manager::MarketCategory::Commodities => (daily_commodities, max_daily_commodities),
                    _ => (0, max_daily), // other categories use overall cap
                };
                if cat_count >= cat_cap {
                    // Far-strike reserve also bypasses per-category caps
                    if is_far_strike && far_strike_daily_used < far_strike_daily_reserve {
                        info!("  ✦ {}: DAILY {} cap full ({}/{}) but using FAR-STRIKE reserve (SD={:.2}%)",
                            signal.ticker, signal_cat_str, cat_count, cat_cap,
                            signal.strike_distance * 100.0);
                    } else {
                        info!("  ⚠ {}: DAILY {} cap reached ({}/{}), skipping",
                            signal.ticker, signal_cat_str, cat_count, cat_cap);
                        continue;
                    }
                }
            }
            if signal_type == "hourly" && hourly_count >= max_hourly {
                if is_far_strike && far_strike_hourly_used < far_strike_hourly_reserve {
                    info!("  ✦ {}: HOURLY cap full ({}/{}) but using FAR-STRIKE reserve ({}/{}, SD={:.2}%)",
                        signal.ticker, hourly_count, max_hourly,
                        far_strike_hourly_used + 1, far_strike_hourly_reserve,
                        signal.strike_distance * 100.0);
                } else {
                    info!("  ⚠ {}: HOURLY slot limit reached ({}/{}), skipping",
                        signal.ticker, hourly_count, max_hourly);
                    continue;
                }
            }
            // Per-category hourly caps
            if signal_type == "hourly" {
                let (cat_count, cat_cap) = match signal_cat {
                    crate::event_manager::MarketCategory::Crypto => (hourly_crypto, max_hourly_crypto),
                    crate::event_manager::MarketCategory::Finance => (hourly_finance, max_hourly_finance),
                    _ => (0, max_hourly), // other categories use overall cap
                };
                if cat_count >= cat_cap {
                    if is_far_strike && far_strike_hourly_used < far_strike_hourly_reserve {
                        info!("  ✦ {}: HOURLY {} cap full ({}/{}) but using FAR-STRIKE reserve (SD={:.2}%)",
                            signal.ticker, signal_cat_str, cat_count, cat_cap,
                            signal.strike_distance * 100.0);
                    } else {
                        info!("  ⚠ {}: HOURLY {} cap reached ({}/{}), skipping",
                            signal.ticker, signal_cat_str, cat_count, cat_cap);
                        continue;
                    }
                }
            }
            if signal_type == "fifteenmin" && fifteenmin_count >= max_fifteenmin {
                info!("  ⚠ {}: FIFTEENMIN slot limit reached ({}/{}), skipping",
                    signal.ticker, fifteenmin_count, max_fifteenmin);
                continue;
            }

            // ── Per-event cap (in-cycle enforced) ──
            // The decision engine checks held_event_counts at cycle start, but all
            // signals from one event pass through before any are placed. This check
            // adds in-cycle tracking so the 2nd, 3rd, ... signals for the same event
            // see the updated count after the 1st was placed.
            {
                let max_positions_per_event: usize = std::env::var("MAX_POSITIONS_PER_EVENT")
                    .ok().and_then(|v| v.parse().ok()).unwrap_or(5);
                // Far-strike signals get 1 extra slot per event beyond the normal cap.
                // This allows e.g. 2 normal + 1 far-strike = 3 per event, giving:
                // 3 threshold strikes + 1 bucket ≈ 4 per crypto event per hour.
                let far_strike_per_event_extra: usize = std::env::var("FAR_STRIKE_PER_EVENT_EXTRA")
                    .ok().and_then(|v| v.parse().ok()).unwrap_or(1);
                let effective_per_event_cap = if is_far_strike {
                    max_positions_per_event + far_strike_per_event_extra
                } else {
                    max_positions_per_event
                };
                let pre_cycle_event_count = held_event_counts.get(&event_key_for_cap).copied().unwrap_or(0);
                let total_event_count = pre_cycle_event_count + cycle_event_placed;
                if total_event_count >= effective_per_event_cap {
                    info!("  ⚠ {}: PER-EVENT cap reached ({}/{}, +{} this cycle), skipping",
                        signal.ticker, total_event_count, effective_per_event_cap, cycle_event_placed);
                    continue;
                }
                if is_far_strike && total_event_count >= max_positions_per_event {
                    info!("  ✦ {}: PER-EVENT normal cap full ({}/{}) but using FAR-STRIKE extra slot (SD={:.2}%)",
                        signal.ticker, total_event_count, max_positions_per_event,
                        signal.strike_distance * 100.0);
                }
            }

            // Sync portfolio counter with tracker (accounts for parked positions freeing slots)
            portfolio.open_positions = position_tracker.read().await.open_positions().len();

            // ── Shadow Gate REMOVED (2026-03-25) ──
            // Analysis showed shadow gate was blocking 95% of qualified signals with
            // zero quality benefit (93.2% WR with gate vs 93.1% without). The engine's
            // own filters (edge, price, risk) are now mature enough to stand alone.
            // Shadow tracking continues for analytics but no longer gates live entry.

            // ── Weather Exclusion: block weather markets from live trading ──
            // Weather markets (KXHIGH/KXLOW) are tracked in shadow for analysis
            // but excluded from live until we have enough shadow data to validate.
            if signal.ticker.starts_with("KXHIGH") || signal.ticker.starts_with("KXLOW") {
                info!("  ⚠ {}: weather market — shadow-only, skipping live entry", signal.ticker);
                continue;
            }

            // ── Volume Floor: block live entry on 0-volume markets ──
            // Vol=0 trades are net negative in live (confirmed: 156 trades, NET -$1.04).
            // These are phantom markets with no real liquidity.
            // Exception: hourly crypto markets are freshly created each hour and
            // legitimately have vol=0 at start. They have AMM liquidity on Kalshi.
            {
                let signal_is_hourly = (classify_market_type(&signal.ticker) == "hourly" || classify_market_type(&signal.ticker) == "fifteenmin");
                let min_live_vol: u64 = if signal_is_hourly {
                    std::env::var("MIN_HOURLY_LIVE_VOLUME")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(0)
                } else {
                    std::env::var("MIN_LIVE_VOLUME")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(1)
                };
                if signal.volume_24h < min_live_vol {
                    info!(
                        "  ⚠ {}: vol={} < {} — skipping live entry (phantom market)",
                        signal.ticker, signal.volume_24h, min_live_vol,
                    );
                    continue;
                }
            }

            // ── Strike Distance Floor: block trades too close to the strike ──
            // Strategy analysis shows 90.7% WR requires SD >= 0.50%.
            // Near-strike positions have extreme gamma risk — small price moves
            // cause large swings. Hourly markets are exempt — short-expiry markets
            // naturally cluster near-money and the stat model accounts for it.
            {
                let signal_is_hourly = (classify_market_type(&signal.ticker) == "hourly" || classify_market_type(&signal.ticker) == "fifteenmin");
                let min_sd: f64 = if signal_is_hourly {
                    std::env::var("HOURLY_MIN_LIVE_STRIKE_DISTANCE")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(0.005)
                } else {
                    std::env::var("MIN_LIVE_STRIKE_DISTANCE")
                        .ok().and_then(|v| v.parse().ok()).unwrap_or(0.005)
                };
                if signal.strike_distance >= 0.0 && signal.strike_distance < min_sd {
                    info!(
                        "  ⚠ {}: sd={:.3}% < {:.3}% min — skipping (near-strike gamma risk{})",
                        signal.ticker, signal.strike_distance * 100.0, min_sd * 100.0,
                        if signal_is_hourly { ", hourly" } else { "" },
                    );
                    {
                        let mut shadow = shadow_tracker.write().await;
                        let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                            signal, &format!("live_sd_floor:{:.3}%<{:.3}%",
                                signal.strike_distance * 100.0, min_sd * 100.0),
                        );
                        if !shadow.has_position(&candidate.ticker, &candidate.side) {
                            shadow.open_position(&candidate);
                        }
                    }
                    continue;
                }
            }

            if let Err(reason) = portfolio.can_open_position(&signal.event_ticker) {
                debug!("Portfolio constraint: {}", reason);
                // Shadow: mark this signal as blocked by portfolio constraint
                {
                    let mut shadow = shadow_tracker.write().await;
                    let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                        signal, &format!("portfolio: {}", reason),
                    );
                    if !shadow.has_position(&candidate.ticker, &candidate.side) {
                        shadow.open_position(&candidate);
                    }
                }
                continue;
            }

            let mut side_str = match signal.side {
                TradeSide::Yes => "yes",
                TradeSide::No => "no",
            };

            if let Err(reason) = portfolio.check_directional_limit(
                &signal.event_ticker, side_str, signal.amount,
            ) {
                info!("  ⚠ {}: {}", signal.ticker, reason);
                // Shadow: track directional-limit blocks
                {
                    let mut shadow = shadow_tracker.write().await;
                    let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                        signal, &format!("directional_limit: {}", reason),
                    );
                    if !shadow.has_position(&candidate.ticker, &candidate.side) {
                        shadow.open_position(&candidate);
                    }
                }
                continue;
            }

            // Check stop-loss cooldown: block re-entry for ticker AND sibling markets in same event
            {
                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
                let event_key = extract_event_from_ticker(&signal.ticker);
                let ticker_blocked = stop_loss_cooldowns.get(&signal.ticker)
                    .map_or(false, |&cu| now_secs < cu);
                let event_blocked = stop_loss_cooldowns.get(&event_key)
                    .map_or(false, |&cu| now_secs < cu);
                if ticker_blocked || event_blocked {
                    let cooldown_until = stop_loss_cooldowns.get(&signal.ticker)
                        .or_else(|| stop_loss_cooldowns.get(&event_key))
                        .copied().unwrap_or(0);
                    let remaining = cooldown_until.saturating_sub(now_secs);
                    info!("  ⚠ {}: stop-loss cooldown active ({}s remaining, event={})",
                        signal.ticker, remaining, event_key);
                    // Shadow: track stop-loss cooldown blocks to find optimal cooldown duration
                    {
                        let mut shadow = shadow_tracker.write().await;
                        let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                            signal, &format!("sl_cooldown:{}s_remaining", remaining),
                        );
                        if !shadow.has_position(&candidate.ticker, &candidate.side) {
                            shadow.open_position(&candidate);
                        }
                    }
                    continue;
                }
            }

            // Check session re-entry cap: prevent excessive fills on the same ticker
            {
                let count = session_entry_counts.get(&signal.ticker).copied().unwrap_or(0);
                if count >= MAX_SESSION_ENTRIES_PER_TICKER {
                    info!("  ⚠ {}: session re-entry cap reached ({}/{} fills this session)",
                        signal.ticker, count, MAX_SESSION_ENTRIES_PER_TICKER);
                    // Shadow: track session cap blocks
                    {
                        let mut shadow = shadow_tracker.write().await;
                        let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                            signal, &format!("session_cap:{}/{}", count, MAX_SESSION_ENTRIES_PER_TICKER),
                        );
                        if !shadow.has_position(&candidate.ticker, &candidate.side) {
                            shadow.open_position(&candidate);
                        }
                    }
                    continue;
                }
            }

            // Check per-ticker stale-cancel cooldown (avoid re-entering illiquid tickers)
            {
                let mgr = order_manager.read().await;
                if mgr.is_stale_cooldown(&signal.ticker) {
                    info!("  ⚠ {}: stale-cancel cooldown active (unfilled order recently expired)", signal.ticker);
                    // Shadow: track stale-cancel cooldown blocks
                    drop(mgr); // release read lock before acquiring shadow write lock
                    {
                        let mut shadow = shadow_tracker.write().await;
                        let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                            signal, "stale_cancel_cooldown",
                        );
                        if !shadow.has_position(&candidate.ticker, &candidate.side) {
                            shadow.open_position(&candidate);
                        }
                    }
                    continue;
                }
            }

            // ── Category exclusion: shadow-only categories ──────────────
            // Some categories (e.g. new Commodities/Forex) should only be shadow-tracked
            // until validated. Weather was the first. Check LIVE_EXCLUDE_CATEGORIES env var.
            {
                let cat = crate::event_manager::MarketCategory::from_context(&signal.ticker, &signal.question);
                let excluded_cats: Vec<String> = std::env::var("LIVE_EXCLUDE_CATEGORIES")
                    .unwrap_or_default()
                    .split(',')
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
                let cat_str = cat.to_string().to_lowercase();
                if excluded_cats.contains(&cat_str) {
                    info!("  ⚠ {}: category {} excluded from live trading (shadow only)", signal.ticker, cat);
                    {
                        let mut shadow = shadow_tracker.write().await;
                        let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                            signal, &format!("live_exclude_category:{}", cat),
                        );
                        if !shadow.has_position(&candidate.ticker, &candidate.side) {
                            shadow.open_position(&candidate);
                        }
                    }
                    continue;
                }
            }

            // ── Ticker-prefix exclusion ─────────────────────────────────
            // Block specific ticker prefixes (e.g. KXINXU) without excluding
            // the entire category they belong to.
            {
                let excluded_prefixes: Vec<String> = std::env::var("LIVE_EXCLUDE_TICKER_PREFIXES")
                    .unwrap_or_default()
                    .split(',')
                    .map(|s| s.trim().to_uppercase())
                    .filter(|s| !s.is_empty())
                    .collect();
                let ticker_upper = signal.ticker.to_uppercase();
                if let Some(prefix) = excluded_prefixes.iter().find(|p| ticker_upper.starts_with(p.as_str())) {
                    info!("  ⚠ {}: ticker prefix {} excluded from live trading (shadow only)", signal.ticker, prefix);
                    {
                        let mut shadow = shadow_tracker.write().await;
                        let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                            signal, &format!("live_exclude_prefix:{}", prefix),
                        );
                        if !shadow.has_position(&candidate.ticker, &candidate.side) {
                            shadow.open_position(&candidate);
                        }
                    }
                    continue;
                }
            }

            audit.log_signal(signal, "PENDING");

            if dry_run {
                // ── Paper Fill Simulator: volume-based skip ──
                if paper_fill.should_skip_entry(&signal.ticker, signal.volume_24h, cycle) {
                    info!(
                        "  [SIM SKIP] {} — low volume ({}) → simulated unfilled order",
                        signal.ticker, signal.volume_24h,
                    );
                    audit.log_signal(signal, "SIM_UNFILLED");
                    continue;
                }

                // ── Paper Fill Simulator: spread penalty ──
                let sim_entry_price = paper_fill.adjust_entry_price(
                    signal.risk.market_prob, side_str,
                );
                let spread_cost_dollars = (sim_entry_price - signal.risk.market_prob).abs()
                    * signal.contracts as f64;

                info!(
                    "  [SIM] {} {} ${:.2} ({} contracts @ {}c{}) | score={:.1} edge={:.1}% vol24h={}",
                    signal.side,
                    signal.ticker,
                    signal.amount,
                    signal.contracts,
                    signal.price_cents,
                    if paper_fill.enabled {
                        format!(" → sim {}c", (sim_entry_price * 100.0).round() as i64)
                    } else {
                        String::new()
                    },
                    signal.score,
                    signal.risk.edge * 100.0,
                    signal.volume_24h,
                );

                // Maker fees are ~0 but keep the estimator for dry run tracking
                let entry_fee = crate::config::estimate_kalshi_maker_fee(
                    signal.contracts as f64,
                    signal.price_cents as f64,
                );

                // ── Guard: reject zero-price entries (API data corruption) ──
                if sim_entry_price <= 0.0 || sim_entry_price >= 1.0 {
                    warn!(
                        "  ❌ [SIM] {} — invalid entry price {:.4} (market_prob={:.4}), skipping to prevent data corruption",
                        signal.ticker, sim_entry_price, signal.risk.market_prob,
                    );
                    audit.log_signal(signal, "INVALID_PRICE");
                    continue;
                }

                {
                    let mut guard = position_tracker.write().await;
                    let pos = guard.get_or_create(&signal.ticker, &signal.question);
                    // Guard: skip if position already has contracts on this side
                    // (prevents stacking on parked/existing positions)
                    let already_has = match signal.side {
                        TradeSide::Yes => pos.kalshi_yes.contracts > 0.0,
                        TradeSide::No => pos.kalshi_no.contracts > 0.0,
                    };
                    if already_has {
                        info!(
                            "  ⚠️ [SIM] {} {} — position already has {:.0} contracts, skipping duplicate",
                            signal.ticker, signal.side,
                            match signal.side {
                                TradeSide::Yes => pos.kalshi_yes.contracts,
                                TradeSide::No => pos.kalshi_no.contracts,
                            },
                        );
                        guard.save_async();
                        // still record in shadow
                        {
                            let mut shadow = shadow_tracker.write().await;
                            let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                                signal, "duplicate_position",
                            );
                            if !shadow.has_position(&candidate.ticker, &candidate.side) {
                                shadow.open_position(&candidate);
                            }
                        }
                        continue;
                    }
                    match signal.side {
                        TradeSide::Yes => pos.kalshi_yes.add(
                            signal.contracts as f64,
                            sim_entry_price,
                        ),
                        TradeSide::No => pos.kalshi_no.add(
                            signal.contracts as f64,
                            1.0 - sim_entry_price,
                        ),
                    }
                    // Store edge recalibration data
                    pos.event_ticker = signal.event_ticker.clone();
                    pos.entry_edge = signal.risk.abs_edge;
                    pos.entry_prob = signal.risk.research_prob;
                    pos.entry_market_price = signal.risk.market_prob;
                    pos.stat_model = signal.stat_model;
                    pos.strike_distance = signal.strike_distance;
                    pos.entry_dvol = signal.entry_dvol;
                    // Beta3 diagnostic fields
                    pos.entry_combined_bias = signal.entry_combined_bias;
                    pos.entry_momentum_4h = signal.entry_momentum_4h;
                    pos.entry_regime = signal.entry_regime.clone();
                    pos.entry_consensus = signal.entry_consensus;
                    pos.entry_news_sentiment = signal.entry_news_sentiment;
                    pos.bias_edge_adjustment = signal.bias_edge_adjustment;

                    // Add simulated spread cost to fees so P&L tracking is realistic
                    pos.total_fees += entry_fee + spread_cost_dollars;
                    guard.save_async();
                }

                // Record entry in trade ledger (dry-run fill) — full signal data
                {
                    let entry_price_for_ledger = if signal.side == TradeSide::Yes {
                        sim_entry_price
                    } else {
                        1.0 - sim_entry_price
                    };
                    let sim_spread = signal.yes_ask.unwrap_or(0) - signal.yes_bid.unwrap_or(0);
                    let mut ledger = trade_ledger.write().await;
                    if !ledger.has_open(&signal.ticker) {
                        let mut record = crate::trade_ledger::TradeRecord::from_entry(
                            &signal.ticker,
                            &signal.event_ticker,
                            &signal.question,
                            &std::env::var("ALPHA_RUN").unwrap_or_default(),
                            side_str,
                            signal.risk.research_prob,
                            signal.risk.market_prob,
                            signal.risk.edge,
                            signal.risk.abs_edge,
                            signal.research.confidence,
                            signal.risk.z_score,
                            signal.risk.r_score,
                            signal.risk.kelly_fraction,
                            signal.risk.expected_value,
                            signal.score,
                            signal.stat_model,
                            signal.strike_distance,
                            &signal.research.reasoning,
                            signal.contracts,
                            entry_price_for_ledger,
                            entry_fee + spread_cost_dollars,
                            signal.volume_24h,
                        );
                        record.fill_route = "simulated".to_string();
                        record.entry_spread_cents = sim_spread;
                        record.market_type = classify_market_type(&signal.ticker).to_string();
                        ledger.record_entry(record);
                    }
                }

                portfolio.record_open(signal.amount, &signal.event_ticker, side_str);
                let sim_pnl = (signal.contracts as f64 * signal.risk.edge.abs() * 100.0) as i64;
                circuit_breaker.record_pnl(sim_pnl);
                audit.log_execution(signal, signal.contracts as i64, "SIMULATED");
                *session_entry_counts.entry(signal.ticker.clone()).or_insert(0) += 1;
                executed += 1;

                // ── In-cycle cap tracking: increment counters for this placement ──
                {
                    let sig_type = classify_market_type(&signal.ticker);
                    match sig_type {
                        "weekly" => cycle_placed_weekly += 1,
                        "fifteenmin" => cycle_placed_fifteenmin += 1,
                        "hourly" => {
                            cycle_placed_hourly += 1;
                            match signal_cat {
                                crate::event_manager::MarketCategory::Crypto => cycle_placed_hourly_crypto += 1,
                                crate::event_manager::MarketCategory::Finance => cycle_placed_hourly_finance += 1,
                                _ => {},
                            }
                        },
                        _ => {
                            cycle_placed_daily += 1;
                            match signal_cat {
                                crate::event_manager::MarketCategory::Crypto => cycle_placed_daily_crypto += 1,
                                crate::event_manager::MarketCategory::Finance => cycle_placed_daily_finance += 1,
                                crate::event_manager::MarketCategory::Commodities => cycle_placed_daily_commodities += 1,
                                _ => {},
                            }
                        },
                    }
                    *cycle_placed_events.entry(event_key_for_cap.clone()).or_insert(0) += 1;
                    // Track far-strike reserve usage
                    if is_far_strike {
                        let sig_type = classify_market_type(&signal.ticker);
                        match sig_type {
                            "hourly" => far_strike_hourly_used += 1,
                            "daily" | _ => far_strike_daily_used += 1,
                        }
                    }
                }
            } else {
                // ══════════════════════════════════════════════════════════
                // LIVE: Strategy J — IOC-first for threshold ≤92c,
                //   maker bid+N for threshold 93-97c & bucket ≥65c
                // ══════════════════════════════════════════════════════════

                // Skip if we already have a pending order for this ticker
                {
                    let mgr = order_manager.read().await;
                    if mgr.has_pending_for(&signal.ticker, "buy") {
                        info!("  ⏳ {} already has a pending buy order, skipping", signal.ticker);
                        continue;
                    }
                }

                // FIX: Fresh position_tracker check before placing order.
                // The held_tickers snapshot (built at cycle start) may be stale if
                // the background maintenance task created a position mid-cycle.
                // This prevents the duplicate-order race condition.
                {
                    let guard = position_tracker.read().await;
                    if let Some(pos) = guard.get(&signal.ticker) {
                        let already_has = match signal.side {
                            TradeSide::Yes => pos.kalshi_yes.contracts > 0.0,
                            TradeSide::No => pos.kalshi_no.contracts > 0.0,
                        };
                        if already_has {
                            info!(
                                "  ⚠️ [LIVE] {} already has {:.0} {} contracts (race guard), skipping duplicate order",
                                signal.ticker,
                                match signal.side { TradeSide::Yes => pos.kalshi_yes.contracts, TradeSide::No => pos.kalshi_no.contracts },
                                signal.side,
                            );
                            continue;
                        }
                    }
                }

                // ── Side divergence monitor (log only, no override) ──
                // Shadow may hold a different side than the current signal.
                // Previously this forced live to match shadow, but data showed
                // all 1,069 overrides went NO→YES (shadow YES bias) and the
                // live signal's fresher evaluation was more profitable.
                {
                    let shadow = shadow_tracker.read().await;
                    if let Some(shadow_side) = shadow.get_side_for_ticker(&signal.ticker) {
                        let live_side_str = match signal.side {
                            TradeSide::Yes => "YES",
                            TradeSide::No => "NO",
                        };
                        if shadow_side != live_side_str {
                            info!("  ℹ️ [SIDE DIVERGENCE] {} — shadow={}, signal={} → keeping signal side (no override)",
                                signal.ticker, shadow_side, live_side_str);
                        }
                    }
                }

                // ── Fee-eaten trade guard: skip if entry cost ≥ 99¢ ──
                // At 99¢ cost, win pays $1.00, fee = 1¢, net profit = 0¢.
                // These trades waste a position slot and capital for zero return.
                {
                    let yes_bid_guard = signal.yes_bid.unwrap_or(0);
                    let yes_ask_guard = signal.yes_ask.unwrap_or(99);
                    let our_cost_cents = if side_str == "yes" {
                        yes_ask_guard  // YES buy: pay yes ask
                    } else {
                        100 - yes_bid_guard  // NO buy: pay 100 - yes_bid
                    };
                    if our_cost_cents >= 99 {
                        info!("  ⚠ {} cost {}¢ ≥ 99¢ — fee-eaten trade, skipping",
                            signal.ticker, our_cost_cents);
                        continue;
                    }
                }

                // ── UTC Hour Block: skip entries during statistically bad hours ──
                // Configurable via OVERNIGHT_BLOCK_HOURS env var (comma-separated UTC hours).
                // Set empty to disable. Default: no block.
                {
                    let blocked_hours: Vec<u32> = std::env::var("OVERNIGHT_BLOCK_HOURS")
                        .unwrap_or_default()
                        .split(',')
                        .filter_map(|s| s.trim().parse::<u32>().ok())
                        .collect();
                    let current_hour_utc = chrono::Utc::now().hour();
                    let sig_type = classify_market_type(&signal.ticker);
                    // Only block hourly and daily — weekly holds are multi-day
                    if blocked_hours.contains(&current_hour_utc) && sig_type != "weekly" {
                        info!("  ⚠ [OVERNIGHT BLOCK] {} — UTC {} ({}), {} market blocked during 11pm-5am ET",
                            signal.ticker, current_hour_utc,
                            match current_hour_utc { 4 => "12am ET", 5 => "1am ET", 6 => "2am ET",
                                7 => "3am ET", 8 => "4am ET", 9 => "5am ET", _ => "overnight" },
                            sig_type);
                        // Shadow-track so we continue to observe outcomes
                        {
                            let mut shadow = shadow_tracker.write().await;
                            let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                                signal, &format!("overnight_block:utc_{}", current_hour_utc),
                            );
                            if !shadow.has_position(&candidate.ticker, &candidate.side) {
                                shadow.open_position(&candidate);
                            }
                        }
                        continue;
                    }
                }

                // ── BETA3: Per-Category Side Blocker ─────────────────────────
                // Upgraded from global per-side to per-category per-side blocking.
                // BTC losing on NO shouldn't block Gold NO trades.
                // Falls back to global side blocker if insufficient category data.
                {
                    let side_blocker_enabled: bool = std::env::var("SIDE_BLOCKER_ENABLED")
                        .map(|v| v == "1" || v == "true")
                        .unwrap_or(true);
                    if side_blocker_enabled {
                        let sb_window: usize = std::env::var("SIDE_BLOCKER_WINDOW")
                            .ok().and_then(|v| v.parse().ok()).unwrap_or(15);
                        let sb_threshold: f64 = std::env::var("SIDE_BLOCKER_THRESHOLD")
                            .ok().and_then(|v| v.parse().ok()).unwrap_or(0.40);
                        let sb_min_data: usize = std::env::var("SIDE_BLOCKER_MIN_DATA")
                            .ok().and_then(|v| v.parse().ok()).unwrap_or(8);
                        let sb_cat_min: usize = std::env::var("SIDE_BLOCKER_CATEGORY_MIN")
                            .ok().and_then(|v| v.parse().ok()).unwrap_or(10);

                        let signal_side_str = match signal.side {
                            TradeSide::Yes => "YES",
                            TradeSide::No => "NO",
                        };

                        // Extract the category from the signal's event ticker
                        let signal_category = &signal.category;

                        // Step 1: Try per-category side WR
                        let (cat_wins, cat_total) = {
                            let shadow_read = shadow_tracker.read().await;
                            let resolved = shadow_read.resolved_positions();
                            let mut wins = 0usize;
                            let mut total = 0usize;
                            for p in resolved.iter().rev() {
                                if total >= sb_window { break; }
                                if p.side != signal_side_str { continue; }
                                if p.category != *signal_category { continue; }
                                let settled = match p.settlement_result {
                                    Some(b) => b,
                                    None => continue,
                                };
                                total += 1;
                                let won = if signal_side_str == "YES" { settled } else { !settled };
                                if won { wins += 1; }
                            }
                            (wins, total)
                        };

                        // Step 2: If enough category data, use per-category blocking
                        let (use_wr, use_total, use_wins, blocker_scope) = if cat_total >= sb_cat_min {
                            let wr = cat_wins as f64 / cat_total as f64;
                            (wr, cat_total, cat_wins, format!("{}:{}", signal_category, signal_side_str))
                        } else {
                            // Fallback to global side WR
                            let (global_wins, global_total) = {
                                let shadow_read = shadow_tracker.read().await;
                                let resolved = shadow_read.resolved_positions();
                                let mut wins = 0usize;
                                let mut total = 0usize;
                                for p in resolved.iter().rev() {
                                    if total >= sb_window { break; }
                                    if p.side != signal_side_str { continue; }
                                    let settled = match p.settlement_result {
                                        Some(b) => b,
                                        None => continue,
                                    };
                                    total += 1;
                                    let won = if signal_side_str == "YES" { settled } else { !settled };
                                    if won { wins += 1; }
                                }
                                (wins, total)
                            };
                            if global_total >= sb_min_data {
                                let wr = global_wins as f64 / global_total as f64;
                                (wr, global_total, global_wins, format!("global:{}", signal_side_str))
                            } else {
                                // Not enough data at all — allow
                                (1.0, 0, 0, String::new())
                            }
                        };

                        if use_total >= sb_cat_min.min(sb_min_data) && use_wr < sb_threshold {
                            info!("  ⛔ [SIDE BLOCKER] {} {} blocked — {} WR={:.0}% ({}/{}) < {:.0}% threshold, shadow-tracking",
                                signal.ticker, signal.side, blocker_scope,
                                use_wr * 100.0, use_wins, use_total, sb_threshold * 100.0);
                            {
                                let mut shadow = shadow_tracker.write().await;
                                let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                                    signal, &format!("side_blocker:{}_{:.0}pct<{:.0}pct",
                                        blocker_scope, use_wr * 100.0, sb_threshold * 100.0),
                                );
                                if !shadow.has_position(&candidate.ticker, &candidate.side) {
                                    shadow.open_position(&candidate);
                                }
                            }
                            continue;
                        } else if use_total > 0 {
                            debug!("  [SIDE BLOCKER] {} {} OK — {} WR={:.0}% ({}/{}) ≥ {:.0}%",
                                signal.ticker, signal.side, blocker_scope,
                                use_wr * 100.0, use_wins, use_total, sb_threshold * 100.0);
                        }
                    }
                }

                // ── Strategy J config from env ──
                let ioc_enabled: bool = std::env::var("IOC_ENTRY_ENABLED")
                    .map(|v| v == "1" || v == "true")
                    .unwrap_or(true);
                let ioc_max_entry_cents: i64 = std::env::var("IOC_MAX_ENTRY_CENTS")
                    .ok().and_then(|v| v.parse().ok()).unwrap_or(92);
                let ioc_max_spread_cents: i64 = std::env::var("IOC_MAX_SPREAD_CENTS")
                    .ok().and_then(|v| v.parse().ok()).unwrap_or(3);
                let bucket_min_cents: i64 = {
                    let signal_is_hourly = (classify_market_type(&signal.ticker) == "hourly" || classify_market_type(&signal.ticker) == "fifteenmin");
                    if signal_is_hourly {
                        std::env::var("HOURLY_BUCKET_MIN_ENTRY_CENTS")
                            .ok().and_then(|v| v.parse().ok()).unwrap_or(65)
                    } else {
                        std::env::var("BUCKET_MIN_ENTRY_CENTS")
                            .ok().and_then(|v| v.parse().ok()).unwrap_or(65)
                    }
                };
                let maker_bid_offset: i64 = std::env::var("MAKER_BID_OFFSET")
                    .ok().and_then(|v| v.parse().ok()).unwrap_or(2);

                // ── Detect market type from ticker ──
                let ticker_parts: Vec<&str> = signal.ticker.split('-').collect();
                let is_bucket = ticker_parts.last()
                    .map(|s| s.starts_with('B') && s.len() > 1 && s.chars().nth(1).map_or(false, |c| c.is_ascii_digit()))
                    .unwrap_or(false);
                let is_threshold = ticker_parts.last()
                    .map(|s| s.starts_with('T'))
                    .unwrap_or(false);

                // ── Compute effective entry price for IOC path ──
                // For YES buys: entry = yes_ask (taker lifts the ask)
                // For NO buys: entry in "yes cents" = 100 - yes_bid (= no_ask)
                let yes_bid_val = signal.yes_bid.unwrap_or(0);
                let yes_ask_val = signal.yes_ask.unwrap_or(99);
                let spread_cents = yes_ask_val - yes_bid_val;

                let ioc_price_cents = if side_str == "yes" {
                    yes_ask_val
                } else {
                    // NO buy: we pay at the no_ask = 100 - yes_bid
                    100 - yes_bid_val
                };

                // Effective entry in "our cost" cents
                // ioc_price_cents already represents our actual cost:
                //   YES: yes_ask (what we pay for YES)
                //   NO:  100 - yes_bid (what we pay for NO)
                let effective_entry_cents = ioc_price_cents;

                // ── Bucket gate: YES 65-74c, NO 60-95c (per-side) ──
                if is_bucket {
                    let bucket_entry = effective_entry_cents;
                    let (bkt_min, bkt_max) = if side_str == "yes" {
                        let lo: i64 = std::env::var("BUCKET_YES_MIN_CENTS")
                            .ok().and_then(|v| v.parse().ok()).unwrap_or(65);
                        let hi: i64 = std::env::var("BUCKET_YES_MAX_CENTS")
                            .ok().and_then(|v| v.parse().ok()).unwrap_or(74);
                        (lo, hi)
                    } else {
                        let hi: i64 = std::env::var("BUCKET_MAX_ENTRY_CENTS")
                            .ok().and_then(|v| v.parse().ok()).unwrap_or(95);
                        (bucket_min_cents, hi)
                    };
                    if bucket_entry < bkt_min || bucket_entry > bkt_max {
                        info!("  ⚠ [BUCKET RANGE] {} {} entry {}¢ outside {}–{}¢ — skipping",
                            signal.ticker, side_str, bucket_entry, bkt_min, bkt_max);
                        {
                            let mut shadow = shadow_tracker.write().await;
                            let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                                signal, &format!("bucket_range:{}c not in {}..{}c", bucket_entry, bkt_min, bkt_max),
                            );
                            if !shadow.has_position(&candidate.ticker, &candidate.side) {
                                shadow.open_position(&candidate);
                            }
                        }
                        continue;
                    }
                }

                // ── Universal entry cost floor (MIN_ENTRY_PRICE) ──
                // Hourly markets use a reduced floor (HOURLY_MIN_ENTRY_CENTS)
                // Static floor from .env (baseline)
                let our_entry_cost_cents = effective_entry_cents;
                let static_floor_cents: i64 = {
                    let signal_is_hourly = (classify_market_type(&signal.ticker) == "hourly" || classify_market_type(&signal.ticker) == "fifteenmin");
                    if signal_is_hourly {
                        std::env::var("HOURLY_MIN_ENTRY_CENTS")
                            .ok().and_then(|v| v.parse().ok()).unwrap_or(55)
                    } else {
                        let mep: f64 = std::env::var("MIN_ENTRY_PRICE")
                            .ok().and_then(|v| v.parse().ok()).unwrap_or(0.55);
                        (mep * 100.0) as i64
                    }
                };
                // Dynamic floor from adaptive WR tracker — takes the higher of static/dynamic
                let adaptive_cents = adaptive_floor.current_floor_cents();
                let min_entry_price_cents = static_floor_cents.max(adaptive_cents);
                if adaptive_cents > static_floor_cents {
                    debug!("  [AdaptiveFloor] {} dynamic floor {}c > static {}c (WR={:.0}%, {}/{})",
                        signal.ticker, adaptive_cents, static_floor_cents,
                        adaptive_floor.rolling_wr() * 100.0,
                        adaptive_floor.outcome_count(), adaptive_floor.window_size());
                }
                if our_entry_cost_cents < min_entry_price_cents {
                    info!("  ⚠ {} entry cost {}¢ < MIN_ENTRY_PRICE {}¢ — BLOCKED",
                        signal.ticker, our_entry_cost_cents, min_entry_price_cents);
                    // Track as shadow candidate with blocked_by tag
                    {
                        let mut shadow = shadow_tracker.write().await;
                        let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                            signal, &format!("min_entry_price:{}c<{}c", our_entry_cost_cents, min_entry_price_cents),
                        );
                        if !shadow.has_position(&candidate.ticker, &candidate.side) {
                            shadow.open_position(&candidate);
                        }
                    }
                    continue;
                }

                // ── Pre-entry spot freshness guard (crypto stat-model only) ──
                // Re-fetches live crypto spot price and recalculates edge.
                // Catches phantom edge from stale cached prices during volatile moves.
                if signal.stat_model && !dry_run {
                    let side_str_check = match signal.side {
                        TradeSide::Yes => "yes",
                        TradeSide::No => "no",
                    };
                    if let Some((fresh_edge, fresh_spot)) = engine.pre_entry_spot_recheck(
                        &signal.ticker,
                        &signal.event_ticker,
                        side_str_check,
                        signal.risk.market_prob,
                        signal.risk.edge,
                    ).await {
                        let min_edge_stat = engine.risk_config().min_edge_stat;
                        if fresh_edge < min_edge_stat {
                            warn!("  ⚠ {} STALE SPOT GUARD: edge {:.1}% → {:.1}% (fresh spot=${:.0}) < min {:.1}% — BLOCKED",
                                signal.ticker,
                                signal.risk.edge * 100.0,
                                fresh_edge * 100.0,
                                fresh_spot,
                                min_edge_stat * 100.0);
                            {
                                let mut shadow = shadow_tracker.write().await;
                                let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                                    signal, &format!("stale_spot_guard:edge_{:.1}%_to_{:.1}%",
                                        signal.risk.edge * 100.0, fresh_edge * 100.0),
                                );
                                if !shadow.has_position(&candidate.ticker, &candidate.side) {
                                    shadow.open_position(&candidate);
                                }
                            }
                            continue;
                        }
                        // Edge collapse guard: if edge shrinks >50% at recheck, the signal
                        // was based on stale data or the market is moving fast against us.
                        // T67699 shrank 5.4%→3.3% (39%), T67899 shrank 10.3%→8.2% (20%) —
                        // but after the second IOC attempt T67899 shrank 10.4%→3.0% (71%).
                        // Block if edge drops more than 50%.
                        let original_edge_abs = signal.risk.edge.abs();
                        if original_edge_abs > 0.0 && fresh_edge < original_edge_abs * 0.50 {
                            warn!("  ⚠ {} EDGE COLLAPSE: edge {:.1}% → {:.1}% ({:.0}% shrinkage, fresh spot=${:.0}) — BLOCKED",
                                signal.ticker,
                                original_edge_abs * 100.0,
                                fresh_edge * 100.0,
                                (1.0 - fresh_edge / original_edge_abs) * 100.0,
                                fresh_spot);
                            {
                                let mut shadow = shadow_tracker.write().await;
                                let candidate = shadow_tracker::ShadowCandidate::from_trade_signal(
                                    signal, &format!("edge_collapse:{:.1}%_to_{:.1}%",
                                        original_edge_abs * 100.0, fresh_edge * 100.0),
                                );
                                if !shadow.has_position(&candidate.ticker, &candidate.side) {
                                    shadow.open_position(&candidate);
                                }
                            }
                            continue;
                        } else if (signal.risk.edge - fresh_edge).abs() > 0.01 {
                            info!("  ✓ {} spot recheck OK: edge {:.1}% → {:.1}% (fresh spot=${:.0})",
                                signal.ticker,
                                signal.risk.edge * 100.0,
                                fresh_edge * 100.0,
                                fresh_spot);
                        }
                    }
                }

                // ── Decide: IOC or Maker? ──
                let use_ioc = ioc_enabled
                    && is_threshold
                    && effective_entry_cents <= ioc_max_entry_cents
                    && spread_cents <= ioc_max_spread_cents
                    && spread_cents > 0; // sanity: must have valid spread

                if use_ioc {
                    // ══════════════════════════════════════════════
                    // IOC ENTRY PATH (threshold ≤92c, spread OK)
                    // ══════════════════════════════════════════════
                    // Price floor check
                    if effective_entry_cents < min_entry_price_cents {
                        info!("  ⚠ {} IOC entry {}¢ below MIN_ENTRY_PRICE {}¢, skipping",
                            signal.ticker, effective_entry_cents, min_entry_price_cents);
                        continue;
                    }

                    // ── TCA: Spread-proportional IOC discount ──
                    // When spread is 3c, reduce IOC price by 1c to avoid overpaying.
                    // This captures the same fill opportunity at a tighter price.
                    let tca_ioc_discount = if spread_cents >= 3 { 1_i64 } else { 0_i64 };
                    let tca_ioc_price = (ioc_price_cents - tca_ioc_discount).max(1);

                    info!(
                        "  [IOC ENTRY] {} {} @{}¢{} x{} (spread={}¢, threshold≤{}¢) | score={:.1} edge={:.1}%",
                        signal.side, signal.ticker, tca_ioc_price,
                        if tca_ioc_discount > 0 { format!(" (TCA -{}¢)", tca_ioc_discount) } else { String::new() },
                        signal.contracts, spread_cents, ioc_max_entry_cents,
                        signal.score, signal.risk.edge * 100.0,
                    );

                    match kalshi_api.buy_ioc(
                        &signal.ticker,
                        side_str,
                        tca_ioc_price,
                        signal.contracts as i64,
                    ).await {
                        Ok(ioc_resp) => {
                            let ioc_status = &ioc_resp.order.status;
                            let raw_filled = ioc_resp.order.filled_count();
                            // FIX: Kalshi sometimes returns filled_count=0 for
                            // IOC orders that actually executed.
                            let ioc_filled = if raw_filled == 0 && ioc_status == "executed" {
                                warn!(
                                    "  ⚠ [IOC] {} status=executed but filled_count=0 — assuming full fill of {} contracts",
                                    signal.ticker, signal.contracts,
                                );
                                signal.contracts as i64
                            } else {
                                raw_filled
                            };

                            if ioc_filled > 0 {
                                info!(
                                    "  ✓ [IOC FILLED] {} {} @{}¢ x{} → filled={}",
                                    signal.side, signal.ticker, ioc_price_cents, signal.contracts, ioc_filled,
                                );

                                let mut pending = OrderManager::pending_from_response(
                                    &ioc_resp,
                                    &signal.ticker,
                                    &signal.question,
                                    &signal.event_ticker,
                                    signal.risk.edge,
                                    signal.score,
                                    false, // is_exit = false
                                    signal.contracts as i64,
                                    signal.strike_distance,
                                    ioc_price_cents,
                                );
                                pending.signal_research_prob = signal.risk.research_prob;
                                pending.signal_market_prob = signal.risk.market_prob;
                                pending.signal_confidence = signal.research.confidence;
                                pending.signal_z_score = signal.risk.z_score;
                                pending.signal_r_score = signal.risk.r_score;
                                pending.signal_kelly = signal.risk.kelly_fraction;
                                pending.signal_ev = signal.risk.expected_value;
                                pending.signal_stat_model = signal.stat_model;
                                pending.signal_reasoning = signal.research.reasoning.clone();
                                pending.signal_volume_24h = signal.volume_24h;
                                pending.entry_spread_cents = spread_cents;

                                // Verify actual fill price by re-fetching order from Kalshi
                                let (entry_price, entry_fee) = {
                                    let verified = verify_fill_from_kalshi(
                                        &kalshi_api, &ioc_resp.order.order_id, &signal.ticker, ioc_filled
                                    ).await;
                                    match verified {
                                        Some((v_price, _v_count, v_fees)) => {
                                            let fee = if v_fees > 0 { v_fees as f64 / 100.0 } else {
                                                crate::config::estimate_kalshi_fee(ioc_filled as f64, v_price * 100.0)
                                            };
                                            (v_price, fee)
                                        }
                                        None => {
                                            // Fallback: use create-order response data
                                            let actual_fill_cost = ioc_resp.order.total_fill_cost();
                                            let price = if actual_fill_cost > 0 && ioc_filled > 0 {
                                                let avg = actual_fill_cost as f64 / (ioc_filled as f64 * 100.0);
                                                info!("  💰 [IOC] {} create-resp fill: {}¢ avg (limit was {}¢)", signal.ticker, (avg * 100.0).round(), ioc_price_cents);
                                                avg
                                            } else {
                                                warn!("  ⚠ [IOC] {} — no fill data anywhere, using limit price {}¢", signal.ticker, ioc_price_cents);
                                                ioc_price_cents as f64 / 100.0
                                            };
                                            let fee = {
                                                let api_fees = ioc_resp.order.total_fees_cents();
                                                if api_fees > 0 { api_fees as f64 / 100.0 } else {
                                                    let fee_price = if actual_fill_cost > 0 && ioc_filled > 0 {
                                                        actual_fill_cost as f64 / ioc_filled as f64
                                                    } else { ioc_price_cents as f64 };
                                                    crate::config::estimate_kalshi_fee(ioc_filled as f64, fee_price)
                                                }
                                            };
                                            (price, fee)
                                        }
                                    }
                                };
                                if entry_price <= 0.0 || entry_price >= 1.0 {
                                    warn!("  ❌ [IOC] {} — suspicious entry price {:.4}", signal.ticker, entry_price);
                                }

                                // ── TCA: Log slippage for monitoring ──
                                {
                                    let market_mid = signal.risk.market_prob;
                                    let our_price = if side_str == "yes" { entry_price } else { 1.0 - entry_price };
                                    let slip_cents = ((our_price - market_mid) * 100.0).round() as i64;
                                    if slip_cents != 0 {
                                        info!("  📊 [TCA] {} slippage: {}¢ (paid {:.0}¢, mid={:.0}¢)",
                                            signal.ticker, slip_cents,
                                            our_price * 100.0, market_mid * 100.0);
                                    }
                                }

                                // Update position tracker
                                {
                                    let mut guard = position_tracker.write().await;
                                    let pos = guard.get_or_create(&signal.ticker, &signal.question);
                                    match signal.side {
                                        TradeSide::Yes => pos.kalshi_yes.add(ioc_filled as f64, entry_price),
                                        TradeSide::No => pos.kalshi_no.add(ioc_filled as f64, entry_price),
                                    }
                                    pos.total_fees += entry_fee;
                                    pos.event_ticker = signal.event_ticker.clone();
                                    pos.entry_edge = signal.risk.abs_edge;
                                    pos.entry_prob = signal.risk.research_prob;
                                    pos.entry_market_price = signal.risk.market_prob;
                                    pos.stat_model = signal.stat_model;
                                    pos.strike_distance = signal.strike_distance;
                                    pos.entry_dvol = signal.entry_dvol;
                                    // Beta3 diagnostic fields
                                    pos.entry_combined_bias = signal.entry_combined_bias;
                                    pos.entry_momentum_4h = signal.entry_momentum_4h;
                                    pos.entry_regime = signal.entry_regime.clone();
                                    pos.entry_consensus = signal.entry_consensus;
                                    pos.entry_news_sentiment = signal.entry_news_sentiment;
                                    pos.bias_edge_adjustment = signal.bias_edge_adjustment;
                                    guard.save_async();

                                    // Record in trade ledger
                                    {
                                        let mut ledger = trade_ledger.write().await;
                                        if !ledger.has_open(&signal.ticker) {
                                            let mut record = crate::trade_ledger::TradeRecord::from_entry(
                                                &signal.ticker,
                                                &signal.event_ticker,
                                                &signal.question,
                                                &std::env::var("ALPHA_RUN").unwrap_or_default(),
                                                side_str,
                                                signal.risk.research_prob,
                                                signal.risk.market_prob,
                                                signal.risk.edge,
                                                signal.risk.abs_edge,
                                                signal.research.confidence,
                                                signal.risk.z_score,
                                                signal.risk.r_score,
                                                signal.risk.kelly_fraction,
                                                signal.risk.expected_value,
                                                signal.score,
                                                signal.stat_model,
                                                signal.strike_distance,
                                                &signal.research.reasoning,
                                                ioc_filled as i32,
                                                entry_price,
                                                entry_fee,
                                                signal.volume_24h,
                                            );
                                            record.fill_route = "ioc".to_string();
                                            record.entry_spread_cents = spread_cents;
                                            record.entry_bid_cents = yes_bid_val;
                                            record.entry_ask_cents = yes_ask_val;
                                            record.market_type = classify_market_type(&signal.ticker).to_string();
                                            let signal_price_cents = if side_str == "yes" {
                                                (signal.risk.market_prob * 100.0).round() as i64
                                            } else {
                                                ((1.0 - signal.risk.market_prob) * 100.0).round() as i64
                                            };
                                            record.set_implementation_shortfall(signal_price_cents);
                                            ledger.record_entry(record);
                                        }
                                    }
                                }

                                let filled_amount = ioc_filled as f64 * ioc_price_cents as f64 / 100.0;
                                portfolio.record_open(filled_amount, &signal.event_ticker, side_str);

                                {
                                    let mut mgr = order_manager.write().await;
                                    mgr.track_order(pending);
                                    mgr.stats.ioc_entries += 1;
                                    let fee_cents = ioc_resp.order.total_fees_cents();
                                    mgr.stats.total_taker_fees_cents += fee_cents;
                                    *mgr.stats.spread_fill_histogram
                                        .entry(spread_cents.to_string())
                                        .or_insert(0) += 1;
                                }

                                let pnl_est = (signal.contracts as f64 * signal.risk.edge.abs() * 100.0) as i64;
                                circuit_breaker.record_pnl(pnl_est);
                                audit.log_execution(signal, ioc_filled, "IOC_ENTRY");
                                *session_entry_counts.entry(signal.ticker.clone()).or_insert(0) += 1;
                                executed += 1;
                                // In-cycle cap tracking
                                {
                                    let sig_type = classify_market_type(&signal.ticker);
                                    match sig_type {
                                        "weekly" => cycle_placed_weekly += 1,
                                        "fifteenmin" => cycle_placed_fifteenmin += 1,
                                        "hourly" => {
                                            cycle_placed_hourly += 1;
                                            match signal_cat {
                                                crate::event_manager::MarketCategory::Crypto => cycle_placed_hourly_crypto += 1,
                                                crate::event_manager::MarketCategory::Finance => cycle_placed_hourly_finance += 1,
                                                _ => {},
                                            }
                                        },
                                        _ => {
                                            cycle_placed_daily += 1;
                                            match signal_cat {
                                                crate::event_manager::MarketCategory::Crypto => cycle_placed_daily_crypto += 1,
                                                crate::event_manager::MarketCategory::Finance => cycle_placed_daily_finance += 1,
                                                crate::event_manager::MarketCategory::Commodities => cycle_placed_daily_commodities += 1,
                                                _ => {},
                                            }
                                        },
                                    }
                                    *cycle_placed_events.entry(event_key_for_cap.clone()).or_insert(0) += 1;
                                    // Track far-strike reserve usage
                                    if is_far_strike {
                                        let sig_type = classify_market_type(&signal.ticker);
                                        match sig_type {
                                            "hourly" => far_strike_hourly_used += 1,
                                            "daily" | _ => far_strike_daily_used += 1,
                                        }
                                    }
                                }
                            } else {
                                info!("  ⚠ [IOC ENTRY] {} filled 0 (status={}) — no liquidity at {}¢",
                                    signal.ticker, ioc_status, ioc_price_cents);
                                audit.log_execution(signal, 0, "IOC_UNFILLED");
                            }
                        }
                        Err(e) => {
                            circuit_breaker.record_error();
                            warn!("  ❌ [IOC ENTRY] {} error: {}", signal.ticker, e);
                            audit.log_execution(signal, 0, &format!("IOC_ERROR: {}", e));
                        }
                    }
                } else {
                    // ══════════════════════════════════════════════
                    // MAKER ENTRY PATH
                    // Handles: threshold 93-97c, bucket ≥65c,
                    //   spread-guarded IOC fallback, IOC disabled
                    // ══════════════════════════════════════════════

                    // Log spread guard rejection if this was an IOC candidate
                    if ioc_enabled && is_threshold && effective_entry_cents <= ioc_max_entry_cents && spread_cents > ioc_max_spread_cents {
                        info!(
                            "  ⚠ [SPREAD GUARD] {} spread={}¢ > {}¢ max — falling back to maker @mid-spread→escalate",
                            signal.ticker, spread_cents, ioc_max_spread_cents,
                        );
                        {
                            let mut mgr = order_manager.write().await;
                            mgr.stats.ioc_spread_rejects += 1;
                            *mgr.stats.spread_reject_histogram
                                .entry(spread_cents.to_string())
                                .or_insert(0) += 1;
                        }
                    }

                    // ── TCA: Spread-aware entry pricing ──
                    // Sub-70c entries: bid+1 (tighter to reduce slippage on lower-confidence trades)
                    // 70-89c entries: mid-spread (balanced fill vs slippage)
                    // 90c+ entries: mid-spread (high confidence, fill priority)
                    let tca_offset = if effective_entry_cents < 70 {
                        1_i64 // tight: join near top of queue
                    } else if spread_cents > 0 {
                        (spread_cents / 2).max(1) // mid-spread
                    } else {
                        1
                    };
                    let initial_offset = tca_offset.min(5); // cap at bid+5 to limit risk
                    let maker_price = crate::order_manager::compute_maker_entry_price_offset(
                        side_str,
                        "buy",
                        signal.yes_bid,
                        signal.yes_ask,
                        signal.price_cents,
                        true, // always aggressive for Strategy J
                        initial_offset,
                    );

                    let price_to_use = match maker_price {
                        Some(p) => p,
                        None => {
                            info!("  ⚠ {} no valid maker price (spread too tight?), skipping", signal.ticker);
                            continue;
                        }
                    };

                    // Compute profitability ceiling for fill escalation:
                    // max_entry = floor(our_probability * 100) - profit_buffer
                    let min_profit_buffer: i64 = {
                        let mgr = order_manager.read().await;
                        mgr.min_profit_buffer_cents
                    };
                    let our_side_prob = match signal.side {
                        TradeSide::Yes => signal.risk.research_prob,
                        TradeSide::No => 1.0 - signal.risk.research_prob,
                    };
                    let max_entry_cents = ((our_side_prob * 100.0).floor() as i64 - min_profit_buffer)
                        .max(price_to_use)  // never below our initial bid
                        .max(min_entry_price_cents) // never below min entry floor
                        .min(99);

                    // ── Maker price floor (MIN_ENTRY_PRICE) ──
                    if price_to_use < min_entry_price_cents {
                        info!("  ⚠ {} maker entry {}¢ below MIN_ENTRY_PRICE {}¢ — skipping",
                            signal.ticker, price_to_use, min_entry_price_cents);
                        continue;
                    }

                    info!(
                        "  [MAKER] {} {} @{}¢ (mid-spread+{}, ceiling={}¢) x{} | score={:.1} edge={:.1}% spread={}¢",
                        signal.side, signal.ticker, price_to_use, initial_offset, max_entry_cents,
                        signal.contracts, signal.score, signal.risk.edge * 100.0, spread_cents,
                    );

                    let resp = kalshi_api.buy_maker(
                        &signal.ticker,
                        side_str,
                        price_to_use,
                        signal.contracts as i64,
                    ).await;

                    match resp {
                        Ok(order_resp) => {
                            let status = &order_resp.order.status;
                            let filled = order_resp.order.filled_count();

                            if status == "resting" || status == "executed" {
                                info!(
                                    "  [MAKER] {} {} @{}¢ x{} → status={} filled={} (score={:.1})",
                                    signal.side, signal.ticker, price_to_use,
                                    signal.contracts, status, filled, signal.score,
                                );

                                let mut pending = OrderManager::pending_from_response(
                                    &order_resp,
                                    &signal.ticker,
                                    &signal.question,
                                    &signal.event_ticker,
                                    signal.risk.edge,
                                    signal.score,
                                    false,
                                    signal.contracts as i64,
                                    signal.strike_distance,
                                    price_to_use,
                                );
                                pending.signal_research_prob = signal.risk.research_prob;
                                pending.signal_market_prob = signal.risk.market_prob;
                                pending.signal_confidence = signal.research.confidence;
                                pending.signal_z_score = signal.risk.z_score;
                                pending.signal_r_score = signal.risk.r_score;
                                pending.signal_kelly = signal.risk.kelly_fraction;
                                pending.signal_ev = signal.risk.expected_value;
                                pending.signal_stat_model = signal.stat_model;
                                pending.signal_reasoning = signal.research.reasoning.clone();
                                pending.signal_volume_24h = signal.volume_24h;
                                pending.max_entry_cents = max_entry_cents;
                                pending.entry_spread_cents = spread_cents;
                                pending.entry_bid_cents = yes_bid_val;
                                pending.entry_ask_cents = yes_ask_val;

                                if filled > 0 {
                                    let mut guard = position_tracker.write().await;
                                    let pos = guard.get_or_create(&signal.ticker, &signal.question);
                                    let entry_price = price_to_use as f64 / 100.0;
                                    if entry_price <= 0.0 || entry_price >= 1.0 {
                                        warn!("  ❌ [LIVE] {} — suspicious entry price {:.4}", signal.ticker, entry_price);
                                    }
                                    match signal.side {
                                        TradeSide::Yes => pos.kalshi_yes.add(filled as f64, entry_price),
                                        TradeSide::No => pos.kalshi_no.add(filled as f64, entry_price),
                                    }
                                    let entry_fee = {
                                        let api_fees = order_resp.order.total_fees_cents();
                                        if api_fees > 0 { api_fees as f64 / 100.0 } else { 0.0 }
                                    };
                                    pos.total_fees += entry_fee;
                                    pos.event_ticker = signal.event_ticker.clone();
                                    pos.entry_edge = signal.risk.abs_edge;
                                    pos.entry_prob = signal.risk.research_prob;
                                    pos.entry_market_price = signal.risk.market_prob;
                                    pos.stat_model = signal.stat_model;
                                    pos.strike_distance = signal.strike_distance;
                                    pos.entry_dvol = signal.entry_dvol;
                                    // Beta3 diagnostic fields
                                    pos.entry_combined_bias = signal.entry_combined_bias;
                                    pos.entry_momentum_4h = signal.entry_momentum_4h;
                                    pos.entry_regime = signal.entry_regime.clone();
                                    pos.entry_consensus = signal.entry_consensus;
                                    pos.entry_news_sentiment = signal.entry_news_sentiment;
                                    pos.bias_edge_adjustment = signal.bias_edge_adjustment;
                                    guard.save_async();

                                    {
                                        let mut ledger = trade_ledger.write().await;
                                        if !ledger.has_open(&signal.ticker) {
                                            let mut record = crate::trade_ledger::TradeRecord::from_entry(
                                                &signal.ticker,
                                                &signal.event_ticker,
                                                &signal.question,
                                                &std::env::var("ALPHA_RUN").unwrap_or_default(),
                                                side_str,
                                                signal.risk.research_prob,
                                                signal.risk.market_prob,
                                                signal.risk.edge,
                                                signal.risk.abs_edge,
                                                signal.research.confidence,
                                                signal.risk.z_score,
                                                signal.risk.r_score,
                                                signal.risk.kelly_fraction,
                                                signal.risk.expected_value,
                                                signal.score,
                                                signal.stat_model,
                                                signal.strike_distance,
                                                &signal.research.reasoning,
                                                filled as i32,
                                                entry_price,
                                                entry_fee,
                                                signal.volume_24h,
                                            );
                                            record.fill_route = "maker".to_string();
                                            record.entry_spread_cents = spread_cents;
                                            record.entry_bid_cents = yes_bid_val;
                                            record.entry_ask_cents = yes_ask_val;
                                            record.market_type = classify_market_type(&signal.ticker).to_string();
                                            let signal_price_cents = if side_str == "yes" {
                                                (signal.risk.market_prob * 100.0).round() as i64
                                            } else {
                                                ((1.0 - signal.risk.market_prob) * 100.0).round() as i64
                                            };
                                            record.set_implementation_shortfall(signal_price_cents);
                                            ledger.record_entry(record);
                                        }
                                    }

                                    let filled_amount = filled as f64 * price_to_use as f64 / 100.0;
                                    portfolio.record_open(filled_amount, &signal.event_ticker, side_str);
                                }

                                {
                                    let mut mgr = order_manager.write().await;
                                    mgr.track_order(pending);
                                }

                                let pnl_est = (signal.contracts as f64 * signal.risk.edge.abs() * 100.0) as i64;
                                circuit_breaker.record_pnl(pnl_est);
                                audit.log_execution(signal, filled, "MAKER_POSTED");
                                executed += 1;
                                // In-cycle cap tracking
                                {
                                    let sig_type = classify_market_type(&signal.ticker);
                                    match sig_type {
                                        "weekly" => cycle_placed_weekly += 1,
                                        "fifteenmin" => cycle_placed_fifteenmin += 1,
                                        "hourly" => {
                                            cycle_placed_hourly += 1;
                                            match signal_cat {
                                                crate::event_manager::MarketCategory::Crypto => cycle_placed_hourly_crypto += 1,
                                                crate::event_manager::MarketCategory::Finance => cycle_placed_hourly_finance += 1,
                                                _ => {},
                                            }
                                        },
                                        _ => {
                                            cycle_placed_daily += 1;
                                            match signal_cat {
                                                crate::event_manager::MarketCategory::Crypto => cycle_placed_daily_crypto += 1,
                                                crate::event_manager::MarketCategory::Finance => cycle_placed_daily_finance += 1,
                                                crate::event_manager::MarketCategory::Commodities => cycle_placed_daily_commodities += 1,
                                                _ => {},
                                            }
                                        },
                                    }
                                    *cycle_placed_events.entry(event_key_for_cap.clone()).or_insert(0) += 1;
                                    // Track far-strike reserve usage
                                    if is_far_strike {
                                        let sig_type = classify_market_type(&signal.ticker);
                                        match sig_type {
                                            "hourly" => far_strike_hourly_used += 1,
                                            "daily" | _ => far_strike_daily_used += 1,
                                        }
                                    }
                                }
                            } else {
                                warn!(
                                    "  ⚠ [MAKER REJECTED] {} {} @{}¢ — status={} (post_only violation?)",
                                    signal.side, signal.ticker, price_to_use, status,
                                );
                                {
                                    let mut mgr = order_manager.write().await;
                                    mgr.stats.maker_rejections += 1;
                                }
                                audit.log_execution(signal, 0, &format!("REJECTED: {}", status));
                            }
                        }
                        Err(e) => {
                            let err_str = format!("{}", e);
                            // "post only cross" means our bid+N price would cross the ask.
                            // Fall back to IOC so we don't miss the trade.
                            if err_str.contains("post only cross") {
                                info!("  ⚠ [POST-ONLY CROSS] {} — falling back to IOC @{}¢", signal.ticker, price_to_use);
                                match kalshi_api.buy_ioc(
                                    &signal.ticker,
                                    side_str,
                                    price_to_use,
                                    signal.contracts as i64,
                                ).await {
                                    Ok(ioc_resp) => {
                                        let ioc_status = &ioc_resp.order.status;
                                        let raw_filled = ioc_resp.order.filled_count();
                                        let ioc_filled = if raw_filled == 0 && ioc_status == "executed" {
                                            warn!(
                                                "  ⚠ [IOC] {} status=executed but filled_count=0 — assuming full fill of {} contracts",
                                                signal.ticker, signal.contracts,
                                            );
                                            signal.contracts as i64
                                        } else {
                                            raw_filled
                                        };
                                        if ioc_filled > 0 {
                                            info!(
                                                "  [IOC ENTRY] {} {} @{}¢ x{} → filled={} (post-only cross fallback)",
                                                signal.side, signal.ticker, price_to_use, signal.contracts, ioc_filled,
                                            );

                                            let mut pending = OrderManager::pending_from_response(
                                                &ioc_resp,
                                                &signal.ticker,
                                                &signal.question,
                                                &signal.event_ticker,
                                                signal.risk.edge,
                                                signal.score,
                                                false,
                                                signal.contracts as i64,
                                                signal.strike_distance,
                                                price_to_use,
                                            );
                                            pending.signal_research_prob = signal.risk.research_prob;
                                            pending.signal_market_prob = signal.risk.market_prob;
                                            pending.signal_confidence = signal.research.confidence;
                                            pending.signal_z_score = signal.risk.z_score;
                                            pending.signal_r_score = signal.risk.r_score;
                                            pending.signal_kelly = signal.risk.kelly_fraction;
                                            pending.signal_ev = signal.risk.expected_value;
                                            pending.signal_stat_model = signal.stat_model;
                                            pending.signal_reasoning = signal.research.reasoning.clone();
                                            pending.signal_volume_24h = signal.volume_24h;
                                            pending.entry_spread_cents = spread_cents;
                                            pending.entry_bid_cents = yes_bid_val;
                                            pending.entry_ask_cents = yes_ask_val;

                                            // Verify actual fill price by re-fetching order from Kalshi
                                            let (entry_price, entry_fee) = {
                                                let verified = verify_fill_from_kalshi(
                                                    &kalshi_api, &ioc_resp.order.order_id, &signal.ticker, ioc_filled
                                                ).await;
                                                match verified {
                                                    Some((v_price, _v_count, v_fees)) => {
                                                        let fee = if v_fees > 0 { v_fees as f64 / 100.0 } else {
                                                            crate::config::estimate_kalshi_fee(ioc_filled as f64, v_price * 100.0)
                                                        };
                                                        (v_price, fee)
                                                    }
                                                    None => {
                                                        let actual_fill_cost = ioc_resp.order.total_fill_cost();
                                                        let price = if actual_fill_cost > 0 && ioc_filled > 0 {
                                                            let avg = actual_fill_cost as f64 / (ioc_filled as f64 * 100.0);
                                                            info!("  💰 [CROSS] {} create-resp fill: {}¢ avg (limit was {}¢)", signal.ticker, (avg * 100.0).round(), price_to_use);
                                                            avg
                                                        } else {
                                                            warn!("  ⚠ [CROSS] {} — no fill data, using limit {}¢", signal.ticker, price_to_use);
                                                            price_to_use as f64 / 100.0
                                                        };
                                                        let fee = {
                                                            let api_fees = ioc_resp.order.total_fees_cents();
                                                            if api_fees > 0 { api_fees as f64 / 100.0 } else {
                                                                let fee_price = if actual_fill_cost > 0 && ioc_filled > 0 {
                                                                    actual_fill_cost as f64 / ioc_filled as f64
                                                                } else { price_to_use as f64 };
                                                                crate::config::estimate_kalshi_fee(ioc_filled as f64, fee_price)
                                                            }
                                                        };
                                                        (price, fee)
                                                    }
                                                }
                                            };
                                            {
                                                let mut guard = position_tracker.write().await;
                                                let pos = guard.get_or_create(&signal.ticker, &signal.question);
                                                match signal.side {
                                                    TradeSide::Yes => pos.kalshi_yes.add(ioc_filled as f64, entry_price),
                                                    TradeSide::No => pos.kalshi_no.add(ioc_filled as f64, entry_price),
                                                }
                                                pos.total_fees += entry_fee;
                                                pos.event_ticker = signal.event_ticker.clone();
                                                pos.entry_edge = signal.risk.abs_edge;
                                                pos.entry_prob = signal.risk.research_prob;
                                                pos.entry_market_price = signal.risk.market_prob;
                                                pos.stat_model = signal.stat_model;
                                                pos.strike_distance = signal.strike_distance;
                                                pos.entry_dvol = signal.entry_dvol;
                                                // Beta3 diagnostic fields
                                                pos.entry_combined_bias = signal.entry_combined_bias;
                                                pos.entry_momentum_4h = signal.entry_momentum_4h;
                                                pos.entry_regime = signal.entry_regime.clone();
                                                pos.entry_consensus = signal.entry_consensus;
                                                pos.entry_news_sentiment = signal.entry_news_sentiment;
                                                pos.bias_edge_adjustment = signal.bias_edge_adjustment;
                                                guard.save_async();

                                                {
                                                    let mut ledger = trade_ledger.write().await;
                                                    if !ledger.has_open(&signal.ticker) {
                                                        let mut record = crate::trade_ledger::TradeRecord::from_entry(
                                                            &signal.ticker,
                                                            &signal.event_ticker,
                                                            &signal.question,
                                                            &std::env::var("ALPHA_RUN").unwrap_or_default(),
                                                            side_str,
                                                            signal.risk.research_prob,
                                                            signal.risk.market_prob,
                                                            signal.risk.edge,
                                                            signal.risk.abs_edge,
                                                            signal.research.confidence,
                                                            signal.risk.z_score,
                                                            signal.risk.r_score,
                                                            signal.risk.kelly_fraction,
                                                            signal.risk.expected_value,
                                                            signal.score,
                                                            signal.stat_model,
                                                            signal.strike_distance,
                                                            &signal.research.reasoning,
                                                            ioc_filled as i32,
                                                            entry_price,
                                                            entry_fee,
                                                            signal.volume_24h,
                                                        );
                                                        record.fill_route = "post_only_cross_ioc".to_string();
                                                        record.entry_spread_cents = spread_cents;
                                                        record.entry_bid_cents = yes_bid_val;
                                                        record.entry_ask_cents = yes_ask_val;
                                                        record.market_type = classify_market_type(&signal.ticker).to_string();
                                                        let signal_price_cents = if side_str == "yes" {
                                                            (signal.risk.market_prob * 100.0).round() as i64
                                                        } else {
                                                            ((1.0 - signal.risk.market_prob) * 100.0).round() as i64
                                                        };
                                                        record.set_implementation_shortfall(signal_price_cents);
                                                        ledger.record_entry(record);
                                                    }
                                                }
                                            }

                                            let filled_amount = ioc_filled as f64 * price_to_use as f64 / 100.0;
                                            portfolio.record_open(filled_amount, &signal.event_ticker, side_str);

                                            {
                                                let mut mgr = order_manager.write().await;
                                                mgr.track_order(pending);
                                                mgr.stats.ioc_fallbacks += 1;
                                                let fee_cents = ioc_resp.order.total_fees_cents();
                                                mgr.stats.total_taker_fees_cents += fee_cents;
                                            }
                                            executed += 1;
                                            // In-cycle cap tracking
                                            {
                                                let sig_type = classify_market_type(&signal.ticker);
                                                match sig_type {
                                                    "weekly" => cycle_placed_weekly += 1,
                                                    "fifteenmin" => cycle_placed_fifteenmin += 1,
                                                    "hourly" => {
                                                        cycle_placed_hourly += 1;
                                                        match signal_cat {
                                                            crate::event_manager::MarketCategory::Crypto => cycle_placed_hourly_crypto += 1,
                                                            crate::event_manager::MarketCategory::Finance => cycle_placed_hourly_finance += 1,
                                                            _ => {},
                                                        }
                                                    },
                                                    _ => {
                                                        cycle_placed_daily += 1;
                                                        match signal_cat {
                                                            crate::event_manager::MarketCategory::Crypto => cycle_placed_daily_crypto += 1,
                                                            crate::event_manager::MarketCategory::Finance => cycle_placed_daily_finance += 1,
                                                            crate::event_manager::MarketCategory::Commodities => cycle_placed_daily_commodities += 1,
                                                            _ => {},
                                                        }
                                                    },
                                                }
                                                *cycle_placed_events.entry(event_key_for_cap.clone()).or_insert(0) += 1;
                                                // Track far-strike reserve usage
                                                if is_far_strike {
                                                    let sig_type = classify_market_type(&signal.ticker);
                                                    match sig_type {
                                                        "hourly" => far_strike_hourly_used += 1,
                                                        "daily" | _ => far_strike_daily_used += 1,
                                                    }
                                                }
                                            }
                                        } else {
                                            info!("  ⚠ [IOC ENTRY] {} filled 0 (status={}) — no liquidity", signal.ticker, ioc_status);
                                        }
                                    }
                                    Err(e2) => {
                                        warn!("  IOC fallback also failed for {}: {}", signal.ticker, e2);
                                    }
                                }
                            } else {
                                circuit_breaker.record_error();
                                warn!("  Order error for {}: {}", signal.ticker, e);
                            }
                            audit.log_execution(signal, 0, &format!("ERROR: {}", e));
                        }
                    }
                }
            }
        }

        info!(
            "[Cycle {}] Executed {}/{} signals | {} | pending_orders={}",
            cycle,
            executed,
            signal_count,
            portfolio.summary(),
            order_manager.read().await.pending_count(),
        );
        if executed > 0 {
            info!(
                "[Cycle {}] In-cycle caps: hr_crypto={} hr_finance={} | events: {:?}",
                cycle, cycle_placed_hourly_crypto, cycle_placed_hourly_finance, cycle_placed_events,
            );
        }
        info!(
            "[Cycle {}] LLM usage: {} calls, {} tokens today",
            cycle,
            predictor.cache.calls_today.load(Ordering::Relaxed),
            predictor.cache.tokens_today.load(Ordering::Relaxed),
        );

        // Per-cycle position summary
        {
            // GC resolved/closed positions before summary to keep active map clean
            {
                let mut wguard = position_tracker.write().await;
                wguard.gc_resolved();
            }
            let guard = position_tracker.read().await;
            let open = guard.open_positions();
            if !open.is_empty() {
                info!("[Cycle {}] Open positions ({}): ", cycle, open.len());
                for pos in &open {
                    let side = if pos.kalshi_yes.contracts > pos.kalshi_no.contracts { "YES" } else { "NO" };
                    let contracts = pos.kalshi_yes.contracts.max(pos.kalshi_no.contracts);
                    let avg = if pos.kalshi_yes.contracts > pos.kalshi_no.contracts {
                        pos.kalshi_yes.avg_price
                    } else {
                        pos.kalshi_no.avg_price
                    };
                    info!("  📌 {} {} {:.0}x @{:.0}¢ | cost=${:.2}",
                        pos.market_id, side, contracts, avg * 100.0, pos.total_cost());
                }
            }
            let summary = guard.summary();
            if summary.resolved_positions > 0 {
                info!("[Cycle {}] Realized P&L: ${:.2} ({} resolved)",
                    cycle, summary.realized_pnl, summary.resolved_positions);
            }
            // Save positions to disk every cycle
            guard.save_async();

            // Sync position snapshots to WebSocket monitor
            // Include BOTH open AND parked positions so parked get emergency SL
            // and MaxValue detection via real-time WS (parked were invisible before).
            {
                let mut snapshots: Vec<PositionSnapshot> = guard.open_positions()
                    .iter()
                    .chain(guard.parked_positions().iter())
                    .filter_map(|p| PositionSnapshot::from_position(p))
                    .collect();
                let mut ws_pos = ws_positions.write().await;
                // Preserve WS-side state (exit_pending, tick stats) from previous snapshots
                // so the main-loop refresh doesn't reset flags set by the WS monitor.
                for snap in snapshots.iter_mut() {
                    if let Some(old) = ws_pos.iter().find(|o| o.market_id == snap.market_id) {
                        snap.exit_pending = old.exit_pending;
                        snap.tick_count = old.tick_count;
                        snap.mae_cents = old.mae_cents;
                        snap.mfe_cents = old.mfe_cents;
                    }
                }
                *ws_pos = snapshots;
            }
            // Scoreboard is updated every 5s by the background writer task

            // ── Win Rate Monitoring: flag below-standard performance ──
            // Skip in DRY_RUN mode — shadow data collection must not be blocked
            // by old live trade results sitting in positions.json.
            if !dry_run {
            // Filter to current alpha_run if set
            let current_run = &guard.alpha_run;
            let resolved_all: Vec<&crate::position_tracker::ArbPosition> = guard.positions_iter()
                .filter(|p| p.status == "resolved" || p.status == "closed")
                .filter(|p| current_run.is_empty() || p.alpha_run == *current_run)
                .collect();
            let n_resolved = resolved_all.len();
            if n_resolved >= 20 {
                let wins = resolved_all.iter()
                    .filter(|p| p.realized_pnl.unwrap_or(0.0) > 0.0)
                    .count();
                let win_rate = wins as f64 / n_resolved as f64;

                if win_rate < 0.58 {
                    if consecutive_wr_pauses < MAX_WR_PAUSES {
                        consecutive_wr_pauses += 1;
                        warn!(
                            "⚠️  WIN RATE ALERT: {:.1}% ({}/{}) BELOW 58% — pausing new trades 1h ({}/{})",
                            win_rate * 100.0, wins, n_resolved, consecutive_wr_pauses, MAX_WR_PAUSES
                        );
                        warn!("Diagnose: check audit logs for losing-trade patterns (asset, Z-score, model type)");
                        // Release lock before sleeping
                        drop(guard);
                        tokio::time::sleep(Duration::from_secs(3600)).await;
                        continue;
                    } else {
                        warn!(
                            "⚠️  WIN RATE: {:.1}% ({}/{}) still below 58% after {} pauses — resuming normal cycles to avoid deadlock",
                            win_rate * 100.0, wins, n_resolved, consecutive_wr_pauses
                        );
                        // Don't pause — resume normal trading so new results can move the rate
                    }
                } else if win_rate < 0.60 {
                    consecutive_wr_pauses = 0; // recovered above 58%
                    warn!(
                        "⚠️  Win rate {:.1}% ({}/{}) below 60% target — monitor closely",
                        win_rate * 100.0, wins, n_resolved
                    );
                } else {
                    consecutive_wr_pauses = 0; // healthy
                    info!(
                        "✅ Win rate: {:.1}% ({}/{}) — on target",
                        win_rate * 100.0, wins, n_resolved
                    );
                }
            }
            } // end if !dry_run (win rate monitoring)
        }

        let cycle_elapsed = cycle_start.elapsed();
        if cycle_elapsed.as_secs() > 120 {
            warn!("[Cycle {}] ⚠ SLOW CYCLE: took {:.1}s (>120s threshold)", cycle, cycle_elapsed.as_secs_f64());
        } else {
            info!("[Cycle {}] completed in {:.1}s", cycle, cycle_elapsed.as_secs_f64());
        }

        tokio::time::sleep(Duration::from_secs(cycle_secs)).await;
    }
}
