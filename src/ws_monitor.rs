//! ws_monitor.rs
//!
//! Real-time WebSocket position monitor for Kalshi markets.
//!
//! Instead of polling every 5 minutes, this module:
//! 1. Opens a persistent WebSocket connection to Kalshi
//! 2. Subscribes to ticker updates for all open position tickers
//! 3. On every price tick, evaluates take-profit / stop-loss / trailing stop
//! 4. Sends exit actions through an mpsc channel to the main loop
//! 5. Maintains a live price cache readable by the scoreboard
//!
//! The main trading loop (market discovery, stat model, LLM) still runs on
//! the 5-minute cycle. This module only handles position monitoring.

use crate::kalshi::{KalshiApiClient, KalshiConfig};
use crate::order_manager::FillEvent;
use crate::position_manager::{ExitAction, ExitConfig, ExitReason, WsFastExitFill};
use crate::position_tracker::ArbPosition;

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, RwLock};
use tracing::{debug, info, warn};

// ─── Kalshi WebSocket URL ────────────────────────────────────────

const WS_URL: &str = "wss://api.elections.kalshi.com/trade-api/ws/v2";
const WS_PATH: &str = "/trade-api/ws/v2";

// ─── Live Price Cache ────────────────────────────────────────────

/// Real-time price data for a single market, updated by websocket ticks.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct LivePrice {
    pub ticker: String,
    pub yes_bid: Option<i64>,
    pub yes_ask: Option<i64>,
    pub last_price: Option<i64>,
    /// Current mid-market YES probability (0.0–1.0)
    pub yes_price: f64,
    /// Timestamp of last update
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl LivePrice {
    /// Build from a WS tick.  Returns `None` when we cannot derive a
    /// meaningful yes_price (empty book + no last trade) — callers
    /// should skip caching in that case to avoid phantom 0¢ prices
    /// that make every position look like a −100 % loss.
    fn from_tick(ticker: &str, bid: Option<i64>, ask: Option<i64>, last: Option<i64>) -> Option<Self> {
        let yes_price = if let (Some(b), Some(a)) = (bid, ask) {
            if b > 0 || a > 0 { (b + a) as f64 / 200.0 } else { 0.0 }
        } else if let Some(lp) = last {
            if lp > 0 && lp < 100 { lp as f64 / 100.0 } else { 0.0 }
        } else {
            0.0
        };

        // Reject zero-price entries — they're meaningless and poison
        // the dashboard & exit logic (every YES position → −100%).
        if yes_price <= 0.0 || yes_price >= 1.0 {
            return None;
        }

        Some(Self {
            ticker: ticker.to_string(),
            yes_bid: bid,
            yes_ask: ask,
            last_price: last,
            yes_price,
            updated_at: chrono::Utc::now(),
        })
    }
}

/// Shared live price state, readable by scoreboard and main loop.
pub type LivePriceCache = Arc<RwLock<HashMap<String, LivePrice>>>;

pub fn new_live_price_cache() -> LivePriceCache {
    Arc::new(RwLock::new(HashMap::new()))
}

// ─── WebSocket Messages ──────────────────────────────────────────

#[derive(Serialize)]
struct WsCommand {
    id: u64,
    cmd: String,
    params: WsParams,
}

#[derive(Serialize)]
struct WsParams {
    channels: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    market_tickers: Vec<String>,
}

#[derive(Deserialize, Debug)]
struct WsMessage {
    #[serde(rename = "type")]
    msg_type: Option<String>,
    msg: Option<serde_json::Value>,
    // id is used for command responses
    #[allow(dead_code)]
    id: Option<u64>,
}

// ─── Position Snapshot for Exit Evaluation ───────────────────────

/// Minimal position data needed for exit checks (avoids holding tracker lock).
#[derive(Clone, Debug)]
pub struct PositionSnapshot {
    pub market_id: String,
    pub side: String,          // "yes" or "no"
    pub contracts: f64,
    pub entry_price: f64,      // YES probability at entry
    pub opened_at: String,
    pub exit_pending: bool,    // true when WS exit signal sent, awaiting main loop processing
    pub strike_distance: f64,  // Rec 2+3: distance-to-strike at entry (0.0 = unknown/legacy)
    pub esl_fail_count: u32,   // Count of failed ESL exit attempts
    pub tick_count: u32,       // WS price ticks observed for this position
    pub mae_cents: i64,        // max adverse excursion (tick-level, positive = drawdown)
    pub mfe_cents: i64,        // max favorable excursion (tick-level, positive = profit)
}

