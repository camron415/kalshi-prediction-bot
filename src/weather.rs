//! weather.rs — Weather data fetcher and temperature probability engine.
//!
//! Provides a pure-statistical edge for Kalshi daily high/low temperature
//! markets (KXHIGHNY, KXHIGHLAX, KXHIGHCHI, KXHIGHTSEA, etc.).
//!
//! ## Strategy
//! 1. Fetch ensemble forecasts from **Open-Meteo** (30 model runs, free, no key)
//!    and hourly forecasts from **NWS API** (NOAA, free, no key).
//! 2. Build a probability distribution over each Kalshi temperature bracket.
//! 3. Compare model probabilities to market prices → trade when edge > threshold.
//!
//! ## Edge sources
//! - **Multi-model ensembling**: HRRR (3km), GFS (25km), ECMWF blend → reduces
//!   single-model bias.
//! - **Time-of-day advantage**: morning model runs update before Kalshi adjusts.
//! - **Ensemble spread → confidence**: tight spread = high confidence on bracket.
//! - **No LLM cost**: pure numerical computation.

use serde::Deserialize;
use std::collections::HashMap;
use std::time::Instant;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

// ═══════════════════════════════════════════════════════════════════
// PUBLIC TYPES
// ═══════════════════════════════════════════════════════════════════

/// A weather forecast result for a specific city
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct WeatherForecast {
    /// City identifier (e.g. "NYC", "LAX", "CHI", "SEA")
    pub city: String,
    /// Forecasted daily high from deterministic model (°F)
    pub forecast_high_f: f64,
    /// Forecasted daily low from deterministic model (°F)
    pub forecast_low_f: f64,
    /// Ensemble member highs (°F) — 30-50 values from ensemble models
    pub ensemble_highs: Vec<f64>,
    /// Ensemble member lows (°F) — 30-50 values from ensemble models
    pub ensemble_lows: Vec<f64>,
    /// NWS forecast high (°F, if available)
    pub nws_high: Option<f64>,
    /// NWS forecast low (°F, if available)  
    pub nws_low: Option<f64>,
    /// Standard deviation of ensemble highs (°F)
    pub ensemble_std: f64,
    /// When this forecast was fetched
    pub fetched_at: Instant,
    /// When this forecast was fetched (RFC3339 UTC for serialization)
    pub fetched_at_utc: String,
    /// Source description
    pub source: String,
}

/// Probability result for a single temperature bracket
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct BracketProbability {
    /// Lower bound of bracket (°F), inclusive
    pub low: f64,
    /// Upper bound of bracket (°F), exclusive
    pub high: f64,
    /// Our model's probability estimate (0.0–1.0)
    pub probability: f64,
    /// Confidence in our estimate (0.0–1.0)
    pub confidence: f64,
    /// How this bracket was described on Kalshi (for matching)
    pub label: String,
}

/// Result of analyzing a weather market
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct WeatherAnalysis {
    /// City ticker (e.g. "KXHIGHNY")
    pub series_ticker: String,
    /// City name
    pub city: String,
    /// Forecast data
    pub forecast: WeatherForecast,
    /// Probability for each bracket
    pub brackets: Vec<BracketProbability>,
    /// Best bracket to trade (highest edge)
    pub best_bracket_idx: Option<usize>,
    /// Edge on best bracket (our_prob - market_price)
    pub best_edge: f64,
    /// Our model confidence
    pub confidence: f64,
}

// ═══════════════════════════════════════════════════════════════════
// METAR LIVE OBSERVATIONS (Alpha 11)
// ═══════════════════════════════════════════════════════════════════

/// A parsed METAR observation from the Aviation Weather API
#[derive(Debug, Clone)]
pub struct MetarObservation {
    /// ICAO station identifier (e.g. "KNYC", "KLGA")
    pub station_id: String,
    /// Current temperature in °F
    pub temp_f: f64,
    /// 6-hour running max temperature in °F (from synoptic reports, if available)
    pub max_t_f: Option<f64>,
    /// 6-hour running min temperature in °F (if available)
    pub min_t_f: Option<f64>,
    /// Observation time (raw string from METAR)
    pub obs_time: String,
    /// Whether this is a primary (settlement) station
    pub is_primary: bool,
}

/// METAR station mapping: primary (settlement source) + corroborating stations
pub struct MetarStations {
    pub primary: &'static str,
    pub corroborating: &'static [&'static str],
}

/// Get METAR station mapping for a city code
pub fn metar_stations(city_code: &str) -> Option<MetarStations> {
    match city_code {
        "NYC" => Some(MetarStations {
            primary: "KNYC",       // Central Park — Kalshi settlement source
            corroborating: &["KLGA", "KJFK"],  // LaGuardia, JFK — nearby airports
        }),
        "CHI" => Some(MetarStations {
            primary: "KORD",       // O'Hare — main airport
            corroborating: &["KMDW"],  // Midway
        }),
        "LAX" => Some(MetarStations {
            primary: "KLAX",       // LAX airport
            corroborating: &["KSMO"],  // Santa Monica
        }),
        "SEA" => Some(MetarStations {
            primary: "KSEA",       // SeaTac
            corroborating: &["KBFI"],  // Boeing Field
        }),
        "MIA" => Some(MetarStations {
            primary: "KMIA",       // Miami Intl
            corroborating: &["KFLL"],  // Fort Lauderdale
        }),
        "DEN" => Some(MetarStations {
            primary: "KDEN",       // Denver Intl
            corroborating: &["KAPA"],  // Centennial
        }),
        "BOS" => Some(MetarStations {
            primary: "KBOS",       // Logan Intl
            corroborating: &["KBED"],  // Hanscom Field
        }),
        "ATL" => Some(MetarStations {
            primary: "KATL",       // Hartsfield-Jackson
            corroborating: &["KPDK"],  // DeKalb-Peachtree
        }),
        "DAL" => Some(MetarStations {
            primary: "KDFW",       // DFW Intl
            corroborating: &["KDAL"],  // Dallas Love Field
        }),
        "OKC" => Some(MetarStations {
            primary: "KOKC",       // Will Rogers World
            corroborating: &["KTIK"],  // Tinker AFB
        }),
        "PHL" => Some(MetarStations {
            primary: "KPHL",       // Philadelphia Intl
            corroborating: &["KPNE"],  // North Philadelphia
        }),
        "AUS" => Some(MetarStations {
            primary: "KAUS",       // Austin-Bergstrom
            corroborating: &["KATT"],  // Camp Mabry
        }),
        "HOU" => Some(MetarStations {
            primary: "KIAH",       // George Bush Intercontinental
            corroborating: &["KHOU"],  // Hobby
        }),
        _ => None,
    }
}

/// Raw METAR JSON response from Aviation Weather API
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct MetarApiEntry {
    #[serde(rename = "icaoId", default)]
    icao_id: String,
    #[serde(default)]
    temp: Option<f64>,     // °C
    #[serde(rename = "maxT", default)]
    max_t: Option<f64>,    // °C (6-hour running max)
    #[serde(rename = "minT", default)]
    min_t: Option<f64>,    // °C (6-hour running min)
    #[serde(rename = "reportTime", default)]
    report_time: String,
    #[serde(rename = "obsTime", default)]
    obs_time: Option<i64>,
}

fn c_to_f(c: f64) -> f64 {
    c * 9.0 / 5.0 + 32.0
}

