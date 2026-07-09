//! market_data.rs
//!
//! External market data integrations for edge enrichment:
//! 1. Deribit implied volatility (BTC/ETH options — free, no API key)
//! 2. Order flow / bid-ask imbalance analysis (uses existing Kalshi data)
//! 3. CryptoQuant on-chain metrics (exchange flows, whale alerts — free tier)
//! 4. LunarCrush social sentiment (tweet volume, sentiment score — free tier)
//! 5. Historical calibration (stat model bias correction from past trades)
//!
//! All fetchers are async with internal caching & graceful degradation.

use serde::Deserialize;
use std::collections::HashMap;
use std::time::Instant;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

// ═══════════════════════════════════════════════════════════════════
// 1. DERIBIT IMPLIED VOLATILITY
// ═══════════════════════════════════════════════════════════════════
//
// Fetches real BTC/ETH options-implied volatility from Deribit's public
// API (no auth needed).  This replaces the hacky `dynamic_volatility()`
// approach of annualising a single 24h price change.

/// Deribit IV data for a single asset
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct DeribitIV {
    /// Annualised implied volatility (e.g. 0.55 = 55%)
    pub iv_annual: f64,
    /// Index (spot) price on Deribit (USD)
    pub index_price: f64,
    /// Underlying asset (e.g. "BTC", "ETH")
    pub asset: String,
    /// When this was fetched
    pub fetched_at: Instant,
}

/// Deribit book summary response (public, unauthenticated)
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeribitResponse {
    result: Option<DeribitBookSummary>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeribitBookSummary {
    /// Annualised IV of the ATM option
    mark_iv: Option<f64>,
    /// Current index price
    underlying_index: Option<String>,
    underlying_price: Option<f64>,
}

/// Full ticker response for fetching IV from Deribit
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeribitTickerResponse {
    result: Option<DeribitTickerResult>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeribitTickerResult {
    /// Annualised IV of this specific option (0–100 scale on Deribit)
    mark_iv: Option<f64>,
    /// Underlying index price
    underlying_price: Option<f64>,
    /// Index price
    index_price: Option<f64>,
}

/// Deribit instruments list response
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeribitInstrumentsResponse {
    result: Option<Vec<DeribitInstrument>>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeribitInstrument {
    instrument_name: String,
    /// "call" or "put"
    option_type: Option<String>,
    strike: Option<f64>,
    /// Settlement time (unix ms)
    expiration_timestamp: Option<u64>,
}

pub struct DeribitFetcher {
    cache: RwLock<HashMap<String, DeribitIV>>,
    http: reqwest::Client,
    /// Cache TTL (default 5 minutes — IV changes slowly)
    cache_secs: u64,
}

impl DeribitFetcher {
    pub fn new() -> Self {
        Self {
            cache: RwLock::new(HashMap::new()),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(8))
                .build()
                .unwrap_or_default(),
            cache_secs: 300,
        }
    }

    /// Get implied volatility for BTC or ETH.
    /// Returns (annualised IV as fraction, index price) or None on failure.
    pub async fn get_iv(&self, asset: &str) -> Option<DeribitIV> {
        let key = asset.to_uppercase();
        let deribit_currency = match key.as_str() {
            "BTC" | "BITCOIN" => "BTC",
            "ETH" | "ETHEREUM" => "ETH",
            _ => return None, // Deribit only has BTC/ETH options (SOL exists but low liquidity)
        };

        // Check cache
        {
            let cache = self.cache.read().await;
            if let Some(cached) = cache.get(deribit_currency) {
                if cached.fetched_at.elapsed().as_secs() < self.cache_secs {
                    return Some(cached.clone());
                }
            }
        }

        // Strategy: fetch the nearest-expiry ATM option's mark_iv.
        // Deribit public API: GET /public/ticker with instrument_name
        // Format: BTC-{date}-{strike}-C  (e.g. BTC-28FEB25-100000-C)
        // We use the DVOL index which is Deribit's 30-day IV index.
        let dvol_instrument = format!("{}_USDC-DVOL", deribit_currency);
        let url = format!(
            "https://www.deribit.com/api/v2/public/ticker?instrument_name={}",
            dvol_instrument
        );

        let result = self.fetch_dvol(&url, deribit_currency).await;

        // Fallback: try the legacy DVOL instrument name
        if result.is_none() {
            let legacy_url = format!(
                "https://www.deribit.com/api/v2/public/get_volatility_index_data?currency={}&resolution=3600&start_timestamp={}&end_timestamp={}",
                deribit_currency,
                (chrono::Utc::now().timestamp() - 7200) * 1000,
                chrono::Utc::now().timestamp() * 1000,
            );
            return self.fetch_vol_index(&legacy_url, deribit_currency).await;
        }

        result
    }

    async fn fetch_dvol(&self, url: &str, currency: &str) -> Option<DeribitIV> {
        let resp = match self.http.get(url).send().await {
            Ok(r) => r,
            Err(e) => {
                debug!("[Deribit] DVOL request failed for {}: {}", currency, e);
                return None;
            }
        };

        let json: serde_json::Value = match resp.json().await {
            Ok(j) => j,
            Err(e) => {
                debug!("[Deribit] DVOL parse error: {}", e);
                return None;
            }
        };

        // DVOL is quoted as a percentage (e.g. 55.2 = 55.2% annualised)
        let mark_price = json["result"]["mark_price"].as_f64()
            .or_else(|| json["result"]["last_price"].as_f64())?;
        let index_price = json["result"]["underlying_price"].as_f64()
            .or_else(|| json["result"]["index_price"].as_f64())
            .unwrap_or(0.0);

        // DVOL mark price IS the volatility index value (e.g. 55.0 = 55%)
        let iv_annual = mark_price / 100.0;
        if iv_annual < 0.05 || iv_annual > 3.0 {
            debug!("[Deribit] DVOL value out of range: {:.1}% for {}", mark_price, currency);
            return None;
        }

        let data = DeribitIV {
            iv_annual,
            index_price,
            asset: currency.to_string(),
            fetched_at: Instant::now(),
        };

        info!("[Deribit] {} DVOL={:.1}%, index=${:.0}", currency, iv_annual * 100.0, index_price);

        let mut cache = self.cache.write().await;
        cache.insert(currency.to_string(), data.clone());
        Some(data)
    }

    async fn fetch_vol_index(&self, url: &str, currency: &str) -> Option<DeribitIV> {
        let resp = match self.http.get(url).send().await {
            Ok(r) => r,
            Err(e) => {
                debug!("[Deribit] vol_index request failed for {}: {}", currency, e);
                return None;
            }
        };

        let json: serde_json::Value = match resp.json().await {
            Ok(j) => j,
            Err(e) => {
                debug!("[Deribit] vol_index parse error: {}", e);
                return None;
            }
        };

        // Response: {"result": {"data": [[timestamp, open, high, low, close], ...], ...}}
        let data_arr = json["result"]["data"].as_array()?;
        let last_point = data_arr.last()?;
        let close_vol = last_point.get(4)?.as_f64()?; // close value of DVOL

        let iv_annual = close_vol / 100.0;
        if iv_annual < 0.05 || iv_annual > 3.0 {
            return None;
        }

        // We don't get index price from this endpoint, fall back to 0
        let data = DeribitIV {
            iv_annual,
            index_price: 0.0,
            asset: currency.to_string(),
            fetched_at: Instant::now(),
        };

        info!("[Deribit] {} DVOL (historical)={:.1}%", currency, iv_annual * 100.0);

        let mut cache = self.cache.write().await;
        cache.insert(currency.to_string(), data.clone());
        Some(data)
    }
}

// ═══════════════════════════════════════════════════════════════════
// 2. ORDER FLOW / BID-ASK IMBALANCE
// ═══════════════════════════════════════════════════════════════════
//
// Analyses the Kalshi order book snapshot (yes_bid, yes_ask, no_bid,
// no_ask) that we already receive with each market.  Produces a
// signal in [-1.0, +1.0] where +1 means heavy YES-side pressure.

/// Order flow signal for a single market
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct OrderFlowSignal {
    /// Bid-ask imbalance signal: -1.0 (strong NO pressure) to +1.0 (strong YES pressure)
    pub imbalance: f64,
    /// Spread in cents (wider = less confident market)
    pub spread_cents: i64,
    /// Whether the spread is narrow enough to be informative (< 8¢)
    pub is_tight: bool,
}

#[allow(dead_code)]
impl OrderFlowSignal {
    /// Compute order flow signal from Kalshi market data.
    ///
    /// Logic:
    /// - Tight spread + strong bid = bullish
    /// - Tight spread + strong ask = bearish
    /// - Wide spread = uninformative
    pub fn from_market(yes_bid: Option<i64>, yes_ask: Option<i64>,
                       no_bid: Option<i64>, no_ask: Option<i64>) -> Self {
        let yb = yes_bid.unwrap_or(0);
        let ya = yes_ask.unwrap_or(100);
        let nb = no_bid.unwrap_or(0);
        let na = no_ask.unwrap_or(100);

        let spread = ya - yb;
        let is_tight = spread > 0 && spread <= 8;

        // Imbalance: compare YES bid strength vs NO bid strength
        // If YES bid is high relative to YES ask → buyers are aggressive on YES
        // We normalize: (yes_bid - no_bid) / 100 gives rough directionality
        let imbalance = if is_tight && yb > 0 && nb > 0 {
            // bid proximity to mid: closer bid = more aggressive buyer
            let yes_mid = (yb + ya) as f64 / 2.0;
            let yes_bid_strength = if yes_mid > 0.0 { yb as f64 / yes_mid } else { 0.5 };

            let no_mid = (nb + na) as f64 / 2.0;
            let no_bid_strength = if no_mid > 0.0 { nb as f64 / no_mid } else { 0.5 };

            // +1 = YES buyers are much more aggressive, -1 = NO buyers more aggressive
            (yes_bid_strength - no_bid_strength).clamp(-1.0, 1.0)
        } else {
            0.0 // spread too wide or missing data
        };

        Self { imbalance, spread_cents: spread, is_tight }
    }

    /// Confidence weight: how much to trust this signal (0.0 – 0.15)
    /// Tight spread = more weight; wide spread ≈ zero weight
    pub fn confidence_weight(&self) -> f64 {
        if !self.is_tight { return 0.0; }
        // Tighter spread → higher weight (max 15% probability shift)
        let spread_factor = (1.0 - (self.spread_cents as f64 / 8.0)).max(0.0);
        0.15 * spread_factor * self.imbalance.abs()
    }
}

// ═══════════════════════════════════════════════════════════════════
// 3. CRYPTOQUANT ON-CHAIN DATA
// ═══════════════════════════════════════════════════════════════════
//
// Exchange netflow (positive = inflows = bearish, negative = outflows = bullish)
// and whale activity signals.

/// On-chain signal summary
#[derive(Debug, Clone)]
pub struct OnChainSignal {
    /// Net exchange flow direction: -1.0 (heavy outflows = bullish) to +1.0 (heavy inflows = bearish)
    pub flow_signal: f64,
    /// Human-readable description
    pub description: String,
    /// When this was fetched
    pub fetched_at: Instant,
}

pub struct CryptoQuantFetcher {
    cache: RwLock<HashMap<String, OnChainSignal>>,
    http: reqwest::Client,
    api_key: Option<String>,
    cache_secs: u64,
    /// Daily call counter (free tier = 50/day)
    calls_today: std::sync::atomic::AtomicU32,
    last_reset_day: RwLock<Option<u32>>,
}

impl CryptoQuantFetcher {
    pub fn new() -> Self {
        let api_key = std::env::var("CRYPTOQUANT_API_KEY").ok()
            .filter(|k| !k.is_empty());
        Self {
            cache: RwLock::new(HashMap::new()),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(8))
                .build()
                .unwrap_or_default(),
            api_key,
            cache_secs: 7200, // 2 hour cache — free tier = 50 req/day
            calls_today: std::sync::atomic::AtomicU32::new(0),
            last_reset_day: RwLock::new(None),
        }
    }

    pub fn is_available(&self) -> bool {
        self.api_key.is_some()
    }

    /// Get on-chain flow signal for BTC or ETH.
    /// Returns a signal in [-1, +1]: negative = bullish (outflows), positive = bearish (inflows).
    pub async fn get_flow_signal(&self, asset: &str) -> Option<OnChainSignal> {
        let key = asset.to_uppercase();
        let cq_asset = match key.as_str() {
            "BTC" | "BITCOIN" => "btc",
            "ETH" | "ETHEREUM" => "eth",
            _ => return None,
        };

        // Daily call counter reset + check (free tier = 50/day, cap at 45 for safety)
        {
            use std::time::{SystemTime, UNIX_EPOCH};
            let today = (SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() / 86400) as u32;
            let mut last = self.last_reset_day.write().await;
            if *last != Some(today) {
                self.calls_today.store(0, std::sync::atomic::Ordering::Relaxed);
                *last = Some(today);
            }
            if self.calls_today.load(std::sync::atomic::Ordering::Relaxed) >= 45 {
                debug!("[CryptoQuant] Daily limit reached (45/day) — skipping");
                return None;
            }
        }

        // Check cache
        {
            let cache = self.cache.read().await;
            if let Some(cached) = cache.get(cq_asset) {
                if cached.fetched_at.elapsed().as_secs() < self.cache_secs {
                    return Some(cached.clone());
                }
            }
        }

        let api_key = self.api_key.as_ref()?;

        // CryptoQuant API: exchange netflow (inflow - outflow)
        // Positive netflow = coins flowing INTO exchanges = potential sell pressure
        // Negative netflow = coins leaving exchanges = accumulation / bullish
        let url = format!(
            "https://api.cryptoquant.com/v1/btc/exchange-flows/netflow?window=hour&limit=1"
        );
        // CryptoQuant uses different endpoint paths per asset
        let url = if cq_asset == "eth" {
            format!("https://api.cryptoquant.com/v1/eth/exchange-flows/netflow?window=hour&limit=1")
        } else {
            url
        };

        let resp = match self.http.get(&url)
            .header("Authorization", format!("Bearer {}", api_key))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                debug!("[CryptoQuant] Request failed for {}: {}", cq_asset, e);
                return None;
            }
        };

        if !resp.status().is_success() {
            let status = resp.status();
            debug!("[CryptoQuant] HTTP {} for {}", status, cq_asset);
            return None;
        }

        let json: serde_json::Value = match resp.json().await {
            Ok(j) => j,
            Err(e) => {
                debug!("[CryptoQuant] Parse error: {}", e);
                return None;
            }
        };

        // Parse netflow value
        // Response shape: {"status": {...}, "result": {"data": [{"netflow": 123.45, ...}]}}
        let netflow = json["result"]["data"][0]["netflow"].as_f64()
            .or_else(|| json["result"]["data"][0]["value"].as_f64());

        let Some(nf) = netflow else {
            debug!("[CryptoQuant] No netflow data for {}", cq_asset);
            return None;
        };

        // Normalize: typical BTC hourly netflow is -5000 to +5000 BTC
        // ETH: -50000 to +50000
        let normalizer = if cq_asset == "btc" { 3000.0 } else { 30000.0 };
        let flow_signal = (nf / normalizer).clamp(-1.0, 1.0);

        let direction = if flow_signal > 0.2 {
            "exchange inflows (bearish)"
        } else if flow_signal < -0.2 {
            "exchange outflows (bullish)"
        } else {
            "neutral flow"
        };

        let signal = OnChainSignal {
            flow_signal,
            description: format!("{} {} netflow: {:.0} ({:.0}% normalized — {})",
                cq_asset.to_uppercase(), "hourly",
                nf, flow_signal * 100.0, direction),
            fetched_at: Instant::now(),
        };

        info!("[CryptoQuant] {}", signal.description);

        self.calls_today.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut cache = self.cache.write().await;
        cache.insert(cq_asset.to_string(), signal.clone());
        Some(signal)
    }
}

