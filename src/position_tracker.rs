//! Position tracking and P&L calculation system (Kalshi-only).
//!
//! This module tracks all Kalshi positions, calculates cost basis,
//! and maintains real-time profit and loss calculations.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use tracing::{info, warn};

const POSITION_FILE: &str = "data/positions.json";
const BACKUP_DIR: &str = "data/backups";
/// Maximum number of backup files to keep. Oldest are pruned.
const MAX_BACKUPS: usize = 20;
/// Minimum seconds between backup snapshots (avoid spamming disk).
const BACKUP_INTERVAL_SECS: i64 = 300; // 5 minutes
/// Maximum number of closed/resolved positions to keep in memory.
/// When exceeded, the oldest positions are trimmed on save.
const MAX_CLOSED_POSITIONS: usize = 500;

/// Tracks when the last backup was written (epoch seconds).
static LAST_BACKUP_TS: AtomicI64 = AtomicI64::new(0);

/// A single position leg on Kalshi
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PositionLeg {
    /// Number of contracts held
    pub contracts: f64,
    /// Total cost paid (in dollars)
    pub cost_basis: f64,
    /// Average price per contract
    pub avg_price: f64,
}

impl PositionLeg {
    pub fn add(&mut self, contracts: f64, price: f64) {
        let new_cost = contracts * price;
        self.cost_basis += new_cost;
        self.contracts += contracts;
        if self.contracts > 0.0 {
            self.avg_price = self.cost_basis / self.contracts;
        }
    }
}

/// A Kalshi-only position (YES/NO)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ArbPosition {
    /// Market identifier (Kalshi ticker)
    pub market_id: String,
    /// Description for logging
    pub description: String,
    /// Kalshi YES position
    pub kalshi_yes: PositionLeg,
    /// Kalshi NO position
    pub kalshi_no: PositionLeg,
    /// Total fees paid (Kalshi fees)
    pub total_fees: f64,
    /// Timestamp when position was opened
    pub opened_at: String,
    /// Status: "open", "exiting", "closed", "resolved"
    pub status: String,
    /// Realized P&L (set when position closes/resolves)
    pub realized_pnl: Option<f64>,

    // ─── Edge recalibration fields (Phase A) ─────────────────
    /// Event ticker (for spot price lookup & expiry parsing)
    #[serde(default)]
    pub event_ticker: String,
    /// Edge at time of entry (|research_prob - market_price|)
    #[serde(default)]
    pub entry_edge: f64,
    /// Our probability estimate at entry
    #[serde(default)]
    pub entry_prob: f64,
    /// Market price at entry
    #[serde(default)]
    pub entry_market_price: f64,
    /// Whether this position was opened via the stat model (vs LLM)
    #[serde(default)]
    pub stat_model: bool,
    /// Timestamp when position was closed/resolved
    #[serde(default)]
    pub closed_at: Option<String>,
    /// Alpha run tag — identifies which run opened this position
    #[serde(default)]
    pub alpha_run: String,
    /// Current recalculated edge (updated each cycle, 0.0 = not yet recalculated)
    #[serde(default)]
    pub current_edge: f64,
    /// Dynamically adjusted take-profit percentage (overrides config when > 0)
    #[serde(default)]
    pub dynamic_take_profit: f64,
    /// Distance from spot to strike at entry (fraction, e.g. 0.03 = 3%).
    /// Used by exit logic: far-from-strike positions get wider/disabled stop-losses.
    #[serde(default)]
    pub strike_distance: f64,
    /// Market category (e.g. "Crypto", "Weather", "Economics").
    /// Auto-detected from ticker/question at entry time.
    #[serde(default)]
    pub category: String,
    /// Deribit DVOL at time of entry (e.g. 0.52 = 52% annualised).
    /// Tracked for analysis: DVOL 40-55% = 100% WR, >65% = 10% WR across all runs.
    #[serde(default)]
    pub entry_dvol: Option<f64>,
    /// Count of failed ESL exit attempts (IOC filled 0 or API error).
    /// After MAX_ESL_RETRIES, stop retrying and let the position ride to settlement.
    #[serde(default)]
    pub esl_fail_count: u32,
    /// Consecutive cycles where edge evaporated (!favorable && <2%).
    /// Exit triggers only after count >= 2 (2-check confirmation).
    /// Reset to 0 when edge recovers.
    #[serde(default)]
    pub evaporation_count: u32,
    /// Exit reason: "settlement", "stop_loss", "take_profit", "trailing_stop",
    /// "edge_evaporated", "max_value", "emergency_stop_loss", "observation_threat"
    #[serde(default)]
    pub exit_reason: String,
    /// Timestamp when the order was first placed / position entered pending state
    /// (same as opened_at for paper mode, may differ in live mode)
    #[serde(default)]
    pub pending_at: Option<String>,
    /// Timestamp when the fill was confirmed and position became "open"
    #[serde(default)]
    pub filled_at: Option<String>,

    // ─── Beta3 diagnostic fields ─────────────────────────────
    /// Combined bias at entry (from enrichment)
    #[serde(default)]
    pub entry_combined_bias: f64,
    /// 4h momentum at entry (from enrichment)
    #[serde(default)]
    pub entry_momentum_4h: Option<f64>,
    /// Market regime at entry (Calm/Trending/Volatile/Crisis)
    #[serde(default)]
    pub entry_regime: String,
    /// Cross-asset consensus score at entry (-1.0 to 1.0)
    #[serde(default)]
    pub entry_consensus: f64,
    /// News sentiment score at entry
    #[serde(default)]
    pub entry_news_sentiment: f64,
    /// Bias + momentum edge adjustment applied at entry
    #[serde(default)]
    pub bias_edge_adjustment: f64,
}

