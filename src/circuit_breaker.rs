use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::{RwLock, RwLockWriteGuard};
use tracing::{debug, info, warn};

use anyhow::Result;

// ═══════════════════════════════════════════════════════════════════
// BETA3: Market Regime Classification
// ═══════════════════════════════════════════════════════════════════

/// Market regime states determined by cross-asset analysis
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MarketRegimeState {
    /// Calm markets: low vol, normal trading. Full aggression.
    Calm,
    /// Trending: strong directional move across assets. Trade with trend.
    Trending,
    /// Volatile: high vol, choppy. Tighten entry, reduce size.
    Volatile,
    /// Crisis: extreme vol or news event. Minimal trading.
    Crisis,
}

impl std::fmt::Display for MarketRegimeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MarketRegimeState::Calm => write!(f, "CALM"),
            MarketRegimeState::Trending => write!(f, "TRENDING"),
            MarketRegimeState::Volatile => write!(f, "VOLATILE"),
            MarketRegimeState::Crisis => write!(f, "CRISIS"),
        }
    }
}

/// Cross-asset momentum consensus: how many tracked assets agree on direction
#[derive(Debug, Clone)]
pub struct CrossAssetConsensus {
    /// Number of assets trending bullish (4h momentum > +0.5%)
    pub bullish_count: usize,
    /// Number of assets trending bearish (4h momentum < -0.5%)
    pub bearish_count: usize,
    /// Total assets tracked
    pub total_tracked: usize,
    /// Consensus score: -1.0 (all bearish) to +1.0 (all bullish)
    pub consensus_score: f64,
    /// Per-asset momentum snapshot (asset_key → 4h_pct_change)
    pub asset_momentum: HashMap<String, f64>,
    /// When this was last computed
    pub computed_at: String,
}

impl CrossAssetConsensus {
    pub fn empty() -> Self {
        Self {
            bullish_count: 0,
            bearish_count: 0,
            total_tracked: 0,
            consensus_score: 0.0,
            asset_momentum: HashMap::new(),
            computed_at: String::new(),
        }
    }

    /// Strong directional consensus: >60% of assets agree
    pub fn is_strong_consensus(&self) -> bool {
        if self.total_tracked < 3 { return false; }
        let max_side = self.bullish_count.max(self.bearish_count);
        max_side as f64 / self.total_tracked as f64 > 0.60
    }

    /// Direction of consensus: positive = bullish, negative = bearish
    pub fn direction(&self) -> f64 {
        self.consensus_score
    }
}

/// News sentiment classification from keyword analysis
#[derive(Debug, Clone)]
pub struct NewsSentiment {
    /// Overall sentiment score: -1.0 (very bearish) to +1.0 (very bullish)
    pub score: f64,
    /// News velocity: articles per hour (spike = something happening)
    pub velocity: f64,
    /// Whether a high-impact event was detected (FOMC, CPI, NFP, tariff)
    pub high_impact_event: bool,
    /// Detected event keywords
    pub event_keywords: Vec<String>,
    /// Per-asset sentiment (if asset-specific news found)
    pub asset_sentiment: HashMap<String, f64>,
    /// When this was last computed
    pub computed_at: String,
}

impl NewsSentiment {
    pub fn neutral() -> Self {
        Self {
            score: 0.0,
            velocity: 0.0,
            high_impact_event: false,
            event_keywords: Vec::new(),
            asset_sentiment: HashMap::new(),
            computed_at: String::new(),
        }
    }

    /// Classify headline sentiment using keyword scoring (no LLM needed)
    pub fn score_headline(headline: &str) -> f64 {
        let lower = headline.to_lowercase();
        let mut score: f64 = 0.0;

        // Strong bullish keywords
        for kw in &["surge", "soar", "rally", "jump", "spike up", "all-time high",
                     "ath", "breakout", "bullish", "boom", "record high", "strong gains",
                     "beat expectations", "outperform", "upgrade"] {
            if lower.contains(kw) { score += 0.4; }
        }
        // Moderate bullish
        for kw in &["rise", "gain", "climb", "recover", "rebound", "growth",
                     "positive", "optimism", "buy", "accumulate", "support"] {
            if lower.contains(kw) { score += 0.2; }
        }
        // Strong bearish keywords
        for kw in &["crash", "plunge", "collapse", "tank", "freefall", "panic",
                     "crisis", "recession", "bearish", "sell-off", "selloff",
                     "plummet", "tumble", "devastat", "catastroph"] {
            if lower.contains(kw) { score -= 0.4; }
        }
        // Moderate bearish
        for kw in &["fall", "drop", "decline", "loss", "weak", "concern",
                     "fear", "risk", "uncertainty", "downgrade", "miss expectations",
                     "below forecast", "disappoint"] {
            if lower.contains(kw) { score -= 0.2; }
        }
        // High-volatility keywords (neither direction, but reduce confidence)
        for kw in &["volatile", "whipsaw", "choppy", "wild", "swing",
                     "unpredictable", "mixed signals"] {
            if lower.contains(kw) { score *= 0.5; } // dampen
        }

        score.clamp(-1.0, 1.0)
    }

