use tracing::{info, debug, warn};
use std::sync::{Arc, atomic::Ordering};
use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use pkcs1::DecodeRsaPrivateKey;
use rsa::{
    pss::SigningKey,
    sha2::Sha256,
    signature::{RandomizedSigner, SignatureEncoding},
    RsaPrivateKey,
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::{KALSHI_API_BASE, KALSHI_API_DELAY_MS};
use crate::circuit_breaker::CircuitBreaker;

use std::borrow::Cow;
use std::fmt::Write;
use arrayvec::ArrayString;

// === Constants ===
const ORDER_TIMEOUT: Duration = Duration::from_secs(5);
static ORDER_COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

// === Order Request ===
#[derive(Debug, Clone, Serialize)]
pub struct KalshiOrderRequest<'a> {
    pub ticker: Cow<'a, str>,
    pub action: &'static str,
    pub side: &'static str,
    #[serde(rename = "type")]
    pub order_type: &'static str,
    pub count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yes_price: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_price: Option<i64>,
    pub client_order_id: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiration_ts: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_in_force: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel_order_on_pause: Option<bool>,
}

impl<'a> KalshiOrderRequest<'a> {
    #[allow(dead_code)]
    pub fn ioc_buy(ticker: Cow<'a, str>, side: &'static str, price_cents: i64, count: i64, client_order_id: Cow<'a, str>) -> Self {
        let (yes_price, no_price) = if side == "yes" {
            (Some(price_cents), None)
        } else {
            (None, Some(price_cents))
        };
        Self {
            ticker,
            action: "buy",
            side,
            order_type: "limit",
            count,
            yes_price,
            no_price,
            client_order_id,
            expiration_ts: None,
            time_in_force: Some("immediate_or_cancel"),
            post_only: None,
            cancel_order_on_pause: None,
        }
    }

    pub fn ioc_sell(ticker: Cow<'a, str>, side: &'static str, price_cents: i64, count: i64, client_order_id: Cow<'a, str>) -> Self {
        let (yes_price, no_price) = if side == "yes" {
            (Some(price_cents), None)
        } else {
            (None, Some(price_cents))
        };
        Self {
            ticker,
            action: "sell",
            side,
            order_type: "limit",
            count,
            yes_price,
            no_price,
            client_order_id,
            expiration_ts: None,
            time_in_force: Some("immediate_or_cancel"),
            post_only: None,
            cancel_order_on_pause: None,
        }
    }

    /// Create a maker (GTC + post_only) BUY order.
    /// This order rests on the book and is never a taker — zero/low maker fees.
    /// If it would cross the spread and fill immediately, Kalshi rejects it.
    pub fn maker_buy(ticker: Cow<'a, str>, side: &'static str, price_cents: i64, count: i64, client_order_id: Cow<'a, str>) -> Self {
        let (yes_price, no_price) = if side == "yes" {
            (Some(price_cents), None)
        } else {
            (None, Some(price_cents))
        };
        Self {
            ticker,
            action: "buy",
            side,
            order_type: "limit",
            count,
            yes_price,
            no_price,
            client_order_id,
            expiration_ts: None,
            time_in_force: Some("good_till_canceled"),
            post_only: Some(true),
            cancel_order_on_pause: Some(true),
        }
    }

    /// Create a maker (GTC + post_only) SELL order.
    /// Rests on the book as a maker. Rejected if it would immediately cross.
    pub fn maker_sell(ticker: Cow<'a, str>, side: &'static str, price_cents: i64, count: i64, client_order_id: Cow<'a, str>) -> Self {
        let (yes_price, no_price) = if side == "yes" {
            (Some(price_cents), None)
        } else {
            (None, Some(price_cents))
        };
        Self {
            ticker,
            action: "sell",
            side,
            order_type: "limit",
            count,
            yes_price,
            no_price,
            client_order_id,
            expiration_ts: None,
            time_in_force: Some("good_till_canceled"),
            post_only: Some(true),
            cancel_order_on_pause: Some(true),
        }
    }
}