impl PositionSnapshot {
    pub fn from_position(pos: &ArbPosition) -> Option<Self> {
        let yes_c = pos.kalshi_yes.contracts;
        let no_c = pos.kalshi_no.contracts;

        if yes_c > 0.0 && yes_c >= no_c {
            Some(Self {
                market_id: pos.market_id.clone(),
                side: "yes".to_string(),
                contracts: yes_c,
                entry_price: pos.kalshi_yes.avg_price,
                opened_at: pos.opened_at.clone(),
                exit_pending: false,
                strike_distance: pos.strike_distance,
                esl_fail_count: pos.esl_fail_count,
                tick_count: 0,
                mae_cents: 0,
                mfe_cents: 0,
            })
        } else if no_c > 0.0 {
            Some(Self {
                market_id: pos.market_id.clone(),
                side: "no".to_string(),
                contracts: no_c,
                entry_price: 1.0 - pos.kalshi_no.avg_price, // convert to YES reference
                opened_at: pos.opened_at.clone(),
                exit_pending: false,
                strike_distance: pos.strike_distance,
                esl_fail_count: pos.esl_fail_count,
                tick_count: 0,
                mae_cents: 0,
                mfe_cents: 0,
            })
        } else {
            None
        }
    }
}

// ─── WebSocket Monitor ──────────────────────────────────────────

/// The WebSocket monitor runs as a background task.
/// It receives position updates through a watch channel and sends
/// exit actions back through an mpsc channel.
pub struct WsMonitor {
    config: KalshiConfig,
    exit_config: ExitConfig,
    live_prices: LivePriceCache,
    /// When Some, WS monitor fires IOC sells directly on ESL (live mode).
    kalshi_api: Option<Arc<KalshiApiClient>>,
}

impl WsMonitor {
    pub fn new(
        config: KalshiConfig,
        exit_config: ExitConfig,
        live_prices: LivePriceCache,
        kalshi_api: Option<Arc<KalshiApiClient>>,
    ) -> Self {
        Self { config, exit_config, live_prices, kalshi_api }
    }

    /// Spawn the monitor as a background tokio task.
    /// Returns the sender for position snapshots, receiver for exit actions,
    /// and receiver for fill events (maker order fills).
    pub fn spawn(
        self,
    ) -> (
        Arc<RwLock<Vec<PositionSnapshot>>>,    // positions: main loop writes, ws reads
        mpsc::UnboundedReceiver<ExitAction>,   // exit actions: ws writes, main loop reads
        mpsc::UnboundedReceiver<FillEvent>,    // fill events: ws writes, order_manager reads
    ) {
        let positions = Arc::new(RwLock::new(Vec::<PositionSnapshot>::new()));
        let (exit_tx, exit_rx) = mpsc::unbounded_channel();
        let (fill_tx, fill_rx) = mpsc::unbounded_channel();

        let pos_clone = Arc::clone(&positions);
        let prices_clone = Arc::clone(&self.live_prices);

        tokio::spawn(async move {
            loop {
                match self.run_connection(&pos_clone, &exit_tx, &fill_tx, &prices_clone).await {
                    Ok(_) => {
                        info!("[WsMonitor] Connection closed cleanly, reconnecting in 5s...");
                    }
                    Err(e) => {
                        warn!("[WsMonitor] Connection error: {}. Reconnecting in 5s...", e);
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        });

        (positions, exit_rx, fill_rx)
    }

    /// Run a single websocket connection lifetime.
    async fn run_connection(
        &self,
        positions: &Arc<RwLock<Vec<PositionSnapshot>>>,
        exit_tx: &mpsc::UnboundedSender<ExitAction>,
        fill_tx: &mpsc::UnboundedSender<FillEvent>,
        live_prices: &LivePriceCache,
    ) -> Result<()> {
        // Build auth headers
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis() as u64;
        let msg = format!("{}GET{}", timestamp_ms, WS_PATH);
        let signature = self.config.sign(&msg)?;

        let ws_request = tokio_tungstenite::tungstenite::http::Request::builder()
            .uri(WS_URL)
            .header("KALSHI-ACCESS-KEY", &self.config.api_key_id)
            .header("KALSHI-ACCESS-SIGNATURE", &signature)
            .header("KALSHI-ACCESS-TIMESTAMP", timestamp_ms.to_string())
            .header("Host", "api.elections.kalshi.com")
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", tokio_tungstenite::tungstenite::handshake::client::generate_key())
            .body(())?;

        let (ws_stream, _) = tokio_tungstenite::connect_async(ws_request).await?;
        let (mut ws_write, mut ws_read) = ws_stream.split();

        info!("[WsMonitor] ✅ Connected to Kalshi WebSocket");

        // Track what we're currently subscribed to
        let mut subscribed_tickers: HashSet<String> = HashSet::new();
        let mut high_water: HashMap<String, f64> = HashMap::new();
        let mut cmd_id: u64 = 1;

        // Initial subscription for any positions we already have
        {
            let pos = positions.read().await;
            let tickers: Vec<String> = pos.iter().map(|p| p.market_id.clone()).collect();
            if !tickers.is_empty() {
                let sub = WsCommand {
                    id: cmd_id,
                    cmd: "subscribe".to_string(),
                    params: WsParams {
                        channels: vec!["ticker".to_string()],
                        market_tickers: tickers.clone(),
                    },
                };
                cmd_id += 1;
                let json = serde_json::to_string(&sub)?;
                ws_write.send(tokio_tungstenite::tungstenite::Message::Text(json)).await?;
                for t in &tickers {
                    subscribed_tickers.insert(t.clone());
                }
                info!("[WsMonitor] Subscribed to {} tickers: {:?}", tickers.len(), tickers);
            }
        }

        // Subscribe to the `fill` channel for maker order fill notifications.
        // This is a private channel (auth headers already sent in WS handshake).
        {
            let sub = WsCommand {
                id: cmd_id,
                cmd: "subscribe".to_string(),
                params: WsParams {
                    channels: vec!["fill".to_string()],
                    market_tickers: vec![],
                },
            };
            cmd_id += 1;
            let json = serde_json::to_string(&sub)?;
            ws_write.send(tokio_tungstenite::tungstenite::Message::Text(json)).await?;
            info!("[WsMonitor] Subscribed to 'fill' channel for maker order notifications");
        }

        // Periodic subscription sync interval (check for new/removed positions)
        let mut sync_interval = tokio::time::interval(std::time::Duration::from_secs(10));
        // Track tickers already sold in this WS session to prevent double-sells
        let mut sold_tickers: HashSet<String> = HashSet::new();

        loop {
            tokio::select! {
                // Handle incoming websocket messages
                msg = ws_read.next() => {
                    match msg {
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text))) => {
                            if let Ok(ws_msg) = serde_json::from_str::<WsMessage>(&text) {
                                self.handle_message(
                                    &ws_msg, positions, exit_tx, fill_tx, live_prices, &mut high_water,
                                    &mut sold_tickers,
                                ).await;
                            }
                        }
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Ping(data))) => {
                            let _ = ws_write.send(tokio_tungstenite::tungstenite::Message::Pong(data)).await;
                        }
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) => {
                            info!("[WsMonitor] Server sent close frame");
                            break;
                        }
                        Some(Err(e)) => {
                            warn!("[WsMonitor] WebSocket error: {}", e);
                            break;
                        }
                        None => {
                            info!("[WsMonitor] Stream ended");
                            break;
                        }
                        _ => {} // binary, pong, etc.
                    }
                }