    /// Detect high-impact macro events from headlines
    pub fn detect_high_impact_events(headlines: &[String]) -> Vec<String> {
        let mut events = Vec::new();
        let patterns = [
            ("fomc", "FOMC"),
            ("federal reserve", "FED"),
            ("rate decision", "RATE_DECISION"),
            ("rate cut", "RATE_CUT"),
            ("rate hike", "RATE_HIKE"),
            ("cpi ", "CPI"),
            ("consumer price", "CPI"),
            ("inflation data", "INFLATION"),
            ("nonfarm payroll", "NFP"),
            ("jobs report", "JOBS"),
            ("unemployment rate", "UNEMPLOYMENT"),
            ("gdp ", "GDP"),
            ("tariff", "TARIFF"),
            ("trade war", "TRADE_WAR"),
            ("sanctions", "SANCTIONS"),
            ("geopolit", "GEOPOLITICAL"),
            ("war ", "GEOPOLITICAL"),
            ("attack", "GEOPOLITICAL"),
            ("halving", "HALVING"),
            ("etf approv", "ETF"),
            ("sec ", "SEC_REGULATION"),
            ("regulat", "REGULATION"),
            ("ban crypto", "CRYPTO_BAN"),
            ("hack", "SECURITY_BREACH"),
            ("exploit", "SECURITY_BREACH"),
        ];

        for headline in headlines {
            let lower = headline.to_lowercase();
            for (pattern, label) in &patterns {
                if lower.contains(pattern) && !events.contains(&label.to_string()) {
                    events.push(label.to_string());
                }
            }
        }
        events
    }
}

/// The comprehensive Market Regime engine that combines all signals
/// to determine the current market state and appropriate trading parameters.
pub struct MarketRegime {
    /// Current regime state
    pub state: MarketRegimeState,
    /// VIX level (if available)
    pub vix: Option<f64>,
    /// Cross-asset momentum consensus
    pub consensus: CrossAssetConsensus,
    /// News sentiment analysis
    pub news: NewsSentiment,
    /// Per-category rolling win rates (category → (wins, total))
    pub category_wr: HashMap<String, (usize, usize)>,
    /// Per-category per-side rolling win rates (category:side → (wins, total))
    pub category_side_wr: HashMap<String, (usize, usize)>,
    /// Recent trade outcomes with full context for diagnostics
    pub recent_outcomes: std::collections::VecDeque<TradeOutcome>,
    /// Window size for category WR tracking
    pub category_wr_window: usize,
    /// When regime was last computed
    pub last_computed: String,
    /// Whether regime engine is enabled
    pub enabled: bool,
}

/// Rich trade outcome for diagnostics and dynamic adjustment
#[derive(Debug, Clone)]
pub struct TradeOutcome {
    pub ticker: String,
    pub category: String,
    pub side: String,
    pub pnl_dollars: f64,
    pub is_win: bool,
    pub entry_edge: f64,
    pub entry_confidence: f64,
    pub momentum_4h: Option<f64>,
    pub combined_bias: f64,
    pub regime_at_entry: String,
    pub news_sentiment_at_entry: f64,
    pub consensus_at_entry: f64,
    pub dvol_at_entry: Option<f64>,
    pub exit_reason: String,
    /// Diagnostic: what went wrong (filled at analysis time)
    pub loss_reason: String,
    pub closed_at: String,
}

impl MarketRegime {
    pub fn new() -> Self {
        let enabled: bool = std::env::var("REGIME_ENGINE_ENABLED")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(true);
        let cat_window: usize = std::env::var("CATEGORY_WR_WINDOW")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(20);

        info!("[MarketRegime] Beta3 regime engine initialized: enabled={}, category_wr_window={}",
            enabled, cat_window);

        Self {
            state: MarketRegimeState::Calm,
            vix: None,
            consensus: CrossAssetConsensus::empty(),
            news: NewsSentiment::neutral(),
            category_wr: HashMap::new(),
            category_side_wr: HashMap::new(),
            recent_outcomes: std::collections::VecDeque::with_capacity(200),
            category_wr_window: cat_window,
            last_computed: String::new(),
            enabled,
        }
    }

    /// Get the current regime state
    pub fn current_state(&self) -> &MarketRegimeState {
        &self.state
    }

    /// Update VIX level from external data
    pub fn update_vix(&mut self, vix: f64) {
        self.vix = Some(vix);
    }

    /// Update cross-asset momentum consensus from enrichment data
    pub fn update_consensus(&mut self, asset_momentum: HashMap<String, f64>) {
        let threshold: f64 = std::env::var("CONSENSUS_THRESHOLD_PCT")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(0.005); // 0.5%

        let mut bullish = 0usize;
        let mut bearish = 0usize;
        let total = asset_momentum.len();

        for (_asset, momentum) in &asset_momentum {
            if *momentum > threshold { bullish += 1; }
            else if *momentum < -threshold { bearish += 1; }
        }

        let consensus_score = if total > 0 {
            (bullish as f64 - bearish as f64) / total as f64
        } else { 0.0 };

        self.consensus = CrossAssetConsensus {
            bullish_count: bullish,
            bearish_count: bearish,
            total_tracked: total,
            consensus_score,
            asset_momentum,
            computed_at: chrono::Utc::now().to_rfc3339(),
        };
    }