// === Order Response Types ===
#[derive(Debug, Clone, Deserialize)]
pub struct KalshiOrderResponse {
    pub order: KalshiOrderDetails,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct KalshiOrderDetails {
    pub order_id: String,
    pub ticker: String,
    pub status: String,
    #[serde(default)]
    pub remaining_count: Option<i64>,
    #[serde(default)]
    pub queue_position: Option<i64>,
    pub action: String,
    pub side: String,
    #[serde(rename = "type")]
    pub order_type: String,
    pub yes_price: Option<i64>,
    pub no_price: Option<i64>,
    pub created_time: Option<String>,
    #[serde(default)]
    pub taker_fill_count: Option<i64>,
    #[serde(default)]
    pub maker_fill_count: Option<i64>,
    #[serde(default)]
    pub place_count: Option<i64>,
    #[serde(default)]
    pub taker_fill_cost: Option<i64>,
    #[serde(default)]
    pub maker_fill_cost: Option<i64>,
    #[serde(default)]
    pub taker_fees: Option<i64>,
    #[serde(default)]
    pub maker_fees: Option<i64>,

    // ─── Kalshi API v2 dollar-string fields ─────────────────
    #[serde(default)]
    pub yes_price_dollars: Option<String>,
    #[serde(default)]
    pub no_price_dollars: Option<String>,
    #[serde(default)]
    pub taker_fill_cost_dollars: Option<String>,
    #[serde(default)]
    pub maker_fill_cost_dollars: Option<String>,
    #[serde(default)]
    pub taker_fees_dollars: Option<String>,
    #[serde(default)]
    pub maker_fees_dollars: Option<String>,
}

impl KalshiOrderDetails {
    /// Convert Kalshi API v2 dollar-string fields to legacy cent integers.
    /// Call this immediately after deserializing an order response.
    pub fn normalize_prices(&mut self) {
        fn dollars_to_cents(s: &str) -> Option<i64> {
            s.parse::<f64>().ok().map(|v| (v * 100.0).round() as i64)
        }
        if self.yes_price.is_none() {
            if let Some(ref s) = self.yes_price_dollars {
                self.yes_price = dollars_to_cents(s);
            }
        }
        if self.no_price.is_none() {
            if let Some(ref s) = self.no_price_dollars {
                self.no_price = dollars_to_cents(s);
            }
        }
        if self.taker_fill_cost.is_none() {
            if let Some(ref s) = self.taker_fill_cost_dollars {
                self.taker_fill_cost = dollars_to_cents(s);
            }
        }
        if self.maker_fill_cost.is_none() {
            if let Some(ref s) = self.maker_fill_cost_dollars {
                self.maker_fill_cost = dollars_to_cents(s);
            }
        }
        if self.taker_fees.is_none() {
            if let Some(ref s) = self.taker_fees_dollars {
                self.taker_fees = dollars_to_cents(s);
            }
        }
        if self.maker_fees.is_none() {
            if let Some(ref s) = self.maker_fees_dollars {
                self.maker_fees = dollars_to_cents(s);
            }
        }
    }

    pub fn filled_count(&self) -> i64 {
        self.taker_fill_count.unwrap_or(0) + self.maker_fill_count.unwrap_or(0)
    }

    /// Total fill cost/revenue in cents (taker + maker).
    /// For BUY orders: how much we paid. For SELL orders: how much we received.
    pub fn total_fill_cost(&self) -> i64 {
        self.taker_fill_cost.unwrap_or(0) + self.maker_fill_cost.unwrap_or(0)
    }

    /// Return the total fees (taker + maker) in cents, as reported by Kalshi.
    /// Returns 0 if the API did not include fee fields.
    pub fn total_fees_cents(&self) -> i64 {
        self.taker_fees.unwrap_or(0) + self.maker_fees.unwrap_or(0)
    }
}

// === Kalshi Config ===
#[derive(Clone)]
pub struct KalshiConfig {
    pub api_key_id: String,
    pub private_key: RsaPrivateKey,
}

impl KalshiConfig {
    pub fn from_env() -> Result<Self> {
        dotenvy::dotenv().ok();
        let api_key_id = std::env::var("KALSHI_API_KEY_ID").context("KALSHI_API_KEY_ID not set")?;
        let key_path = std::env::var("KALSHI_PRIVATE_KEY_PATH")
            .or_else(|_| std::env::var("KALSHI_PRIVATE_KEY_FILE"))
            .unwrap_or_else(|_| "kalshi_private_key.txt".to_string());
        let private_key_pem = std::fs::read_to_string(&key_path)
            .with_context(|| format!("Failed to read private key from {}", key_path))?
            .trim()
            .to_owned();
        let private_key = RsaPrivateKey::from_pkcs1_pem(&private_key_pem)
            .context("Failed to parse private key PEM")?;
        Ok(Self { api_key_id, private_key })
    }

