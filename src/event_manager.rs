//! event_manager.rs
//!
//! Groups Kalshi markets by event for smarter analysis.
//!
//! Instead of analyzing every market individually, we:
//! 1. Fetch events (which contain groups of related markets)
//! 2. Rank events by volume, category importance, and opportunity
//! 3. Analyze event-level context once, then apply to each market in the group
//!
//! This saves LLM calls and provides better context (correlated markets).

use crate::kalshi::KalshiMarket;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tracing::info;

// ─── Event Types ─────────────────────────────────────────────────

/// An event with its grouped markets
#[derive(Debug, Clone)]
pub struct EventGroup {
    /// Event ticker (e.g. "KXFED-25JUL")
    pub event_ticker: String,
    /// All markets under this event
    pub markets: Vec<KalshiMarket>,
    /// Total volume across all markets in event
    pub total_volume: u64,
    /// Total 24h volume
    pub total_volume_24h: u64,
    /// Category tag (inferred from ticker/title)
    pub category: MarketCategory,
    /// Event-level title (from first market's event context)
    pub title: String,
    /// Priority score (higher = more interesting)
    pub priority: f64,
}

/// Market categories for prioritization
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MarketCategory {
    Economics,    // CPI, GDP, Fed, unemployment, etc.
    Politics,     // Elections, legislation, etc.
    Crypto,       // Bitcoin, ETH, etc.
    Sports,       // NFL, NBA, MLB, soccer, etc.
    Finance,      // S&P, NASDAQ, stocks, etc.
    Commodities,  // Gold, Silver, Copper, Oil, NatGas
    Forex,        // EUR/USD, USD/JPY
    Weather,      // Temperature, climate
    Culture,      // Entertainment, tech, social
    Other,
}

impl MarketCategory {
    /// Infer category from ticker + title
    pub fn from_context(ticker: &str, title: &str) -> Self {
        let t = ticker.to_uppercase();
        let tl = title.to_lowercase();

        // Economics
        if t.contains("CPI") || t.contains("GDP") || t.contains("FED")
            || t.contains("FOMC") || t.contains("UNEMP") || t.contains("INFL")
            || tl.contains("inflation") || tl.contains("interest rate")
            || tl.contains("federal reserve") || tl.contains("jobs report")
        {
            return Self::Economics;
        }

        // Politics
        if t.contains("PRES") || t.contains("ELECT") || t.contains("SENATE")
            || t.contains("HOUSE") || t.contains("GOV") || t.contains("TRUMP")
            || t.contains("BIDEN") || t.contains("HARRIS")
            || tl.contains("election") || tl.contains("president")
            || tl.contains("congress") || tl.contains("vote")
        {
            return Self::Politics;
        }

        // Crypto
        if t.contains("BTC") || t.contains("ETH") || t.contains("CRYPTO")
            || t.contains("BITCOIN") || t.contains("SOL")
            || tl.contains("bitcoin") || tl.contains("ethereum")
            || tl.contains("crypto")
        {
            return Self::Crypto;
        }

        // Sports
        if t.contains("NFL") || t.contains("NBA") || t.contains("MLB")
            || t.contains("NHL") || t.contains("EPL") || t.contains("MLS")
            || t.contains("UFC") || t.contains("FIFA")
            || t.contains("PGA") || t.contains("TENNIS") || t.contains("ATP")
            || t.contains("WTA") || t.contains("NCAA") || t.contains("LIVR")
            || t.contains("SOCCER") || t.contains("CRICKET")
            || tl.contains("game") || tl.contains("match")
            || tl.contains("win") || tl.contains("championship")
            || tl.contains("tournament") || tl.contains("golf")
            || tl.contains("tennis") || tl.contains("basketball")
        {
            return Self::Sports;
        }

        // Finance
        if t.contains("SPX") || t.contains("SPY") || t.contains("NASDAQ")
            || t.contains("NDX") || t.contains("STOCK") || t.contains("DOW")
            || t.contains("INXU") || t.contains("RUSSELL")
            || tl.contains("s&p") || tl.contains("stock market")
            || tl.contains("nasdaq") || tl.contains("dow jones")
        {
            return Self::Finance;
        }

        // Commodities — Gold, Silver, Copper, Oil, Natural Gas
        if t.contains("GOLD") || t.contains("SILVER") || t.contains("COPPER")
            || t.contains("WTI") || t.contains("BRENT") || t.contains("NATGAS")
            || tl.contains("gold") || tl.contains("silver") || tl.contains("copper")
            || tl.contains("crude oil") || tl.contains("brent") || tl.contains("natural gas")
            || tl.contains("wti")
        {
            return Self::Commodities;
        }

        // Forex — Currency pairs
        if t.contains("EURUSD") || t.contains("USDJPY")
            || t.contains("GBPUSD") || t.contains("USDCAD")
            || tl.contains("eur/usd") || tl.contains("usd/jpy")
            || tl.contains("exchange rate")
        {
            return Self::Forex;
        }

        // Weather — enhanced detection for KXHIGH*/KXLOWT* temperature markets
        if t.starts_with("KXHIGH") || t.starts_with("KXLOWT")
            || t.starts_with("KXSNOW") || t.starts_with("KXNYCSNOW")
            || t.contains("TEMP") || t.contains("WEATHER") || t.contains("CLIMATE")
            || t.contains("HURR") || tl.contains("temperature")
            || tl.contains("weather") || tl.contains("hurricane")
            || tl.contains("highest temp") || tl.contains("lowest temp")
        {
            return Self::Weather;
        }

        Self::Other
    }