impl ArbPosition {
    pub fn new(market_id: &str, description: &str) -> Self {
        let category = crate::event_manager::MarketCategory::from_context(market_id, description).to_string();
        Self {
            market_id: market_id.to_string(),
            description: description.to_string(),
            status: "open".to_string(),
            opened_at: chrono::Utc::now().to_rfc3339(),
            category,
            ..Default::default()
        }
    }
    /// Total contracts across both legs
    pub fn total_contracts(&self) -> f64 {
        self.kalshi_yes.contracts + self.kalshi_no.contracts
    }
    /// Total cost basis across both legs
    pub fn total_cost(&self) -> f64 {
        self.kalshi_yes.cost_basis + self.kalshi_no.cost_basis + self.total_fees
    }
    /// For a proper Kalshi position (YES + NO), one side always wins
    /// This calculates the guaranteed profit assuming the position is balanced
    pub fn guaranteed_profit(&self) -> f64 {
        let balanced_contracts = self.matched_contracts();
        balanced_contracts - self.total_cost()
    }
    /// Number of matched contract pairs (min of YES and NO)
    pub fn matched_contracts(&self) -> f64 {
        self.kalshi_yes.contracts.min(self.kalshi_no.contracts)
    }
    /// Unmatched exposure (contracts without offsetting position)
    pub fn unmatched_exposure(&self) -> f64 {
        (self.kalshi_yes.contracts - self.kalshi_no.contracts).abs()
    }
    /// Mark position as resolved with outcome
    pub fn resolve(&mut self, outcome_yes_won: bool) {
        let payout = if outcome_yes_won {
            self.kalshi_yes.contracts
        } else {
            self.kalshi_no.contracts
        };
        self.realized_pnl = Some(payout - self.total_cost());
        self.status = "resolved".to_string();
        self.closed_at = Some(chrono::Utc::now().to_rfc3339());
        if self.exit_reason.is_empty() {
            self.exit_reason = "settlement".to_string();
        }
    }
}

/// Summary of all positions
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PositionSummary {
    /// Total cost basis across all open positions
    pub total_cost_basis: f64,
    /// Total guaranteed profit from matched positions
    pub total_guaranteed_profit: f64,
    /// Total unmatched exposure (risk)
    pub total_unmatched_exposure: f64,
    /// Total realized P&L from closed/resolved positions
    pub realized_pnl: f64,
    /// Number of open positions
    pub open_positions: usize,
    /// Number of resolved positions
    pub resolved_positions: usize,
    /// Total contracts held
    pub total_contracts: f64,
}