    pub fn sign(&self, message: &str) -> Result<String> {
        debug!("[KALSHI-DEBUG] Signing message: {}", message);
        let signing_key = SigningKey::<Sha256>::new(self.private_key.clone());
        let signature = signing_key.sign_with_rng(&mut rand::thread_rng(), message.as_bytes());
        let sig_b64 = BASE64.encode(signature.to_bytes());
        debug!("[KALSHI-DEBUG] Signature (first 50 chars): {}...", &sig_b64[..50.min(sig_b64.len())]);
        Ok(sig_b64)
    }
}

// === Kalshi REST API Client ===
pub struct KalshiApiClient {
    http: reqwest::Client,
    pub config: KalshiConfig,
    pub circuit: Arc<CircuitBreaker>,
}

impl KalshiApiClient {
    pub fn new(config: KalshiConfig, circuit: Arc<CircuitBreaker>) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("Failed to build HTTP client"),
            config,
            circuit,
        }
    }

    #[inline]
    fn next_order_id() -> ArrayString<24> {
        let counter = ORDER_COUNTER.fetch_add(1, Ordering::Relaxed);
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let mut buf = ArrayString::<24>::new();
        let _ = write!(&mut buf, "a{}{}", ts, counter);
        buf
    }

    /// Look up a single market by ticker. Returns settlement result for closed/settled markets.
    /// Kalshi API: GET /trade-api/v2/markets/{ticker}
    pub async fn get_market(&self, ticker: &str) -> Result<KalshiMarket> {
        let path = format!("/markets/{}", ticker);
        let resp: KalshiSingleMarketResponse = self.get(&path).await?;
        let mut market = resp.market;
        market.normalize_prices();
        Ok(market)
    }

    pub async fn fetch_all_open_markets(&self) -> Result<Vec<KalshiMarket>> {
        let mut markets = Vec::new();
        let mut cursor: Option<String> = None;
        let mut retries = 0;
        let mut page = 0u32;
        const MAX_RETRIES: u32 = 5;
        const MAX_PAGES: u32 = 50;
        let target_markets: usize = std::env::var("TARGET_MARKETS")
            .ok().and_then(|v| v.parse().ok()).unwrap_or(25_000);

        loop {
            page += 1;
            // mve_filter=exclude removes all multivariate combo markets server-side
            let mut url = format!("{}/markets?status=open&limit=1000&mve_filter=exclude", KALSHI_API_BASE);
            if let Some(ref c) = cursor {
                url.push_str(&format!("&cursor={}", c));
            }

            let resp = self.http.get(&url)
                .header("KALSHI-ACCESS-KEY", &self.config.api_key_id)
                .send()
                .await?;

            let status = resp.status();
            if !status.is_success() {
                if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    retries += 1;
                    if retries > MAX_RETRIES {
                        anyhow::bail!("Kalshi API rate limited after {} retries", MAX_RETRIES);
                    }
                    let backoff_ms = 2000 * (1 << retries);
                    debug!("[KALSHI] Rate limited, backing off {}ms (retry {}/{})", backoff_ms, retries, MAX_RETRIES);
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    continue;
                }
                let body = resp.text().await.unwrap_or_default();
                anyhow::bail!("Kalshi API error {}: {}", status, body);
            }

            let data: KalshiMarketsResponse = resp.json().await?;
            if data.markets.is_empty() {
                break;
            }

            markets.extend(data.markets);
            cursor = if data.cursor.is_empty() { None } else { Some(data.cursor) };

            debug!("[KALSHI] Page {}: {} markets so far", page, markets.len());

            if cursor.is_none() {
                break;
            }
            if markets.len() >= target_markets {
                info!("[KALSHI] Reached target ({} markets after {} pages)",
                    markets.len(), page);
                break;
            }
            if page >= MAX_PAGES {
                info!("[KALSHI] Reached page cap ({} pages, {} markets)",
                    MAX_PAGES, markets.len());
                break;
            }
            // Respect Kalshi rate limit (20 req/sec)
            tokio::time::sleep(Duration::from_millis(KALSHI_API_DELAY_MS)).await;
        }

        info!("[KALSHI] Fetched {} bulk markets across {} pages", markets.len(), page);

        // ── Targeted fetch: ensure we never miss key series ──────────────
        // The bulk fetch caps at TARGET_MARKETS (25K default). When Kalshi has >25K
        // open markets (mostly sports/esports), our tradeable crypto/finance/weather
        // daily events can fall outside the first 25K. Fix: make targeted fetches
        // for the specific series tickers we trade, then merge/deduplicate.
        let priority_series: Vec<String> = std::env::var("PRIORITY_SERIES")
            .unwrap_or_else(|_| "KXBTCD,KXETHD,KXSOLD,KXBTC,KXETH,KXSOL,KXHIGHNY,KXHIGHCHI,KXHIGHLAX,KXHIGHMIA,KXLOWTCHI,KXLOWTLAX,KXLOWTMIA,KXINXU,KXNYCSNOWM,KXGOLDD,KXSILVERD,KXCOPPERD,KXWTI,KXBRENTD,KXNATGASD,KXEURUSD,KXUSDJPY".to_string())
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        if !priority_series.is_empty() {
            let existing_tickers: std::collections::HashSet<String> =
                markets.iter().map(|m| m.ticker.clone()).collect();
            let mut supplemental = 0usize;
            let mut series_fetched = 0usize;

            for series in &priority_series {
                // Single page of 200 per series is enough for daily events (~30-60 markets each)
                let url = format!(
                    "{}/markets?status=open&limit=200&series_ticker={}&mve_filter=exclude",
                    KALSHI_API_BASE, series
                );
                match self.http.get(&url)
                    .header("KALSHI-ACCESS-KEY", &self.config.api_key_id)
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {
                        if let Ok(data) = resp.json::<KalshiMarketsResponse>().await {
                            series_fetched += 1;
                            for m in data.markets {
                                if !existing_tickers.contains(&m.ticker) {
                                    supplemental += 1;
                                    markets.push(m);
                                }
                            }
                        }
                    }
                    Ok(resp) => {
                        debug!("[KALSHI] Priority series {} fetch failed: {}", series, resp.status());
                    }
                    Err(e) => {
                        debug!("[KALSHI] Priority series {} fetch error: {}", series, e);
                    }
                }
                tokio::time::sleep(Duration::from_millis(KALSHI_API_DELAY_MS)).await;
            }

            if supplemental > 0 {
                info!("[KALSHI] Priority series: fetched {} series, added {} new markets (total now {})",
                    series_fetched, supplemental, markets.len());
            }
        }

        info!("[KALSHI] Final market count: {}", markets.len());
        if !markets.is_empty() {
            info!("[KALSHI] Sample tickers: {:?}", markets.iter().take(5).map(|m| &m.ticker).collect::<Vec<_>>());
        }

        // ── Normalize: convert new dollar-string fields → legacy cents ──
        for m in &mut markets {
            m.normalize_prices();
        }

        Ok(markets)
    }

    async fn post<T: serde::de::DeserializeOwned, B: Serialize>(&self, path: &str, body: &B) -> Result<T> {
        let url = format!("{}{}", KALSHI_API_BASE, path);
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis() as u64;
        // Kalshi HMAC signing uses path WITHOUT query parameters
        let sign_path = path.split('?').next().unwrap_or(path);
        let full_path = format!("/trade-api/v2{}", sign_path);
        let msg = format!("{}POST{}", timestamp_ms, full_path);
        let signature = self.config.sign(&msg)?;

        let resp = self.http
            .post(&url)
            .header("KALSHI-ACCESS-KEY", &self.config.api_key_id)
            .header("KALSHI-ACCESS-SIGNATURE", &signature)
            .header("KALSHI-ACCESS-TIMESTAMP", timestamp_ms.to_string())
            .header("Content-Type", "application/json")
            .timeout(ORDER_TIMEOUT)
            .json(body)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Kalshi API error {}: {}", status, body);
        }

        let data: T = resp.json().await?;
        Ok(data)
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{}", KALSHI_API_BASE, path);
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis() as u64;
        // Kalshi HMAC signing uses path WITHOUT query parameters
        let sign_path = path.split('?').next().unwrap_or(path);
        let full_path = format!("/trade-api/v2{}", sign_path);
        let msg = format!("{}GET{}", timestamp_ms, full_path);
        let signature = self.config.sign(&msg)?;

        let resp = self.http
            .get(&url)
            .header("KALSHI-ACCESS-KEY", &self.config.api_key_id)
            .header("KALSHI-ACCESS-SIGNATURE", &signature)
            .header("KALSHI-ACCESS-TIMESTAMP", timestamp_ms.to_string())
            .timeout(ORDER_TIMEOUT)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Kalshi API GET error {}: {}", status, body);
        }

        let data: T = resp.json().await?;
        Ok(data)
    }

    async fn delete<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{}", KALSHI_API_BASE, path);
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis() as u64;
        // Kalshi HMAC signing uses path WITHOUT query parameters
        let sign_path = path.split('?').next().unwrap_or(path);
        let full_path = format!("/trade-api/v2{}", sign_path);
        let msg = format!("{}DELETE{}", timestamp_ms, full_path);
        let signature = self.config.sign(&msg)?;

        let resp = self.http
            .delete(&url)
            .header("KALSHI-ACCESS-KEY", &self.config.api_key_id)
            .header("KALSHI-ACCESS-SIGNATURE", &signature)
            .header("KALSHI-ACCESS-TIMESTAMP", timestamp_ms.to_string())
            .timeout(ORDER_TIMEOUT)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("Kalshi API DELETE error {}: {}", status, body);
        }

        let data: T = resp.json().await?;
        Ok(data)
    }

    pub async fn create_order(&self, order: &KalshiOrderRequest<'_>) -> Result<KalshiOrderResponse> {
        if self.circuit.is_halted() {
            anyhow::bail!("Circuit breaker is halted");
        }

        let path = "/portfolio/orders";
        let mut resp: KalshiOrderResponse = self.post(path, order).await?;
        resp.order.normalize_prices();

        // Update circuit breaker position
        let fill = resp.order.filled_count();
        let delta = match order.action {
            "buy" => fill,
            "sell" => -fill,
            _ => 0,
        };
        let yes_delta = if order.side == "yes" { delta } else { 0 };
        let no_delta = if order.side == "no" { delta } else { 0 };

        let _ = self.circuit.try_update_position(&order.ticker, yes_delta, no_delta).await;

        Ok(resp)
    }

    #[allow(dead_code)]
    pub async fn buy_ioc(&self, ticker: &str, side: &str, price_cents: i64, count: i64) -> Result<KalshiOrderResponse> {
        debug_assert!(!ticker.is_empty(), "ticker must not be empty");
        debug_assert!(price_cents >= 1 && price_cents <= 99, "price must be 1-99");
        debug_assert!(count >= 1, "count must be >= 1");

        let side_static: &'static str = if side == "yes" { "yes" } else { "no" };
        let order_id = Self::next_order_id();

        let order = KalshiOrderRequest::ioc_buy(
            Cow::Borrowed(ticker),
            side_static,
            price_cents,
            count,
            Cow::Borrowed(&order_id),
        );

        debug!("[KALSHI] IOC {} {} @{}¢ x{}", side, ticker, price_cents, count);
        let resp = self.create_order(&order).await?;
        debug!("[KALSHI] {} filled={}", resp.order.status, resp.order.filled_count());
        Ok(resp)
    }

    pub async fn sell_ioc(&self, ticker: &str, side: &str, price_cents: i64, count: i64) -> Result<KalshiOrderResponse> {
        debug_assert!(!ticker.is_empty(), "ticker must not be empty");
        debug_assert!(price_cents >= 1 && price_cents <= 99, "price must be 1-99");
        debug_assert!(count >= 1, "count must be >= 1");

        let side_static: &'static str = if side == "yes" { "yes" } else { "no" };
        let order_id = Self::next_order_id();

        let order = KalshiOrderRequest::ioc_sell(
            Cow::Borrowed(ticker),
            side_static,
            price_cents,
            count,
            Cow::Borrowed(&order_id),
        );

        debug!("[KALSHI] SELL {} {} @{}¢ x{}", side, ticker, price_cents, count);
        let resp = self.create_order(&order).await?;
        debug!("[KALSHI] {} filled={}", resp.order.status, resp.order.filled_count());
        Ok(resp)
    }

    // ── Maker Order Methods ─────────────────────────────────────

    /// Place a maker BUY order (GTC + post_only). Returns immediately with a resting order.
    /// The order will be rejected by Kalshi if the price crosses the spread (would fill as taker).
    pub async fn buy_maker(&self, ticker: &str, side: &str, price_cents: i64, count: i64) -> Result<KalshiOrderResponse> {
        debug_assert!(!ticker.is_empty(), "ticker must not be empty");
        debug_assert!(price_cents >= 1 && price_cents <= 99, "price must be 1-99");
        debug_assert!(count >= 1, "count must be >= 1");

        let side_static: &'static str = if side == "yes" { "yes" } else { "no" };
        let order_id = Self::next_order_id();

        let order = KalshiOrderRequest::maker_buy(
            Cow::Borrowed(ticker),
            side_static,
            price_cents,
            count,
            Cow::Borrowed(&order_id),
        );

        info!("[KALSHI] MAKER BUY {} {} @{}¢ x{}", side, ticker, price_cents, count);
        let resp = self.create_order(&order).await?;
        info!("[KALSHI] order_id={} status={} remaining={:?} queue_pos={:?}",
            resp.order.order_id, resp.order.status,
            resp.order.remaining_count, resp.order.queue_position);
        Ok(resp)
    }

    /// Place a maker SELL order (GTC + post_only). Returns immediately with a resting order.
    pub async fn sell_maker(&self, ticker: &str, side: &str, price_cents: i64, count: i64) -> Result<KalshiOrderResponse> {
        debug_assert!(!ticker.is_empty(), "ticker must not be empty");
        debug_assert!(count >= 1, "count must be >= 1");
        // Kalshi prices must be 1-99; clamp instead of panicking
        let price_cents = price_cents.clamp(1, 99);

        let side_static: &'static str = if side == "yes" { "yes" } else { "no" };
        let order_id = Self::next_order_id();

        let order = KalshiOrderRequest::maker_sell(
            Cow::Borrowed(ticker),
            side_static,
            price_cents,
            count,
            Cow::Borrowed(&order_id),
        );

        info!("[KALSHI] MAKER SELL {} {} @{}¢ x{}", side, ticker, price_cents, count);
        let resp = self.create_order(&order).await?;
        info!("[KALSHI] order_id={} status={} remaining={:?} queue_pos={:?}",
            resp.order.order_id, resp.order.status,
            resp.order.remaining_count, resp.order.queue_position);
        Ok(resp)
    }

    // ── Order Lifecycle Methods ─────────────────────────────────

    /// Get the current status of an order by ID.
    pub async fn get_order(&self, order_id: &str) -> Result<KalshiOrderResponse> {
        let path = format!("/portfolio/orders/{}", order_id);
        let mut resp: KalshiOrderResponse = self.get(&path).await?;
        resp.order.normalize_prices();
        Ok(resp)
    }

    /// Cancel a resting order. Returns the final order state.
    /// Safe to call on already-filled orders (Kalshi just returns current state).
    pub async fn cancel_order(&self, order_id: &str) -> Result<KalshiOrderResponse> {
        let path = format!("/portfolio/orders/{}", order_id);
        info!("[KALSHI] Canceling order {}", order_id);
        let mut resp: KalshiOrderResponse = self.delete(&path).await?;
        resp.order.normalize_prices();
        info!("[KALSHI] Cancel result: status={} remaining={:?} filled={}",
            resp.order.status, resp.order.remaining_count, resp.order.filled_count());
        Ok(resp)
    }

    /// Amend a resting order's price and/or count. This is an atomic cancel-and-replace.
    /// Returns the updated order. Only works on orders with status="resting".
    /// The Kalshi API requires ticker, side, action plus exactly one of
    /// yes_price / no_price / yes_price_dollars / no_price_dollars.
    pub async fn amend_order(
        &self,
        order_id: &str,
        ticker: &str,
        side: &str,
        action: &str,
        new_price_cents: Option<i64>,
        new_count: Option<i64>,
    ) -> Result<KalshiOrderResponse> {
        let path = format!("/portfolio/orders/{}/amend", order_id);

        #[derive(Serialize)]
        struct AmendBody {
            ticker: String,
            side: String,
            action: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            yes_price: Option<i64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            no_price: Option<i64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            count: Option<i64>,
        }

        let (yes_price, no_price) = match (side, new_price_cents) {
            ("yes", Some(p)) => (Some(p), None),
            ("no", Some(p)) => (None, Some(p)),
            _ => (None, None),
        };

        let body = AmendBody {
            ticker: ticker.to_string(),
            side: side.to_string(),
            action: action.to_string(),
            yes_price,
            no_price,
            count: new_count,
        };

        info!("[KALSHI] Amending order {} → side={} yes_price={:?} no_price={:?} count={:?}",
            order_id, side, yes_price, no_price, new_count);
        let mut resp: KalshiOrderResponse = self.post(&path, &body).await?;
        resp.order.normalize_prices();
        info!("[KALSHI] Amend result: status={} remaining={:?}",
            resp.order.status, resp.order.remaining_count);
        Ok(resp)
    }

    /// Get all resting orders, optionally filtered by ticker.
    #[allow(dead_code)]
    pub async fn get_resting_orders(&self, ticker: Option<&str>) -> Result<Vec<KalshiOrderDetails>> {
        let mut path = "/portfolio/orders?status=resting".to_string();
        if let Some(t) = ticker {
            path.push_str(&format!("&ticker={}", t));
        }

        #[derive(Deserialize)]
        struct OrdersListResponse {
            orders: Vec<KalshiOrderDetails>,
            #[allow(dead_code)]
            cursor: Option<String>,
        }

        let mut resp: OrdersListResponse = self.get(&path).await?;
        for order in &mut resp.orders {
            order.normalize_prices();
        }
        Ok(resp.orders)
    }

    /// Get portfolio positions from Kalshi API.
    /// Returns positions with realized_pnl and fees info for reconciliation.
    pub async fn get_portfolio_positions(&self) -> Result<Vec<KalshiPortfolioPosition>> {
        #[derive(Deserialize)]
        struct PortfolioPositionsResponse {
            market_positions: Vec<KalshiPortfolioPosition>,
            #[allow(dead_code)]
            cursor: Option<String>,
        }

        let resp: PortfolioPositionsResponse = self.get("/portfolio/positions?limit=200").await?;
        Ok(resp.market_positions)
    }

    /// Get cash balance from Kalshi (in cents).
    pub async fn get_balance(&self) -> Result<i64> {
        #[derive(Deserialize)]
        struct BalanceResponse {
            #[serde(default)]
            balance: Option<i64>,
        }
        let resp: BalanceResponse = self.get("/portfolio/balance").await?;
        Ok(resp.balance.unwrap_or(0))
    }

    /// Batch cancel multiple orders by ID. Up to 20 per call.
    #[allow(dead_code)]
    pub async fn batch_cancel_orders(&self, order_ids: &[String]) -> Result<Vec<KalshiOrderDetails>> {
        if order_ids.is_empty() {
            return Ok(Vec::new());
        }

        // Kalshi DELETE /portfolio/orders/batched expects order_ids as query params
        // Actually we need to use the batched delete endpoint
        let mut cancelled = Vec::new();
        for chunk in order_ids.chunks(20) {
            for id in chunk {
                match self.cancel_order(id).await {
                    Ok(resp) => cancelled.push(resp.order),
                    Err(e) => warn!("[KALSHI] Failed to cancel order {}: {}", id, e),
                }
            }
        }
        Ok(cancelled)
    }
}