    /// Base priority multiplier for this category
    pub fn priority_weight(&self) -> f64 {
        match self {
            Self::Economics => 1.5,  // High edge potential
            Self::Politics => 1.3,  // Good volume
            Self::Crypto => 1.4,    // Volatile, edge exists
            Self::Finance => 1.3,   // Parallel signals
            Self::Commodities => 1.3, // Stat model, diversification
            Self::Forex => 1.3,     // Stat model, low vol but liquid
            Self::Sports => 1.0,    // Requires domain expertise
            Self::Weather => 1.4,   // Strong stat model edge (ensemble forecasts)
            Self::Culture => 0.7,   // Low volume usually
            Self::Other => 0.5,
        }
    }
}

impl std::fmt::Display for MarketCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Economics => write!(f, "Economics"),
            Self::Politics => write!(f, "Politics"),
            Self::Crypto => write!(f, "Crypto"),
            Self::Sports => write!(f, "Sports"),
            Self::Finance => write!(f, "Finance"),
            Self::Commodities => write!(f, "Commodities"),
            Self::Forex => write!(f, "Forex"),
            Self::Weather => write!(f, "Weather"),
            Self::Culture => write!(f, "Culture"),
            Self::Other => write!(f, "Other"),
        }
    }
}

// ─── Event Manager ───────────────────────────────────────────────

/// Manages event grouping, prioritization, and market selection
pub struct EventManager {
    /// Maximum events to analyze per cycle
    max_events_per_cycle: usize,
    /// Maximum markets per event to analyze
    max_markets_per_event: usize,
    /// Minimum volume for an event to be considered
    min_event_volume: u64,
    /// Category filters (empty = all)
    enabled_categories: Vec<MarketCategory>,
}