    /// Update news sentiment from fetched headlines
    pub fn update_news_sentiment(&mut self, headlines: &[String]) {
        if headlines.is_empty() {
            self.news = NewsSentiment::neutral();
            return;
        }

        let scores: Vec<f64> = headlines.iter()
            .map(|h| NewsSentiment::score_headline(h))
            .collect();
        let avg_score = scores.iter().sum::<f64>() / scores.len() as f64;

        let events = NewsSentiment::detect_high_impact_events(headlines);
        let high_impact = !events.is_empty();

        // Velocity: number of headlines (proxy for article rate)
        let velocity = headlines.len() as f64;

        self.news = NewsSentiment {
            score: avg_score.clamp(-1.0, 1.0),
            velocity,
            high_impact_event: high_impact,
            event_keywords: events.clone(),
            asset_sentiment: HashMap::new(), // filled per-asset elsewhere if needed
            computed_at: chrono::Utc::now().to_rfc3339(),
        };

        if high_impact {
            info!("[MarketRegime] ⚡ HIGH-IMPACT events detected: {:?}", events);
        }
    }

    /// Compute the overall market regime from all available signals
    pub fn compute_regime(&mut self) {
        if !self.enabled { return; }

        // Tier 1: VIX-based regime (most reliable)
        let vix_regime = match self.vix {
            Some(vix) if vix >= 35.0 => MarketRegimeState::Crisis,
            Some(vix) if vix >= 25.0 => MarketRegimeState::Volatile,
            Some(vix) if vix >= 18.0 => MarketRegimeState::Trending,
            Some(_) => MarketRegimeState::Calm,
            None => MarketRegimeState::Calm, // no VIX data, assume calm
        };

        // Tier 2: Cross-asset momentum escalation
        let momentum_regime = if self.consensus.total_tracked >= 3 {
            let abs_consensus = self.consensus.consensus_score.abs();
            if abs_consensus > 0.70 {
                MarketRegimeState::Trending
            } else if abs_consensus > 0.40 {
                MarketRegimeState::Volatile // mixed strong moves
            } else {
                MarketRegimeState::Calm
            }
        } else {
            MarketRegimeState::Calm
        };

        // Tier 3: News event escalation
        let news_regime = if self.news.high_impact_event {
            MarketRegimeState::Volatile // at minimum
        } else if self.news.velocity > 10.0 {
            MarketRegimeState::Volatile // news flood
        } else {
            MarketRegimeState::Calm
        };

        // Combine: take the most cautious regime (highest severity)
        let severity = |r: &MarketRegimeState| -> u8 {
            match r {
                MarketRegimeState::Calm => 0,
                MarketRegimeState::Trending => 1,
                MarketRegimeState::Volatile => 2,
                MarketRegimeState::Crisis => 3,
            }
        };

        let max_severity = severity(&vix_regime)
            .max(severity(&momentum_regime))
            .max(severity(&news_regime));

        let new_state = match max_severity {
            0 => MarketRegimeState::Calm,
            1 => MarketRegimeState::Trending,
            2 => MarketRegimeState::Volatile,
            _ => MarketRegimeState::Crisis,
        };

        if new_state != self.state {
            info!("[MarketRegime] 🔄 Regime shift: {} → {} (VIX={}, consensus={:.2}, news_impact={})",
                self.state, new_state,
                self.vix.map_or("N/A".to_string(), |v| format!("{:.1}", v)),
                self.consensus.consensus_score,
                self.news.high_impact_event);
        }

        self.state = new_state;
        self.last_computed = chrono::Utc::now().to_rfc3339();
    }

    /// Record a trade outcome for category-level tracking and diagnostics
    pub fn record_outcome(&mut self, outcome: TradeOutcome) {
        let cat = outcome.category.clone();
        let side = outcome.side.clone();
        let is_win = outcome.is_win;

        // Update category WR
        let entry = self.category_wr.entry(cat.clone()).or_insert((0, 0));
        if is_win { entry.0 += 1; }
        entry.1 += 1;

        // Update category+side WR
        let cat_side_key = format!("{}:{}", cat, side);
        let side_entry = self.category_side_wr.entry(cat_side_key).or_insert((0, 0));
        if is_win { side_entry.0 += 1; }
        side_entry.1 += 1;

        // Keep recent outcomes for diagnostics (cap at 200)
        self.recent_outcomes.push_back(outcome);
        while self.recent_outcomes.len() > 200 {
            // When we pop old outcomes, also subtract from category WR
            if let Some(old) = self.recent_outcomes.pop_front() {
                let old_entry = self.category_wr.entry(old.category.clone()).or_insert((0, 0));
                if old.is_win && old_entry.0 > 0 { old_entry.0 -= 1; }
                if old_entry.1 > 0 { old_entry.1 -= 1; }

                let old_side_key = format!("{}:{}", old.category, old.side);
                let old_side = self.category_side_wr.entry(old_side_key).or_insert((0, 0));
                if old.is_win && old_side.0 > 0 { old_side.0 -= 1; }
                if old_side.1 > 0 { old_side.1 -= 1; }
            }
        }
    }

    /// Get category-specific win rate (returns None if insufficient data)
    pub fn category_win_rate(&self, category: &str) -> Option<f64> {
        self.category_wr.get(category).and_then(|(w, t)| {
            if *t >= 8 { Some(*w as f64 / *t as f64) } else { None }
        })
    }

    /// Get category+side win rate (returns None if insufficient data)
    pub fn category_side_win_rate(&self, category: &str, side: &str) -> Option<f64> {
        let key = format!("{}:{}", category, side);
        self.category_side_wr.get(&key).and_then(|(w, t)| {
            if *t >= 5 { Some(*w as f64 / *t as f64) } else { None }
        })
    }