// ═══════════════════════════════════════════════════════════════════
// CITY CONFIGURATIONS
// ═══════════════════════════════════════════════════════════════════

/// Configuration for a tracked weather city
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CityConfig {
    /// City code used in log messages (e.g. "NYC")
    pub code: &'static str,
    /// Kalshi series ticker prefix (e.g. "KXHIGHNY")
    pub kalshi_ticker: &'static str,
    /// Latitude for API calls
    pub lat: f64,
    /// Longitude for API calls
    pub lon: f64,
    /// NWS gridpoint (office, grid_x, grid_y) — pre-resolved for speed
    pub nws_grid: (&'static str, u32, u32),
    /// IANA timezone  
    pub timezone: &'static str,
    /// Is this a "highest temp" market (true) or "lowest temp" (false)?
    pub is_high: bool,
}

/// All cities we track for weather markets
pub fn tracked_cities() -> Vec<CityConfig> {
    vec![
        CityConfig {
            code: "NYC",
            kalshi_ticker: "KXHIGHNY",
            lat: 40.7128,
            lon: -74.0060,
            nws_grid: ("OKX", 33, 37),  // Central Park area
            timezone: "America/New_York",
            is_high: true,
        },
        CityConfig {
            code: "LAX",
            kalshi_ticker: "KXHIGHLAX",
            lat: 34.0522,
            lon: -118.2437,
            nws_grid: ("LOX", 154, 44),  // Downtown LA
            timezone: "America/Los_Angeles",
            is_high: true,
        },
        CityConfig {
            code: "CHI",
            kalshi_ticker: "KXHIGHCHI",
            lat: 41.8781,
            lon: -87.6298,
            nws_grid: ("LOT", 75, 72),  // O'Hare area
            timezone: "America/Chicago",
            is_high: true,
        },
        CityConfig {
            code: "SEA",
            kalshi_ticker: "KXHIGHTSEA",
            lat: 47.6062,
            lon: -122.3321,
            nws_grid: ("SEW", 124, 67),  // Seattle-Tacoma
            timezone: "America/Los_Angeles",
            is_high: true,
        },
        CityConfig {
            code: "MIA",
            kalshi_ticker: "KXHIGHMIA",
            lat: 25.7617,
            lon: -80.1918,
            nws_grid: ("MFL", 75, 51),
            timezone: "America/New_York",
            is_high: true,
        },
        CityConfig {
            code: "DEN",
            kalshi_ticker: "KXHIGHDEN",
            lat: 39.7392,
            lon: -104.9903,
            nws_grid: ("BOU", 62, 60),
            timezone: "America/Denver",
            is_high: true,
        },
        // ── New cities (Mar 2026) — matching Kalshi's expanded market set ──
        CityConfig {
            code: "BOS",
            kalshi_ticker: "KXHIGHTBOS",
            lat: 42.3601,
            lon: -71.0589,
            nws_grid: ("BOX", 71, 90),  // Boston/Logan
            timezone: "America/New_York",
            is_high: true,
        },
        CityConfig {
            code: "ATL",
            kalshi_ticker: "KXHIGHTATL",
            lat: 33.7490,
            lon: -84.3880,
            nws_grid: ("FFC", 50, 88),  // Hartsfield-Jackson
            timezone: "America/New_York",
            is_high: true,
        },
        CityConfig {
            code: "DAL",
            kalshi_ticker: "KXHIGHTDAL",
            lat: 32.7767,
            lon: -96.7970,
            nws_grid: ("FWD", 80, 108),  // DFW area
            timezone: "America/Chicago",
            is_high: true,
        },
        CityConfig {
            code: "OKC",
            kalshi_ticker: "KXHIGHTOKC",
            lat: 35.4676,
            lon: -97.5164,
            nws_grid: ("OUN", 41, 37),  // Will Rogers World
            timezone: "America/Chicago",
            is_high: true,
        },
        CityConfig {
            code: "PHL",
            kalshi_ticker: "KXHIGHPHIL",
            lat: 39.9526,
            lon: -75.1652,
            nws_grid: ("PHI", 57, 97),  // Philadelphia Intl
            timezone: "America/New_York",
            is_high: true,
        },
        CityConfig {
            code: "AUS",
            kalshi_ticker: "KXHIGHAUS",
            lat: 30.2672,
            lon: -97.7431,
            nws_grid: ("EWX", 156, 91),  // Austin-Bergstrom
            timezone: "America/Chicago",
            is_high: true,
        },
        CityConfig {
            code: "HOU",
            kalshi_ticker: "KXHIGHTHOU",
            lat: 29.7604,
            lon: -95.3698,
            nws_grid: ("HGX", 65, 97),  // Houston Hobby
            timezone: "America/Chicago",
            is_high: true,
        },
        // ═══ LOW temperature markets ═══
        CityConfig {
            code: "NYC_LOW",
            kalshi_ticker: "KXLOWTNY",
            lat: 40.7128,
            lon: -74.0060,
            nws_grid: ("OKX", 33, 37),
            timezone: "America/New_York",
            is_high: false,
        },
        CityConfig {
            code: "LAX_LOW",
            kalshi_ticker: "KXLOWTLAX",
            lat: 34.0522,
            lon: -118.2437,
            nws_grid: ("LOX", 154, 44),
            timezone: "America/Los_Angeles",
            is_high: false,
        },
        CityConfig {
            code: "CHI_LOW",
            kalshi_ticker: "KXLOWTCHI",
            lat: 41.8781,
            lon: -87.6298,
            nws_grid: ("LOT", 75, 72),
            timezone: "America/Chicago",
            is_high: false,
        },
        CityConfig {
            code: "SEA_LOW",
            kalshi_ticker: "KXLOWTTSEA",
            lat: 47.6062,
            lon: -122.3321,
            nws_grid: ("SEW", 124, 67),
            timezone: "America/Los_Angeles",
            is_high: false,
        },
        CityConfig {
            code: "MIA_LOW",
            kalshi_ticker: "KXLOWTMIA",
            lat: 25.7617,
            lon: -80.1918,
            nws_grid: ("MFL", 75, 51),
            timezone: "America/New_York",
            is_high: false,
        },
        CityConfig {
            code: "DEN_LOW",
            kalshi_ticker: "KXLOWTDEN",
            lat: 39.7392,
            lon: -104.9903,
            nws_grid: ("BOU", 62, 60),
            timezone: "America/Denver",
            is_high: false,
        },
        CityConfig {
            code: "BOS_LOW",
            kalshi_ticker: "KXLOWTTBOS",
            lat: 42.3601,
            lon: -71.0589,
            nws_grid: ("BOX", 71, 90),
            timezone: "America/New_York",
            is_high: false,
        },
        CityConfig {
            code: "ATL_LOW",
            kalshi_ticker: "KXLOWTTATL",
            lat: 33.7490,
            lon: -84.3880,
            nws_grid: ("FFC", 50, 88),
            timezone: "America/New_York",
            is_high: false,
        },
        CityConfig {
            code: "DAL_LOW",
            kalshi_ticker: "KXLOWTTDAL",
            lat: 32.7767,
            lon: -96.7970,
            nws_grid: ("FWD", 80, 108),
            timezone: "America/Chicago",
            is_high: false,
        },
        CityConfig {
            code: "OKC_LOW",
            kalshi_ticker: "KXLOWTTOKC",
            lat: 35.4676,
            lon: -97.5164,
            nws_grid: ("OUN", 41, 37),
            timezone: "America/Chicago",
            is_high: false,
        },
        CityConfig {
            code: "PHL_LOW",
            kalshi_ticker: "KXLOWTPHIL",
            lat: 39.9526,
            lon: -75.1652,
            nws_grid: ("PHI", 57, 97),
            timezone: "America/New_York",
            is_high: false,
        },
        CityConfig {
            code: "AUS_LOW",
            kalshi_ticker: "KXLOWTAUS",
            lat: 30.2672,
            lon: -97.7431,
            nws_grid: ("EWX", 156, 91),
            timezone: "America/Chicago",
            is_high: false,
        },
        CityConfig {
            code: "HOU_LOW",
            kalshi_ticker: "KXLOWTTHOU",
            lat: 29.7604,
            lon: -95.3698,
            nws_grid: ("HGX", 65, 97),
            timezone: "America/Chicago",
            is_high: false,
        },
    ]
}

/// Helper: get the base city code (strip "_LOW" suffix)
pub fn base_city_code(code: &str) -> &str {
    code.strip_suffix("_LOW").unwrap_or(code)
}

/// Check if a city config is for LOW temperature markets
pub fn is_low_market(city_code: &str) -> bool {
    city_code.ends_with("_LOW")
}

// ═══════════════════════════════════════════════════════════════════
// OPEN-METEO API (Primary — ensemble + deterministic, free, no key)
// ═══════════════════════════════════════════════════════════════════

/// Open-Meteo deterministic hourly response
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct OpenMeteoHourly {
    #[serde(default)]
    time: Vec<String>,
    #[serde(default, rename = "temperature_2m")]
    temperature_2m: Vec<Option<f64>>,
}

#[derive(Debug, Deserialize)]
struct OpenMeteoDaily {
    #[serde(default, rename = "temperature_2m_max")]
    temperature_2m_max: Vec<Option<f64>>,
    #[serde(default, rename = "temperature_2m_min")]
    temperature_2m_min: Vec<Option<f64>>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct OpenMeteoResponse {
    #[serde(default)]
    hourly: Option<OpenMeteoHourly>,
    #[serde(default)]
    daily: Option<OpenMeteoDaily>,
}

/// Open-Meteo ensemble response (30 or 51 members)
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct OpenMeteoEnsembleResponse {
    #[serde(default)]
    hourly: Option<OpenMeteoEnsembleHourly>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct OpenMeteoEnsembleHourly {
    #[serde(default)]
    time: Vec<String>,
    // temperature_2m is a 2D-ish array; Open-Meteo returns separate keys
    // for each member: temperature_2m_member01, ..., temperature_2m_member30
    // We handle this via raw JSON parsing instead.
}

// ═══════════════════════════════════════════════════════════════════
// NWS API (Secondary — NOAA HRRR/GFS, free, no key)
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Deserialize)]
struct NwsForecastResponse {
    properties: Option<NwsForecastProperties>,
}

#[derive(Debug, Deserialize)]
struct NwsForecastProperties {
    periods: Option<Vec<NwsForecastPeriod>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct NwsForecastPeriod {
    #[serde(default)]
    name: String,
    #[serde(default)]
    temperature: Option<i64>,
    #[serde(default)]
    temperature_unit: Option<String>,
    #[serde(default)]
    is_daytime: Option<bool>,
    #[serde(default)]
    short_forecast: Option<String>,
}

// ═══════════════════════════════════════════════════════════════════
// WEATHER FETCHER — main data pipeline
// ═══════════════════════════════════════════════════════════════════

pub struct WeatherFetcher {
    http: reqwest::Client,
    /// Cache: city_code → (forecast, fetched_at)
    cache: RwLock<HashMap<String, WeatherForecast>>,
    /// Cache TTL in seconds (default 20 minutes — models update hourly)
    cache_ttl_secs: u64,
}

impl WeatherFetcher {
    pub fn new() -> Self {
        let cache_ttl: u64 = std::env::var("WEATHER_CACHE_SECS")
            .ok().and_then(|v| v.parse().ok())
            .unwrap_or(1200); // 20 minutes
        Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .user_agent("KalshiWeatherBot/1.0 (contact@example.com)")
                .build()
                .unwrap_or_default(),
            cache: RwLock::new(HashMap::new()),
            cache_ttl_secs: cache_ttl,
        }
    }

    // ═══════════════════════════════════════════════════════════════
    // METAR OBSERVATION FETCHING (Alpha 11)
    // ═══════════════════════════════════════════════════════════════

    /// Fetch latest METAR observations for a city (primary + corroborating stations).
    /// Returns all available observations, ordered primary first.
    /// Uses the free Aviation Weather API — no key required.
    pub async fn fetch_metar(&self, city_code: &str) -> Vec<MetarObservation> {
        let stations = match metar_stations(city_code) {
            Some(s) => s,
            None => {
                debug!("[METAR] No station mapping for {}", city_code);
                return Vec::new();
            }
        };

        let mut all_stations: Vec<&str> = vec![stations.primary];
        all_stations.extend_from_slice(stations.corroborating);
        let ids = all_stations.join(",");

        // Fetch 3 hours of observations — enough to detect trends
        let url = format!(
            "https://aviationweather.gov/api/data/metar?ids={}&format=json&hours=3",
            ids,
        );

        let resp = match self.http.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                warn!("[METAR] API request failed for {}: {}", city_code, e);
                return Vec::new();
            }
        };

        if !resp.status().is_success() {
            warn!("[METAR] API returned {} for {}", resp.status(), city_code);
            return Vec::new();
        }

        let entries: Vec<MetarApiEntry> = match resp.json().await {
            Ok(d) => d,
            Err(e) => {
                warn!("[METAR] Parse error for {}: {}", city_code, e);
                return Vec::new();
            }
        };

        let mut observations: Vec<MetarObservation> = Vec::new();
        for entry in entries {
            let temp_c = match entry.temp {
                Some(t) => t,
                None => continue,
            };

            let is_primary = entry.icao_id == stations.primary;

            observations.push(MetarObservation {
                station_id: entry.icao_id.clone(),
                temp_f: c_to_f(temp_c),
                max_t_f: entry.max_t.map(c_to_f),
                min_t_f: entry.min_t.map(c_to_f),
                obs_time: entry.report_time.clone(),
                is_primary,
            });
        }

        // Sort: primary station first, then by observation time (newest first)
        observations.sort_by(|a, b| {
            b.is_primary.cmp(&a.is_primary)
                .then_with(|| b.obs_time.cmp(&a.obs_time))
        });

        if !observations.is_empty() {
            let primary_obs = observations.iter().find(|o| o.is_primary);
            let corr_obs = observations.iter().find(|o| !o.is_primary);
            info!("[METAR] {} observations={}: primary {} temp={:.1}°F maxT={:?}, corroborating {:?}",
                city_code, observations.len(),
                primary_obs.map(|o| o.station_id.as_str()).unwrap_or("N/A"),
                primary_obs.map(|o| o.temp_f).unwrap_or(-999.0),
                primary_obs.and_then(|o| o.max_t_f),
                corr_obs.map(|o| format!("{} {:.1}°F", o.station_id, o.temp_f)),
            );
        }

        observations
    }

    /// Check if METAR observations indicate the temperature is trending toward
    /// or has already breached a weather bracket, threatening our position.
    ///
    /// Returns a threat level:
    /// - `None` — no threat detected, position is safe
    /// - `Some((threat_description, severity))` — threat detected
    ///   - severity 1: trend alarm (warming/cooling rate threatening bracket)
    ///   - severity 2: proximity alarm (within 1°F of bracket edge)
    ///   - severity 3: breach alarm (observation inside bracket)
    pub fn check_metar_threat(
        &self,
        observations: &[MetarObservation],
        bracket_low: f64,
        bracket_high: f64,
        our_side_is_in_bracket: bool,
    ) -> Option<(String, u8)> {
        if observations.is_empty() {
            return None;
        }

        // Get the latest primary station observation
        let latest_primary = observations.iter().find(|o| o.is_primary)?;
        let current_temp = latest_primary.temp_f;

        // Use maxT if available (6-hour running max from synoptic reports)
        let effective_max = latest_primary.max_t_f.unwrap_or(current_temp).max(current_temp);

        // If we're betting the temp WILL be in the bracket:
        // Threat = if observations show temp moving AWAY from bracket
        // If we're betting the temp WON'T be in the bracket:
        // Threat = if observations show temp moving INTO bracket
        if our_side_is_in_bracket {
            // We bet YES on this bracket — threat is temp moving away from it
            // (Less common threat; usually convergence means we win)
            // Only alert if current temp is well outside bracket
            if bracket_low.is_finite() && bracket_high.is_finite() {
                if current_temp > bracket_high + 2.0 || current_temp < bracket_low - 2.0 {
                    return Some((
                        format!("Current {:.1}°F is >2°F outside bracket [{:.0},{:.0})°F",
                            current_temp, bracket_low, bracket_high),
                        1,
                    ));
                }
            }
            return None;
        }

        // We bet NO on this bracket (or we're outside it) — threat is temp entering bracket

        // SEVERITY 3: Breach — maxT or current temp is inside the bracket
        let in_bracket = |t: f64| -> bool {
            if bracket_low.is_finite() && bracket_high.is_finite() {
                t >= bracket_low && t < bracket_high
            } else if bracket_low.is_finite() {
                t >= bracket_low  // "X or above"
            } else if bracket_high.is_finite() {
                t < bracket_high  // "X or below"
            } else {
                false
            }
        };

        if in_bracket(effective_max) {
            return Some((
                format!("🚨 BREACH: maxT/current {:.1}°F IN bracket [{:.0},{:.0})°F (station={})",
                    effective_max, bracket_low, bracket_high, latest_primary.station_id),
                3,
            ));
        }

        // Check corroborating stations for breaches
        for obs in observations.iter().filter(|o| !o.is_primary) {
            let obs_max = obs.max_t_f.unwrap_or(obs.temp_f).max(obs.temp_f);
            if in_bracket(obs_max) {
                return Some((
                    format!("⚠️ CORROBORATING BREACH: {} maxT/current {:.1}°F IN bracket [{:.0},{:.0})°F",
                        obs.station_id, obs_max, bracket_low, bracket_high),
                    2,
                ));
            }
        }

        // SEVERITY 2: Proximity — within 1°F of bracket edge
        if bracket_low.is_finite() && effective_max >= bracket_low - 1.0 && effective_max < bracket_low {
            return Some((
                format!("⚠️ PROXIMITY: {:.1}°F is within 1°F of bracket floor {:.0}°F (station={})",
                    effective_max, bracket_low, latest_primary.station_id),
                2,
            ));
        }

        // For "X or below" brackets, check if temp is within 1°F of ceiling
        if bracket_high.is_finite() && !bracket_low.is_finite() {
            if current_temp <= bracket_high && current_temp >= bracket_high - 1.0 {
                return Some((
                    format!("⚠️ PROXIMITY: {:.1}°F within 1°F of bracket ceiling {:.0}°F",
                        current_temp, bracket_high),
                    2,
                ));
            }
        }

        // SEVERITY 1: Trend — compute warming rate from primary station history
        let primary_obs: Vec<&MetarObservation> = observations.iter()
            .filter(|o| o.is_primary)
            .collect();

        if primary_obs.len() >= 2 {
            let newest = primary_obs[0].temp_f;
            let oldest = primary_obs[primary_obs.len() - 1].temp_f;
            let warming_rate_per_hour = (newest - oldest) / (primary_obs.len() as f64 * 1.0); // rough approximation

            // If warming at >0.5°F/hr toward bracket, raise alarm
            if bracket_low.is_finite() && newest < bracket_low && warming_rate_per_hour > 0.5 {
                // Estimate hours to bracket entry
                let degrees_to_bracket = bracket_low - newest;
                let hours_to_breach = degrees_to_bracket / warming_rate_per_hour;
                if hours_to_breach < 4.0 {
                    return Some((
                        format!("📈 TREND: warming {:.1}°F/hr, {:.1}°F to bracket floor, ~{:.1}h to breach",
                            warming_rate_per_hour, degrees_to_bracket, hours_to_breach),
                        1,
                    ));
                }
            }
        }

        None
    }

    /// Fetch weather forecast for a city (cached).
    pub async fn get_forecast(&self, city: &CityConfig) -> Option<WeatherForecast> {
        // Check cache
        {
            let cache = self.cache.read().await;
            if let Some(cached) = cache.get(city.code) {
                if cached.fetched_at.elapsed().as_secs() < self.cache_ttl_secs {
                    debug!("[Weather] Cache hit for {} (age {}s)", city.code,
                        cached.fetched_at.elapsed().as_secs());
                    return Some(cached.clone());
                }
            }
        }

        // Fetch from multiple sources in parallel
        let (om_result, nws_result) = tokio::join!(
            self.fetch_open_meteo(city),
            self.fetch_nws(city),
        );

        // Also fetch ensemble data
        let ensemble_result = self.fetch_open_meteo_ensemble(city).await;

        // Merge results
        let forecast = self.merge_forecasts(city, om_result, nws_result, ensemble_result);

        if let Some(ref fc) = forecast {
            info!("[Weather] {} forecast: high={:.1}°F (ensemble σ={:.1}°F, n={}), nws={:?}",
                city.code, fc.forecast_high_f, fc.ensemble_std,
                fc.ensemble_highs.len(), fc.nws_high);
            let mut cache = self.cache.write().await;
            cache.insert(city.code.to_string(), fc.clone());
        }

        forecast
    }

    /// Fetch deterministic forecast from Open-Meteo (best multi-model blend)
    async fn fetch_open_meteo(&self, city: &CityConfig) -> Option<(f64, f64)> {
        let url = format!(
            "https://api.open-meteo.com/v1/forecast?\
             latitude={}&longitude={}\
             &daily=temperature_2m_max,temperature_2m_min\
             &temperature_unit=fahrenheit\
             &timezone={}\
             &forecast_days=2",
            city.lat, city.lon, city.timezone,
        );

        let resp = match self.http.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                warn!("[Weather] Open-Meteo request failed for {}: {}", city.code, e);
                return None;
            }
        };

        let data: OpenMeteoResponse = match resp.json().await {
            Ok(d) => d,
            Err(e) => {
                warn!("[Weather] Open-Meteo parse error for {}: {}", city.code, e);
                return None;
            }
        };

        let daily = data.daily?;
        let high = daily.temperature_2m_max.first()?.as_ref().copied()?;
        let low = daily.temperature_2m_min.first()?.as_ref().copied()?;

        debug!("[Weather] Open-Meteo {} deterministic: high={:.1}°F low={:.1}°F", city.code, high, low);
        Some((high, low))
    }

    /// Fetch ensemble forecasts from Open-Meteo using multiple models.
    /// Returns (member_highs, member_lows) — max and min per-member per day.
    async fn fetch_open_meteo_ensemble(&self, city: &CityConfig) -> Option<(Vec<f64>, Vec<f64>)> {
        // Use multiple ensemble models for better spread estimation:
        // - gfs_seamless: 31 members, NOAA global model
        // - icon_seamless: 40 members, DWD (German) global model
        // - gem_global: 21 members, Canadian global model
        // All free, no API key required.
        let url = format!(
            "https://ensemble-api.open-meteo.com/v1/ensemble?\
             latitude={}&longitude={}\
             &hourly=temperature_2m\
             &temperature_unit=fahrenheit\
             &timezone={}\
             &forecast_days=1\
             &models=gfs_seamless,icon_seamless,gem_global",
            city.lat, city.lon, city.timezone,
        );

        let resp = match self.http.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                debug!("[Weather] Ensemble request failed for {}: {}", city.code, e);
                return None;
            }
        };

        let json: serde_json::Value = match resp.json().await {
            Ok(j) => j,
            Err(e) => {
                debug!("[Weather] Ensemble parse error for {}: {}", city.code, e);
                return None;
            }
        };

        // Parse ensemble members: keys like "temperature_2m_member01" .. "temperature_2m_member50"
        // Multi-model responses return keys with model suffixes, e.g.
        // "temperature_2m_member01_ncep_gefs_seamless", "temperature_2m_member01_dwd_icon_seamless"
        // Single-model responses use plain keys: "temperature_2m_member01"
        // Handle both by iterating all keys that start with "temperature_2m_member".
        let hourly = json.get("hourly")?;
        let hourly_map = hourly.as_object()?;
        let mut member_highs: Vec<f64> = Vec::new();
        let mut member_lows: Vec<f64> = Vec::new();

        for (key, temps_arr) in hourly_map.iter() {
            if !key.starts_with("temperature_2m_member") {
                continue;
            }
            if let Some(temps) = temps_arr.as_array() {
                let valid_temps: Vec<f64> = temps.iter()
                    .filter_map(|v| v.as_f64())
                    .collect();
                if !valid_temps.is_empty() {
                    let max_temp = valid_temps.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
                    let min_temp = valid_temps.iter().cloned().fold(f64::INFINITY, f64::min);
                    if max_temp > -100.0 {
                        member_highs.push(max_temp);
                    }
                    if min_temp < 200.0 {
                        member_lows.push(min_temp);
                    }
                }
            }
        }

        if member_highs.is_empty() {
            debug!("[Weather] No ensemble members found for {}", city.code);
            return None;
        }

        debug!("[Weather] Ensemble {} members={} highs={:.1}-{:.1}°F lows={:.1}-{:.1}°F",
            city.code, member_highs.len(),
            member_highs.iter().cloned().fold(f64::INFINITY, f64::min),
            member_highs.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
            member_lows.iter().cloned().fold(f64::INFINITY, f64::min),
            member_lows.iter().cloned().fold(f64::NEG_INFINITY, f64::max));

        Some((member_highs, member_lows))
    }

    /// Fetch NWS forecast (NOAA)
    async fn fetch_nws(&self, city: &CityConfig) -> Option<(f64, f64)> {
        let (office, x, y) = city.nws_grid;
        let url = format!(
            "https://api.weather.gov/gridpoints/{}/{},{}/forecast",
            office, x, y,
        );

        let resp = match self.http.get(&url)
            .header("Accept", "application/geo+json")
            .send().await
        {
            Ok(r) => r,
            Err(e) => {
                debug!("[Weather] NWS request failed for {}: {}", city.code, e);
                return None;
            }
        };

        if !resp.status().is_success() {
            debug!("[Weather] NWS {} status={}", city.code, resp.status());
            return None;
        }

        let data: NwsForecastResponse = match resp.json().await {
            Ok(d) => d,
            Err(e) => {
                debug!("[Weather] NWS parse error for {}: {}", city.code, e);
                return None;
            }
        };

        let periods = data.properties?.periods?;

        // Find today's daytime high and tonight's low
        let mut high: Option<f64> = None;
        let mut low: Option<f64> = None;

        for period in &periods {
            let is_f = period.temperature_unit.as_deref() == Some("F");
            if let Some(temp) = period.temperature {
                let temp_f = if is_f { temp as f64 } else { temp as f64 * 9.0 / 5.0 + 32.0 };
                let is_day = period.is_daytime.unwrap_or(false);
                if is_day && high.is_none() {
                    high = Some(temp_f);
                } else if !is_day && low.is_none() {
                    low = Some(temp_f);
                }
                if high.is_some() && low.is_some() {
                    break;
                }
            }
        }

        if let Some(h) = high {
            debug!("[Weather] NWS {} forecast: high={:.0}°F low={:?}°F", city.code, h, low);
            Some((h, low.unwrap_or(h - 15.0)))
        } else {
            debug!("[Weather] NWS {} no usable periods", city.code);
            None
        }
    }

    /// Merge all forecast sources into a single WeatherForecast
    fn merge_forecasts(
        &self,
        city: &CityConfig,
        open_meteo: Option<(f64, f64)>,
        nws: Option<(f64, f64)>,
        ensemble: Option<(Vec<f64>, Vec<f64>)>,
    ) -> Option<WeatherForecast> {
        // Need at least one source
        if open_meteo.is_none() && nws.is_none() {
            warn!("[Weather] No forecast data for {}", city.code);
            return None;
        }

        let (om_high, om_low) = open_meteo.unwrap_or_else(|| {
            let (h, l) = nws.unwrap();
            (h, l)
        });

        let nws_high = nws.map(|(h, _)| h);
        let nws_low = nws.map(|(_, l)| l);

        // Blend deterministic forecasts: Open-Meteo (60%) + NWS (40%)
        // Open-Meteo uses a multi-model blend internally; NWS uses GFS/HRRR.
        let blended_high = if let Some(nh) = nws_high {
            0.60 * om_high + 0.40 * nh
        } else {
            om_high
        };

        let blended_low = if let Some(nl) = nws_low {
            0.60 * om_low + 0.40 * nl
        } else {
            om_low
        };

        // Ensemble statistics — both highs and lows
        let (ensemble_highs, ensemble_lows) = ensemble.unwrap_or_default();
        let ensemble_std = if ensemble_highs.len() >= 5 {
            let mean: f64 = ensemble_highs.iter().sum::<f64>() / ensemble_highs.len() as f64;
            let variance: f64 = ensemble_highs.iter()
                .map(|x| (x - mean).powi(2))
                .sum::<f64>() / ensemble_highs.len() as f64;
            variance.sqrt()
        } else {
            3.5 // Default uncertainty when ensemble unavailable
        };
        // Compute σ for lows too (used by LOW temperature markets)
        let ensemble_low_std = if ensemble_lows.len() >= 5 {
            let mean: f64 = ensemble_lows.iter().sum::<f64>() / ensemble_lows.len() as f64;
            let variance: f64 = ensemble_lows.iter()
                .map(|x| (x - mean).powi(2))
                .sum::<f64>() / ensemble_lows.len() as f64;
            variance.sqrt()
        } else {
            ensemble_std // Fall back to high σ
        };

        let mut source_parts = Vec::new();
        if open_meteo.is_some() { source_parts.push("Open-Meteo"); }
        if nws.is_some() { source_parts.push("NWS"); }
        if !ensemble_highs.is_empty() {
            source_parts.push("Ensemble");
        }

        // For LOW markets, use the low-specific σ
        let effective_std = if city.is_high { ensemble_std } else { ensemble_low_std };

        Some(WeatherForecast {
            city: city.code.to_string(),
            forecast_high_f: blended_high,
            forecast_low_f: blended_low,
            ensemble_highs,
            ensemble_lows,
            nws_high,
            nws_low,
            ensemble_std: effective_std,
            fetched_at: Instant::now(),
            fetched_at_utc: chrono::Utc::now().to_rfc3339(),
            source: source_parts.join("+"),
        })
    }
}