// === Portfolio Position Type (from /portfolio/positions) ===

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct KalshiPortfolioPosition {
    pub ticker: String,

    /// Net contract position as decimal string: positive = YES, negative = NO
    #[serde(default)]
    pub position_fp: Option<String>,

    /// Legacy integer field (Kalshi no longer sends this; kept for compat)
    #[serde(default)]
    pub position: i32,

    #[serde(default)]
    pub realized_pnl_dollars: Option<String>,
    #[serde(default)]
    pub fees_paid_dollars: Option<String>,
    #[serde(default)]
    pub market_exposure_dollars: Option<String>,
    #[serde(default)]
    pub total_traded_dollars: Option<String>,

    // Legacy cent-based fields (kept for compat, always default to 0 now)
    #[serde(default)]
    pub realized_pnl: i64,
    #[serde(default)]
    pub fees_paid: i64,
    #[serde(default)]
    pub market_exposure: Option<i64>,
    #[serde(default)]
    pub total_traded: Option<i64>,
}

impl KalshiPortfolioPosition {
    /// Get net position as i32, preferring position_fp over legacy field.
    pub fn net_position(&self) -> i32 {
        if let Some(ref fp) = self.position_fp {
            fp.parse::<f64>().unwrap_or(0.0) as i32
        } else {
            self.position
        }
    }