// ═══════════════════════════════════════════════════════════════════
// 4. LUNARCRUSH SOCIAL SENTIMENT
// ═══════════════════════════════════════════════════════════════════
//
// Social media sentiment & activity for crypto assets.
// Sentiment score, galaxy score, tweet/post volume.

/// Social sentiment data
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SocialSentiment {
    /// Sentiment: -1.0 (very bearish) to +1.0 (very bullish)
    pub sentiment: f64,
    /// Social volume (relative activity, 0–100)
    pub social_volume: f64,
    /// Galaxy score (LunarCrush proprietary, 0–100; >60 = bullish momentum)
    pub galaxy_score: f64,
    /// Human-readable summary
    pub description: String,
    pub fetched_at: Instant,
}

pub struct LunarCrushFetcher {
    cache: RwLock<HashMap<String, SocialSentiment>>,
    http: reqwest::Client,
    api_key: Option<String>,
    cache_secs: u64,
}

impl LunarCrushFetcher {
    pub fn new() -> Self {
        let api_key = std::env::var("LUNARCRUSH_API_KEY").ok()
            .filter(|k| !k.is_empty());
        Self {
            cache: RwLock::new(HashMap::new()),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(8))
                .build()
                .unwrap_or_default(),
            api_key,
            cache_secs: 1800, // 30 min — LunarCrush requires paid subscription for real data
        }
    }

    pub fn is_available(&self) -> bool {
        self.api_key.is_some()
    }

    /// Get social sentiment for an asset. Returns sentiment data or None.
    pub async fn get_sentiment(&self, asset: &str) -> Option<SocialSentiment> {
        let key = asset.to_uppercase();
        let symbol = match key.as_str() {
            "BTC" | "BITCOIN" => "BTC",
            "ETH" | "ETHEREUM" => "ETH",
            "SOL" | "SOLANA" => "SOL",
            _ => return None,
        };

        // Check cache
        {
            let cache = self.cache.read().await;
            if let Some(cached) = cache.get(symbol) {
                if cached.fetched_at.elapsed().as_secs() < self.cache_secs {
                    return Some(cached.clone());
                }
            }
        }

        let api_key = self.api_key.as_ref()?;

        // LunarCrush v2 API
        let url = format!(
            "https://lunarcrush.com/api4/public/coins/{}/v1",
            symbol.to_lowercase()
        );

        let resp = match self.http.get(&url)
            .header("Authorization", format!("Bearer {}", api_key))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                debug!("[LunarCrush] Request failed for {}: {}", symbol, e);
                return None;
            }
        };

        if !resp.status().is_success() {
            let status = resp.status();
            debug!("[LunarCrush] HTTP {} for {}", status, symbol);
            return None;
        }

        let json: serde_json::Value = match resp.json().await {
            Ok(j) => j,
            Err(e) => {
                debug!("[LunarCrush] Parse error: {}", e);
                return None;
            }
        };

        // Parse LunarCrush response
        // v4 API: {"data": {"sentiment": 60, "galaxy_score": 72, "social_volume": 45000, ...}}
        let data = &json["data"];
        let raw_sentiment = data["sentiment"].as_f64()
            .or_else(|| data["average_sentiment"].as_f64())
            .unwrap_or(50.0);

        // LunarCrush sentiment is typically 0–100 scale, centre at ~50
        // Normalize to [-1, +1]
        let sentiment = ((raw_sentiment - 50.0) / 50.0).clamp(-1.0, 1.0);

        let galaxy_score = data["galaxy_score"].as_f64()
            .or_else(|| data["alt_rank"].as_f64())
            .unwrap_or(50.0);

        let social_volume = data["social_volume"].as_f64()
            .or_else(|| data["social_mentions"].as_f64())
            .unwrap_or(0.0);
        // Normalize social volume (typical range for BTC: 10k–200k mentions/day)
        let social_vol_norm = (social_volume / 100_000.0 * 100.0).clamp(0.0, 100.0);

        let bias = if sentiment > 0.3 { "bullish" }
            else if sentiment < -0.3 { "bearish" }
            else { "neutral" };

        let signal = SocialSentiment {
            sentiment,
            social_volume: social_vol_norm,
            galaxy_score,
            description: format!(
                "{} social: sentiment={:.0}% ({}) galaxy={:.0} volume={:.0}",
                symbol, raw_sentiment, bias, galaxy_score, social_vol_norm
            ),
            fetched_at: Instant::now(),
        };

        info!("[LunarCrush] {}", signal.description);

        let mut cache = self.cache.write().await;
        cache.insert(symbol.to_string(), signal.clone());
        Some(signal)
    }
}