// ═══════════════════════════════════════════════════════════════════
// TEMPERATURE PROBABILITY ENGINE
// ═══════════════════════════════════════════════════════════════════

/// Compute probability that the daily high falls within a temperature bracket.
///
/// Uses a Gaussian mixture approach:
/// 1. If ensemble data available: empirical probability (count members in bracket).
/// 2. Gaussian model centered on blended forecast with σ from ensemble spread.
/// 3. Weighted blend of empirical (60%) + Gaussian (40%) for robustness.
pub fn bracket_probability_weather(
    forecast: &WeatherForecast,
    bracket_low: f64,
    bracket_high: f64,
) -> (f64, f64) {
    let center = forecast.forecast_high_f;
    // Multi-model ensemble (GFS+ICON+GEM) produces 60-90 members.
    // Real day-ahead forecast MAE is 2-4°F; σ < 3°F is overconfident.
    // Raised floor from 2.0→3.0 after shadow data showed 0.7°F σ producing
    // phantom 50%+ edges that lost money (32% win rate at edge>50%).
    let sigma = forecast.ensemble_std.max(3.0); // minimum 3°F uncertainty

    // --- Gaussian model ---
    let z_low = (bracket_low - center) / sigma;
    let z_high = (bracket_high - center) / sigma;
    let gaussian_prob = (normal_cdf(z_high) - normal_cdf(z_low)).clamp(0.005, 0.995);

    // --- Empirical model (from ensemble members) ---
    let empirical_prob = if forecast.ensemble_highs.len() >= 10 {
        let in_bracket = forecast.ensemble_highs.iter()
            .filter(|&&t| t >= bracket_low && t < bracket_high)
            .count();
        // Laplace smoothing: avoid 0% or 100% from small samples
        let n = forecast.ensemble_highs.len() as f64;
        let smoothed = (in_bracket as f64 + 0.5) / (n + 1.0);
        Some(smoothed)
    } else {
        None
    };

    // --- Blend ---
    let (prob, confidence) = if let Some(emp) = empirical_prob {
        // Weight: 60% empirical + 40% Gaussian
        let blended = 0.60 * emp + 0.40 * gaussian_prob;

        // Confidence based on:
        // - Agreement between empirical and Gaussian (higher = better)
        // - Ensemble spread (lower σ = higher confidence)
        // - Number of ensemble members
        let agreement = 1.0 - (emp - gaussian_prob).abs();
        let spread_factor = (1.0 - sigma / 5.0).clamp(0.3, 1.0); // σ=2→0.6, σ=5→0.3
        let n_factor = (forecast.ensemble_highs.len() as f64 / 30.0).min(1.0);
        let conf = (agreement * 0.4 + spread_factor * 0.4 + n_factor * 0.2).clamp(0.40, 0.95);

        (blended.clamp(0.005, 0.995), conf)
    } else {
        // Gaussian only — lower confidence
        let spread_factor = (1.0 - sigma / 5.0).clamp(0.3, 1.0);
        let conf = (0.50 + spread_factor * 0.20).clamp(0.40, 0.75);
        (gaussian_prob, conf)
    };

    (prob, confidence)
}