/// Position tracker with persistence
#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct PositionTracker {
    /// All positions keyed by market_id
    positions: HashMap<String, ArbPosition>,
    /// Closed/resolved positions archived after re-entry into the same market.
    /// Preserves realized P&L records so the scoreboard stays accurate.
    closed_positions: Vec<ArbPosition>,
    /// Daily realized P&L
    pub daily_realized_pnl: f64,
    /// Daily trading date (for reset)
    pub trading_date: String,
    /// Cumulative all-time P&L
    pub all_time_pnl: f64,
    /// Current alpha run tag (set from ALPHA_RUN env var, applied to new positions)
    #[serde(default)]
    pub alpha_run: String,
}

#[derive(Serialize)]
struct SaveData {
    positions: HashMap<String, ArbPosition>,
    closed_positions: Vec<ArbPosition>,
    daily_realized_pnl: f64,
    trading_date: String,
    all_time_pnl: f64,
    alpha_run: String,
}

impl Default for PositionTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl PositionTracker {
    pub fn new() -> Self {
        let alpha_run = std::env::var("ALPHA_RUN").unwrap_or_default();
        Self {
            positions: HashMap::new(),
            closed_positions: Vec::new(),
            daily_realized_pnl: 0.0,
            trading_date: today_string(),
            all_time_pnl: 0.0,
            alpha_run,
        }
    }
    /// Load from file or create new
    pub fn load() -> Self {
        Self::load_from(POSITION_FILE)
    }
    pub fn load_from<P: AsRef<Path>>(path: P) -> Self {
        match Self::try_load_file(path.as_ref()) {
            Some(tracker) => tracker,
            None => {
                // Primary file failed — try restoring from newest backup
                warn!("[POSITIONS] Primary file failed, scanning backups...");
                if let Some(tracker) = Self::restore_from_backup() {
                    tracker
                } else {
                    info!("[POSITIONS] No valid backups found, starting fresh");
                    Self::new()
                }
            }
        }
    }

    /// Try to load and initialize a tracker from a single file path.
    fn try_load_file(path: &Path) -> Option<Self> {
        let contents = std::fs::read_to_string(path).ok()?;
        match serde_json::from_str::<Self>(&contents) {
            Ok(mut tracker) => {
                let today = today_string();
                if tracker.trading_date != today {
                    info!("[POSITIONS] New trading day, resetting daily P&L");
                    tracker.daily_realized_pnl = 0.0;
                    tracker.trading_date = today.clone();
                }
                // Always recalculate daily PnL from closed_positions to fix drift
                tracker.recalc_daily_pnl();
                // Always use the current env's ALPHA_RUN for new positions
                tracker.alpha_run = std::env::var("ALPHA_RUN").unwrap_or_default();
                info!("[POSITIONS] Loaded {} positions from {:?}",
                      tracker.positions.len(), path);
                // GC any resolved/closed positions left in the active map
                // from previous runs that didn't clean up
                tracker.gc_resolved();
                Some(tracker)
            }
            Err(e) => {
                warn!("[POSITIONS] Failed to parse {:?}: {}", path, e);
                None
            }
        }
    }