// ═══════════════════════════════════════════════════════════════════
// 5a. BINANCE FUTURES DATA (Funding Rate + Open Interest — free, no key)
// ═══════════════════════════════════════════════════════════════════
//
// Fetches real-time funding rates and open interest from Binance Futures.
// Free public API, no authentication needed.  Rate limit: 2400 req/min.
//
// Funding rate: periodic payment between longs and shorts.
//   Positive → longs pay shorts → crowd is over-leveraged long (contrarian bearish)
//   Negative → shorts pay longs → crowd is over-leveraged short (contrarian bullish)
//   Extreme (|rate| > 0.05%) → strong contrarian signal
//
// Open Interest: total value of outstanding futures contracts.
//   Rising OI + rising price → new money flowing in (trend confirmation)
//   Rising OI + falling price → aggressive shorting
//   Falling OI → positions being closed (trend weakening)

/// Binance funding rate + open interest snapshot
#[derive(Debug, Clone)]
pub struct BinanceFuturesData {
    /// Current funding rate (e.g. 0.0001 = 0.01%)
    pub funding_rate: f64,
    /// Open interest in contracts (notional USD)
    pub open_interest_usd: f64,
    /// When this data was fetched
    pub fetched_at: Instant,
}

pub struct BinanceFetcher {
    client: reqwest::Client,
    /// Cache: symbol -> (data, fetch_time)
    cache: RwLock<HashMap<String, BinanceFuturesData>>,
}

impl BinanceFetcher {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap(),
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// Map our asset key (e.g. "BTC", "ETH") to Binance futures symbol
    fn to_symbol(asset: &str) -> Option<String> {
        match asset.to_uppercase().as_str() {
            "BTC" | "BITCOIN" => Some("BTCUSDT".to_string()),
            "ETH" | "ETHEREUM" => Some("ETHUSDT".to_string()),
            "SOL" | "SOLANA" => Some("SOLUSDT".to_string()),
            "XRP" | "RIPPLE" => Some("XRPUSDT".to_string()),
            "DOGE" | "DOGECOIN" => Some("DOGEUSDT".to_string()),
            "ADA" | "CARDANO" => Some("ADAUSDT".to_string()),
            "AVAX" | "AVALANCHE" => Some("AVAXUSDT".to_string()),
            "LINK" | "CHAINLINK" => Some("LINKUSDT".to_string()),
            _ => None,
        }
    }

    /// Fetch funding rate + open interest for an asset.
    /// Cached for 15 minutes (funding rates update every 8h, OI changes slowly).
    pub async fn get_futures_data(&self, asset: &str) -> Option<BinanceFuturesData> {
        let symbol = Self::to_symbol(asset)?;

        // Check cache (15-min TTL)
        {
            let cache = self.cache.read().await;
            if let Some(data) = cache.get(&symbol) {
                if data.fetched_at.elapsed() < std::time::Duration::from_secs(900) {
                    return Some(data.clone());
                }
            }
        }

        // Fetch funding rate and OI in parallel
        let fr_url = format!(
            "https://fapi.binance.com/fapi/v1/fundingRate?symbol={}&limit=1",
            symbol
        );
        let oi_url = format!(
            "https://fapi.binance.com/fapi/v1/openInterest?symbol={}",
            symbol
        );

        let (fr_resp, oi_resp) = tokio::join!(
            self.client.get(&fr_url).send(),
            self.client.get(&oi_url).send(),
        );

        // Parse funding rate
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct FundingRateResp {
            symbol: String,
            #[serde(rename = "fundingRate")]
            funding_rate: String,
            #[serde(rename = "fundingTime")]
            funding_time: u64,
        }

        let funding_rate = match fr_resp {
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<Vec<FundingRateResp>>().await {
                    Ok(v) if !v.is_empty() => v[0].funding_rate.parse::<f64>().unwrap_or(0.0),
                    Ok(_) => { debug!("[Binance] Empty funding rate for {}", symbol); 0.0 }
                    Err(e) => { debug!("[Binance] Funding rate parse error for {}: {}", symbol, e); 0.0 }
                }
            }
            Ok(resp) => { debug!("[Binance] Funding rate HTTP {} for {}", resp.status(), symbol); 0.0 }
            Err(e) => { debug!("[Binance] Funding rate request failed for {}: {}", symbol, e); 0.0 }
        };

        // Parse open interest
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct OpenInterestResp {
            symbol: String,
            #[serde(rename = "openInterest")]
            open_interest: String,
        }

        let oi_usd = match oi_resp {
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<OpenInterestResp>().await {
                    Ok(data) => data.open_interest.parse::<f64>().unwrap_or(0.0),
                    Err(e) => { debug!("[Binance] OI parse error for {}: {}", symbol, e); 0.0 }
                }
            }
            Ok(resp) => { debug!("[Binance] OI HTTP {} for {}", resp.status(), symbol); 0.0 }
            Err(e) => { debug!("[Binance] OI request failed for {}: {}", symbol, e); 0.0 }
        };

        let data = BinanceFuturesData {
            funding_rate,
            open_interest_usd: oi_usd,
            fetched_at: Instant::now(),
        };

        info!("[Binance] {} funding_rate={:+.4}% OI={:.0} contracts",
            symbol, funding_rate * 100.0, oi_usd);

        let mut cache = self.cache.write().await;
        cache.insert(symbol, data.clone());
        Some(data)
    }

    /// Interpret funding rate as a directional signal.
    /// Positive funding → longs paying shorts → contrarian bearish (-1 to 0)
    /// Negative funding → shorts paying longs → contrarian bullish (0 to +1)
    pub fn funding_signal(rate: f64) -> f64 {
        // Typical neutral range: -0.01% to +0.01%
        // Strong signal: |rate| > 0.05%
        // Map: rate * -10000 gives signal in [-1, 1] range for typical values
        // Negative sign because high funding = contrarian bearish
        let signal = -rate * 10000.0;
        signal.clamp(-1.0, 1.0)
    }
}

// ═══════════════════════════════════════════════════════════════════
// 5a¼. BINANCE LIQUIDATION STREAM — SHADOW DATA COLLECTION (free, no key)
// ═══════════════════════════════════════════════════════════════════
//
// Polls recent force-liquidation orders from Binance Futures to detect
// liquidation cascades.  Large sell-off / buy-in cascades often precede
// or accompany flash crashes that hurt our positions.
//
// This data is collected in SHADOW MODE ONLY — it is logged alongside
// shadow positions so we can correlate liquidation surges with our
// losses over the next week.  No trading decisions are affected.
//
// Public API endpoint: /fapi/v1/allForceOrders (no key, 1000 req/5min).
// Returns the most recent 100 liquidation events.  We poll every 60s
// and maintain a rolling window of liquidation volume per asset.

/// Snapshot of recent liquidation activity for a single asset
#[derive(Debug, Clone, serde::Serialize)]
pub struct LiquidationSnapshot {
    /// Total USD liquidated in the last 5 minutes
    pub liq_volume_5m_usd: f64,
    /// Total USD liquidated in the last 15 minutes
    pub liq_volume_15m_usd: f64,
    /// Total USD liquidated in the last 60 minutes
    pub liq_volume_60m_usd: f64,
    /// Count of liquidation events in the last 5 minutes
    pub liq_count_5m: u32,
    /// Count of liquidation events in the last 15 minutes
    pub liq_count_15m: u32,
    /// Count of liquidation events in the last 60 minutes
    pub liq_count_60m: u32,
    /// Net direction: positive = more longs liquidated (bearish), negative = more shorts
    pub liq_net_direction_5m: f64,
    /// Whether this is a "surge" — 5m volume > 2x the 60m hourly average
    pub is_surge: bool,
    /// When this snapshot was computed
    pub computed_at: String,
}

impl LiquidationSnapshot {
    pub fn empty() -> Self {
        Self {
            liq_volume_5m_usd: 0.0,
            liq_volume_15m_usd: 0.0,
            liq_volume_60m_usd: 0.0,
            liq_count_5m: 0,
            liq_count_15m: 0,
            liq_count_60m: 0,
            liq_net_direction_5m: 0.0,
            is_surge: false,
            computed_at: chrono::Utc::now().to_rfc3339(),
        }
    }
}

/// A single liquidation event
#[derive(Debug, Clone)]
struct LiqEvent {
    /// Timestamp in milliseconds
    time_ms: u64,
    /// Symbol (e.g. "BTCUSDT")
    symbol: String,
    /// "sell" = long liquidated (bearish), "buy" = short liquidated (bullish)
    side: String,
    /// Notional value in USD
    notional_usd: f64,
}

pub struct BinanceLiquidationTracker {
    client: reqwest::Client,
    /// Rolling window of recent liquidation events (all assets combined)
    events: RwLock<Vec<LiqEvent>>,
    /// Last fetch timestamp to avoid fetching too frequently
    last_fetch: RwLock<Option<Instant>>,
    /// JSONL log file path for correlation analysis
    log_path: String,
}