/// Compute probability that the daily LOW falls within a temperature bracket.
/// Same model as bracket_probability_weather but uses forecast_low and ensemble_lows.
pub fn bracket_probability_weather_low(
    forecast: &WeatherForecast,
    bracket_low: f64,
    bracket_high: f64,
) -> (f64, f64) {
    let center = forecast.forecast_low_f;
    let sigma = forecast.ensemble_std.max(3.0); // same 3°F floor

    // --- Gaussian model ---
    let z_low = (bracket_low - center) / sigma;
    let z_high = (bracket_high - center) / sigma;
    let gaussian_prob = (normal_cdf(z_high) - normal_cdf(z_low)).clamp(0.005, 0.995);

    // --- Empirical model (from ensemble member lows) ---
    let empirical_prob = if forecast.ensemble_lows.len() >= 10 {
        let in_bracket = forecast.ensemble_lows.iter()
            .filter(|&&t| t >= bracket_low && t < bracket_high)
            .count();
        let n = forecast.ensemble_lows.len() as f64;
        let smoothed = (in_bracket as f64 + 0.5) / (n + 1.0);
        Some(smoothed)
    } else {
        None
    };

    // --- Blend ---
    let (prob, confidence) = if let Some(emp) = empirical_prob {
        let blended = 0.60 * emp + 0.40 * gaussian_prob;
        let agreement = 1.0 - (emp - gaussian_prob).abs();
        let spread_factor = (1.0 - sigma / 5.0).clamp(0.3, 1.0);
        let n_factor = (forecast.ensemble_lows.len() as f64 / 30.0).min(1.0);
        let conf = (agreement * 0.4 + spread_factor * 0.4 + n_factor * 0.2).clamp(0.40, 0.95);
        (blended.clamp(0.005, 0.995), conf)
    } else {
        let spread_factor = (1.0 - sigma / 5.0).clamp(0.3, 1.0);
        let conf = (0.50 + spread_factor * 0.20).clamp(0.40, 0.75);
        (gaussian_prob, conf)
    };

    (prob, confidence)
}
///
/// Kalshi brackets look like:
/// - "38° to 39°" → (38.0, 40.0) — note: "38 to 39" means [38, 40) effectively
/// - "37° or below" → (-inf, 38.0)
/// - "40° or above" → (40.0, +inf)
/// - "38°F to 39°F" → (38.0, 40.0)
///
/// Returns (low_bound, high_bound) in °F.
pub fn parse_weather_bracket(text: &str) -> Option<(f64, f64)> {
    let clean = text.replace('°', "").replace("F", "").replace("f", "").trim().to_string();

    // "X or below" / "X or lower"
    if clean.contains("or below") || clean.contains("or lower") {
        let num_str = clean.split("or").next()?.trim();
        let val: f64 = num_str.parse().ok()?;
        return Some((f64::NEG_INFINITY, val + 1.0)); // "37 or below" means ≤37, so bucket is (-∞, 38)
    }

    // "X or above" / "X or higher"
    if clean.contains("or above") || clean.contains("or higher") {
        let num_str = clean.split("or").next()?.trim();
        let val: f64 = num_str.parse().ok()?;
        return Some((val, f64::INFINITY));
    }

    // "X to Y"
    if clean.contains(" to ") {
        let parts: Vec<&str> = clean.split(" to ").collect();
        if parts.len() == 2 {
            let low: f64 = parts[0].trim().parse().ok()?;
            let high: f64 = parts[1].trim().parse().ok()?;
            return Some((low, high + 1.0)); // "38 to 39" means [38, 40)
        }
    }

    None
}