    /// Get realized PnL in cents, preferring dollars string over legacy field.
    pub fn realized_pnl_cents(&self) -> i64 {
        if let Some(ref d) = self.realized_pnl_dollars {
            (d.parse::<f64>().unwrap_or(0.0) * 100.0).round() as i64
        } else {
            self.realized_pnl
        }
    }

    /// Get fees paid in cents, preferring dollars string over legacy field.
    pub fn fees_paid_cents(&self) -> i64 {
        if let Some(ref d) = self.fees_paid_dollars {
            (d.parse::<f64>().unwrap_or(0.0) * 100.0).round() as i64
        } else {
            self.fees_paid
        }
    }
}

// === Market Types ===

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KalshiMarket {
    pub ticker: String,
    #[serde(default)]
    pub event_ticker: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub yes_sub_title: String,

    // ── Legacy cent-based fields (populated by normalize_prices) ──
    #[serde(default)]
    pub yes_bid: Option<i64>,
    #[serde(default)]
    pub yes_ask: Option<i64>,
    #[serde(default)]
    pub no_bid: Option<i64>,
    #[serde(default)]
    pub no_ask: Option<i64>,
    #[serde(default)]
    pub last_price: Option<i64>,
    #[serde(default)]
    pub previous_close: Option<i64>,
    #[serde(default)]
    pub volume: Option<u64>,
    #[serde(default)]
    pub volume_24h: Option<u64>,

    // ── New dollar-string fields from Kalshi API v2 (2025) ──
    #[serde(default)]
    pub yes_bid_dollars: Option<String>,
    #[serde(default)]
    pub yes_ask_dollars: Option<String>,
    #[serde(default)]
    pub no_bid_dollars: Option<String>,
    #[serde(default)]
    pub no_ask_dollars: Option<String>,
    #[serde(default)]
    pub last_price_dollars: Option<String>,
    #[serde(default)]
    pub previous_price_dollars: Option<String>,
    #[serde(default)]
    pub volume_fp: Option<String>,
    #[serde(default)]
    pub volume_24h_fp: Option<String>,

    #[serde(default)]
    pub close_time: Option<String>,
    #[serde(default)]
    pub expected_expiration_time: Option<String>,
    #[serde(default)]
    pub price: Option<f64>, // for backward compatibility, not required
    #[serde(default)]
    pub result: Option<String>, // "yes", "no", or empty/null for unsettled
    #[serde(default)]
    pub status: Option<String>, // "active", "closed", "settled", etc.
}