impl BinanceLiquidationTracker {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap(),
            events: RwLock::new(Vec::new()),
            last_fetch: RwLock::new(None),
            log_path: "data/liquidation_events.jsonl".to_string(),
        }
    }

    /// Map our asset key to Binance futures symbol
    fn to_symbol(asset: &str) -> Option<String> {
        match asset.to_uppercase().as_str() {
            "BTC" | "BITCOIN" => Some("BTCUSDT".to_string()),
            "ETH" | "ETHEREUM" => Some("ETHUSDT".to_string()),
            "SOL" | "SOLANA" => Some("SOLUSDT".to_string()),
            "XRP" | "RIPPLE" => Some("XRPUSDT".to_string()),
            "DOGE" | "DOGECOIN" => Some("DOGEUSDT".to_string()),
            "ADA" | "CARDANO" => Some("ADAUSDT".to_string()),
            "AVAX" | "AVALANCHE" => Some("AVAXUSDT".to_string()),
            "LINK" | "CHAINLINK" => Some("LINKUSDT".to_string()),
            _ => None,
        }
    }

    /// Fetch recent liquidation events from OKX (accessible from US VPS).
    /// Polls at most once per 60 seconds.  Stores all events in
    /// rolling window, pruning anything older than 70 minutes.
    pub async fn poll(&self) {
        // Rate limit: at most once per 60 seconds
        {
            let last = self.last_fetch.read().await;
            if let Some(t) = *last {
                if t.elapsed() < std::time::Duration::from_secs(60) {
                    return;
                }
            }
        }

        // Fetch from OKX (works from US VPS, unlike Binance Futures)
        // Query multiple assets in parallel
        let assets = ["BTC-USDT", "ETH-USDT", "SOL-USDT"];
        let mut all_new_events = Vec::new();

        for uly in &assets {
            let url = format!(
                "https://www.okx.com/api/v5/public/liquidation-orders?instType=SWAP&uly={}&state=filled&limit=1",
                uly
            );
            let resp = match self.client.get(&url).send().await {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    debug!("[Liquidation] HTTP {} from OKX for {}", r.status(), uly);
                    continue;
                }
                Err(e) => {
                    debug!("[Liquidation] Request failed for {}: {}", uly, e);
                    continue;
                }
            };

            // OKX response: {"code":"0","data":[{"details":[{...},...], "uly":"BTC-USDT"},...]}
            let body: serde_json::Value = match resp.json().await {
                Ok(v) => v,
                Err(e) => {
                    debug!("[Liquidation] Parse error for {}: {}", uly, e);
                    continue;
                }
            };

            if body["code"].as_str() != Some("0") {
                debug!("[Liquidation] OKX error for {}: {:?}", uly, body["msg"]);
                continue;
            }

            // Map OKX underlying to our symbol format (e.g. "BTC-USDT" -> "BTCUSDT")
            let symbol = uly.replace("-", "");

            if let Some(data_arr) = body["data"].as_array() {
                for entry in data_arr {
                    if let Some(details) = entry["details"].as_array() {
                        for d in details {
                            let ts: u64 = d["ts"].as_str()
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                            let px: f64 = d["bkPx"].as_str()
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0.0);
                            let sz: f64 = d["sz"].as_str()
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0.0);
                            let side = d["side"].as_str().unwrap_or("sell").to_string();
                            let notional = sz * px;
                            if notional > 0.0 && ts > 0 {
                                all_new_events.push(LiqEvent {
                                    time_ms: ts,
                                    symbol: symbol.clone(),
                                    side: side, // OKX: "sell" = long liquidated, "buy" = short liquidated
                                    notional_usd: notional,
                                });
                            }
                        }
                    }
                }
            }
        }

        // Log new events to JSONL for offline analysis
        if !all_new_events.is_empty() {
            self.append_log(&all_new_events).await;
        }

        // Merge into rolling window, dedup
        let cutoff_ms = {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            now_ms.saturating_sub(70 * 60 * 1000) // 70 minutes ago
        };

        let mut events = self.events.write().await;
        events.retain(|e| e.time_ms > cutoff_ms);
        let existing_count = events.len();
        for ne in all_new_events {
            if ne.time_ms > cutoff_ms {
                let dup = events.iter().any(|e|
                    e.time_ms == ne.time_ms && e.symbol == ne.symbol && e.side == ne.side
                    && (e.notional_usd - ne.notional_usd).abs() < 1.0
                );
                if !dup {
                    events.push(ne);
                }
            }
        }
        drop(events);

        let events = self.events.read().await;
        let total_count = events.len();
        if total_count != existing_count {
            debug!("[Liquidation] Rolling window: {} events (added {} new)",
                total_count, total_count.saturating_sub(existing_count));
        }
        drop(events);

        // Update last fetch time
        let mut last = self.last_fetch.write().await;
        *last = Some(Instant::now());
    }

    /// Get a liquidation snapshot for a specific asset.
    /// Returns volume/count bucketed into 5m/15m/60m windows + surge detection.
    pub async fn get_snapshot(&self, asset: &str) -> LiquidationSnapshot {
        let symbol = match Self::to_symbol(asset) {
            Some(s) => s,
            None => return LiquidationSnapshot::empty(),
        };

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let cutoff_5m = now_ms.saturating_sub(5 * 60 * 1000);
        let cutoff_15m = now_ms.saturating_sub(15 * 60 * 1000);
        let cutoff_60m = now_ms.saturating_sub(60 * 60 * 1000);

        let events = self.events.read().await;
        let relevant: Vec<&LiqEvent> = events.iter()
            .filter(|e| e.symbol == symbol && e.time_ms > cutoff_60m)
            .collect();

        let mut vol_5m = 0.0f64;
        let mut vol_15m = 0.0f64;
        let mut vol_60m = 0.0f64;
        let mut count_5m = 0u32;
        let mut count_15m = 0u32;
        let mut count_60m = 0u32;
        let mut net_5m = 0.0f64; // positive = longs liquidated

        for e in &relevant {
            let sign = if e.side == "sell" || e.side == "SELL" { 1.0 } else { -1.0 };
            vol_60m += e.notional_usd;
            count_60m += 1;
            if e.time_ms > cutoff_15m {
                vol_15m += e.notional_usd;
                count_15m += 1;
            }
            if e.time_ms > cutoff_5m {
                vol_5m += e.notional_usd;
                count_5m += 1;
                net_5m += sign * e.notional_usd;
            }
        }

        // Surge detection: 5m volume > 2x the 60m average (per 5-min window)
        let avg_5m_in_60m = if vol_60m > 0.0 { vol_60m / 12.0 } else { 0.0 };
        let is_surge = vol_5m > avg_5m_in_60m * 2.0 && count_5m >= 3;

        if is_surge {
            info!("[Liquidation] ⚠ SURGE detected for {}: ${:.0} in 5m ({} events) vs ${:.0} avg/5m",
                symbol, vol_5m, count_5m, avg_5m_in_60m);
        }

        LiquidationSnapshot {
            liq_volume_5m_usd: vol_5m,
            liq_volume_15m_usd: vol_15m,
            liq_volume_60m_usd: vol_60m,
            liq_count_5m: count_5m,
            liq_count_15m: count_15m,
            liq_count_60m: count_60m,
            liq_net_direction_5m: if vol_5m > 0.0 { net_5m / vol_5m } else { 0.0 },
            is_surge,
            computed_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    /// Get a cross-asset liquidation snapshot (all tracked assets combined).
    /// Useful for detecting market-wide liquidation cascades.
    pub async fn get_aggregate_snapshot(&self) -> LiquidationSnapshot {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let cutoff_5m = now_ms.saturating_sub(5 * 60 * 1000);
        let cutoff_15m = now_ms.saturating_sub(15 * 60 * 1000);
        let cutoff_60m = now_ms.saturating_sub(60 * 60 * 1000);

        let events = self.events.read().await;
        let relevant: Vec<&LiqEvent> = events.iter()
            .filter(|e| e.time_ms > cutoff_60m)
            .collect();

        let mut vol_5m = 0.0f64;
        let mut vol_15m = 0.0f64;
        let mut vol_60m = 0.0f64;
        let mut count_5m = 0u32;
        let mut count_15m = 0u32;
        let mut count_60m = 0u32;
        let mut net_5m = 0.0f64;

        for e in &relevant {
            let sign = if e.side == "sell" || e.side == "SELL" { 1.0 } else { -1.0 };
            vol_60m += e.notional_usd;
            count_60m += 1;
            if e.time_ms > cutoff_15m {
                vol_15m += e.notional_usd;
                count_15m += 1;
            }
            if e.time_ms > cutoff_5m {
                vol_5m += e.notional_usd;
                count_5m += 1;
                net_5m += sign * e.notional_usd;
            }
        }

        let avg_5m_in_60m = if vol_60m > 0.0 { vol_60m / 12.0 } else { 0.0 };
        let is_surge = vol_5m > avg_5m_in_60m * 2.0 && count_5m >= 5;

        if is_surge {
            info!("[Liquidation] ⚠ MARKET-WIDE SURGE: ${:.0} in 5m ({} events) vs ${:.0} avg/5m",
                vol_5m, count_5m, avg_5m_in_60m);
        }

        LiquidationSnapshot {
            liq_volume_5m_usd: vol_5m,
            liq_volume_15m_usd: vol_15m,
            liq_volume_60m_usd: vol_60m,
            liq_count_5m: count_5m,
            liq_count_15m: count_15m,
            liq_count_60m: count_60m,
            liq_net_direction_5m: if vol_5m > 0.0 { net_5m / vol_5m } else { 0.0 },
            is_surge,
            computed_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    /// Append liquidation events to JSONL log for offline analysis
    async fn append_log(&self, events: &[LiqEvent]) {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true).append(true)
            .open(&self.log_path)
        {
            let ts = chrono::Utc::now().to_rfc3339();
            for e in events {
                let _ = writeln!(file,
                    r#"{{"ts":"{}","symbol":"{}","side":"{}","notional_usd":{:.2},"time_ms":{}}}"#,
                    ts, e.symbol, e.side, e.notional_usd, e.time_ms
                );
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// 5a½. BINANCE KLINES — SHORT-TERM MOMENTUM  (free, no key)
// ═══════════════════════════════════════════════════════════════════
//
// Fetches recent 1h and 4h candles from Binance to compute short-term
// price momentum.  This is the "METAR for crypto" — real-time ground
// truth about recent price *direction* that the Black-Scholes model
// (which assumes zero drift / random walk) is structurally blind to.
//
// Momentum is converted to an annualised drift parameter (μ) that
// gets injected into the BS probability formula:
//   d = [ln(S/K) + μ·T] / (σ√T)
//
// This shifts probability estimates in the direction of the recent
// trend so the bot naturally avoids betting against strong moves.
//
// Public API, 1200 req/min.  We only hit it every 5 minutes per asset.

/// Momentum snapshot for a single asset
#[derive(Debug, Clone)]
pub struct MomentumData {
    /// 1-hour price change as a fraction (e.g. 0.015 = +1.5%)
    pub change_1h: f64,
    /// 4-hour price change as a fraction (e.g. 0.033 = +3.3%)
    pub change_4h: f64,
    /// Annualised drift parameter derived from momentum
    /// Positive = bullish trend, negative = bearish
    pub annualised_drift: f64,
    /// When this was fetched
    pub fetched_at: Instant,
}

pub struct BinanceKlinesFetcher {
    client: reqwest::Client,
    cache: RwLock<HashMap<String, MomentumData>>,
}

impl BinanceKlinesFetcher {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap(),
            cache: RwLock::new(HashMap::new()),
        }
    }

    /// Map asset key to Binance spot symbol
    fn to_symbol(asset: &str) -> Option<String> {
        match asset.to_uppercase().as_str() {
            "BTC" | "BITCOIN" => Some("BTCUSDT".to_string()),
            "ETH" | "ETHEREUM" => Some("ETHUSDT".to_string()),
            "SOL" | "SOLANA" => Some("SOLUSDT".to_string()),
            "XRP" | "RIPPLE" => Some("XRPUSDT".to_string()),
            "DOGE" | "DOGECOIN" => Some("DOGEUSDT".to_string()),
            "ADA" | "CARDANO" => Some("ADAUSDT".to_string()),
            "AVAX" | "AVALANCHE" => Some("AVAXUSDT".to_string()),
            "LINK" | "CHAINLINK" => Some("LINKUSDT".to_string()),
            _ => None,
        }
    }

    /// Fetch momentum data for an asset.
    /// Cached for 5 minutes — momentum doesn't change on a per-second basis.
    pub async fn get_momentum(&self, asset: &str) -> Option<MomentumData> {
        let symbol = Self::to_symbol(asset)?;

        // Check cache (5-min TTL)
        {
            let cache = self.cache.read().await;
            if let Some(data) = cache.get(&symbol) {
                if data.fetched_at.elapsed() < std::time::Duration::from_secs(300) {
                    return Some(data.clone());
                }
            }
        }

        // Fetch last 5 hourly candles (gives us 1h and 4h momentum)
        // Use Binance.US — global Binance API is geo-blocked in the US
        let url = format!(
            "https://api.binance.us/api/v3/klines?symbol={}&interval=1h&limit=5",
            symbol
        );

        let resp = match self.client.get(&url).send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                debug!("[BinanceKlines] HTTP {} for {}", r.status(), symbol);
                return None;
            }
            Err(e) => {
                debug!("[BinanceKlines] Request failed for {}: {}", symbol, e);
                return None;
            }
        };

        // Klines response: [[open_time, open, high, low, close, volume, ...], ...]
        let candles: Vec<Vec<serde_json::Value>> = match resp.json().await {
            Ok(c) => c,
            Err(e) => {
                debug!("[BinanceKlines] Parse error for {}: {}", symbol, e);
                return None;
            }
        };

        if candles.len() < 5 {
            debug!("[BinanceKlines] Not enough candles for {} (got {})", symbol, candles.len());
            return None;
        }

        // Parse prices: candle format is [open_time, open, high, low, close, ...]
        // All values are strings in Binance klines API
        let parse_close = |candle: &Vec<serde_json::Value>| -> Option<f64> {
            candle.get(4)?.as_str()?.parse::<f64>().ok()
        };
        let parse_open = |candle: &Vec<serde_json::Value>| -> Option<f64> {
            candle.get(1)?.as_str()?.parse::<f64>().ok()
        };

        // Current price = close of most recent candle
        let current = parse_close(&candles[4])?;
        // 1h ago = open of most recent candle
        let price_1h_ago = parse_open(&candles[4])?;
        // 4h ago = open of candle[1] (4 candles back)
        let price_4h_ago = parse_open(&candles[1])?;

        if current <= 0.0 || price_1h_ago <= 0.0 || price_4h_ago <= 0.0 {
            return None;
        }

        let change_1h = (current - price_1h_ago) / price_1h_ago;
        let change_4h = (current - price_4h_ago) / price_4h_ago;

        // Convert to annualised drift:
        // Weight 4h change more heavily (more statistically meaningful)
        // Blend: 30% weight on 1h, 70% weight on 4h
        let blended_hourly = 0.30 * change_1h + 0.70 * (change_4h / 4.0);
        // Annualise: hourly_return * hours_per_year
        // But we dampen it — raw annualisation of short-term moves is too aggressive
        // Use a damping factor from .env (MOMENTUM_DRIFT_WEIGHT, default 0.50)
        let drift_weight: f64 = std::env::var("MOMENTUM_DRIFT_WEIGHT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.50);
        let annualised_drift = blended_hourly * 8760.0 * drift_weight;
        // Clamp to prevent insane drift values — max ±300% annualised
        let annualised_drift = annualised_drift.clamp(-3.0, 3.0);

        let data = MomentumData {
            change_1h,
            change_4h,
            annualised_drift,
            fetched_at: Instant::now(),
        };

        info!("[BinanceKlines] {} momentum: 1h={:+.2}% 4h={:+.2}% → drift={:+.1}%/yr",
            symbol, change_1h * 100.0, change_4h * 100.0, annualised_drift * 100.0);

        let mut cache = self.cache.write().await;
        cache.insert(symbol, data.clone());
        Some(data)
    }
}

// ═══════════════════════════════════════════════════════════════════
// 5b. FRED ECONOMIC DATA (Federal Reserve — free API)
// ═══════════════════════════════════════════════════════════════════
//
// Fetches latest economic indicators from the St. Louis Fed's FRED API.
// Free tier: 120 requests/minute, unlimited daily.
// Key series: CPI, GDP, unemployment rate, Fed funds rate, nonfarm payrolls.
// Sign up: https://fred.stlouisfed.org/docs/api/api_key.html

/// Snapshot of key economic indicators from FRED
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct EconSnapshot {
    /// Latest CPI year-over-year % (inflation)
    pub cpi_yoy_pct: Option<f64>,
    /// Latest unemployment rate %
    pub unemployment_rate: Option<f64>,
    /// Effective Federal Funds Rate %
    pub fed_funds_rate: Option<f64>,
    /// Latest GDP growth (annualised quarter-over-quarter %)
    pub gdp_growth_pct: Option<f64>,
    /// Latest nonfarm payrolls change (thousands)
    pub nonfarm_payrolls_k: Option<f64>,
    /// 10-Year Treasury yield %
    pub treasury_10y: Option<f64>,
    /// 2-Year Treasury yield %
    pub treasury_2y: Option<f64>,
    /// 10Y-2Y yield spread % (yield curve — negative = inverted = recession signal)
    pub yield_curve_spread: Option<f64>,
    /// Initial jobless claims (weekly, thousands)
    pub initial_claims_k: Option<f64>,
    /// U. of Michigan Consumer Sentiment Index
    pub consumer_sentiment: Option<f64>,
    /// Trade-weighted USD index (broad)
    pub usd_index: Option<f64>,
    /// Textual summary for LLM prompt
    pub summary: String,
    pub fetched_at: Instant,
}

pub struct FredFetcher {
    api_key: Option<String>,
    client: reqwest::Client,
    /// Cached snapshot — refresh every 6 hours (data updates daily at most)
    cache: RwLock<Option<EconSnapshot>>,
}

impl FredFetcher {
    pub fn new() -> Self {
        let api_key = std::env::var("FRED_API_KEY").ok().filter(|k| !k.is_empty());
        Self {
            api_key,
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap(),
            cache: RwLock::new(None),
        }
    }

    pub fn is_available(&self) -> bool {
        self.api_key.is_some()
    }

    /// Fetch the latest observation for a FRED series
    async fn fetch_series(&self, series_id: &str) -> Option<f64> {
        let key = self.api_key.as_ref()?;
        let url = format!(
            "https://api.stlouisfed.org/fred/series/observations?series_id={}&api_key={}&file_type=json&limit=1&sort_order=desc",
            series_id, key
        );
        let resp = match self.client.get(&url).send().await {
            Ok(r) => r,
            Err(e) => { debug!("[FRED] Request failed for {}: {}", series_id, e); return None; }
        };
        if !resp.status().is_success() {
            debug!("[FRED] HTTP {} for {}", resp.status(), series_id);
            return None;
        }

        #[derive(Deserialize)]
        struct FredResponse { observations: Vec<FredObs> }
        #[derive(Deserialize)]
        struct FredObs { value: String }

        let body: FredResponse = match resp.json().await {
            Ok(b) => b,
            Err(e) => { debug!("[FRED] Parse error for {}: {}", series_id, e); return None; }
        };
        body.observations.first()
            .and_then(|obs| obs.value.parse::<f64>().ok())
    }

    /// Get the full economic snapshot, cached for 6 hours
    pub async fn get_snapshot(&self) -> Option<EconSnapshot> {
        if self.api_key.is_none() { return None; }

        // Check cache (6-hour TTL)
        {
            let cache = self.cache.read().await;
            if let Some(ref snap) = *cache {
                if snap.fetched_at.elapsed() < std::time::Duration::from_secs(21600) {
                    return Some(snap.clone());
                }
            }
        }

        info!("[FRED] Fetching latest economic indicators...");

        // Fetch key series in parallel
        let (_cpi_index, unemp, fed_rate, gdp, nfp, t10y, t2y, yield_spread, claims, sentiment, usd) = tokio::join!(
            self.fetch_series("CPIAUCSL"),        // CPI (index level)
            self.fetch_series("UNRATE"),          // Unemployment rate %
            self.fetch_series("EFFR"),            // Effective Fed Funds Rate %
            self.fetch_series("A191RL1Q225SBEA"), // Real GDP growth %
            self.fetch_series("PAYEMS"),          // Total nonfarm payrolls (thousands)
            self.fetch_series("DGS10"),           // 10-Year Treasury yield %
            self.fetch_series("DGS2"),            // 2-Year Treasury yield %
            self.fetch_series("T10Y2Y"),          // 10Y-2Y yield spread (yield curve)
            self.fetch_series("ICSA"),            // Initial claims (weekly, thousands)
            self.fetch_series("UMCSENT"),         // U. of Michigan Consumer Sentiment
            self.fetch_series("DTWEXBGS"),        // Trade-weighted USD index (broad)
        );

        // We also need prior CPI to compute YoY% change
        // CPIAUCSL is an index (e.g. 310.5), we want the YoY% change
        // FRED has CPALTT01USM657N for that, let's use the simpler approach
        let cpi_yoy = self.fetch_series("CPALTT01USM657N").await; // CPI YoY % change

        // Build summary
        let mut parts: Vec<String> = Vec::new();
        let cpi_val = cpi_yoy;
        if let Some(v) = cpi_val {
            parts.push(format!("CPI inflation: {:.1}% YoY", v));
        }
        if let Some(v) = unemp {
            parts.push(format!("Unemployment: {:.1}%", v));
        }
        if let Some(v) = fed_rate {
            parts.push(format!("Fed Funds Rate: {:.2}%", v));
        }
        if let Some(v) = gdp {
            parts.push(format!("GDP growth: {:.1}% (annualised)", v));
        }
        if let Some(v) = nfp {
            parts.push(format!("Nonfarm payrolls: {:.0}K", v));
        }
        if let Some(v) = t10y {
            parts.push(format!("10Y Treasury: {:.2}%", v));
        }
        if let Some(v) = t2y {
            parts.push(format!("2Y Treasury: {:.2}%", v));
        }
        if let Some(v) = yield_spread {
            let state = if v < 0.0 { " (INVERTED — recession signal)" } else { "" };
            parts.push(format!("Yield curve (10Y-2Y): {:+.2}%{}", v, state));
        }
        if let Some(v) = claims {
            parts.push(format!("Initial jobless claims: {:.0}K/week", v));
        }
        if let Some(v) = sentiment {
            parts.push(format!("Consumer sentiment (UMich): {:.1}", v));
        }
        if let Some(v) = usd {
            parts.push(format!("Trade-weighted USD index: {:.1}", v));
        }

        if parts.is_empty() {
            info!("[FRED] No data retrieved");
            return None;
        }

        let summary = format!(
            "ECONOMIC DATA (FRED/Federal Reserve, latest available):\n  • {}\n",
            parts.join("\n  • ")
        );

        info!("[FRED] Retrieved {} indicators: {}", parts.len(), parts.join(", "));

        let snapshot = EconSnapshot {
            cpi_yoy_pct: cpi_val,
            unemployment_rate: unemp,
            fed_funds_rate: fed_rate,
            gdp_growth_pct: gdp,
            nonfarm_payrolls_k: nfp,
            treasury_10y: t10y,
            treasury_2y: t2y,
            yield_curve_spread: yield_spread,
            initial_claims_k: claims,
            consumer_sentiment: sentiment,
            usd_index: usd,
            summary,
            fetched_at: Instant::now(),
        };

        let mut cache = self.cache.write().await;
        *cache = Some(snapshot.clone());
        Some(snapshot)
    }

    /// Fetch latest VIX close from FRED (VIXCLS series).
    /// Returns daily close — delayed but useful as fallback when TwelveData is rate-limited.
    /// Caches for 6 hours (same as econ snapshot).
    pub async fn fetch_vix(&self) -> Option<f64> {
        // Use the same fetch_series helper
        self.fetch_series("VIXCLS").await
    }
}

// ═══════════════════════════════════════════════════════════════════
// TWELVE DATA — COMMODITIES & FOREX SPOT PRICES
// ═══════════════════════════════════════════════════════════════════
//
// Fetches real-time spot prices for commodities (Gold, Silver, Copper,
// WTI, Brent, NatGas) and forex (EUR/USD, USD/JPY) from Twelve Data.
// Free tier: 800 API credits/day, 8 credits/min.

/// Spot price data from Twelve Data
#[derive(Debug, Clone)]
pub struct TwelveDataSpot {
    /// Asset display name (e.g. "Gold (XAU)")
    pub asset: String,
    /// Price in USD
    pub price: f64,
    /// When this was fetched
    pub fetched_at: Instant,
}

pub struct TwelveDataFetcher {
    api_key: Option<String>,
    client: reqwest::Client,
    /// Cache: twelve_data_symbol -> (price_usd, fetched_at)
    cache: RwLock<HashMap<String, (f64, Instant)>>,
    /// Cache TTL in seconds (default 120 — commodity/forex move slower than crypto)
    cache_ttl_secs: u64,
    /// Backoff: when API returns an error, wait this long before retrying.
    /// Prevents burning credits on repeated rate-limit errors every cycle.
    last_error_at: RwLock<Option<Instant>>,
}

impl TwelveDataFetcher {
    pub fn new() -> Self {
        let api_key = std::env::var("TWELVEDATA_API_KEY").ok().filter(|k| !k.is_empty());
        let cache_ttl: u64 = std::env::var("TWELVEDATA_CACHE_SECS")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(1800);
        Self {
            api_key,
            client: reqwest::Client::new(),
            cache: RwLock::new(HashMap::new()),
            cache_ttl_secs: cache_ttl,
            last_error_at: RwLock::new(None),
        }
    }

    pub fn is_available(&self) -> bool {
        self.api_key.is_some()
    }

    /// Map our asset key to Twelve Data symbol
    fn td_symbol(asset_key: &str) -> Option<&'static str> {
        match asset_key {
            "XAU" => Some("XAU/USD"),
            "XAG" => Some("XAG/USD"),
            "HG" => Some("HG"),
            "CL" => Some("CL"),
            "BZ" => Some("BZ"),
            "NG" => Some("NG"),
            "EURUSD" => Some("EUR/USD"),
            "USDJPY" => Some("USD/JPY"),
            // Equity indices
            "SPX" => Some("SPX"),
            "NASDAQ" => Some("IXIC"),
            // Volatility index
            "VIX" => Some("VIX"),
            _ => None,
        }
    }

    /// Map our asset key to display name
    fn display_name(asset_key: &str) -> &'static str {
        match asset_key {
            "XAU" => "Gold (XAU)",
            "XAG" => "Silver (XAG)",
            "HG" => "Copper (HG)",
            "CL" => "WTI Crude Oil",
            "BZ" => "Brent Crude Oil",
            "NG" => "Natural Gas",
            "EURUSD" => "EUR/USD",
            "USDJPY" => "USD/JPY",
            "SPX" => "S&P 500",
            "NASDAQ" => "NASDAQ Composite",
            "VIX" => "CBOE VIX",
            _ => "Unknown",
        }
    }

    /// Fetch spot price for a single asset key (e.g. "XAU", "CL", "EURUSD").
    /// Returns cached data only — never makes individual API calls.
    /// Use refresh_all() to populate the cache (saves API credits).
    pub async fn get_spot(&self, asset_key: &str) -> Option<TwelveDataSpot> {
        self.api_key.as_ref()?;
        let td_symbol = Self::td_symbol(asset_key)?;

        // Return cached data if fresh enough, or slightly stale data (up to 2× TTL)
        // to avoid burning credits on individual calls
        let cache = self.cache.read().await;
        if let Some((price, fetched_at)) = cache.get(td_symbol) {
            let age = fetched_at.elapsed().as_secs();
            if age < self.cache_ttl_secs * 2 {
                return Some(TwelveDataSpot {
                    asset: Self::display_name(asset_key).to_string(),
                    price: *price,
                    fetched_at: *fetched_at,
                });
            }
        }
        None
    }

    /// Get a cached price directly by asset key (convenience for regime engine).
    /// Returns None if not cached or stale.
    pub async fn get_cached_price(&self, asset_key: &str) -> Option<f64> {
        self.get_spot(asset_key).await.map(|s| s.price)
    }

    /// Batch-fetch all commodity/forex/index prices at once.
    /// Each symbol in the batch costs 1 API credit on Twelve Data's free plan (800/day).
    /// Skips the call entirely if cache is still fresh to conserve credits.
    pub async fn refresh_all(&self) {
        let api_key = match &self.api_key {
            Some(k) => k,
            None => return,
        };

        // Backoff: if last API call returned an error, wait 30 minutes before retrying.
        // This prevents burning 11 credits/cycle when rate-limited (the bug that burned 13K credits).
        {
            let last_err = self.last_error_at.read().await;
            if let Some(err_at) = *last_err {
                if err_at.elapsed().as_secs() < 1800 {
                    return; // still in backoff period
                }
            }
        }

        // Skip if cache is still fresh — check any symbol as proxy.
        // This prevents burning 11 credits every 30s cycle.
        {
            let cache = self.cache.read().await;
            if let Some((_, fetched_at)) = cache.get("XAU/USD") {
                if fetched_at.elapsed().as_secs() < self.cache_ttl_secs {
                    return; // cache still valid, skip API call
                }
            }
        }

        // 8 symbols max — TwelveData free tier = 8 credits/minute.
        // Dropped: HG (copper, low vol), BZ (Brent, use CL/WTI), IXIC (use SPX).
        let symbols = "XAU/USD,XAG/USD,CL,NG,EUR/USD,USD/JPY,SPX,VIX";
        let url = format!("https://api.twelvedata.com/price?symbol={}&apikey={}",
            symbols, api_key);

        let resp = match self.client.get(&url)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                warn!("[TwelveData] Batch refresh failed: {}", e);
                *self.last_error_at.write().await = Some(Instant::now());
                return;
            }
        };

        if !resp.status().is_success() {
            warn!("[TwelveData] Batch HTTP {} — may be rate-limited (800 credits/day free tier)", resp.status());
            *self.last_error_at.write().await = Some(Instant::now());
            return;
        }

        let json: serde_json::Value = match resp.json().await {
            Ok(j) => j,
            Err(e) => {
                warn!("[TwelveData] Batch parse error: {}", e);
                *self.last_error_at.write().await = Some(Instant::now());
                return;
            }
        };

        // Check for API-level error (e.g. rate limit returns 200 with {"code":429, ...})
        if json.get("code").is_some() || json.get("status").and_then(|s| s.as_str()) == Some("error") {
            let msg = json.get("message").and_then(|m| m.as_str()).unwrap_or("unknown");
            warn!("[TwelveData] API error: {}", msg);
            *self.last_error_at.write().await = Some(Instant::now());
            return;
        }

        // Batch response: {"XAU/USD": {"price": "2345.67"}, "CL": {"price": "68.50"}, ...}
        let now = Instant::now();
        let mut cache = self.cache.write().await;
        let mut count = 0;
        for symbol in symbols.split(',') {
            if let Some(price_str) = json[symbol]["price"].as_str() {
                if let Ok(price) = price_str.parse::<f64>() {
                    if price > 0.0 {
                        cache.insert(symbol.to_string(), (price, now));
                        count += 1;
                    }
                }
            }
        }
        if count > 0 {
            info!("[TwelveData] Batch refreshed {} commodity/forex/index prices (VIX cached: {})", count, cache.contains_key("VIX"));
            // Clear error backoff on successful fetch
            *self.last_error_at.write().await = None;
        } else {
            warn!("[TwelveData] Batch returned 0 prices from response");
        }
    }

    /// Get the latest cached VIX value (CBOE Volatility Index).
    /// Returns the VIX level (e.g. 25.0 = 25% annualized S&P implied vol).
    /// Returns None if VIX hasn't been fetched or cache is very stale (>2× TTL).
    pub async fn get_vix(&self) -> Option<f64> {
        let cache = self.cache.read().await;
        if let Some((price, fetched_at)) = cache.get("VIX") {
            if fetched_at.elapsed().as_secs() < self.cache_ttl_secs * 2 {
                return Some(*price);
            }
        }
        None
    }
}

