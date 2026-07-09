//! predictor.rs
//!
//! Two-stage LLM prediction pipeline for Kalshi markets.
//!
//! Stage 1 ("Research"): Given a market question + news context, predict probability
//!          WITHOUT seeing current market price (avoids anchoring bias).
//! Stage 2 ("Decision"): Given research probability + live market price + risk math,
//!          output a structured trading decision (buy_yes / buy_no / skip).
//!
//! Supports xAI (Grok) and OpenAI-compatible endpoints.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use time::{Date, Duration as TimeDuration, OffsetDateTime};
use tokio::sync::RwLock;
use tracing::{debug, info, trace, warn};

/// Safely truncate a string to at most `max_bytes` without splitting a multi-byte char.
fn safe_truncate(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

// ─── Configuration ───────────────────────────────────────────────

/// Which LLM backend to use
#[derive(Debug, Clone)]
pub enum LlmBackend {
    /// xAI Grok (default)
    Grok { api_key: String, model: String },
}

impl LlmBackend {
    /// Create xAI Grok backend from environment
    pub fn grok_from_env() -> Result<Self> {
        let api_key = std::env::var("XAI_API_KEY").context("XAI_API_KEY not set")?;
        let model = std::env::var("XAI_MODEL").unwrap_or_else(|_| "grok-3-fast".to_string());
        Ok(Self::Grok { api_key, model })
    }

    fn api_url(&self) -> String {
        match self {
            Self::Grok { .. } => "https://api.x.ai/v1/chat/completions".to_string(),
        }
    }

    fn api_key(&self) -> &str {
        match self {
            Self::Grok { api_key, .. } => api_key,
        }
    }

    fn model(&self) -> &str {
        match self {
            Self::Grok { model, .. } => model,
        }
    }
}

// ─── Data Types ──────────────────────────────────────────────────

/// Result of Stage 1: Research-based probability prediction
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResearchPrediction {
    /// Predicted probability (0.0 - 1.0)
    pub probability: f64,
    /// Confidence in the prediction (0.0 - 1.0)
    pub confidence: f64,
    /// Brief reasoning for the prediction
    pub reasoning: String,
}

/// Recommended action from the decision stage
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    BuyYes,
    BuyNo,
    Skip,
}

impl std::fmt::Display for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Action::BuyYes => write!(f, "buy_yes"),
            Action::BuyNo => write!(f, "buy_no"),
            Action::Skip => write!(f, "skip"),
        }
    }
}

/// Result of Stage 2: Trading decision
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradingDecision {
    /// The action to take
    pub action: Action,
    /// Confidence in the decision (0.0 - 1.0)
    pub confidence: f64,
    /// Recommended bet amount in dollars
    pub recommended_amount: f64,
    /// Brief reasoning
    pub reasoning: String,
    /// Research probability used (0.0 - 1.0)
    pub research_probability: f64,
    /// Market price at decision time (0.0 - 1.0)
    pub market_price: f64,
}

// ─── LLM Chat Types ─────────────────────────────────────────────

#[derive(Debug, Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    temperature: f64,
    max_tokens: u32,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    choices: Option<Vec<ChatChoice>>,
    usage: Option<UsageInfo>,
    error: Option<ChatError>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatMessageResp,
}