/// Determine if a Kalshi market is a weather temperature market.
/// Returns the city code (e.g. "NYC", "NYC_LOW") matching our CityConfig codes.
pub fn identify_weather_market(ticker: &str, title: &str) -> Option<&'static str> {
    let t = ticker.to_uppercase();

    // LOW temperature markets — check first (KXLOWT* before KXHIGH*)
    // Order matters: more specific prefixes first to avoid partial matches.
    let low_cities = [
        ("KXLOWTTSEA", "SEA_LOW"), ("KXLOWTTBOS", "BOS_LOW"), ("KXLOWTTATL", "ATL_LOW"),
        ("KXLOWTTDAL", "DAL_LOW"), ("KXLOWTTOKC", "OKC_LOW"), ("KXLOWTTHOU", "HOU_LOW"),
        ("KXLOWTNY", "NYC_LOW"), ("KXLOWTLAX", "LAX_LOW"), ("KXLOWTCHI", "CHI_LOW"),
        ("KXLOWTMIA", "MIA_LOW"), ("KXLOWTDEN", "DEN_LOW"),
        ("KXLOWTPHIL", "PHL_LOW"), ("KXLOWTAUS", "AUS_LOW"),
    ];
    for (prefix, code) in &low_cities {
        if t.starts_with(prefix) {
            return Some(code);
        }
    }

    // HIGH temperature markets
    let high_cities = [
        ("KXHIGHTSEA", "SEA"), ("KXHIGHTBOS", "BOS"), ("KXHIGHTATL", "ATL"),
        ("KXHIGHTDAL", "DAL"), ("KXHIGHTOKC", "OKC"), ("KXHIGHTHOU", "HOU"),
        ("KXHIGHNY", "NYC"), ("KXHIGHLAX", "LAX"), ("KXHIGHCHI", "CHI"),
        ("KXHIGHMIA", "MIA"), ("KXHIGHDEN", "DEN"),
        ("KXHIGHPHIL", "PHL"), ("KXHIGHAUS", "AUS"),
        ("KXHIGHSF", "SFO"), ("KXHIGHDCA", "DCA"),
    ];
    for (prefix, code) in &high_cities {
        if t.starts_with(prefix) {
            return Some(code);
        }
    }

    // Fallback: check title for temperature keywords
    let tl = title.to_lowercase();
    let is_low = tl.contains("lowest temperature") || tl.contains("low temp");
    if tl.contains("highest temperature") || tl.contains("lowest temperature")
        || tl.contains("high temp") || tl.contains("low temp")
    {
        let suffix = if is_low { "_LOW" } else { "" };
        if tl.contains("nyc") || tl.contains("new york") { return if is_low { Some("NYC_LOW") } else { Some("NYC") }; }
        if tl.contains("los angeles") || tl.contains(" la ") { return if is_low { Some("LAX_LOW") } else { Some("LAX") }; }
        if tl.contains("chicago") { return if is_low { Some("CHI_LOW") } else { Some("CHI") }; }
        if tl.contains("seattle") { return if is_low { Some("SEA_LOW") } else { Some("SEA") }; }
        if tl.contains("miami") { return if is_low { Some("MIA_LOW") } else { Some("MIA") }; }
        if tl.contains("denver") { return if is_low { Some("DEN_LOW") } else { Some("DEN") }; }
        if tl.contains("boston") { return if is_low { Some("BOS_LOW") } else { Some("BOS") }; }
        if tl.contains("atlanta") { return if is_low { Some("ATL_LOW") } else { Some("ATL") }; }
        if tl.contains("dallas") { return if is_low { Some("DAL_LOW") } else { Some("DAL") }; }
        if tl.contains("oklahoma") || tl.contains("okc") { return if is_low { Some("OKC_LOW") } else { Some("OKC") }; }
        if tl.contains("austin") { return if is_low { Some("AUS_LOW") } else { Some("AUS") }; }
        if tl.contains("houston") { return if is_low { Some("HOU_LOW") } else { Some("HOU") }; }
        if tl.contains("philadelphia") || tl.contains("philly") { return if is_low { Some("PHL_LOW") } else { Some("PHL") }; }
        let _ = suffix; // suppress unused warning
    }

    None
}