// ═══════════════════════════════════════════════════════════════════
// 6. HISTORICAL CALIBRATION
// ═══════════════════════════════════════════════════════════════════
//
// Tracks model-vs-outcome to compute a calibration correction.
// If our model says "60% YES" but historically that settles at 52%,
// we apply a correction factor.

/// Per-asset calibration data built from historical trades
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CalibrationData {
    /// Number of observations
    pub n: u32,
    /// Mean bias: model_prob - realized_prob (positive = model overestimates)
    pub mean_bias: f64,
    /// Calibration slope: if <1, model is overconfident; if >1, underconfident
    pub slope: f64,
}

/// Persistent calibration tracker
pub struct CalibrationTracker {
    /// Per-asset calibration: asset -> (model_probs, outcomes)
    history: RwLock<HashMap<String, Vec<(f64, bool)>>>,
    /// Computed calibration adjustments
    pub calibration: RwLock<HashMap<String, CalibrationData>>,
}

#[allow(dead_code)]
impl CalibrationTracker {
    pub fn new() -> Self {
        Self {
            history: RwLock::new(HashMap::new()),
            calibration: RwLock::new(HashMap::new()),
        }
    }

    /// Load historical data from the audit CSV if available
    pub async fn load_from_audit(&self, audit_path: &str) {
        let Ok(content) = tokio::fs::read_to_string(audit_path).await else {
            info!("[Calibration] No audit history found at {}", audit_path);
            return;
        };

        let mut loaded = 0u32;
        let mut history = self.history.write().await;

        for line in content.lines().skip(1) {
            // Expected CSV columns: timestamp,ticker,event,action,edge,prob,...,outcome
            let fields: Vec<&str> = line.split(',').collect();
            if fields.len() < 10 { continue; }

            // Extract asset from event ticker
            let event = fields[2].to_uppercase();
            let asset = if event.contains("BTC") { "BTC" }
                else if event.contains("ETH") { "ETH" }
                else if event.contains("SOL") { "SOL" }
                else { continue }; // only calibrate stat-model assets

            // Parse probability and outcome
            let prob: f64 = match fields[5].parse() {
                Ok(p) if (0.0..=1.0).contains(&p) => p,
                _ => continue,
            };
            let outcome = match fields.last().map(|s| s.trim().to_lowercase()) {
                Some(ref s) if s == "win" || s == "yes" || s == "1" => true,
                Some(ref s) if s == "loss" || s == "no" || s == "0" => false,
                _ => continue,
            };

            history.entry(asset.to_string()).or_default().push((prob, outcome));
            loaded += 1;
        }

        if loaded > 0 {
            info!("[Calibration] Loaded {} historical observations", loaded);
            drop(history);
            self.recompute().await;
        }
    }