impl KalshiMarket {
    /// Convert new dollar-string fields to legacy cent-based integers.
    /// Call after deserializing from the API so all downstream code works unchanged.
    pub fn normalize_prices(&mut self) {
        // Helper: parse dollar string "0.5500" → cents 55
        fn dollars_to_cents(s: &str) -> Option<i64> {
            s.parse::<f64>().ok().map(|v| (v * 100.0).round() as i64)
        }
        fn dollars_to_vol(s: &str) -> Option<u64> {
            s.parse::<f64>().ok().map(|v| v.round() as u64)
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
        if self.no_bid.is_none() {
            if let Some(ref s) = self.no_bid_dollars {
                self.no_bid = dollars_to_cents(s);
            }
        }
        if self.no_ask.is_none() {
            if let Some(ref s) = self.no_ask_dollars {
                self.no_ask = dollars_to_cents(s);
            }
        }
        if self.previous_close.is_none() {
            if let Some(ref s) = self.previous_price_dollars {
                self.previous_close = dollars_to_cents(s);
            }
        }
        if self.volume.is_none() {
            if let Some(ref s) = self.volume_fp {
                self.volume = dollars_to_vol(s);
            }
        }
        if self.volume_24h.is_none() {
            if let Some(ref s) = self.volume_24h_fp {
                self.volume_24h = dollars_to_vol(s);
            }
        }

        // Diagnostic: warn if no price data is available after normalization
        if self.last_price.is_none() && self.yes_bid.is_none() && self.yes_ask.is_none() {
            tracing::trace!(
                "[API] Market {} has no price data after normalization (status={:?})",
                self.ticker, self.status
            );
        }
    }
}

/// Response wrapper for GET /markets/{ticker} (single market lookup)
#[derive(Debug, Clone, Deserialize)]
pub struct KalshiSingleMarketResponse {
    pub market: KalshiMarket,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KalshiMarketsResponse {
    pub markets: Vec<KalshiMarket>,
    pub cursor: String,
}