/// Check if a ticker belongs to a weather market series
#[allow(dead_code)]
pub fn is_weather_ticker(ticker: &str) -> bool {
    let t = ticker.to_uppercase();
    t.starts_with("KXHIGH") || t.starts_with("KXLOWT")
        || t.starts_with("KXSNOW") || t.starts_with("KXNYCSNOW")
        || t.contains("TEMP") || t.contains("WEATHER")
}

// ═══════════════════════════════════════════════════════════════════
// GAUSSIAN HELPERS  
// ═══════════════════════════════════════════════════════════════════

/// Standard normal CDF (same as decision_engine.rs — duplicated to avoid
/// complex cross-module dependency, and it's 5 lines).
fn normal_cdf(x: f64) -> f64 {
    let abs_x = x.abs();
    let t = 1.0 / (1.0 + 0.2316419 * abs_x);
    let pdf = 0.3989422804014327 * (-abs_x * abs_x / 2.0).exp();
    let poly = t * (0.319381530
        + t * (-0.356563782
        + t * (1.781477937
        + t * (-1.821255978
        + t * 1.330274429))));
    let cdf = 1.0 - pdf * poly;
    if x >= 0.0 { cdf } else { 1.0 - cdf }
}

// ═══════════════════════════════════════════════════════════════════
// TESTS
// ═══════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_weather_bracket() {
        assert_eq!(parse_weather_bracket("38° to 39°"), Some((38.0, 40.0)));
        assert_eq!(parse_weather_bracket("38°F to 39°F"), Some((38.0, 40.0)));
        assert_eq!(parse_weather_bracket("37° or below"), Some((f64::NEG_INFINITY, 38.0)));
        assert_eq!(parse_weather_bracket("40° or above"), Some((40.0, f64::INFINITY)));
        assert_eq!(parse_weather_bracket("42 to 43"), Some((42.0, 44.0)));
        assert!(parse_weather_bracket("random text").is_none());
    }

    #[test]
    fn test_identify_weather_market() {
        assert_eq!(identify_weather_market("KXHIGHNY-26FEB22", ""), Some("NYC"));
        assert_eq!(identify_weather_market("KXHIGHLAX-26FEB22", ""), Some("LAX"));
        assert_eq!(identify_weather_market("KXHIGHCHI-26FEB22", ""), Some("CHI"));
        assert_eq!(identify_weather_market("KXHIGHTSEA-26FEB22", ""), Some("SEA"));
        // KXHIGHT* variants (Kalshi's expanded format with T for temperature)
        assert_eq!(identify_weather_market("KXHIGHTBOS-26MAR01", ""), Some("BOS"));
        assert_eq!(identify_weather_market("KXHIGHTATL-26MAR01", ""), Some("ATL"));
        assert_eq!(identify_weather_market("KXHIGHTDAL-26MAR01", ""), Some("DAL"));
        assert_eq!(identify_weather_market("KXHIGHTOKC-26MAR01", ""), Some("OKC"));
        assert_eq!(identify_weather_market("KXHIGHAUS-26MAR01", ""), Some("AUS"));
        assert_eq!(identify_weather_market("KXHIGHPHIL-26MAR01", ""), Some("PHL"));
        assert!(identify_weather_market("KXBTCD-26FEB22", "Bitcoin").is_none());
        // Title-based fallback
        assert_eq!(identify_weather_market("KXFOO", "Highest temperature in NYC today?"), Some("NYC"));
        assert_eq!(identify_weather_market("KXFOO", "Highest temperature in Boston today?"), Some("BOS"));
    }

    #[test]
    fn test_is_weather_ticker() {
        assert!(is_weather_ticker("KXHIGHNY-26FEB22"));
        assert!(is_weather_ticker("KXHIGHLAX-26FEB22"));
        assert!(is_weather_ticker("KXLOWTLAX-26FEB22"));
        assert!(is_weather_ticker("KXSNOWSTORM-26FEB22"));
        assert!(!is_weather_ticker("KXBTCD-26FEB22"));
        assert!(!is_weather_ticker("KXCPI-25JUL"));
    }

    #[test]
    fn test_bracket_probability_gaussian() {
        // Forecast: 40°F, σ=2°F
        let forecast = WeatherForecast {
            city: "TEST".into(),
            forecast_high_f: 40.0,
            forecast_low_f: 30.0,
            ensemble_highs: vec![],
            ensemble_lows: vec![],
            nws_high: None,
            nws_low: None,
            ensemble_std: 2.0,
            fetched_at: Instant::now(),
            fetched_at_utc: String::new(),
            source: "test".into(),
        };

        // Bracket 39-41: center of distribution → highest probability
        let (p_center, _) = bracket_probability_weather(&forecast, 39.0, 41.0);
        assert!(p_center > 0.30, "Center bracket should be high: {}", p_center);

        // Bracket 35-37: 1.5-2.5 σ below → low probability
        let (p_low, _) = bracket_probability_weather(&forecast, 35.0, 37.0);
        assert!(p_low < 0.15, "Far bracket should be low: {}", p_low);

        // Bracket 39-41 should be higher than 35-37
        assert!(p_center > p_low, "Center > far: {} vs {}", p_center, p_low);
    }

    #[test]
    fn test_bracket_probability_with_ensemble() {
        // Forecast: 40°F with ensemble data clustered around 39-41
        let forecast = WeatherForecast {
            city: "TEST".into(),
            forecast_high_f: 40.0,
            forecast_low_f: 30.0,
            ensemble_highs: vec![
                39.0, 39.5, 39.8, 40.0, 40.0, 40.2, 40.5, 40.8, 41.0, 41.2,
                39.2, 39.7, 40.1, 40.3, 40.6, 39.9, 40.4, 40.7, 39.6, 40.0,
                38.5, 39.0, 40.0, 41.0, 41.5, 39.5, 40.5, 40.0, 39.8, 40.2,
            ],
            ensemble_lows: vec![],
            nws_high: Some(40.0),
            nws_low: Some(30.0),
            ensemble_std: 0.7,
            fetched_at: Instant::now(),
            fetched_at_utc: String::new(),
            source: "test".into(),
        };

        // Most members are in 39-41 range
        let (p_center, conf) = bracket_probability_weather(&forecast, 39.0, 42.0);
        assert!(p_center > 0.70, "Most ensemble members in bracket: {}", p_center);
        assert!(conf > 0.60, "Tight ensemble = good confidence: {}", conf);
    }

    #[test]
    fn test_metar_stations_mapping() {
        assert!(metar_stations("NYC").is_some());
        assert_eq!(metar_stations("NYC").unwrap().primary, "KNYC");
        assert!(metar_stations("CHI").is_some());
        assert_eq!(metar_stations("CHI").unwrap().primary, "KORD");
        assert!(metar_stations("UNKNOWN").is_none());
    }

    #[test]
    fn test_c_to_f() {
        assert!((c_to_f(0.0) - 32.0).abs() < 0.001);
        assert!((c_to_f(100.0) - 212.0).abs() < 0.001);
        assert!((c_to_f(-40.0) - -40.0).abs() < 0.001);
    }

    #[test]
    fn test_metar_threat_breach() {
        let fetcher = WeatherFetcher::new();
        let obs = vec![
            MetarObservation {
                station_id: "KNYC".into(),
                temp_f: 39.0,
                max_t_f: Some(39.5),
                min_t_f: None,
                obs_time: "2025-02-17T12:00:00Z".into(),
                is_primary: true,
            },
        ];
        // Bracket 38-40: temp 39.5 IS inside → should detect breach
        let threat = fetcher.check_metar_threat(&obs, 38.0, 40.0, false);
        assert!(threat.is_some(), "Should detect breach");
        let (_, severity) = threat.unwrap();
        assert_eq!(severity, 3, "Breach should be severity 3");
    }

    #[test]
    fn test_metar_threat_proximity() {
        let fetcher = WeatherFetcher::new();
        let obs = vec![
            MetarObservation {
                station_id: "KNYC".into(),
                temp_f: 37.2,
                max_t_f: Some(37.5),
                min_t_f: None,
                obs_time: "2025-02-17T12:00:00Z".into(),
                is_primary: true,
            },
        ];
        // Bracket 38-40: maxT 37.5 is within 1°F of floor (38) → proximity alarm
        let threat = fetcher.check_metar_threat(&obs, 38.0, 40.0, false);
        assert!(threat.is_some(), "Should detect proximity");
        let (_, severity) = threat.unwrap();
        assert_eq!(severity, 2, "Proximity should be severity 2");
    }

    #[test]
    fn test_metar_threat_no_threat() {
        let fetcher = WeatherFetcher::new();
        let obs = vec![
            MetarObservation {
                station_id: "KNYC".into(),
                temp_f: 30.0,
                max_t_f: Some(31.0),
                min_t_f: None,
                obs_time: "2025-02-17T12:00:00Z".into(),
                is_primary: true,
            },
        ];
        // Bracket 38-40: temp 31 is 7°F away → no threat
        let threat = fetcher.check_metar_threat(&obs, 38.0, 40.0, false);
        assert!(threat.is_none(), "Should not detect threat when far from bracket");
    }

    #[test]
    fn test_metar_threat_corroborating_breach() {
        let fetcher = WeatherFetcher::new();
        let obs = vec![
            MetarObservation {
                station_id: "KNYC".into(),
                temp_f: 36.0,
                max_t_f: Some(37.0),
                min_t_f: None,
                obs_time: "2025-02-17T14:00:00Z".into(),
                is_primary: true,
            },
            MetarObservation {
                station_id: "KLGA".into(),
                temp_f: 39.0,
                max_t_f: Some(39.5),
                min_t_f: None,
                obs_time: "2025-02-17T14:00:00Z".into(),
                is_primary: false,
            },
        ];
        // Bracket 38-40: primary 37°F safe, but KLGA 39.5°F is in bracket
        let threat = fetcher.check_metar_threat(&obs, 38.0, 40.0, false);
        assert!(threat.is_some(), "Should detect corroborating breach");
        let (desc, severity) = threat.unwrap();
        assert_eq!(severity, 2, "Corroborating breach should be severity 2");
        assert!(desc.contains("KLGA"), "Should mention the corroborating station");
    }
}