    /// Record a new observation (called when a position settles)
    pub async fn record(&self, asset: &str, model_prob: f64, outcome: bool) {
        let key = asset.to_uppercase();
        let mut history = self.history.write().await;
        history.entry(key).or_default().push((model_prob, outcome));
        drop(history);
        self.recompute().await;
    }

    /// Apply calibration correction to a raw model probability.
    /// If we don't have enough data (< 20 observations), returns the original.
    pub async fn correct(&self, asset: &str, raw_prob: f64) -> f64 {
        let cal = self.calibration.read().await;
        let key = asset.to_uppercase();
        let Some(data) = cal.get(&key) else { return raw_prob; };

        if data.n < 20 {
            return raw_prob; // not enough history for reliable correction
        }

        // Simple linear correction: corrected = raw - bias
        // Then clamp to valid probability range
        let corrected = (raw_prob - data.mean_bias).clamp(0.02, 0.98);

        if (corrected - raw_prob).abs() > 0.005 {
            debug!("[Calibration] {} prob {:.3} → {:.3} (bias correction {:.3}, n={})",
                asset, raw_prob, corrected, data.mean_bias, data.n);
        }

        corrected
    }

    /// Recompute calibration from all historical data
    async fn recompute(&self) {
        let history = self.history.read().await;
        let mut cal = self.calibration.write().await;

        for (asset, observations) in history.iter() {
            if observations.len() < 10 { continue; }

            let n = observations.len() as f64;
            // Mean bias: average(model_prob) - average(outcome)
            let model_mean: f64 = observations.iter().map(|(p, _)| *p).sum::<f64>() / n;
            let outcome_mean: f64 = observations.iter()
                .map(|(_, o)| if *o { 1.0 } else { 0.0 })
                .sum::<f64>() / n;
            let mean_bias = model_mean - outcome_mean;

            // Calibration slope via linear regression
            // slope = cov(model, outcome) / var(model)
            let cov: f64 = observations.iter()
                .map(|(p, o)| (p - model_mean) * (if *o { 1.0 } else { 0.0 } - outcome_mean))
                .sum::<f64>() / n;
            let var_model: f64 = observations.iter()
                .map(|(p, _)| (p - model_mean).powi(2))
                .sum::<f64>() / n;
            let slope = if var_model > 1e-10 { cov / var_model } else { 1.0 };

            let data = CalibrationData {
                n: observations.len() as u32,
                mean_bias,
                slope,
            };

            info!("[Calibration] {}: n={}, bias={:+.3}, slope={:.3}{}",
                asset, data.n, mean_bias, slope,
                if slope < 0.8 { " (overconfident)" }
                else if slope > 1.2 { " (underconfident)" }
                else { "" }
            );

            cal.insert(asset.clone(), data);
        }
    }