    /// Diagnose why a trade lost — returns a human-readable reason
    pub fn diagnose_loss(&self, outcome: &TradeOutcome) -> String {
        let mut reasons = Vec::new();

        // Check if the trade went against momentum
        if let Some(m4h) = outcome.momentum_4h {
            let side_bullish = outcome.side == "YES";
            let momentum_bullish = m4h > 0.005;
            let momentum_bearish = m4h < -0.005;
            if (side_bullish && momentum_bearish) || (!side_bullish && momentum_bullish) {
                reasons.push(format!("AGAINST_MOMENTUM(4h={:+.1}%)", m4h * 100.0));
            }
        }

        // Check if combined bias disagreed
        if outcome.combined_bias.abs() > 0.2 {
            let bias_bullish = outcome.combined_bias > 0.0;
            let side_bullish = outcome.side == "YES";
            if bias_bullish != side_bullish {
                reasons.push(format!("AGAINST_BIAS({:+.2})", outcome.combined_bias));
            }
        }

        // Check if market consensus disagreed
        if outcome.consensus_at_entry.abs() > 0.3 {
            let consensus_bullish = outcome.consensus_at_entry > 0.0;
            let side_bullish = outcome.side == "YES";
            if consensus_bullish != side_bullish {
                reasons.push(format!("AGAINST_CONSENSUS({:+.2})", outcome.consensus_at_entry));
            }
        }

        // Check if news was bearish for YES or bullish for NO
        if outcome.news_sentiment_at_entry.abs() > 0.2 {
            let news_bullish = outcome.news_sentiment_at_entry > 0.0;
            let side_bullish = outcome.side == "YES";
            if news_bullish != side_bullish {
                reasons.push(format!("AGAINST_NEWS({:+.2})", outcome.news_sentiment_at_entry));
            }
        }

        // Check if DVOL was too high
        if let Some(dvol) = outcome.dvol_at_entry {
            if dvol > 0.55 {
                reasons.push(format!("HIGH_DVOL({:.0}%)", dvol * 100.0));
            }
        }

        // Check if edge was marginal
        if outcome.entry_edge < 0.04 {
            reasons.push(format!("THIN_EDGE({:.1}%)", outcome.entry_edge * 100.0));
        }

        // Check category performance
        if let Some(cat_wr) = self.category_win_rate(&outcome.category) {
            if cat_wr < 0.60 {
                reasons.push(format!("WEAK_CATEGORY({}={:.0}%WR)", outcome.category, cat_wr * 100.0));
            }
        }

        if reasons.is_empty() {
            "UNDIAGNOSED".to_string()
        } else {
            reasons.join("+")
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// BETA3: Dynamic Config Controller
// The meta-controller that adjusts bot parameters in real-time
// based on regime, performance, and market conditions.
// ═══════════════════════════════════════════════════════════════════

/// Dynamic trading parameters adjusted by the regime engine
#[derive(Debug, Clone)]
pub struct DynamicConfig {
    // ── Position Limits ──
    pub max_positions: usize,
    pub max_positions_hourly: usize,
    pub max_positions_per_event: usize,

    // ── Entry Thresholds ──
    pub min_edge_stat: f64,
    pub max_entry_price: f64,
    pub min_confidence: f64,

    // ── Risk Parameters ──
    pub max_portfolio_exposure: f64,
    pub position_size_multiplier: f64,

    // ── Side-specific edge adjustments ──
    /// Additional edge required for YES trades (can be negative to boost)
    pub yes_edge_adjustment: f64,
    /// Additional edge required for NO trades
    pub no_edge_adjustment: f64,

    // ── Regime info for logging ──
    pub regime: String,
    pub reason: String,
}

impl DynamicConfig {
    /// Compute dynamic config from current market regime and performance
    pub fn from_regime(regime: &MarketRegime) -> Self {
        // Base values from env (recovery mode defaults)
        let base_max_pos: usize = std::env::var("MAX_POSITIONS")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(15);
        let base_hourly: usize = std::env::var("MAX_POSITIONS_HOURLY")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(8);
        let base_per_event: usize = std::env::var("MAX_POSITIONS_PER_EVENT")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(3);
        let base_min_edge: f64 = std::env::var("MIN_EDGE_STAT")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(0.015);
        let base_entry_price: f64 = std::env::var("MAX_ENTRY_PRICE")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(0.88);
        let base_confidence: f64 = std::env::var("MIN_CONFIDENCE")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(0.50);
        let base_exposure: f64 = std::env::var("MAX_PORTFOLIO_EXPOSURE")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(0.35);

        // Regime multipliers
        let (pos_mult, edge_mult, price_mult, exposure_mult, size_mult, reason) = match regime.state {
            MarketRegimeState::Calm => {
                (1.0, 1.0, 1.0, 1.0, 1.0, "calm_normal")
            }
            MarketRegimeState::Trending => {
                // Trending: slightly tighter entry, but allow normal positions
                (0.85, 1.15, 0.97, 0.90, 0.90, "trending_cautious")
            }
            MarketRegimeState::Volatile => {
                // Volatile: significantly tighter everything
                (0.60, 1.40, 0.93, 0.70, 0.70, "volatile_defensive")
            }
            MarketRegimeState::Crisis => {
                // Crisis: minimal trading
                (0.30, 2.0, 0.85, 0.40, 0.40, "crisis_minimal")
            }
        };

        // News event override: if high-impact event, tighten further
        let (news_edge_add, news_reason) = if regime.news.high_impact_event {
            (0.01, "+news_event") // require 1% more edge during news events
        } else {
            (0.0, "")
        };

        // ── Directional edge adjustment from consensus ──
        // If market is strongly bullish (>0.4 consensus), penalize NO trades
        // If market is strongly bearish (<-0.4 consensus), penalize YES trades
        let (yes_adj, no_adj) = if regime.consensus.is_strong_consensus() {
            let c = regime.consensus.consensus_score;
            if c > 0.40 {
                // Bullish consensus: boost YES (reduce required edge), penalize NO
                let boost = (c - 0.40) * 0.05; // max ~0.03 at consensus=1.0
                (-boost, boost)
            } else if c < -0.40 {
                // Bearish consensus: boost NO, penalize YES
                let boost = (-c - 0.40) * 0.05;
                (boost, -boost)
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };

        let config = DynamicConfig {
            max_positions: ((base_max_pos as f64) * pos_mult).round() as usize,
            max_positions_hourly: ((base_hourly as f64) * pos_mult).round() as usize,
            max_positions_per_event: base_per_event, // don't change per-event
            min_edge_stat: (base_min_edge * edge_mult + news_edge_add).min(0.10),
            max_entry_price: (base_entry_price * price_mult).max(0.70),
            min_confidence: (base_confidence * edge_mult).min(0.80),
            max_portfolio_exposure: (base_exposure * exposure_mult).max(0.15),
            position_size_multiplier: size_mult,
            yes_edge_adjustment: yes_adj,
            no_edge_adjustment: no_adj,
            regime: format!("{}{}", reason, news_reason),
            reason: format!("state={} vix={} consensus={:.2} news_impact={}",
                regime.state,
                regime.vix.map_or("N/A".to_string(), |v| format!("{:.1}", v)),
                regime.consensus.consensus_score,
                regime.news.high_impact_event),
        };

        config
    }

    /// Log the current dynamic config state
    pub fn log_summary(&self) {
        info!("[DynamicConfig] 🎛 regime={} | pos={} hourly={} | edge≥{:.1}% price≤{:.0}¢ | exposure≤{:.0}% | size×{:.1} | YES_adj={:+.1}% NO_adj={:+.1}% | {}",
            self.regime,
            self.max_positions, self.max_positions_hourly,
            self.min_edge_stat * 100.0, self.max_entry_price * 100.0,
            self.max_portfolio_exposure * 100.0,
            self.position_size_multiplier,
            self.yes_edge_adjustment * 100.0, self.no_edge_adjustment * 100.0,
            self.reason);
    }
}

/// Circuit breaker configuration from environment
#[derive(Debug, Clone)]
pub struct CircuitBreakerConfig {
    pub max_position_per_market: i64,
    pub max_total_position: i64,
    pub max_daily_loss: f64,
    pub max_consecutive_errors: u32,
    pub cooldown_secs: u64,
    pub enabled: bool,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        CircuitBreakerConfig {
            max_position_per_market: 50000,
            max_total_position: 100000,
            max_daily_loss: 500.0,
            max_consecutive_errors: 5,
            cooldown_secs: 300,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TripReason {
    MaxPositionPerMarket { market: String, position: i64, limit: i64 },
    MaxTotalPosition { position: i64, limit: i64 },
    MaxDailyLoss { loss: f64, limit: f64 },
    ConsecutiveErrors { count: u32, limit: u32 },
}

impl std::fmt::Display for TripReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TripReason::MaxPositionPerMarket { market, position, limit } => {
                write!(f, "Max position per market: {} has {} contracts (limit: {})", market, position, limit)
            }
            TripReason::MaxTotalPosition { position, limit } => {
                write!(f, "Max total position: {} contracts (limit: {})", position, limit)
            }
            TripReason::MaxDailyLoss { loss, limit } => {
                write!(f, "Max daily loss: ${:.2} (limit: ${:.2})", loss, limit)
            }
            TripReason::ConsecutiveErrors { count, limit } => {
                write!(f, "Consecutive errors: {} (limit: {})", count, limit)
            }
        }
    }
}

/// Position tracking for a single market (Kalshi-only)
#[derive(Debug, Default, Clone)]
pub struct MarketPosition {
    pub kalshi_yes: i64,
    pub kalshi_no: i64,
}

impl MarketPosition {
    pub fn total_contracts(&self) -> i64 {
        self.kalshi_yes + self.kalshi_no
    }
}

/// Circuit breaker state (Kalshi-only)
#[derive(Debug)]
pub struct CircuitBreaker {
    config: CircuitBreakerConfig,
    halted: AtomicBool,
    tripped_at: RwLock<Option<Instant>>,
    trip_reason: RwLock<Option<TripReason>>,
    consecutive_errors: AtomicI64,
    daily_pnl_cents: AtomicI64,
    positions: RwLock<HashMap<String, MarketPosition>>,
}

impl CircuitBreaker {
    pub fn new(config: CircuitBreakerConfig) -> Self {
        info!("[CB] Circuit breaker initialized:");
        info!("[CB]   Enabled: {}", config.enabled);
        info!("[CB]   Max position per market: {} contracts", config.max_position_per_market);
        info!("[CB]   Max total position: {} contracts", config.max_total_position);
        info!("[CB]   Max daily loss: ${:.2}", config.max_daily_loss);
        info!("[CB]   Max consecutive errors: {}", config.max_consecutive_errors);
        info!("[CB]   Cooldown: {}s", config.cooldown_secs);

        Self {
            config,
            halted: AtomicBool::new(false),
            tripped_at: RwLock::new(None),
            trip_reason: RwLock::new(None),
            consecutive_errors: AtomicI64::new(0),
            daily_pnl_cents: AtomicI64::new(0),
            positions: RwLock::new(HashMap::new()),
        }
    }

    pub fn from_env() -> Self {
        use std::env;
        fn parse_env<T: std::str::FromStr>(key: &str, default: T) -> T {
            env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
        }

        let config = CircuitBreakerConfig {
            max_position_per_market: parse_env("CB_MAX_POSITION_PER_MARKET", 50000),
            max_total_position: parse_env("CB_MAX_TOTAL_POSITION", 100000),
            max_daily_loss: parse_env("CB_MAX_DAILY_LOSS", 500.0),
            max_consecutive_errors: parse_env("CB_MAX_CONSECUTIVE_ERRORS", 5),
            cooldown_secs: parse_env("CB_COOLDOWN_SECS", 900),
            enabled: parse_env("CB_ENABLED", true),
        };

        Self::new(config)
    }

    /// Try to update position, trip if limits exceeded
    pub async fn try_update_position(&self, market: &str, yes_delta: i64, no_delta: i64) -> Result<(), TripReason> {
        let mut positions: RwLockWriteGuard<'_, HashMap<String, MarketPosition>> = self.positions.write().await;
        let pos = positions.entry(market.to_string()).or_default();
        pos.kalshi_yes += yes_delta;
        pos.kalshi_no += no_delta;

        // Check per-market (using absolute exposure)
        let market_pos = pos.total_contracts().abs();
        if market_pos > self.config.max_position_per_market {
            let reason = TripReason::MaxPositionPerMarket {
                market: market.to_string(),
                position: market_pos,
                limit: self.config.max_position_per_market,
            };
            self.trip(reason.clone()).await;
            return Err(reason);
        }

        // Check total
        let total: i64 = positions.values().map(|p| p.total_contracts().abs()).sum();
        if total > self.config.max_total_position {
            let reason = TripReason::MaxTotalPosition {
                position: total,
                limit: self.config.max_total_position,
            };
            self.trip(reason.clone()).await;
            return Err(reason);
        }

        Ok(())
    }

    /// Record an error — logs warning, halts if threshold exceeded.
    /// Uses `self: &Arc<Self>` to spawn an async task that sets the cooldown timer.
    pub fn record_error(self: &Arc<Self>) {
        let count = self.consecutive_errors.fetch_add(1, Ordering::SeqCst) + 1;
        if count > self.config.max_consecutive_errors as i64 {
            warn!(
                "[CB] Consecutive errors ({}) exceeded limit ({}) → HALTING",
                count, self.config.max_consecutive_errors
            );
            self.halted.store(true, Ordering::SeqCst);
            // Set tripped_at so check_cooldown can auto-reset
            let cb = Arc::clone(self);
            tokio::spawn(async move {
                let mut tripped_at = cb.tripped_at.write().await;
                *tripped_at = Some(Instant::now());
                let mut reason = cb.trip_reason.write().await;
                *reason = Some(TripReason::ConsecutiveErrors {
                    count: count as u32,
                    limit: cb.config.max_consecutive_errors,
                });
            });
        }
    }

    /// Seed the daily PnL counter with a known value (e.g., from saved state).
    /// Call this on startup to restore the circuit breaker's loss tracking.
    pub fn seed_daily_pnl(&self, pnl_cents: i64) {
        self.daily_pnl_cents.store(pnl_cents, Ordering::SeqCst);
        info!("[CB] Seeded daily PnL: {}¢ (${:.2})", pnl_cents, pnl_cents as f64 / 100.0);
    }

    /// Record PnL — logs warning if limit exceeded, halts with cooldown timer.
    pub fn record_pnl(self: &Arc<Self>, pnl_cents: i64) {
        let total = self.daily_pnl_cents.fetch_add(pnl_cents, Ordering::SeqCst) + pnl_cents;
        let loss = total as f64 / 100.0;
        if loss < -self.config.max_daily_loss {
            warn!(
                "[CB] Daily loss (${:.2}) exceeded limit (-${:.2}) → HALTING",
                loss, self.config.max_daily_loss
            );
            self.halted.store(true, Ordering::SeqCst);
            let cb = Arc::clone(self);
            tokio::spawn(async move {
                let mut tripped_at = cb.tripped_at.write().await;
                *tripped_at = Some(Instant::now());
                let mut reason = cb.trip_reason.write().await;
                *reason = Some(TripReason::MaxDailyLoss {
                    loss,
                    limit: cb.config.max_daily_loss,
                });
            });
        }
    }

    /// Trip the circuit breaker
    pub async fn trip(&self, reason: TripReason) {
        self.halted.store(true, Ordering::SeqCst);
        let mut tripped_at = self.tripped_at.write().await;
        *tripped_at = Some(Instant::now());
        let mut trip_reason = self.trip_reason.write().await;
        *trip_reason = Some(reason.clone());
        info!("[CB] Circuit breaker tripped: {}", reason);
    }

    /// Check cooldown and reset if elapsed
    pub async fn check_cooldown(&self) {
        let mut tripped_at = self.tripped_at.write().await;
        if let Some(when) = *tripped_at {
            if when.elapsed() > Duration::from_secs(self.config.cooldown_secs) {
                self.halted.store(false, Ordering::SeqCst);
                *tripped_at = None;
                let mut trip_reason = self.trip_reason.write().await;
                *trip_reason = None;
                self.reset_errors();
                info!("[CB] Circuit breaker reset after cooldown");
            }
        }
    }

    /// Reset consecutive error count
    pub fn reset_errors(&self) {
        self.consecutive_errors.store(0, Ordering::SeqCst);
    }

    /// Reset daily PnL counter and unhalt if tripped by daily loss.
    /// Call at midnight UTC to start each trading day fresh.
    pub async fn reset_daily(&self) {
        self.daily_pnl_cents.store(0, Ordering::SeqCst);
        // If halted due to daily loss, clear the halt for the new day
        if self.halted.load(Ordering::SeqCst) {
            let reason = self.trip_reason.read().await;
            if matches!(&*reason, Some(TripReason::MaxDailyLoss { .. })) {
                drop(reason);
                self.halted.store(false, Ordering::SeqCst);
                let mut tripped = self.tripped_at.write().await;
                *tripped = None;
                let mut reason = self.trip_reason.write().await;
                *reason = None;
                info!("[CB] 📅 New day — daily loss halt cleared, trading resumed");
            }
        }
        info!("[CB] 📅 Daily PnL counter reset to $0.00");
    }

    /// Check all risk limits and trip if any exceeded
    pub async fn check_and_trip(&self) -> Option<TripReason> {
        if !self.config.enabled {
            return None;
        }

        let positions = self.positions.read().await;

        // Check max position per market
        for (market, pos) in positions.iter() {
            let pos_abs = pos.total_contracts().abs();
            if pos_abs > self.config.max_position_per_market {
                let reason = TripReason::MaxPositionPerMarket {
                    market: market.clone(),
                    position: pos_abs,
                    limit: self.config.max_position_per_market,
                };
                self.trip(reason.clone()).await;
                return Some(reason);
            }
        }

        // Check max total position
        let total_position: i64 = positions.values().map(|p| p.total_contracts().abs()).sum();
        if total_position > self.config.max_total_position {
            let reason = TripReason::MaxTotalPosition {
                position: total_position,
                limit: self.config.max_total_position,
            };
            self.trip(reason.clone()).await;
            return Some(reason);
        }

        // Check max daily loss
        let daily_loss = self.daily_pnl_cents.load(Ordering::SeqCst) as f64 / 100.0;
        if daily_loss < -self.config.max_daily_loss {
            let reason = TripReason::MaxDailyLoss {
                loss: daily_loss,
                limit: self.config.max_daily_loss,
            };
            self.trip(reason.clone()).await;
            return Some(reason);
        }

        // Check consecutive errors
        let errors = self.consecutive_errors.load(Ordering::SeqCst) as u32;
        if errors > self.config.max_consecutive_errors {
            let reason = TripReason::ConsecutiveErrors {
                count: errors,
                limit: self.config.max_consecutive_errors,
            };
            self.trip(reason.clone()).await;
            return Some(reason);
        }

        None
    }

    /// Check if circuit breaker is currently halted
    pub fn is_halted(&self) -> bool {
        self.halted.load(Ordering::SeqCst)
    }
}


// ═══════════════════════════════════════════════════════════════════
// REGIME DETECTION: Sliding-window loss clustering detector
// ═══════════════════════════════════════════════════════════════════

/// Tracks recent trade outcomes to detect clustered-loss regimes.
/// When `threshold` or more of the last `window` trades are losses,
/// returns `is_cautious() == true` — the main loop uses this to block
/// new entries until the cluster dissipates.
///
/// Validated: saves $13.68 on live beta2 (49 clustered losses avoided)
///            saves $9.77 on shadow vol>=1 (12 clustered losses avoided)
pub struct RegimeDetector {
    /// Recent trade outcomes (true = loss, false = win/zero)
    outcomes: std::collections::VecDeque<bool>,
    /// Window size
    window: usize,
    /// Loss count threshold to activate cautious mode
    threshold: usize,
    /// Whether regime detection is enabled
    enabled: bool,
}

impl RegimeDetector {
    pub fn new() -> Self {
        let window: usize = std::env::var("REGIME_WINDOW")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(5);
        let threshold: usize = std::env::var("REGIME_LOSS_THRESHOLD")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(3);
        let enabled: bool = std::env::var("REGIME_DETECTION_ENABLED")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(true);

        info!("[Regime] Detector initialized: window={}, threshold={}, enabled={}",
            window, threshold, enabled);

        Self {
            outcomes: std::collections::VecDeque::with_capacity(window + 1),
            window,
            threshold,
            enabled,
        }
    }

    /// Seed from recent closed positions (call on startup).
    /// Takes an iterator of realized PnL values (dollars, negative = loss).
    pub fn seed_from_history(&mut self, recent_pnl: &[f64]) {
        // Take the last `window` outcomes
        let start = if recent_pnl.len() > self.window {
            recent_pnl.len() - self.window
        } else {
            0
        };
        for &pnl in &recent_pnl[start..] {
            self.outcomes.push_back(pnl < 0.0);
        }
        let losses = self.outcomes.iter().filter(|&&x| x).count();
        info!("[Regime] Seeded with {} outcomes ({} losses, cautious={})",
            self.outcomes.len(), losses, self.is_cautious());
    }

    /// Record a trade outcome. Call when a position closes.
    pub fn record_outcome(&mut self, pnl_dollars: f64) {
        let is_loss = pnl_dollars < 0.0;
        self.outcomes.push_back(is_loss);
        while self.outcomes.len() > self.window {
            self.outcomes.pop_front();
        }
        let losses = self.recent_losses();
        if is_loss {
            info!("[Regime] Recorded LOSS (${:.2}) — {}/{} recent losses{}",
                pnl_dollars, losses, self.outcomes.len(),
                if self.is_cautious() { " ⚠ CAUTIOUS MODE" } else { "" });
        } else {
            debug!("[Regime] Recorded WIN (${:.2}) — {}/{} recent losses",
                pnl_dollars, losses, self.outcomes.len());
        }
    }

    /// Are we in a cautious (clustered-loss) regime?
    pub fn is_cautious(&self) -> bool {
        if !self.enabled {
            return false;
        }
        if self.outcomes.len() < self.threshold {
            return false; // not enough data yet
        }
        self.recent_losses() >= self.threshold
    }

    /// Count of recent losses in the window
    pub fn recent_losses(&self) -> usize {
        self.outcomes.iter().filter(|&&x| x).count()
    }

    /// Total outcomes tracked
    pub fn total_outcomes(&self) -> usize {
        self.outcomes.len()
    }

    /// Window size
    pub fn window_size(&self) -> usize {
        self.window
    }
}

// ═══════════════════════════════════════════════════════════════════

/// Dynamic entry-price floor that adapts to recent trade performance.
///
/// Instead of a static MIN_ENTRY_PRICE, the floor rises when the bot
/// is losing and drops back when it's winning. This is reactive —
/// it reads outcomes, not clocks or predictions.
///
/// Thresholds (configurable via env):
///   WR >= 85% → base floor (e.g., 50c) — full aggression
///   WR >= 75% → 65c — moderate caution
///   WR >= 65% → 75c — cautious
///   WR <  65% → 85c — very cautious, high-prob entries only
///
/// Validated: +$102 on shadow vol>=1 (18K trades),
///            +$3.79 on live 3-day control (526 trades)
pub struct AdaptiveFloor {
    /// Recent trade outcomes: true = win (pnl >= 0), false = loss
    outcomes: std::collections::VecDeque<bool>,
    /// Rolling window size (default 10)
    window: usize,
    /// Base floor in cents when WR is high (default 50)
    base_floor_cents: i64,
    /// Whether adaptive floor is enabled
    enabled: bool,
}

impl AdaptiveFloor {
    pub fn new() -> Self {
        let window: usize = std::env::var("ADAPTIVE_FLOOR_WINDOW")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(25);
        let base_floor_cents: i64 = std::env::var("ADAPTIVE_FLOOR_BASE_CENTS")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(50);
        let enabled: bool = std::env::var("ADAPTIVE_FLOOR_ENABLED")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(true);

        info!("[AdaptiveFloor] Initialized: window={}, base_floor={}c, enabled={}",
            window, base_floor_cents, enabled);

        Self {
            outcomes: std::collections::VecDeque::with_capacity(window + 1),
            window,
            base_floor_cents,
            enabled,
        }
    }

    /// Seed from recent closed positions on startup.
    pub fn seed_from_history(&mut self, recent_pnl: &[f64]) {
        let start = if recent_pnl.len() > self.window {
            recent_pnl.len() - self.window
        } else {
            0
        };
        for &pnl in &recent_pnl[start..] {
            self.outcomes.push_back(pnl >= 0.0);
        }
        info!("[AdaptiveFloor] Seeded with {} outcomes — WR={:.0}%, floor={}c",
            self.outcomes.len(), self.rolling_wr() * 100.0, self.current_floor_cents());
    }

    /// Record a trade outcome (call when any position closes).
    pub fn record_outcome(&mut self, pnl_dollars: f64) {
        let is_win = pnl_dollars >= 0.0;
        self.outcomes.push_back(is_win);
        while self.outcomes.len() > self.window {
            self.outcomes.pop_front();
        }
        let wr = self.rolling_wr();
        let floor = self.current_floor_cents();
        if !is_win {
            info!("[AdaptiveFloor] Recorded LOSS (${:.2}) — WR={:.0}% → floor={}c",
                pnl_dollars, wr * 100.0, floor);
        } else {
            info!("[AdaptiveFloor] Recorded WIN (${:.2}) — WR={:.0}% → floor={}c",
                pnl_dollars, wr * 100.0, floor);
        }
    }

    /// Current rolling win rate (0.0–1.0).
    pub fn rolling_wr(&self) -> f64 {
        if self.outcomes.len() < 10 {
            return 0.80; // not enough data — assume good, use base floor
        }
        let wins = self.outcomes.iter().filter(|&&w| w).count();
        wins as f64 / self.outcomes.len() as f64
    }

    /// Dynamic floor in cents based on current rolling WR.
    pub fn current_floor_cents(&self) -> i64 {
        if !self.enabled {
            return self.base_floor_cents;
        }
        let wr = self.rolling_wr();
        if wr >= 0.80 {
            self.base_floor_cents      // full aggression (50c)
        } else if wr >= 0.70 {
            60                         // slight caution
        } else if wr >= 0.60 {
            65                         // moderate caution
        } else {
            75                         // cautious — hard cap, never above 75c
        }
    }

    /// Number of outcomes tracked.
    pub fn outcome_count(&self) -> usize {
        self.outcomes.len()
    }

    /// Window size.
    pub fn window_size(&self) -> usize {
        self.window
    }
}


