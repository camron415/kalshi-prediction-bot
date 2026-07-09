//! audit.rs
//!
//! CSV audit trail for all trading decisions.
//! Logs every signal (traded or skipped) for analysis and debugging.

use crate::decision_engine::TradeSignal;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tracing::warn;

/// One row in the audit trail CSV
#[derive(Debug, Serialize)]
struct AuditRow {
    timestamp: String,
    ticker: String,
    event_ticker: String,
    side: String,
    amount: f64,
    contracts: i32,
    price_cents: i64,
    research_prob: f64,
    market_prob: f64,
    edge: f64,
    confidence: f64,
    r_score: f64,
    z_score: f64,
    kelly: f64,
    ev: f64,
    score: f64,
    reasoning: String,
    outcome: String,
    filled: i64,
    status: String,
}

/// The audit trail writer
pub struct AuditTrail {
    path: PathBuf,
    writer: Mutex<Option<csv::Writer<std::fs::File>>>,
}

impl AuditTrail {
    pub fn new(dir: &str) -> Self {
        let path = PathBuf::from(dir);
        std::fs::create_dir_all(&path).ok();

        let date = chrono::Utc::now().format("%Y-%m-%d").to_string();
        let file_path = path.join(format!("audit_{}.csv", date));

        let writer = Self::open_writer(&file_path);

        Self {
            path: file_path,
            writer: Mutex::new(writer),
        }
    }

    fn open_writer(path: &Path) -> Option<csv::Writer<std::fs::File>> {
        let needs_header = !path.exists();
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            Ok(file) => {
                let w = csv::Writer::from_writer(file);
                if needs_header {
                    // csv::Writer handles headers from Serialize
                }
                Some(w)
            }
            Err(e) => {
                warn!("[Audit] Failed to open audit file: {}", e);
                None
            }
        }
    }

    /// Log a trade signal (before execution)
    pub fn log_signal(&self, signal: &TradeSignal, status: &str) {
        let row = AuditRow {
            timestamp: chrono::Utc::now().to_rfc3339(),
            ticker: signal.ticker.clone(),
            event_ticker: signal.event_ticker.clone(),
            side: signal.side.to_string(),
            amount: signal.amount,
            contracts: signal.contracts,
            price_cents: signal.price_cents,
            research_prob: signal.research.probability,
            market_prob: signal.risk.market_prob,
            edge: signal.risk.edge,
            confidence: signal.research.confidence,
            r_score: signal.risk.r_score,
            z_score: signal.risk.z_score,
            kelly: signal.risk.half_kelly,
            ev: signal.risk.expected_value,
            score: signal.score,
            reasoning: signal.research.reasoning.chars().take(200).collect(),
            outcome: String::new(),
            filled: 0,
            status: status.to_string(),
        };

        self.write_row(&row);
    }

    /// Log a completed trade (after execution)
    pub fn log_execution(
        &self,
        signal: &TradeSignal,
        filled: i64,
        status: &str,
    ) {
        let row = AuditRow {
            timestamp: chrono::Utc::now().to_rfc3339(),
            ticker: signal.ticker.clone(),
            event_ticker: signal.event_ticker.clone(),
            side: signal.side.to_string(),
            amount: signal.amount,
            contracts: signal.contracts,
            price_cents: signal.price_cents,
            research_prob: signal.research.probability,
            market_prob: signal.risk.market_prob,
            edge: signal.risk.edge,
            confidence: signal.research.confidence,
            r_score: signal.risk.r_score,
            z_score: signal.risk.z_score,
            kelly: signal.risk.half_kelly,
            ev: signal.risk.expected_value,
            score: signal.score,
            reasoning: signal.research.reasoning.chars().take(200).collect(),
            outcome: String::new(),
            filled,
            status: status.to_string(),
        };

        self.write_row(&row);
    }

    fn write_row(&self, row: &AuditRow) {
        if let Ok(mut guard) = self.writer.lock() {
            if let Some(ref mut w) = *guard {
                if let Err(e) = w.serialize(row) {
                    warn!("[Audit] Failed to write row: {}", e);
                }
                let _ = w.flush();
            }
        }
    }

    /// Get the current audit file path
    pub fn file_path(&self) -> &Path {
        &self.path
    }
}