    /// Get summary for logging
    pub async fn summary(&self) -> String {
        let cal = self.calibration.read().await;
        if cal.is_empty() {
            return "No calibration data yet".to_string();
        }
        cal.iter()
            .map(|(asset, d)| format!("{}(n={},bias={:+.2}%)", asset, d.n, d.mean_bias * 100.0))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

// ═══════════════════════════════════════════════════════════════════
// 6. DUAL-PROMPT CONSENSUS (SKEPTIC VERIFICATION)
// ═══════════════════════════════════════════════════════════════════
//
// Second LLM call with a contrarian/skeptic prompt to verify the
// primary prediction. Only trade when both estimates are close.

/// Consensus result from dual prompts
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ConsensusResult {
    /// Primary (advocate) probability
    pub primary_prob: f64,
    /// Skeptic probability
    pub skeptic_prob: f64,
    /// Agreement: 1.0 = perfect, 0.0 = completely opposed
    pub agreement: f64,
    /// Whether consensus is strong enough to trade (agreement > threshold)
    pub is_consensus: bool,
    /// Blended probability (weighted average favouring skeptic slightly)
    pub blended_prob: f64,
}

impl ConsensusResult {
    pub fn compute(primary: f64, skeptic: f64) -> Self {
        let diff = (primary - skeptic).abs();
        // Agreement score: 1.0 when identical, 0.0 when 50%+ apart
        let agreement = (1.0 - diff / 0.50).clamp(0.0, 1.0);
        let is_consensus = agreement > 0.55; // require > 55% agreement

        // Blend: give skeptic slightly more weight (shrinkage toward base rates)
        // This reduces overconfidence from the primary prompt
        let blended = 0.45 * primary + 0.55 * skeptic;

        Self {
            primary_prob: primary,
            skeptic_prob: skeptic,
            agreement,
            is_consensus,
            blended_prob: blended,
        }
    }
}

/// Build the skeptic system prompt (used by predictor)
pub fn skeptic_system_prompt() -> &'static str {
    "You are a SKEPTICAL prediction market analyst who plays devil's advocate.\n\n\
     Your job is to critically evaluate claims and find reasons events may NOT occur as expected.\n\n\
     APPROACH:\n\
     1. Consider why the consensus view might be WRONG.\n\
     2. Look for base rate neglect — events that 'seem likely' but historically don't happen.\n\
     3. Regression to the mean: extreme outcomes are always less likely than they seem.\n\
     4. Beware of recency bias — recent trends may not continue.\n\
     5. For crypto: consider that big moves in either direction often reverse (mean-reversion).\n\
     6. For crypto threshold questions: if price is currently near a strike, \
        the probability should be CLOSE TO 50%, not skewed by recent momentum.\n\n\
     You are estimating probability that the answer is YES (0.0 = definitely NO, 1.0 = YES).\n\
     Be honest and calibrated, but lean toward base rates over narrative.\n\
     Respond with ONLY a JSON object: {\"probability\": 0.XX, \"confidence\": 0.XX, \"reasoning\": \"your analysis\"}"
}

// ═══════════════════════════════════════════════════════════════════
// COMBINED MARKET DATA HUB
// ═══════════════════════════════════════════════════════════════════
//
// Orchestrates all data sources and produces a unified enrichment
// that the DecisionEngine uses to adjust its signals.

/// Combined enrichment data for a single asset
#[derive(Debug, Clone)]
pub struct MarketEnrichment {
    /// Deribit implied volatility (if available)
    pub deribit_iv: Option<f64>,
    /// Deribit index price (if available, serves as alternative spot)
    pub deribit_index: Option<f64>,
    /// On-chain flow signal: -1 to +1
    pub onchain_flow: Option<f64>,
    /// Social sentiment: -1 to +1
    pub social_sentiment: Option<f64>,
    /// Social galaxy score (0–100)
    pub social_galaxy: Option<f64>,
    /// Calibration bias correction (applied to model prob)
    pub calibration_bias: Option<f64>,
    /// Order flow imbalance for a specific ticker
    pub order_flow: Option<OrderFlowSignal>,
    /// Binance funding rate signal: -1 (contrarian bullish) to +1 (contrarian bearish)
    pub funding_signal: Option<f64>,
    /// Binance open interest in USD notional
    pub open_interest_usd: Option<f64>,
    /// Short-term momentum from Binance klines (annualised).
    /// Used DEFENSIVELY: dampens confidence during sharp moves.
    /// NOT injected into BS formula (reverts ~70% at 18-24h horizon).
    pub momentum_drift: Option<f64>,
    /// Raw 1h price change (for logging)
    pub momentum_1h: Option<f64>,
    /// Raw 4h price change (for logging)
    pub momentum_4h: Option<f64>,

    // ── Liquidation data (shadow collection only) ────────────
    /// Per-asset liquidation snapshot (None if non-crypto or data unavailable)
    pub liquidation: Option<LiquidationSnapshot>,
    /// Cross-asset aggregate liquidation snapshot
    pub liquidation_aggregate: Option<LiquidationSnapshot>,