                // Sync subscriptions with current positions every 10s
                _ = sync_interval.tick() => {
                    let pos = positions.read().await;
                    let current: HashSet<String> = pos.iter().map(|p| p.market_id.clone()).collect();

                    // Subscribe to new tickers
                    let to_add: Vec<String> = current.difference(&subscribed_tickers).cloned().collect();
                    if !to_add.is_empty() {
                        let sub = WsCommand {
                            id: cmd_id,
                            cmd: "subscribe".to_string(),
                            params: WsParams {
                                channels: vec!["ticker".to_string()],
                                market_tickers: to_add.clone(),
                            },
                        };
                        cmd_id += 1;
                        if let Ok(json) = serde_json::to_string(&sub) {
                            let _ = ws_write.send(tokio_tungstenite::tungstenite::Message::Text(json)).await;
                        }
                        for t in &to_add {
                            subscribed_tickers.insert(t.clone());
                        }
                        info!("[WsMonitor] New position(s) — subscribed to: {:?}", to_add);
                    }

                    // Clean up stale high-water marks
                    high_water.retain(|k, _| current.contains(k));

                    // Clean up stale sold_tickers (position gone = safe to clear)
                    sold_tickers.retain(|k| current.contains(k));

                    // Clean up stale live prices
                    {
                        let mut prices = live_prices.write().await;
                        prices.retain(|k, _| current.contains(k));
                    }
                }
            }
        }

        Ok(())
    }

    /// Process a single websocket message.
    async fn handle_message(
        &self,
        msg: &WsMessage,
        positions: &Arc<RwLock<Vec<PositionSnapshot>>>,
        exit_tx: &mpsc::UnboundedSender<ExitAction>,
        fill_tx: &mpsc::UnboundedSender<FillEvent>,
        live_prices: &LivePriceCache,
        high_water: &mut HashMap<String, f64>,
        sold_tickers: &mut HashSet<String>,
    ) {
        let msg_type = match &msg.msg_type {
            Some(t) => t.as_str(),
            None => return,
        };

        let data = match &msg.msg {
            Some(d) => d,
            None => return,
        };

        match msg_type {
            "ticker" => {
                let ticker = data.get("market_ticker")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if ticker.is_empty() { return; }

                // Parse cents from old format OR new _dollars string format.
                fn parse_cents(data: &serde_json::Value, old_key: &str, new_key: &str) -> Option<i64> {
                    // Try old integer-cents field first
                    if let Some(v) = data.get(old_key).and_then(|v| v.as_i64()) {
                        return Some(v);
                    }
                    // Try new dollar-string field: "0.5500" → 55
                    if let Some(s) = data.get(new_key).and_then(|v| v.as_str()) {
                        if let Ok(d) = s.parse::<f64>() {
                            return Some((d * 100.0).round() as i64);
                        }
                    }
                    // Also try new field as a number (in case WS sends floats)
                    if let Some(d) = data.get(new_key).and_then(|v| v.as_f64()) {
                        return Some((d * 100.0).round() as i64);
                    }
                    None
                }

                let yes_bid = parse_cents(data, "yes_bid", "yes_bid_dollars");
                let yes_ask = parse_cents(data, "yes_ask", "yes_ask_dollars");
                let last = parse_cents(data, "last_price", "last_price_dollars");

                // Update live price cache — skip if the tick yields no
                // meaningful price (empty book), so stale-but-valid prices
                // are preserved instead of being overwritten with 0.
                let live = LivePrice::from_tick(ticker, yes_bid, yes_ask, last);
                let current_price = match &live {
                    Some(lp) => lp.yes_price,
                    None => 0.0,
                };
                if let Some(lp) = live {
                    let mut cache = live_prices.write().await;
                    cache.insert(ticker.to_string(), lp);
                }

                // (MaxValue early exit removed — let positions ride to actual settlement)

                if current_price <= 0.0 || current_price >= 1.0 {
                    return;
                }

                // ── Tick-level execution tracking ──
                // Update tick count and MAE/MFE on the live position BEFORE cloning
                // the snap, so ExitAction gets current (not stale) values.
                {
                    let mut pos_write = positions.write().await;
                    if let Some(p) = pos_write.iter_mut().find(|p| p.market_id == ticker) {
                        p.tick_count += 1;
                        let our_price_cents = if p.side == "yes" {
                            (current_price * 100.0).floor() as i64
                        } else {
                            ((1.0 - current_price) * 100.0).floor() as i64
                        };
                        let entry_cents = if p.side == "yes" {
                            (p.entry_price * 100.0).round() as i64
                        } else {
                            ((1.0 - p.entry_price) * 100.0).round() as i64
                        };
                        let excursion = entry_cents - our_price_cents; // positive = adverse
                        if excursion > p.mae_cents {
                            p.mae_cents = excursion;
                        }
                        if -excursion > p.mfe_cents {
                            p.mfe_cents = -excursion;
                        }
                    }
                }

                // Guard: skip tickers already sold in this WS session
                if sold_tickers.contains(ticker) {
                    return;
                }

                // Find matching position and evaluate exits (snap now has current tick data)
                let pos_guard = positions.read().await;
                let snap = pos_guard.iter().find(|p| p.market_id == ticker && !p.exit_pending);
                let snap = match snap {
                    Some(s) => s.clone(),
                    None => return,
                };
                drop(pos_guard);

                // EMERGENCY STOP LOSS — bypasses min_hold_secs (same as Phase 0)
                if let Some(mut action) = self.evaluate_emergency_exit(&snap, current_price) {
                    warn!("[WsMonitor] 🚨 EMERGENCY EXIT SIGNAL: {} — {}", action.ticker, action.reason);

                    // ── Option C: Fast WS exit — fire IOC sell immediately ──
                    if let Some(ref api) = self.kalshi_api {
                        let ioc_price = {
                            let cache = live_prices.read().await;
                            if let Some(lp) = cache.get(&action.ticker) {
                                let our_bid = if action.side == "yes" {
                                    lp.yes_bid.unwrap_or(1)
                                } else {
                                    lp.yes_ask.map(|a| 100 - a).unwrap_or(1)
                                };
                                (our_bid - 1).max(1)
                            } else {
                                (action.price_cents - 5).max(1)
                            }
                        };
                        info!(
                            "[WsMonitor] ⚡ FAST IOC SELL: {} {} x{} — limit={}¢",
                            action.ticker, action.side, action.contracts, ioc_price,
                        );
                        match api.sell_ioc(
                            &action.ticker,
                            &action.side,
                            ioc_price,
                            action.contracts,
                        ).await {
                            Ok(resp) => {
                                let raw_filled = resp.order.filled_count();
                                let filled = if raw_filled == 0 && resp.order.status == "executed" {
                                    warn!("[WsMonitor] IOC filled_count=0 but status=executed — using requested count {}", action.contracts);
                                    action.contracts
                                } else {
                                    raw_filled
                                };
                                let raw_fill_cost = resp.order.total_fill_cost();
                                let sell_revenue_cents = if raw_fill_cost > 0 {
                                    ((filled * 100) - raw_fill_cost).max(0)
                                } else {
                                    0
                                };
                                info!(
                                    "[WsMonitor] ⚡ FAST EXIT RESULT: {} filled={} revenue={}¢ fees={}¢",
                                    action.ticker, filled, sell_revenue_cents, resp.order.total_fees_cents(),
                                );
                                action.ws_fill = Some(WsFastExitFill {
                                    filled_count: filled,
                                    sell_revenue_cents,
                                    fees_cents: resp.order.total_fees_cents(),
                                });
                            }
                            Err(e) => {
                                warn!("[WsMonitor] ⚡ FAST IOC SELL FAILED for {}: {} — main loop will retry", action.ticker, e);
                                // Leave ws_fill as None — main loop will do the normal sell
                            }
                        }
                    }

                    let _ = exit_tx.send(action);
                    sold_tickers.insert(ticker.to_string());
                    let mut pos_write = positions.write().await;
                    if let Some(p) = pos_write.iter_mut().find(|p| p.market_id == ticker) {
                        p.exit_pending = true;
                    }
                    return;
                }

                // ── BETA 3: Cent-based stop loss (hourly/15min only) ────
                // Bypasses min_hold_secs — fires on every tick regardless of
                // position age. Uses fast IOC execution (same path as ESL).
                // When active, ALL other exits (TP, trailing, tiered SL) are
                // skipped — only ESL + this + settlement remain active.
                // Daily/weekly markets are excluded: 20% of their winners dip
                // >15c before recovering; those use normal Beta 2 exits.
                if self.exit_config.is_beta3_eligible(ticker) {
                    if let Some(mut action) = self.evaluate_beta3_exit(&snap, current_price) {
                        warn!("[WsMonitor] 🛑 BETA3 SL EXIT: {} — {}", action.ticker, action.reason);

                        // Fast IOC sell (same execution path as ESL)
                        if let Some(ref api) = self.kalshi_api {
                            let ioc_price = {
                                let cache = live_prices.read().await;
                                if let Some(lp) = cache.get(&action.ticker) {
                                    let our_bid = if action.side == "yes" {
                                        lp.yes_bid.unwrap_or(1)
                                    } else {
                                        lp.yes_ask.map(|a| 100 - a).unwrap_or(1)
                                    };
                                    (our_bid - 1).max(1)
                                } else {
                                    (action.price_cents - 5).max(1)
                                }
                            };
                            info!(
                                "[WsMonitor] ⚡ B3 FAST IOC SELL: {} {} x{} — limit={}¢",
                                action.ticker, action.side, action.contracts, ioc_price,
                            );
                            match api.sell_ioc(
                                &action.ticker,
                                &action.side,
                                ioc_price,
                                action.contracts,
                            ).await {
                                Ok(resp) => {
                                    let raw_filled = resp.order.filled_count();
                                    let filled = if raw_filled == 0 && resp.order.status == "executed" {
                                        warn!("[WsMonitor] B3 IOC filled_count=0 but status=executed — using requested count {}", action.contracts);
                                        action.contracts
                                    } else {
                                        raw_filled
                                    };
                                    let raw_fill_cost = resp.order.total_fill_cost();
                                    let sell_revenue_cents = if raw_fill_cost > 0 {
                                        ((filled * 100) - raw_fill_cost).max(0)
                                    } else {
                                        0
                                    };
                                    info!(
                                        "[WsMonitor] ⚡ B3 EXIT RESULT: {} filled={} revenue={}¢ fees={}¢",
                                        action.ticker, filled, sell_revenue_cents, resp.order.total_fees_cents(),
                                    );
                                    action.ws_fill = Some(WsFastExitFill {
                                        filled_count: filled,
                                        sell_revenue_cents,
                                        fees_cents: resp.order.total_fees_cents(),
                                    });
                                }
                                Err(e) => {
                                    warn!("[WsMonitor] ⚡ B3 FAST IOC SELL FAILED for {}: {} — main loop will retry", action.ticker, e);
                                }
                            }
                        }

                        let _ = exit_tx.send(action);
                        sold_tickers.insert(ticker.to_string());
                        let mut pos_write = positions.write().await;
                        if let Some(p) = pos_write.iter_mut().find(|p| p.market_id == ticker) {
                            p.exit_pending = true;
                        }
                        return;
                    }
                    // Beta 3 active but SL not triggered — skip all other exits, ride to settlement
                    return;
                }

                // Check if position is old enough for normal exits
                if !self.is_old_enough(&snap) {
                    return;
                }

                // Skip active exits (TP/SL/trailing) if disabled — settlement-only mode
                if !self.exit_config.enabled {
                    return;
                }

                // Evaluate normal exit conditions (TP, SL, trailing)
                if let Some(action) = self.evaluate_exit(&snap, current_price, high_water) {
                    info!("[WsMonitor] 🔔 EXIT SIGNAL: {} {} — {}", 
                        action.ticker, 
                        match &action.reason {
                            ExitReason::TakeProfit { .. } => "💰 TAKE PROFIT",
                            ExitReason::StopLoss { .. } => "🛑 STOP LOSS",
                            ExitReason::EmergencyStopLoss { .. } => "🚨 EMERGENCY STOP LOSS",
                            ExitReason::TrailingStop { .. } => "📉 TRAILING STOP",
                            ExitReason::Settlement { .. } => "🏁 SETTLED",
                            ExitReason::EdgeEvaporated { .. } => "🔻 EDGE EVAPORATED",
                            ExitReason::MaxValue { .. } => "🏆 MAX VALUE",
                            ExitReason::Parked { .. } => "🅿️ PARKED",
                            ExitReason::Unparked { .. } => "📤 UNPARKED",
                            ExitReason::ObservationThreat { .. } => "🌡️ OBSERVATION THREAT",
                            ExitReason::PriceFloorStopLoss { .. } => "🛑 PRICE FLOOR SL",
                            ExitReason::Beta3StopLoss { .. } => "🛑 BETA3 SL",
                        },
                        action.reason
                    );
                    let _ = exit_tx.send(action);

                    // Mark as pending exit — keeps position visible on scoreboard
                    // until main loop processes it. Prevents duplicate signals.
                    sold_tickers.insert(ticker.to_string());
                    let mut pos_write = positions.write().await;
                    if let Some(p) = pos_write.iter_mut().find(|p| p.market_id == ticker) {
                        p.exit_pending = true;
                    }
                }
            }
            "fill" => {
                // Maker order fill notification from the `fill` private channel.
                // Forward to the order manager via the fill_tx channel.
                let order_id = data.get("order_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let ticker = data.get("ticker")
                    .or_else(|| data.get("market_ticker"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let side = data.get("side")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let action = data.get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let count = data.get("count")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let yes_price = data.get("yes_price").and_then(|v| v.as_i64());
                let no_price = data.get("no_price").and_then(|v| v.as_i64());
                let taker_fees = data.get("taker_fees").and_then(|v| v.as_i64());
                let maker_fees = data.get("maker_fees").and_then(|v| v.as_i64());

                if !order_id.is_empty() && count > 0 {
                    info!(
                        "[WsMonitor] 🔔 FILL: {} {} {} x{} @yes={:?}/no={:?} (maker_fee={:?}¢)",
                        action, side, ticker, count, yes_price, no_price, maker_fees,
                    );
                    let fill = FillEvent {
                        order_id: order_id.to_string(),
                        ticker: ticker.to_string(),
                        side: side.to_string(),
                        action: action.to_string(),
                        count,
                        yes_price,
                        no_price,
                        taker_fees,
                        maker_fees,
                    };
                    let _ = fill_tx.send(fill);
                } else {
                    debug!("[WsMonitor] Ignoring fill with missing data: {:?}", data);
                }
            }
            "subscribed" => {
                debug!("[WsMonitor] Subscription confirmed: {:?}", data);
            }
            "error" => {
                let code = data.get("code").and_then(|v| v.as_i64()).unwrap_or(0);
                let msg_text = data.get("msg").and_then(|v| v.as_str()).unwrap_or("unknown");
                warn!("[WsMonitor] Error {}: {}", code, msg_text);
            }
            _ => {
                debug!("[WsMonitor] Unhandled message type: {}", msg_type);
            }
        }
    }

    /// Evaluate emergency stop loss — bypasses min_hold_secs.
    /// Hard cap to prevent catastrophic losses on young positions.
    fn evaluate_emergency_exit(
        &self,
        snap: &PositionSnapshot,
        current_price: f64,
    ) -> Option<ExitAction> {
        // Skip if ESL retries exhausted (matches position_manager MAX_ESL_RETRIES=5)
        const MAX_ESL_RETRIES: u32 = 5;
        if snap.esl_fail_count >= MAX_ESL_RETRIES {
            return None;
        }

        let entry_price = snap.entry_price;
        let contracts = snap.contracts;

        // Tiered ESL: cheap entries get tighter protection (extreme gamma)
        // If base >= 0.90 (i.e. ESL effectively disabled via config), skip tiering.
        let our_cost = if snap.side == "yes" { entry_price } else { 1.0 - entry_price };
        let base = self.exit_config.emergency_stop_loss_pct;
        let esl_pct = if base >= 0.90 {
            base
        } else if our_cost < 0.30 {
            base.min(0.30)
        } else if our_cost < 0.40 {
            base.min(0.35)
        } else {
            base.min(0.45)
        };

        let loss_pct = if snap.side == "yes" {
            let loss = entry_price - current_price;
            if entry_price > 0.0 { loss / entry_price } else { 0.0 }
        } else {
            let entry_no = 1.0 - entry_price;
            let current_no = 1.0 - current_price;
            let loss = entry_no - current_no;
            if entry_no > 0.0 { loss / entry_no } else { 0.0 }
        };

        if loss_pct >= esl_pct {
            let sell_price = if snap.side == "yes" {
                (current_price * 100.0).floor() as i64
            } else {
                ((1.0 - current_price) * 100.0).floor() as i64
            };
            let unrealized_cents = if snap.side == "yes" {
                -(loss_pct * entry_price * contracts * 100.0) as i64
            } else {
                let entry_no = 1.0 - entry_price;
                -(loss_pct * entry_no * contracts * 100.0) as i64
            };

            return Some(ExitAction {
                ticker: snap.market_id.clone(),
                side: snap.side.clone(),
                contracts: contracts as i64,
                price_cents: sell_price.max(1),
                reason: ExitReason::EmergencyStopLoss { loss_pct },
                unrealized_pnl_cents: unrealized_cents,
                            ws_fill: None, exit_signal_at: chrono::Utc::now().to_rfc3339(), ws_tick_count: snap.tick_count, ws_mae_cents: snap.mae_cents, ws_mfe_cents: snap.mfe_cents,
            });
        }

        None
    }

    /// Beta 3: simple cent-based stop loss.
    /// Returns an exit action if the position has dropped beta3_sl_cents from entry.
    /// Bypasses min_hold_secs — fires on every tick regardless of position age.
    fn evaluate_beta3_exit(
        &self,
        snap: &PositionSnapshot,
        current_price: f64,
    ) -> Option<ExitAction> {
        let sl_cents = self.exit_config.beta3_sl_cents;

        // Compute entry cost and current value on our side (in cents)
        let (entry_cents, current_cents) = if snap.side == "yes" {
            (
                (snap.entry_price * 100.0).round() as i64,
                (current_price * 100.0).floor() as i64,
            )
        } else {
            (
                ((1.0 - snap.entry_price) * 100.0).round() as i64,
                ((1.0 - current_price) * 100.0).floor() as i64,
            )
        };

        let drop = entry_cents - current_cents;

        if drop >= sl_cents {
            let sell_price = current_cents.max(1);
            let unrealized_cents = -(drop * snap.contracts as i64);

            return Some(ExitAction {
                ticker: snap.market_id.clone(),
                side: snap.side.clone(),
                contracts: snap.contracts as i64,
                price_cents: sell_price,
                reason: ExitReason::Beta3StopLoss {
                    entry_cents,
                    drop_cents: drop,
                },
                unrealized_pnl_cents: unrealized_cents,
                ws_fill: None, exit_signal_at: chrono::Utc::now().to_rfc3339(), ws_tick_count: snap.tick_count, ws_mae_cents: snap.mae_cents, ws_mfe_cents: snap.mfe_cents,
            });
        }

        None
    }

    /// Evaluate take-profit, stop-loss, and trailing stop for a position at a given price.
    fn evaluate_exit(
        &self,
        snap: &PositionSnapshot,
        current_price: f64,
        high_water: &mut HashMap<String, f64>,
    ) -> Option<ExitAction> {
        let entry_price = snap.entry_price;
        let contracts = snap.contracts;

        // 1. Take profit — ROI-based (% of invested cost), symmetric with stop-loss
        if self.exit_config.take_profit_enabled {
            let (gain_pct, unrealized_cents) = if snap.side == "yes" {
                let gain = current_price - entry_price;
                let pct = if entry_price > 0.0 { gain / entry_price } else { 0.0 };
                let cents = (gain * contracts * 100.0) as i64;
                (pct, cents)
            } else {
                let entry_no = 1.0 - entry_price;
                let current_no = 1.0 - current_price;
                let gain = current_no - entry_no;
                let pct = if entry_no > 0.0 { gain / entry_no } else { 0.0 };
                let cents = (gain * contracts * 100.0) as i64;
                (pct, cents)
            };

            if gain_pct >= self.exit_config.take_profit_pct {
                let sell_price = if snap.side == "yes" {
                    (current_price * 100.0).floor() as i64
                } else {
                    ((1.0 - current_price) * 100.0).floor() as i64
                };
                return Some(ExitAction {
                    ticker: snap.market_id.clone(),
                    side: snap.side.clone(),
                    contracts: contracts as i64,
                    price_cents: sell_price.max(1),
                    reason: ExitReason::TakeProfit { gain_pct },
                    unrealized_pnl_cents: unrealized_cents,
                            ws_fill: None, exit_signal_at: chrono::Utc::now().to_rfc3339(), ws_tick_count: snap.tick_count, ws_mae_cents: snap.mae_cents, ws_mfe_cents: snap.mfe_cents,
                });
            }
        }

        // 2. Stop loss — tiered absolute price floors (cross-validated 10c buckets)
        //    Priority: (a) 90c+ entries exempt from SL entirely,
        //              (b) 50-89c use tiered floor, (c) <50c use legacy percentage SL
        if self.exit_config.stop_loss_enabled {
            let entry_cost = if snap.side == "yes" { entry_price } else { 1.0 - entry_price };
            let our_current = if snap.side == "yes" { current_price } else { 1.0 - current_price };
            let entry_cost_cents = (entry_cost * 100.0).round() as i64;

            // Rec 3: Hold-to-settlement — skip SL entirely when strike is very far
            if snap.strike_distance >= self.exit_config.hold_to_settlement_distance {
                // Far enough from strike: let it ride to settlement (emergency SL still active above)
            } else if entry_cost_cents >= 90 {
                // 90c+ entries: exempt from ALL stop-loss (only ESL catches catastrophic drops)
                // These positions have 80%+ win rates; SL hurts more than it helps.
            } else if let Some(floor_cents) = self.exit_config.tiered_sl_floor_cents(entry_cost_cents) {
                // Tiered absolute price floor: exit when our-side price drops to or below floor
                let current_sell_cents = (our_current * 100.0).floor() as i64;
                if current_sell_cents <= floor_cents {
                    let sell_price = current_sell_cents.max(1);
                    let loss_cents = ((entry_cost - our_current) * contracts * 100.0) as i64;
                    return Some(ExitAction {
                        ticker: snap.market_id.clone(),
                        side: snap.side.clone(),
                        contracts: contracts as i64,
                        price_cents: sell_price,
                        reason: ExitReason::PriceFloorStopLoss {
                            floor_cents,
                            entry_cents: entry_cost_cents,
                        },
                        unrealized_pnl_cents: -loss_cents,
                        ws_fill: None, exit_signal_at: chrono::Utc::now().to_rfc3339(), ws_tick_count: snap.tick_count, ws_mae_cents: snap.mae_cents, ws_mfe_cents: snap.mfe_cents,
                    });
                }
            } else {
                // Entries <50c (shouldn't happen with entry filter, but safety net):
                // fall back to legacy percentage-based SL
                let loss_pct = if snap.side == "yes" {
                    let loss = entry_price - current_price;
                    if entry_price > 0.0 { loss / entry_price } else { 0.0 }
                } else {
                    let entry_no = 1.0 - entry_price;
                    let current_no = 1.0 - current_price;
                    let loss = entry_no - current_no;
                    if entry_no > 0.0 { loss / entry_no } else { 0.0 }
                };

                let effective_sl = self.exit_config.effective_stop_loss_pct(entry_cost, snap.strike_distance);
                if loss_pct >= effective_sl {
                    let sell_price = if snap.side == "yes" {
                        (current_price * 100.0).floor() as i64
                    } else {
                        ((1.0 - current_price) * 100.0).floor() as i64
                    };
                    let unrealized_cents = if snap.side == "yes" {
                        -(loss_pct * entry_price * contracts * 100.0) as i64
                    } else {
                        let entry_no = 1.0 - entry_price;
                        -(loss_pct * entry_no * contracts * 100.0) as i64
                    };
                    return Some(ExitAction {
                        ticker: snap.market_id.clone(),
                        side: snap.side.clone(),
                        contracts: contracts as i64,
                        price_cents: sell_price.max(1),
                        reason: ExitReason::StopLoss { loss_pct },
                        unrealized_pnl_cents: unrealized_cents,
                        ws_fill: None, exit_signal_at: chrono::Utc::now().to_rfc3339(), ws_tick_count: snap.tick_count, ws_mae_cents: snap.mae_cents, ws_mfe_cents: snap.mfe_cents,
                    });
                }
            }
        }

        // 3. Trailing stop (if enabled)
        if self.exit_config.trailing_stop_enabled {
            let favorable_price = if snap.side == "yes" {
                current_price
            } else {
                1.0 - current_price
            };

            let hw = high_water.entry(snap.market_id.clone()).or_insert(favorable_price);
            if favorable_price > *hw {
                *hw = favorable_price;
            }
            let hw_val = *hw;

            let gain_from_entry = if snap.side == "yes" {
                (hw_val - entry_price) / entry_price
            } else {
                let entry_no = 1.0 - entry_price;
                (hw_val - entry_no) / entry_no
            };

            if gain_from_entry >= self.exit_config.trailing_activate_pct {
                let drop_from_high = if hw_val > 0.0 {
                    (hw_val - favorable_price) / hw_val
                } else {
                    0.0
                };

                if drop_from_high >= self.exit_config.trailing_drop_pct {
                    let sell_price = if snap.side == "yes" {
                        (current_price * 100.0).floor() as i64
                    } else {
                        ((1.0 - current_price) * 100.0).floor() as i64
                    };
                    // FIX: For NO positions, entry_price is YES-reference (1.0 - NO_avg).
                    // favorable_price is NO-scale. Must use entry_no for correct P&L.
                    let unrealized_cents = if snap.side == "yes" {
                        ((favorable_price - entry_price) * contracts * 100.0) as i64
                    } else {
                        let entry_no = 1.0 - entry_price;
                        ((favorable_price - entry_no) * contracts * 100.0) as i64
                    };

                    high_water.remove(&snap.market_id);

                    return Some(ExitAction {
                        ticker: snap.market_id.clone(),
                        side: snap.side.clone(),
                        contracts: contracts as i64,
                        price_cents: sell_price.max(1),
                        reason: ExitReason::TrailingStop {
                            high_water: hw_val,
                            current: favorable_price,
                        },
                        unrealized_pnl_cents: unrealized_cents,
                            ws_fill: None, exit_signal_at: chrono::Utc::now().to_rfc3339(), ws_tick_count: snap.tick_count, ws_mae_cents: snap.mae_cents, ws_mfe_cents: snap.mfe_cents,
                    });
                }
            }
        }

        None
    }

    fn is_old_enough(&self, snap: &PositionSnapshot) -> bool {
        if let Ok(opened) = chrono::DateTime::parse_from_rfc3339(&snap.opened_at) {
            let age = chrono::Utc::now().signed_duration_since(opened);
            age.num_seconds() as u64 >= self.exit_config.min_hold_secs
        } else {
            true
        }
    }
}