    /// Scan the backup directory and restore from the newest valid backup.
    fn restore_from_backup() -> Option<Self> {
        let backup_dir = Path::new(BACKUP_DIR);
        let entries = std::fs::read_dir(backup_dir).ok()?;
        let mut files: Vec<std::path::PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|e| e == "json").unwrap_or(false))
            .collect();
        // Sort descending by filename (newest first, since names contain timestamps)
        files.sort_by(|a, b| b.cmp(a));

        for path in &files {
            info!("[POSITIONS] Trying backup {:?}...", path);
            if let Some(tracker) = Self::try_load_file(path) {
                info!(
                    "[POSITIONS] ✅ Restored {} positions from backup {:?}",
                    tracker.positions.len(),
                    path
                );
                return Some(tracker);
            }
        }
        None
    }
    /// Save to file (async, fire-and-forget for non-critical updates)
    pub fn save_async(&self) {
        let data = SaveData {
            positions: self.positions.clone(),
            closed_positions: self.closed_positions.clone(),
            daily_realized_pnl: self.daily_realized_pnl,
            trading_date: self.trading_date.clone(),
            all_time_pnl: self.all_time_pnl,
            alpha_run: self.alpha_run.clone(),
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                match serde_json::to_string_pretty(&data) {
                    Ok(json) => {
                        if let Err(e) = tokio::fs::write(POSITION_FILE, json).await {
                            eprintln!("[CRITICAL] Failed to save positions to {}: {}", POSITION_FILE, e);
                        }
                    }
                    Err(e) => eprintln!("[CRITICAL] Failed to serialize positions: {}", e),
                }
            });
        } else if let Ok(json) = serde_json::to_string_pretty(&data) {
            let _ = std::fs::write(POSITION_FILE, json);
        }
    }
    /// Save to file synchronously. Use for critical PnL updates and position closes
    /// where data loss would corrupt the scoreboard if the process freezes.
    pub fn save_sync(&self) {
        // Create a periodic backup before overwriting
        self.maybe_create_backup();

        let data = SaveData {
            positions: self.positions.clone(),
            closed_positions: self.closed_positions.clone(),
            daily_realized_pnl: self.daily_realized_pnl,
            trading_date: self.trading_date.clone(),
            all_time_pnl: self.all_time_pnl,
            alpha_run: self.alpha_run.clone(),
        };
        match serde_json::to_string_pretty(&data) {
            Ok(json) => {
                // Write to temp file then rename for atomicity
                let tmp = format!("{}.tmp", POSITION_FILE);
                if let Err(e) = std::fs::write(&tmp, &json) {
                    eprintln!("[CRITICAL] Failed to write positions temp file: {}", e);
                    return;
                }
                if let Err(e) = std::fs::rename(&tmp, POSITION_FILE) {
                    eprintln!("[CRITICAL] Failed to rename positions temp file: {}", e);
                    // Fall back to direct write
                    let _ = std::fs::write(POSITION_FILE, json);
                }
            }
            Err(e) => eprintln!("[CRITICAL] Failed to serialize positions: {}", e),
        }
    }

    /// Create a timestamped backup of the current positions file if enough time
    /// has elapsed since the last backup. Prunes old backups beyond MAX_BACKUPS.
    fn maybe_create_backup(&self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let last = LAST_BACKUP_TS.load(Ordering::Relaxed);
        if now - last < BACKUP_INTERVAL_SECS {
            return;
        }

        // Only back up if the primary file actually exists (don't back up nothing)
        let src = Path::new(POSITION_FILE);
        if !src.exists() {
            return;
        }

        let backup_dir = Path::new(BACKUP_DIR);
        if let Err(e) = std::fs::create_dir_all(backup_dir) {
            warn!("[BACKUP] Failed to create backup dir: {}", e);
            return;
        }

        let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S");
        let dest = backup_dir.join(format!("positions_{}.json", ts));
        match std::fs::copy(src, &dest) {
            Ok(_) => {
                info!("[BACKUP] Created backup {:?}", dest);
                LAST_BACKUP_TS.store(now, Ordering::Relaxed);
            }
            Err(e) => {
                warn!("[BACKUP] Failed to copy to {:?}: {}", dest, e);
                return;
            }
        }

        // Prune old backups
        if let Ok(entries) = std::fs::read_dir(backup_dir) {
            let mut files: Vec<std::path::PathBuf> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.starts_with("positions_") && n.ends_with(".json"))
                        .unwrap_or(false)
                })
                .collect();
            files.sort();
            while files.len() > MAX_BACKUPS {
                let oldest = files.remove(0);
                if let Err(e) = std::fs::remove_file(&oldest) {
                    warn!("[BACKUP] Failed to prune {:?}: {}", oldest, e);
                }
            }
        }
    }
    /// Get or create position for a market.
    /// If a position was previously closed/resolved, archive it and start fresh.
    pub fn get_or_create(&mut self, market_id: &str, description: &str) -> &mut ArbPosition {
        // If the position exists but is closed/resolved, archive the old record
        // (preserving its realized_pnl for scoreboard display) and create a
        // fresh position for the new entry.
        let alpha_run = self.alpha_run.clone();
        if let Some(existing) = self.positions.get(market_id) {
            if existing.status == "closed" || existing.status == "resolved" {
                // Only archive+recreate if the old position had actual fills.
                // Positions with 0 contracts were never filled - skip re-creation
                // to avoid ghost entries in the dashboard open list.
                let had_fills = existing.kalshi_yes.contracts > 0.0
                    || existing.kalshi_no.contracts > 0.0
                    || existing.total_cost() > 0.0;
                if had_fills {
                    info!("[POSITIONS] Archiving closed position {} for re-entry", market_id);
                    let archived = existing.clone();
                    self.closed_positions.push(archived);
                    let mut new_pos = ArbPosition::new(market_id, description);
                    new_pos.alpha_run = alpha_run.clone();
                    self.positions.insert(
                        market_id.to_string(),
                        new_pos,
                    );
                }
            }
        }
        self.positions
            .entry(market_id.to_string())
            .or_insert_with(|| {
                let mut pos = ArbPosition::new(market_id, description);
                pos.alpha_run = alpha_run;
                pos
            })
    }
    /// Get position (if exists)
    pub fn get(&self, market_id: &str) -> Option<&ArbPosition> {
        self.positions.get(market_id)
    }
    /// Mutable access to all positions (for exit updates)
    pub fn positions_mut(&mut self) -> &mut HashMap<String, ArbPosition> {
        &mut self.positions
    }
    /// Mark a position as resolved
    /// Returns Some((pnl, same_run)) where same_run indicates whether PnL was accumulated.
    pub fn resolve_position(&mut self, market_id: &str, yes_won: bool) -> Option<(f64, bool)> {
        // Extract values from position before borrowing self mutably
        let (pnl, pos_alpha_run) = {
            let position = self.positions.get_mut(market_id)?;
            position.resolve(yes_won);
            let pnl = position.realized_pnl.unwrap_or(0.0);
            let pos_alpha_run = position.alpha_run.clone();
            (pnl, pos_alpha_run)
        };
        self.check_day_rollover();
        // Only accumulate PnL for positions belonging to the current run
        let same_run = self.alpha_run.is_empty() || pos_alpha_run == self.alpha_run;
        if same_run {
            self.daily_realized_pnl += pnl;
            self.all_time_pnl += pnl;
        } else {
            info!("[POSITIONS] Skipping PnL accumulation for legacy position {} (run={}, current={})",
                  market_id, pos_alpha_run, self.alpha_run);
        }
        info!("[POSITIONS] Resolved {}: {} won, P&L: ${:.2}{}",
              market_id, if yes_won { "YES" } else { "NO" }, pnl,
              if same_run { "" } else { " (legacy, not accumulated)" });
        // Archive the resolved position out of the active map
        self.gc_resolved();
        self.save_sync(); // Critical PnL update — save synchronously
        Some((pnl, same_run))
    }
    /// Get summary statistics
    pub fn summary(&self) -> PositionSummary {
        let mut summary = PositionSummary::default();
        for position in self.positions_iter() {
            match position.status.as_str() {
                "open" | "exiting" => {
                    summary.open_positions += 1;
                    summary.total_cost_basis += position.total_cost();
                    summary.total_guaranteed_profit += position.guaranteed_profit();
                    summary.total_unmatched_exposure += position.unmatched_exposure();
                    summary.total_contracts += position.total_contracts();
                }
                "resolved" | "closed" => {
                    summary.resolved_positions += 1;
                    summary.realized_pnl += position.realized_pnl.unwrap_or(0.0);
                }
                _ => {}
            }
        }
        summary
    }
    /// Get all open positions
    pub fn open_positions(&self) -> Vec<&ArbPosition> {
        self.positions.values()
            .filter(|p| p.status == "open"
                && (p.kalshi_yes.contracts > 0.0 || p.kalshi_no.contracts > 0.0))
            .collect()
    }

    /// Get all parked positions (riding to settlement, not counting toward slot limit)
        /// Get all closed positions (for regime detection seeding)
    pub fn closed_positions(&self) -> &[ArbPosition] {
        &self.closed_positions
    }

    pub fn parked_positions(&self) -> Vec<&ArbPosition> {
        self.positions.values()
            .filter(|p| p.status == "parked")
            .collect()
    }
    pub fn len(&self) -> usize {
        self.positions.len()
    }

    /// Garbage-collect resolved/closed positions from the main HashMap.
    /// Moves them into `closed_positions` so the active map stays small.
    /// Returns the number of positions archived.
    pub fn gc_resolved(&mut self) -> usize {
        let to_archive: Vec<String> = self.positions.iter()
            .filter(|(_, p)| {
                // Archive resolved/closed positions
                p.status == "resolved" || p.status == "closed"
                // Also archive ghost positions: status="open" but 0 contracts
                // These are from unfilled maker orders or stale restarts
                || (p.status == "open"
                    && p.kalshi_yes.contracts == 0.0
                    && p.kalshi_no.contracts == 0.0)
            })
            .map(|(k, _)| k.clone())
            .collect();
        let count = to_archive.len();
        for key in &to_archive {
            if let Some(mut pos) = self.positions.remove(key) {
                // Fix ghost status: unfilled maker orders with status="open" but 0
                // contracts should be marked "closed" so they don't appear as
                // active positions in the dashboard.
                if pos.status == "open"
                    && pos.kalshi_yes.contracts == 0.0
                    && pos.kalshi_no.contracts == 0.0
                {
                    pos.status = "closed".to_string();
                }
                self.closed_positions.push(pos);
            }
        }
        if count > 0 {
            info!("[POSITIONS] GC: archived {} resolved/closed positions (active map: {})",
                  count, self.positions.len());
        }
        // Trim oldest closed positions if we exceed the cap
        if self.closed_positions.len() > MAX_CLOSED_POSITIONS {
            let excess = self.closed_positions.len() - MAX_CLOSED_POSITIONS;
            // closed_positions is append-only so oldest are at the front
            self.closed_positions.drain(..excess);
            info!("[POSITIONS] GC: trimmed {} oldest archived positions (keeping {})",
                  excess, MAX_CLOSED_POSITIONS);
        }
        count
    }

    /// Iterate over all positions (open + resolved + archived closed)
    pub fn positions_iter(&self) -> impl Iterator<Item = &ArbPosition> {
        self.positions.values().chain(self.closed_positions.iter())
    }

    /// Iterate over only positions in the active HashMap (open/parked/exiting).
    /// Use this for hot-path operations like dashboard and scoreboard that
    /// don't need the full closed archive.
    pub fn active_positions_iter(&self) -> impl Iterator<Item = &ArbPosition> {
        self.positions.values()
    }

    /// Number of archived/closed positions
    pub fn closed_count(&self) -> usize {
        self.closed_positions.len()
    }

    /// Get all-time P&L
    pub fn all_time_pnl(&self) -> f64 {
        self.all_time_pnl
    }

    /// Add realized PnL to daily and all-time accumulators.
    /// Skips accumulation if the position belongs to a different alpha run,
    /// preventing legacy positions from polluting new run stats.
    pub fn accumulate_pnl(&mut self, pnl: f64, pos_alpha_run: &str) {
        if self.alpha_run.is_empty() || pos_alpha_run == self.alpha_run {
            self.daily_realized_pnl += pnl;
            self.all_time_pnl += pnl;
        } else {
            info!("[POSITIONS] Skipping PnL accumulation for legacy position (run={}, current={})",
                  pos_alpha_run, self.alpha_run);
        }
    }

    /// Get daily P&L
    pub fn daily_pnl(&self) -> f64 {
        self.daily_realized_pnl
    }

    /// Check if we've crossed a UTC midnight boundary and reset daily P&L if so.
    /// Also recalculates from closed_positions to recover from any drift.
    pub fn check_day_rollover(&mut self) {
        let today = today_string();
        if self.trading_date != today {
            info!("[POSITIONS] 🌅 New trading day ({} → {}), resetting daily P&L (was ${:.2})",
                  self.trading_date, today, self.daily_realized_pnl);
            self.daily_realized_pnl = 0.0;
            self.trading_date = today;
            self.save_sync();
        }
    }

    /// Recalculate daily realized PnL from closed_positions to fix accumulator drift.
    /// Call this after startup or whenever the accumulator might be stale.
    pub fn recalc_daily_pnl(&mut self) {
        let today = today_string();
        let current_run = &self.alpha_run;
        let recalc: f64 = self.closed_positions.iter()
            .filter(|p| p.closed_at.as_deref().unwrap_or("").starts_with(&today))
            .filter(|p| current_run.is_empty() || p.alpha_run == *current_run)
            .map(|p| p.realized_pnl.unwrap_or(0.0))
            .sum();
        if (recalc - self.daily_realized_pnl).abs() > 0.001 {
            info!("[POSITIONS] 🔧 Daily PnL recalc: ${:.2} → ${:.2} (drift: ${:.2})",
                  self.daily_realized_pnl, recalc, recalc - self.daily_realized_pnl);
            self.daily_realized_pnl = recalc;
            self.save_sync();
        }
    }

    /// Get trading date string
    pub fn trading_date(&self) -> &str {
        &self.trading_date
    }

    /// Generate a human-readable P&L report
    pub fn pnl_report(&self) -> String {
        let mut lines = Vec::new();
        lines.push("╔══════════════════════════════════════════════════════════════╗".to_string());
        lines.push("║             📊 PAPER TRADE P&L REPORT                       ║".to_string());
        lines.push("╠══════════════════════════════════════════════════════════════╣".to_string());

        // Resolved positions (active map + archived closed)
        let mut resolved: Vec<&ArbPosition> = self.positions_iter()
            .filter(|p| p.status == "resolved" || p.status == "closed")
            .collect();
        resolved.sort_by(|a, b| a.opened_at.cmp(&b.opened_at));

        let mut total_realized = 0.0f64;
        let mut wins = 0u32;
        let mut losses = 0u32;

        if !resolved.is_empty() {
            lines.push("║ RESOLVED POSITIONS:                                         ║".to_string());
            for pos in &resolved {
                let pnl = pos.realized_pnl.unwrap_or(0.0);
                let cost = pos.total_cost();
                total_realized += pnl;
                let emoji = if pnl >= 0.0 { "✅" } else { "❌" };
                let pnl_pct = if cost > 0.0 { (pnl / cost) * 100.0 } else { 0.0 };
                lines.push(format!(
                    "║  {} {:<35} ${:>8.2} ({:>+6.1}%)  ║",
                    emoji,
                    truncate_str(&pos.market_id, 35),
                    pnl,
                    pnl_pct,
                ));
                if pnl >= 0.0 { wins += 1; } else { losses += 1; }
            }
            lines.push("║                                                              ║".to_string());
        }

        // Open positions (including those with exit in flight or parked)
        let open: Vec<&ArbPosition> = self.positions.values()
            .filter(|p| p.status == "open" || p.status == "exiting" || p.status == "parked")
            .collect();

        let mut total_open_cost = 0.0f64;
        if !open.is_empty() {
            lines.push("║ OPEN POSITIONS (unrealized, awaiting settlement):           ║".to_string());
            for pos in &open {
                let cost = pos.total_cost();
                total_open_cost += cost;
                let side = if pos.kalshi_yes.contracts > pos.kalshi_no.contracts { "YES" } else { "NO" };
                let contracts = pos.kalshi_yes.contracts.max(pos.kalshi_no.contracts);
                let avg = if pos.kalshi_yes.contracts > pos.kalshi_no.contracts {
                    pos.kalshi_yes.avg_price
                } else {
                    pos.kalshi_no.avg_price
                };
                lines.push(format!(
                    "║  ⏳ {:<35} {} {:.0}x @{:.0}¢ (${:.2})  ║",
                    truncate_str(&pos.market_id, 35),
                    side,
                    contracts,
                    avg * 100.0,
                    cost,
                ));
            }
            lines.push("║                                                              ║".to_string());
        }

        // Summary
        lines.push("╠══════════════════════════════════════════════════════════════╣".to_string());
        let total = resolved.len() as u32;
        let win_rate = if total > 0 { (wins as f64 / total as f64) * 100.0 } else { 0.0 };
        lines.push(format!("║  Resolved:     {} trades ({} wins, {} losses, {:.0}% win rate) ║",
            total, wins, losses, win_rate));
        lines.push(format!("║  Realized P&L: ${:>+10.2}                                  ║", total_realized));
        lines.push(format!("║  Open cost:    ${:>10.2}  ({} positions)                  ║",
            total_open_cost, open.len()));
        lines.push(format!("║  All-time P&L: ${:>+10.2}                                  ║", self.all_time_pnl));
        lines.push(format!("║  Daily P&L:    ${:>+10.2}  (today: {})               ║",
            self.daily_realized_pnl, self.trading_date));
        lines.push("╚══════════════════════════════════════════════════════════════╝".to_string());

        lines.join("\n")
    }
}

/// Helper: truncate a string to max len, append ".." if truncated
fn truncate_str(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        format!("{}..", &s[..max.saturating_sub(2)])
    }
}

fn today_string() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