    /// Number of enrichment sources available (0–8)
    pub source_count: u8,
    /// Combined directional bias: -1 (strong bearish) to +1 (strong bullish)
    pub combined_bias: f64,
}

impl MarketEnrichment {
    pub fn empty() -> Self {
        Self {
            deribit_iv: None,
            deribit_index: None,
            onchain_flow: None,
            social_sentiment: None,
            social_galaxy: None,
            calibration_bias: None,
            order_flow: None,
            funding_signal: None,
            open_interest_usd: None,
            momentum_drift: None,
            momentum_1h: None,
            momentum_4h: None,
            liquidation: None,
            liquidation_aggregate: None,
            source_count: 0,
            combined_bias: 0.0,
        }
    }

    /// Compute combined directional bias from all available signals.
    /// Positive = bullish (more likely to go up), negative = bearish.
    pub fn compute_bias(&mut self) {
        let mut sum = 0.0f64;
        let mut weight_total = 0.0f64;

        // On-chain flow (weight 0.30): exchange inflows are bearish
        if let Some(flow) = self.onchain_flow {
            sum += -flow * 0.30; // negate because positive flow = inflow = bearish
            weight_total += 0.30;
        }

        // Social sentiment (weight 0.20): bullish crowd = slightly bullish
        // (contrarian view: extreme crowd bullishness can be bearish — handled by galaxy score)
        if let Some(sent) = self.social_sentiment {
            let mut s = sent * 0.20;
            // If galaxy score is extreme (>80), crowd is too bullish → reduce weight
            if let Some(gs) = self.social_galaxy {
                if gs > 80.0 { s *= 0.5; } // contrarian damping
                if gs < 20.0 { s *= 0.5; } // extreme fear — could bounce
            }
            sum += s;
            weight_total += 0.20;
        }

        // Order flow (weight 0.15): bid-ask imbalance
        if let Some(ref of_signal) = self.order_flow {
            if of_signal.is_tight {
                sum += of_signal.imbalance * 0.15;
                weight_total += 0.15;
            }
        }

        // Binance funding rate (weight 0.20): contrarian signal
        if let Some(fs) = self.funding_signal {
            sum += fs * 0.20;
            weight_total += 0.20;
        }

        self.combined_bias = if weight_total > 0.0 { sum / weight_total } else { 0.0 };
        self.combined_bias = self.combined_bias.clamp(-1.0, 1.0);
    }

    /// Log a summary of the enrichment
    pub fn log_summary(&self, asset: &str) {
        let mut parts: Vec<String> = Vec::new();
        if let Some(iv) = self.deribit_iv {
            parts.push(format!("IV={:.1}%", iv * 100.0));
        }
        if let Some(flow) = self.onchain_flow {
            parts.push(format!("flow={:+.2}", flow));
        }
        if let Some(sent) = self.social_sentiment {
            parts.push(format!("sentiment={:+.2}", sent));
        }
        if let Some(ref of_) = self.order_flow {
            if of_.is_tight {
                parts.push(format!("book_imbal={:+.2}", of_.imbalance));
            }
        }
        if let Some(fs) = self.funding_signal {
            parts.push(format!("funding={:+.2}", fs));
        }
        if let Some(oi) = self.open_interest_usd {
            parts.push(format!("OI={:.0}", oi));
        }
        if let Some(_drift) = self.momentum_drift {
            let h1 = self.momentum_1h.unwrap_or(0.0);
            let h4 = self.momentum_4h.unwrap_or(0.0);
            let severity = if h4.abs() > 0.03 { " ⚠ HIGH" } else if h4.abs() > 0.015 { " ⚡" } else { "" };
            parts.push(format!("momentum(1h={:+.2}%,4h={:+.2}%{})",
                h1 * 100.0, h4 * 100.0, severity));
        }
        if let Some(bias) = self.calibration_bias {
            parts.push(format!("cal_bias={:+.3}", bias));
        }
        if !parts.is_empty() {
            info!("[Enrichment] {} [{}src]: {} → combined_bias={:+.3}",
                asset, self.source_count, parts.join(", "), self.combined_bias);
        }
    }
}

/// Central hub that owns all external data fetchers
pub struct MarketDataHub {
    pub deribit: DeribitFetcher,
    pub cryptoquant: CryptoQuantFetcher,
    pub lunarcrush: LunarCrushFetcher,
    pub binance: BinanceFetcher,
    pub klines: BinanceKlinesFetcher,
    pub liquidations: BinanceLiquidationTracker,
    pub fred: FredFetcher,
    pub twelvedata: TwelveDataFetcher,
    pub calibration: CalibrationTracker,
    pub weather: crate::weather::WeatherFetcher,
}

impl MarketDataHub {
    pub fn new() -> Self {
        Self {
            deribit: DeribitFetcher::new(),
            cryptoquant: CryptoQuantFetcher::new(),
            lunarcrush: LunarCrushFetcher::new(),
            binance: BinanceFetcher::new(),
            klines: BinanceKlinesFetcher::new(),
            liquidations: BinanceLiquidationTracker::new(),
            fred: FredFetcher::new(),
            twelvedata: TwelveDataFetcher::new(),
            calibration: CalibrationTracker::new(),
            weather: crate::weather::WeatherFetcher::new(),
        }
    }

    /// Fetch all available enrichment for a given asset (e.g. "BTC", "ETH").
    /// Non-blocking: each source that fails is silently skipped.
    pub async fn enrich(&self, asset: &str,
                        yes_bid: Option<i64>, yes_ask: Option<i64>,
                        no_bid: Option<i64>, no_ask: Option<i64>) -> MarketEnrichment {
        let mut e = MarketEnrichment::empty();

        // Deribit IV (free, no key)
        if let Some(iv_data) = self.deribit.get_iv(asset).await {
            e.deribit_iv = Some(iv_data.iv_annual);
            if iv_data.index_price > 0.0 {
                e.deribit_index = Some(iv_data.index_price);
            }
            e.source_count += 1;
        }

        // CryptoQuant on-chain (needs key)
        if self.cryptoquant.is_available() {
            if let Some(flow) = self.cryptoquant.get_flow_signal(asset).await {
                e.onchain_flow = Some(flow.flow_signal);
                e.source_count += 1;
            }
        }

        // LunarCrush sentiment (needs key)
        if self.lunarcrush.is_available() {
            if let Some(sent) = self.lunarcrush.get_sentiment(asset).await {
                e.social_sentiment = Some(sent.sentiment);
                e.social_galaxy = Some(sent.galaxy_score);
                e.source_count += 1;
            }
        }

        // Binance funding rate + open interest (free, no key)
        if let Some(futures) = self.binance.get_futures_data(asset).await {
            e.funding_signal = Some(BinanceFetcher::funding_signal(futures.funding_rate));
            e.open_interest_usd = Some(futures.open_interest_usd);
            e.source_count += 1;
        }

        // Binance klines — short-term momentum (free, no key)
        if let Some(momentum) = self.klines.get_momentum(asset).await {
            e.momentum_drift = Some(momentum.annualised_drift);
            e.momentum_1h = Some(momentum.change_1h);
            e.momentum_4h = Some(momentum.change_4h);
            e.source_count += 1;
        }

        // Binance liquidation data — shadow collection only (no trading impact)
        // Poll the tracker (rate-limited to 1/min internally), then get snapshots
        self.liquidations.poll().await;
        let liq_snap = self.liquidations.get_snapshot(asset).await;
        let liq_agg = self.liquidations.get_aggregate_snapshot().await;
        if liq_snap.liq_count_60m > 0 || liq_agg.liq_count_60m > 0 {
            e.source_count += 1;
        }
        e.liquidation = Some(liq_snap);
        e.liquidation_aggregate = Some(liq_agg);

        // Calibration bias
        let cal = self.calibration.calibration.read().await;
        let key_upper = asset.to_uppercase();
        if let Some(cal_data) = cal.get(&key_upper) {
            if cal_data.n >= 20 {
                e.calibration_bias = Some(cal_data.mean_bias);
                e.source_count += 1;
            }
        }
        drop(cal);

        // Order flow
        let of_signal = OrderFlowSignal::from_market(yes_bid, yes_ask, no_bid, no_ask);
        if of_signal.is_tight {
            e.source_count += 1;
        }
        e.order_flow = Some(of_signal);

        // ── VIX-based enrichment for equity indices ──
        // Mirrors crypto's Deribit IV path: VIX provides real-time implied volatility
        // NOTE: VIX-based enrichment for finance/commodities was removed after analysis
        // showed it blocks mostly winning trades (84% WR for finance, 50% WR for commodities).
        // The vol-adjusted distance filter uses static base vols for these categories.
        // Crypto keeps Deribit IV (proven +$91 profit from unlocked 90% WR trades).

        // Compute combined bias
        e.compute_bias();
        e.log_summary(asset);

        e
    }

    /// Log startup summary of available data sources
    pub fn log_status(&self) {
        info!("[MarketData] Data sources:");
        info!("  ✓ Deribit IV (BTC/ETH options — no key needed)");
        info!("  ✓ Binance Futures (funding rate + OI — no key needed)");
        info!("  ✓ Binance Klines (1h/4h momentum → volatility guard — no key needed)");
        info!("  ✓ Binance Liquidation Tracker (shadow data collection — no key needed)");
        info!("  ✓ Order flow analysis (Kalshi bid/ask data)");
        info!("  ✓ Historical calibration (audit trail)");
        info!("  ✓ Weather forecasts (Open-Meteo + NWS — no key needed)");
        if self.twelvedata.is_available() {
            info!("  ✓ Twelve Data commodity/forex spot prices (API key set)");
        } else {
            info!("  ✗ Twelve Data — set TWELVEDATA_API_KEY for commodity/forex spot prices");
        }
        if self.cryptoquant.is_available() {
            info!("  ✓ CryptoQuant on-chain data (API key set)");
        } else {
            info!("  ✗ CryptoQuant — set CRYPTOQUANT_API_KEY for exchange flow signals");
        }
        if self.lunarcrush.is_available() {
            info!("  ✓ LunarCrush social sentiment (API key set)");
        } else {
            info!("  ✗ LunarCrush — set LUNARCRUSH_API_KEY for social sentiment");
        }
        if self.fred.is_available() {
            info!("  ✓ FRED economic data (CPI, GDP, unemployment, Fed rate, yield curve, claims, sentiment)");
        } else {
            info!("  ✗ FRED — set FRED_API_KEY for economic indicators (free at fred.stlouisfed.org)");
        }
    }
}