impl EventManager {
    pub fn new() -> Self {
        Self {
            max_events_per_cycle: std::env::var("MAX_EVENTS_PER_CYCLE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(60),
            max_markets_per_event: std::env::var("MAX_MARKETS_PER_EVENT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(10),
            min_event_volume: std::env::var("MIN_EVENT_VOLUME")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(100),
            enabled_categories: Vec::new(), // Empty = all categories
        }
    }

    /// Group markets by event_ticker and compute priority
    pub fn group_markets(&self, markets: Vec<KalshiMarket>) -> Vec<EventGroup> {
        let mut event_map: HashMap<String, Vec<KalshiMarket>> = HashMap::new();

        for market in markets {
            let event_key = if market.event_ticker.is_empty() {
                // Markets without event_ticker get their own group
                format!("_single_{}", market.ticker)
            } else {
                market.event_ticker.clone()
            };
            event_map.entry(event_key).or_default().push(market);
        }

        let mut groups: Vec<EventGroup> = event_map
            .into_iter()
            .map(|(event_ticker, mut markets)| {
                // Sort markets within event: prefer high-volume, then mid-price.
                // When volume_24h is 0 for all (newly listed), proximity to 50¢
                // puts the most tradeable (interesting) markets first.
                markets.sort_by(|a, b| {
                    let va = a.volume_24h.unwrap_or(0);
                    let vb = b.volume_24h.unwrap_or(0);
                    // Primary sort: volume descending
                    if va != vb {
                        return vb.cmp(&va);
                    }
                    // Tiebreak: mid-price proximity (closer to 50¢ = better)
                    let price_a = {
                        let lp = a.last_price.unwrap_or(0);
                        if lp > 0 { lp } else {
                            let yb = a.yes_bid.unwrap_or(0);
                            let ya = a.yes_ask.unwrap_or(0);
                            if yb > 0 || ya > 0 { (yb + ya) / 2 } else { 0 }
                        }
                    };
                    let price_b = {
                        let lp = b.last_price.unwrap_or(0);
                        if lp > 0 { lp } else {
                            let yb = b.yes_bid.unwrap_or(0);
                            let ya = b.yes_ask.unwrap_or(0);
                            if yb > 0 || ya > 0 { (yb + ya) / 2 } else { 0 }
                        }
                    };
                    let dist_a = (price_a as i64 - 50).unsigned_abs();
                    let dist_b = (price_b as i64 - 50).unsigned_abs();
                    dist_a.cmp(&dist_b)
                });

                let total_volume: u64 = markets.iter().map(|m| m.volume.unwrap_or(0)).sum();
                let total_volume_24h: u64 = markets.iter().map(|m| m.volume_24h.unwrap_or(0)).sum();

                // Infer category and title from the first/highest-volume market
                let first = &markets[0];
                let title = if !first.title.is_empty() {
                    first.title.clone()
                } else if !first.question.is_empty() {
                    first.question.clone()
                } else {
                    event_ticker.clone()
                };
                let category = MarketCategory::from_context(&event_ticker, &title);

                // Compute priority score
                let volume_score = (total_volume_24h as f64).ln().max(0.0);
                let market_count_bonus = (markets.len() as f64).sqrt();
                let category_weight = category.priority_weight();

                // Expiry proximity boost: daily events (expiring within 48h) get a
                // large priority bonus. This prevents yearly/monthly events from
                // crowding out the short-term daily events we actually trade.
                // Parse close_time from first market to estimate expiry.
                let expiry_boost = {
                    let mut boost = 0.0f64;
                    if let Some(ref ct) = markets[0].close_time {
                        if let Ok(close) = chrono::DateTime::parse_from_rfc3339(ct) {
                            let now = chrono::Utc::now();
                            let hours_remaining = (close.signed_duration_since(now)).num_minutes() as f64 / 60.0;
                            if hours_remaining > 0.0 && hours_remaining <= 48.0 {
                                // Closer to expiry = bigger boost. Max boost ~15 for events expiring in 1h
                                boost = 15.0 * (1.0 - hours_remaining / 48.0);
                            }
                        }
                    }
                    boost
                };

                let priority = volume_score * category_weight + market_count_bonus + expiry_boost;

                EventGroup {
                    event_ticker,
                    markets,
                    total_volume,
                    total_volume_24h,
                    category,
                    title,
                    priority,
                }
            })
            .collect();

        // Sort by priority descending
        groups.sort_by(|a, b| b.priority.partial_cmp(&a.priority).unwrap_or(std::cmp::Ordering::Equal));

        groups
    }

    /// Select the top events and their best markets for this trading cycle
    pub fn select_opportunities(&self, markets: Vec<KalshiMarket>) -> Vec<EventGroup> {
        let mut groups = self.group_markets(markets);

        // Filter by minimum volume — but exempt stat-eligible categories
        // (Crypto/Finance/Weather) since daily events may have low volume
        // when newly listed and we model them with stat, not volume signals.
        groups.retain(|g| {
            matches!(g.category,
                MarketCategory::Crypto | MarketCategory::Finance | MarketCategory::Weather
                | MarketCategory::Commodities | MarketCategory::Forex)
            || g.total_volume >= self.min_event_volume
        });

        // Filter by category if specified
        if !self.enabled_categories.is_empty() {
            groups.retain(|g| self.enabled_categories.contains(&g.category));
        }

        // ── Category-aware slot reservation ──────────────────────────
        // Problem: Sports/esports events dominate by volume (PGA=4.5M, ATP=500K)
        // and can fill all 60 event slots, crowding out Crypto/Finance/Weather
        // events that we actually trade. Fix: reserve a portion of slots for
        // stat-eligible categories (Crypto, Finance, Weather).
        let reserved_stat_slots: usize = std::env::var("RESERVED_STAT_SLOTS")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(20);
        let max_events = self.max_events_per_cycle;

        // Split into stat-eligible vs other
        let (stat_groups, other_groups): (Vec<_>, Vec<_>) = groups.into_iter().partition(|g| {
            matches!(g.category,
                MarketCategory::Crypto | MarketCategory::Finance | MarketCategory::Weather
                | MarketCategory::Commodities | MarketCategory::Forex)
        });

        info!("[EventMgr] Category split: {} stat-eligible, {} other ({} total after volume filter)",
            stat_groups.len(), other_groups.len(), stat_groups.len() + other_groups.len());

        // Log top stat-eligible events to verify daily crypto/weather shows up
        if !stat_groups.is_empty() {
            info!("[EventMgr] Top stat events: {}",
                stat_groups.iter().take(5)
                    .map(|g| format!("{}({}, v24h={}, pri={:.1})", g.event_ticker, g.category, g.total_volume_24h, g.priority))
                    .collect::<Vec<_>>().join(", "));
            // Log weather-specific events to debug daily high/low visibility
            let weather_events: Vec<_> = stat_groups.iter()
                .filter(|g| matches!(g.category, MarketCategory::Weather))
                .take(10)
                .map(|g| format!("{}(v24h={}, pri={:.1})", g.event_ticker, g.total_volume_24h, g.priority))
                .collect();
            if !weather_events.is_empty() {
                info!("[EventMgr] Weather events (top 10): {}", weather_events.join(", "));
            }
        }

        // Take up to reserved_stat_slots from stat groups (already sorted by priority)
        let stat_count = stat_groups.len().min(reserved_stat_slots);
        let remaining_slots = max_events.saturating_sub(stat_count);

        // Fill remaining slots from other categories
        let other_count = other_groups.len().min(remaining_slots);

        // If stat groups underflow their reservation, give extra slots to others
        let extra_other = reserved_stat_slots.saturating_sub(stat_count);
        let final_other_count = (other_count + extra_other).min(other_groups.len());

        let mut selected: Vec<EventGroup> = Vec::with_capacity(max_events);
        selected.extend(stat_groups.into_iter().take(stat_count));
        selected.extend(other_groups.into_iter().take(final_other_count));

        // Re-sort by priority so processing order is optimal
        selected.sort_by(|a, b| b.priority.partial_cmp(&a.priority).unwrap_or(std::cmp::Ordering::Equal));

        // Limit markets per event
        for group in &mut selected {
            group.markets.truncate(self.max_markets_per_event);
        }

        let total_markets: usize = selected.iter().map(|g| g.markets.len()).sum();
        let stat_selected = selected.iter().filter(|g| matches!(g.category,
            MarketCategory::Crypto | MarketCategory::Finance | MarketCategory::Weather
            | MarketCategory::Commodities | MarketCategory::Forex)).count();
        info!(
            "[EventMgr] Selected {} events ({} stat-eligible) with {} total markets",
            selected.len(),
            stat_selected,
            total_markets
        );

        if !selected.is_empty() {
            info!(
                "[EventMgr] Top events: {}",
                selected
                    .iter()
                    .take(5)
                    .map(|g| format!(
                        "{}({}, vol={}, pri={:.1})",
                        g.event_ticker, g.category, g.total_volume_24h, g.priority
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }

        selected
    }

    /// Build a context string describing sibling markets WITHOUT prices.
    /// Used for Stage 1 research to prevent price-anchoring bias.
    /// The LLM should form an independent probability estimate.
    pub fn build_event_context_blind(group: &EventGroup, exclude_ticker: &str) -> String {
        let mut ctx = format!(
            "EVENT: {} (Category: {})\n",
            group.title, group.category
        );

        let siblings: Vec<_> = group.markets.iter()
            .filter(|m| m.ticker != exclude_ticker)
            .collect();

        if !siblings.is_empty() {
            ctx.push_str(&format!("Related markets in this event ({}):\n", siblings.len()));
            for m in siblings.iter().take(8) {
                let q = if m.question.is_empty() { &m.title } else { &m.question };
                ctx.push_str(&format!("  - {}\n", q));
            }
        }

        ctx
    }
}

// ─── Tests ───────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn make_market(ticker: &str, event_ticker: &str, volume_24h: u64) -> KalshiMarket {
        KalshiMarket {
            ticker: ticker.to_string(),
            event_ticker: event_ticker.to_string(),
            title: format!("Will {} happen?", ticker),
            question: String::new(),
            subtitle: String::new(),
            yes_sub_title: String::new(),
            yes_bid: Some(45),
            yes_ask: Some(55),
            no_bid: Some(45),
            no_ask: Some(55),
            last_price: Some(50),
            previous_close: None,
            volume: Some(volume_24h * 10),
            volume_24h: Some(volume_24h),
            close_time: None,
            expected_expiration_time: None,
            price: None,
        }
    }

    #[test]
    fn test_group_markets() {
        let mgr = EventManager::new();
        let markets = vec![
            make_market("CPI-25JUL-3.0", "KXCPI-25JUL", 5000),
            make_market("CPI-25JUL-3.5", "KXCPI-25JUL", 3000),
            make_market("CPI-25JUL-4.0", "KXCPI-25JUL", 1000),
            make_market("BTC-100K", "KXBTC-100K", 8000),
            make_market("SINGLE-MARKET", "", 200),
        ];
        let groups = mgr.group_markets(markets);
        assert_eq!(groups.len(), 3); // 2 event groups + 1 single

        // BTC should likely be first (higher volume)
        let btc_group = groups.iter().find(|g| g.event_ticker == "KXBTC-100K").unwrap();
        assert_eq!(btc_group.markets.len(), 1);
        assert_eq!(btc_group.category, MarketCategory::Crypto);

        let cpi_group = groups.iter().find(|g| g.event_ticker == "KXCPI-25JUL").unwrap();
        assert_eq!(cpi_group.markets.len(), 3);
        assert_eq!(cpi_group.category, MarketCategory::Economics);
    }

    #[test]
    fn test_category_detection() {
        assert_eq!(MarketCategory::from_context("KXCPI-25JUL", "CPI report"), MarketCategory::Economics);
        assert_eq!(MarketCategory::from_context("KXPRES-2028", "Who will be president?"), MarketCategory::Politics);
        assert_eq!(MarketCategory::from_context("KXBTC-100K", "Bitcoin above 100k"), MarketCategory::Crypto);
        assert_eq!(MarketCategory::from_context("KXNFL-SB", "NFL Super Bowl winner"), MarketCategory::Sports);
    }

    #[test]
    fn test_select_with_volume_filter() {
        let mgr = EventManager::new();
        let markets = vec![
            make_market("HIGH-VOL", "EV1", 10000),
            make_market("LOW-VOL", "EV2", 5),
        ];
        let selected = mgr.select_opportunities(markets);
        // EV2 should be filtered out (volume < 100)
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].event_ticker, "EV1");
    }
}