#[derive(Debug, Deserialize)]
struct ChatMessageResp {
    content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UsageInfo {
    total_tokens: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct ChatError {
    message: String,
}

// ─── Cache ───────────────────────────────────────────────────────

/// Caches research predictions to avoid redundant LLM calls
pub struct PredictionCache {
    /// Cached research predictions: ticker -> (prediction, expiry)
    research_cache: RwLock<HashMap<String, (ResearchPrediction, OffsetDateTime)>>,
    /// Daily API call counter
    pub calls_today: AtomicU32,
    /// Daily token counter
    pub tokens_today: AtomicU32,
    /// Date of last counter reset
    pub last_reset: RwLock<Date>,
    /// Max daily calls
    max_daily_calls: u32,
    /// Max daily tokens
    max_daily_tokens: u32,
    /// Cache TTL in seconds
    cache_ttl_secs: i64,
}

impl PredictionCache {
    pub fn new() -> Self {
        Self {
            research_cache: RwLock::new(HashMap::new()),
            calls_today: AtomicU32::new(0),
            tokens_today: AtomicU32::new(0),
            last_reset: RwLock::new(OffsetDateTime::now_utc().date()),
            max_daily_calls: std::env::var("LLM_MAX_DAILY_CALLS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(500),
            max_daily_tokens: std::env::var("LLM_MAX_DAILY_TOKENS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2_000_000),
            cache_ttl_secs: std::env::var("LLM_CACHE_TTL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1800),
        }
    }

    /// Reset daily counters if new day
    async fn maybe_reset_counters(&self) {
        let today = OffsetDateTime::now_utc().date();
        let mut last_reset = self.last_reset.write().await;
        if *last_reset != today {
            self.calls_today.store(0, Ordering::Relaxed);
            self.tokens_today.store(0, Ordering::Relaxed);
            *last_reset = today;
            info!("[LLM] Daily counters reset for new day");
        }
    }

    /// Check if we are within daily limits
    async fn within_limits(&self) -> bool {
        self.maybe_reset_counters().await;
        let calls = self.calls_today.load(Ordering::Relaxed);
        let tokens = self.tokens_today.load(Ordering::Relaxed);
        if calls >= self.max_daily_calls {
            warn!("[LLM] Daily call limit reached ({}/{})", calls, self.max_daily_calls);
            return false;
        }
        if tokens >= self.max_daily_tokens {
            warn!("[LLM] Daily token limit reached ({}/{})", tokens, self.max_daily_tokens);
            return false;
        }
        true
    }

    /// Record a completed API call
    fn record_call(&self, tokens_used: u32) {
        self.calls_today.fetch_add(1, Ordering::Relaxed);
        self.tokens_today.fetch_add(tokens_used, Ordering::Relaxed);
    }

    /// Get cached research prediction if still valid
    pub async fn get_cached_research(&self, ticker: &str) -> Option<ResearchPrediction> {
        let cache = self.research_cache.read().await;
        if let Some((prediction, expiry)) = cache.get(ticker) {
            if *expiry > OffsetDateTime::now_utc() {
                trace!("[LLM] Cache hit for {}", ticker);
                return Some(prediction.clone());
            }
            trace!("[LLM] Cache expired for {}", ticker);
        }
        None
    }

    /// Store a research prediction in cache
    pub async fn cache_research(&self, ticker: &str, prediction: ResearchPrediction) {
        let expiry = OffsetDateTime::now_utc() + TimeDuration::seconds(self.cache_ttl_secs);
        let mut cache = self.research_cache.write().await;
        cache.insert(ticker.to_string(), (prediction, expiry));
    }
}

// ─── Predictor ───────────────────────────────────────────────────

/// The main predictor that orchestrates the two-stage LLM pipeline
pub struct Predictor {
    backend: LlmBackend,
    http: reqwest::Client,
    pub cache: PredictionCache,
}

impl Predictor {
    pub fn new(backend: LlmBackend) -> Self {
        Self {
            backend,
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()
                .expect("Failed to build HTTP client"),
            cache: PredictionCache::new(),
        }
    }

    /// Check if a market is worth analyzing (filter low-value markets)
    /// Uses 24h volume to avoid stale markets with high historical volume.
    pub fn should_analyze(ticker: &str, question: &str, volume: Option<u64>, volume_24h: Option<u64>) -> bool {
        // Skip niche sports where LLM has zero useful data — pure guessing
        let t_upper = ticker.to_uppercase();
        if t_upper.contains("TABLETENNIS")
            || t_upper.contains("ATPCHALLENGER")
            || t_upper.contains("CRICKET")
            || t_upper.contains("LIVR1")
        {
            return false;
        }

        // Crypto/Finance/Commodity stat-model markets: ALWAYS analyze (stat model is free,
        // and daily events start with 0 volume before any trades are placed).
        if t_upper.contains("BTC") || t_upper.contains("ETH") || t_upper.contains("SOL")
            || t_upper.starts_with("KXINXU") || t_upper.starts_with("KXSPX")
            || t_upper.starts_with("KXNASDAQ")
            // Commodities: stat-model eligible, no volume gate needed
            || t_upper.starts_with("KXNATGAS") || t_upper.starts_with("KXBRENT")
            || t_upper.starts_with("KXGOLD") || t_upper.starts_with("KXSILVER")
            || t_upper.starts_with("KXCOPPER") || t_upper.starts_with("KXWTI")
            || t_upper.starts_with("KXCOPPERD") || t_upper.starts_with("KXSILVER")
            || t_upper.starts_with("KXBRENTD") || t_upper.starts_with("KXNATGASD")
            || t_upper.starts_with("KXGOLDD") || t_upper.starts_with("KXWTID")
        {
            return true;
        }

        // Prefer 24h volume; fall back to total volume only when 24h is unavailable
        let vol = volume_24h.or(volume).unwrap_or(0);
        if vol > 100 {
            return true;
        }
        // Weather markets use a free stat model — always analyze them regardless of volume
        if t_upper.starts_with("KXHIGH") || t_upper.starts_with("KXLOWT")
            || t_upper.starts_with("KXSNOW") || t_upper.starts_with("KXNYCSNOW")
            || t_upper.contains("TEMP") || t_upper.contains("WEATHER")
        {
            return true;
        }

        let q_lower = question.to_lowercase();

        // Weather keyword fallback (question text)
        if q_lower.contains("temperature") || q_lower.contains("highest temp")
            || q_lower.contains("lowest temp") || q_lower.contains("weather")
        {
            return true;
        }

        let keywords = [
            "cpi", "inflation", "fed", "president", "election", "gdp",
            "unemployment", "rate", "bitcoin", "btc", "eth", "sol", "trump",
            "biden", "harris", "war", "recession", "nfl", "nba", "mlb",
        ];
        for kw in &keywords {
            if ticker.contains(&kw.to_uppercase()) || q_lower.contains(kw) {
                return true;
            }
        }
        false
    }

    // ─── Stage 1: Research Prediction ────────────────────────────

    /// Stage 1: Predict probability based on question + context ONLY
    /// (no market price shown to avoid anchoring bias)
    pub async fn research_predict(
        &self,
        ticker: &str,
        question: &str,
        news_context: &str,
        parallel_context: &str,
        simulate_llm: bool,
    ) -> Result<ResearchPrediction> {
        // Check cache first
        if let Some(cached) = self.cache.get_cached_research(ticker).await {
            return Ok(cached);
        }

        // Check daily limits
        if !self.cache.within_limits().await {
            return Ok(ResearchPrediction {
                probability: 0.5,
                confidence: 0.0,
                reasoning: "Daily LLM limit reached".to_string(),
            });
        }

        // Simulated mode: return varied but deterministic values without calling LLM
        // Uses a simple hash of the ticker to generate consistent per-market predictions
        if simulate_llm {
            let hash: u64 = ticker.bytes().enumerate().fold(0u64, |acc, (i, b)| {
                acc.wrapping_add((b as u64).wrapping_mul(31u64.wrapping_pow(i as u32)))
            });
            // Generate probability that deviates from 0.5 (range ~0.2 to ~0.8)
            let offset = ((hash % 60) as f64 - 30.0) / 100.0; // -0.30 to +0.30
            let probability = (0.5 + offset).clamp(0.10, 0.90);
            // Confidence varies between 0.4 and 0.85
            let confidence = 0.4 + ((hash / 7 % 45) as f64) / 100.0;
            let sim = ResearchPrediction {
                probability,
                confidence,
                reasoning: format!(
                    "SIMULATED: prob={:.0}%, conf={:.0}% for {}",
                    probability * 100.0, confidence * 100.0, ticker
                ),
            };
            self.cache.cache_research(ticker, sim.clone()).await;
            info!(
                "[LLM] SIMULATED research for {}: prob={:.1}%, conf={:.0}%",
                ticker, probability * 100.0, confidence * 100.0
            );
            return Ok(sim);
        }

        // Build context section
        let mut context_section = String::new();
        if !news_context.is_empty() {
            context_section.push_str(&format!(
                "\n\nRECENT NEWS:\n{}",
                &news_context[..news_context.len().min(2000)]
            ));
        }
        if !parallel_context.is_empty() {
            context_section.push_str(&format!(
                "\n\nRELATED MARKETS:\n{}",
                &parallel_context[..parallel_context.len().min(1500)]
            ));
        }

        let system_prompt = "You are an expert prediction market analyst with deep knowledge of current events, \
            politics, economics, sports, cryptocurrency, and financial markets.\n\n\
            TASK: Estimate the TRUE probability of the event occurring based on fundamentals and your knowledge.\n\n\
            CRITICAL RULES:\n\
            1. Form your OWN independent estimate. Do NOT simply echo any market price or implied probability.\n\
            2. Think from first principles: base rates, recent trends, fundamentals, expert consensus.\n\
            3. Be DECISIVE — avoid clustering around 50%. Take a clear position when evidence supports it.\n\
            4. Be calibrated: when you say 70%, events should resolve YES about 70% of the time.\n\
            5. For crypto/finance: USE the current price data provided. \
               If the question asks 'Will X be above $Y?' and X currently trades at $Z, \
               then if Z < Y the probability should be BELOW 50% (the farther below, the lower). \
               If Z > Y the probability should be ABOVE 50%.\n\
            6. MONOTONICITY: For threshold questions about the same asset, the probability of being \
               above a HIGHER price must ALWAYS be LOWER than the probability of being above a LOWER price. \
               Example: if BTC is at $70K → P(BTC>$69K) ≈ 60-70%, P(BTC>$72K) ≈ 25-35%, P(BTC>$77K) ≈ 5-10%.\n\
            7. For politics/events: consider historical precedent, polling data, current dynamics.\n\
            8. For sports: consider team/player records, matchups, injuries, recent performance.\n\n\
            You are predicting probability that the answer is YES (0.0 = definitely NO, 1.0 = definitely YES).\n\
            Keep your reasoning to 1-2 sentences maximum.\n\
            Respond with ONLY a JSON object, no other text.";

        let today = OffsetDateTime::now_utc().date();
        let user_prompt = format!(
            "Today's date: {}\n\n\
             Predict the probability that the answer is YES:\n\n\
             QUESTION: {}\n\
             {}\n\n\
             Analyze step by step:\n\
             1. What exactly is being asked?\n\
             2. What are the key factors and current state of affairs?\n\
             3. What is the base rate or prior probability?\n\
             4. What recent developments shift the probability?\n\n\
             Respond with ONLY this JSON:\n\
             {{\"probability\": 0.XX, \"confidence\": 0.XX, \"reasoning\": \"your analysis\"}}",
            today, question, context_section
        );

        let response = self.call_llm(system_prompt, &user_prompt, 0.3, 500).await?;
        let prediction = self.parse_research_response(&response, ticker)?;

        self.cache.cache_research(ticker, prediction.clone()).await;

        info!(
            "[LLM] Research for {}: prob={:.2}, conf={:.2}, reason={}",
            ticker,
            prediction.probability,
            prediction.confidence,
            safe_truncate(&prediction.reasoning, 100)
        );

        Ok(prediction)
    }

    // ─── Stage 2: Math-Based Decision ──────────────────────────────

    /// Pure mathematical decision (no LLM call — uses Kelly criterion)
    pub fn math_decision(
        &self,
        research: &ResearchPrediction,
        market_price: f64,
        bankroll: f64,
        max_bet: f64,
    ) -> TradingDecision {
        let p = research.probability;
        let y = market_price;
        let edge = p - y;

        let action = if edge > 0.05 && research.confidence >= 0.5 {
            Action::BuyYes
        } else if edge < -0.05 && research.confidence >= 0.5 {
            Action::BuyNo
        } else {
            Action::Skip
        };

        // Kelly sizing (half-Kelly for safety)
        let kelly_fraction = if action == Action::Skip {
            0.0
        } else {
            let abs_edge = edge.abs();
            let odds = if action == Action::BuyYes {
                if y > 0.0 && y < 1.0 { (1.0 - y) / y } else { 0.0 }
            } else {
                if y > 0.0 && y < 1.0 { y / (1.0 - y) } else { 0.0 }
            };
            if odds > 0.0 {
                let f = abs_edge / (1.0 / (1.0 + odds));
                (f * 0.5).clamp(0.0, 0.25)
            } else {
                0.0
            }
        };

        let amount = (kelly_fraction * bankroll).min(max_bet).max(0.0);

        let reasoning = if action == Action::Skip {
            format!(
                "Edge {:.1}% below threshold or confidence {:.0}% too low",
                edge.abs() * 100.0,
                research.confidence * 100.0
            )
        } else {
            format!(
                "{:.1}% edge (research={:.0}% vs market={:.0}%), Kelly={:.1}%",
                edge.abs() * 100.0,
                p * 100.0,
                y * 100.0,
                kelly_fraction * 100.0
            )
        };

        TradingDecision {
            action,
            confidence: research.confidence,
            recommended_amount: (amount * 100.0).round() / 100.0,
            reasoning,
            research_probability: p,
            market_price: y,
        }
    }

    // ─── LLM Call ────────────────────────────────────────────────

    /// Make a chat completion call to the LLM
    async fn call_llm(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        temperature: f64,
        max_tokens: u32,
    ) -> Result<String> {
        let request = ChatRequest {
            model: self.backend.model().to_string(),
            messages: vec![
                ChatMessage {
                    role: "system".to_string(),
                    content: system_prompt.to_string(),
                },
                ChatMessage {
                    role: "user".to_string(),
                    content: user_prompt.to_string(),
                },
            ],
            temperature,
            max_tokens,
        };

        debug!(
            "[LLM] Calling {} (model={})",
            self.backend.api_url(),
            self.backend.model()
        );

        const MAX_RETRIES: u32 = 3;
        let mut retries = 0u32;
        let resp = loop {
            let r = self
                .http
                .post(&self.backend.api_url())
                .bearer_auth(self.backend.api_key())
                .json(&request)
                .send()
                .await
                .context("LLM API request failed")?;

            if r.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                retries += 1;
                if retries > MAX_RETRIES {
                    anyhow::bail!("LLM API rate limited (429) after {} retries", MAX_RETRIES);
                }
                let backoff_secs = 2u64.pow(retries); // 2, 4, 8 seconds
                warn!("[LLM] Rate limited (429), backing off {}s (retry {}/{})", backoff_secs, retries, MAX_RETRIES);
                tokio::time::sleep(tokio::time::Duration::from_secs(backoff_secs)).await;
                continue;
            }
            break r;
        };

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("LLM API error {}: {}", status, body);
        }

        let chat_resp: ChatResponse = resp.json().await.context("Failed to parse LLM response")?;

        if let Some(err) = chat_resp.error {
            anyhow::bail!("LLM API error: {}", err.message);
        }

        if let Some(usage) = &chat_resp.usage {
            self.cache.record_call(usage.total_tokens.unwrap_or(0));
        } else {
            self.cache.record_call(0);
        }

        let content = chat_resp
            .choices
            .and_then(|c| c.into_iter().next())
            .and_then(|c| c.message.content)
            .unwrap_or_default();

        if content.is_empty() {
            anyhow::bail!("LLM returned empty response");
        }

        Ok(content)
    }

    // ─── Response Parsing ────────────────────────────────────────

    pub fn parse_research_response(
        &self,
        response: &str,
        ticker: &str,
    ) -> Result<ResearchPrediction> {
        let json_str = extract_json_object(response);

        match serde_json::from_str::<serde_json::Value>(&json_str) {
            Ok(v) => {
                let probability = v["probability"]
                    .as_f64()
                    .unwrap_or(0.5)
                    .clamp(0.01, 0.99);
                let confidence = v["confidence"].as_f64().unwrap_or(0.3).clamp(0.0, 1.0);
                let reasoning = v["reasoning"]
                    .as_str()
                    .unwrap_or("No reasoning provided")
                    .to_string();

                Ok(ResearchPrediction {
                    probability,
                    confidence,
                    reasoning,
                })
            }
            Err(e) => {
                warn!(
                    "[LLM] Failed to parse research JSON for {}: {}. Raw: {}",
                    ticker,
                    e,
                    &response[..response.len().min(200)]
                );
                let prob = extract_probability_from_text(response);
                Ok(ResearchPrediction {
                    probability: prob,
                    confidence: 0.2,
                    reasoning: format!(
                        "Parsed from text (fallback): {}",
                        &response[..response.len().min(100)]
                    ),
                })
            }
        }
    }
    /// Public wrapper for LLM calls (used by dual-prompt consensus).
    /// Counts toward daily limits but does NOT cache.
    pub async fn call_llm_raw(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        temperature: f64,
        max_tokens: u32,
    ) -> Result<String> {
        if !self.cache.within_limits().await {
            anyhow::bail!("Daily LLM limit reached");
        }
        self.call_llm(system_prompt, user_prompt, temperature, max_tokens).await
    }
}

// ─── Utility Functions ───────────────────────────────────────────

/// Extract a JSON object from text that may contain markdown code fences
fn extract_json_object(text: &str) -> String {
    let trimmed = text.trim();

    if let Some(start) = trimmed.find("```json") {
        let after = &trimmed[start + 7..];
        if let Some(end) = after.find("```") {
            return after[..end].trim().to_string();
        }
    }
    if let Some(start) = trimmed.find("```") {
        let after = &trimmed[start + 3..];
        if let Some(end) = after.find("```") {
            let inner = after[..end].trim();
            if inner.starts_with('{') {
                return inner.to_string();
            }
        }
    }

    if let Some(start) = trimmed.find('{') {
        if let Some(end) = trimmed.rfind('}') {
            if end > start {
                return trimmed[start..=end].to_string();
            }
        }
    }

    trimmed.to_string()
}

/// Fallback: try to extract a probability value from free text
fn extract_probability_from_text(text: &str) -> f64 {
    if let Some(p) = regex_lite_find_percent(text) {
        return (p / 100.0).clamp(0.01, 0.99);
    }
    if let Some(p) = regex_lite_find_decimal(text) {
        if p > 0.0 && p < 1.0 {
            return p;
        }
    }
    0.5
}

fn regex_lite_find_percent(text: &str) -> Option<f64> {
    for (i, _) in text.match_indices('%') {
        if i == 0 { continue; }
        let before = &text[..i];
        let num_start = before
            .rfind(|c: char| !c.is_ascii_digit() && c != '.')
            .map(|p| p + 1)
            .unwrap_or(0);
        let num_str = &before[num_start..];
        if let Ok(val) = num_str.parse::<f64>() {
            if val >= 0.0 && val <= 100.0 {
                return Some(val);
            }
        }
    }
    None
}

fn regex_lite_find_decimal(text: &str) -> Option<f64> {
    let lower = text.to_lowercase();
    for keyword in &["probability", "prob", "likelihood", "chance"] {
        if let Some(idx) = lower.find(keyword) {
            let after = &text[idx..text.len().min(idx + 60)];
            for word in after.split_whitespace() {
                let cleaned = word.trim_matches(|c: char| !c.is_ascii_digit() && c != '.');
                if let Ok(val) = cleaned.parse::<f64>() {
                    if val > 0.0 && val < 1.0 {
                        return Some(val);
                    }
                }
            }
        }
    }
    None
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_json_from_markdown() {
        let input = "Here is:\n```json\n{\"probability\": 0.72, \"confidence\": 0.8, \"reasoning\": \"test\"}\n```\n";
        let json = extract_json_object(input);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["probability"].as_f64().unwrap(), 0.72);
    }

    #[test]
    fn test_extract_json_raw() {
        let input = "{\"probability\": 0.65, \"confidence\": 0.7, \"reasoning\": \"raw json\"}";
        let json = extract_json_object(input);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["probability"].as_f64().unwrap(), 0.65);
    }

    #[test]
    fn test_percent_extraction() {
        assert_eq!(regex_lite_find_percent("about 75% likely"), Some(75.0));
        assert_eq!(regex_lite_find_percent("12.5% chance"), Some(12.5));
        assert_eq!(regex_lite_find_percent("no percent here"), None);
    }

    #[test]
    fn test_math_decision_buy_yes() {
        let predictor = Predictor::new(LlmBackend::Grok {
            api_key: "test".into(),
            model: "test".into(),
        });
        let research = ResearchPrediction {
            probability: 0.8,
            confidence: 0.85,
            reasoning: "test".into(),
        };
        let decision = predictor.math_decision(&research, 0.5, 1000.0, 50.0);
        assert_eq!(decision.action, Action::BuyYes);
        assert!(decision.recommended_amount > 0.0);
    }

    #[test]
    fn test_math_decision_skip_small_edge() {
        let predictor = Predictor::new(LlmBackend::Grok {
            api_key: "test".into(),
            model: "test".into(),
        });
        let research = ResearchPrediction {
            probability: 0.52,
            confidence: 0.85,
            reasoning: "test".into(),
        };
        let decision = predictor.math_decision(&research, 0.5, 1000.0, 50.0);
        assert_eq!(decision.action, Action::Skip);
    }
}
