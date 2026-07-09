//! api_server.rs — Axum-based HTTP + WebSocket API for the dashboard GUI.
//!
//! Endpoints:
//!   GET  /api/dashboard    → JSON snapshot of DashboardData
//!   GET  /api/history      → JSON of AlphaHistory (past alpha runs)
//!   GET  /api/shadow_raw   → raw shadow_positions.json for analysis page
//!   GET  /api/trade_ledger → complete trade_ledger.jsonl as JSON array
//!   GET  /api/logs         → recent bot log lines (terminal tab)
//!   POST /api/command      → send a DashboardCommand, get CommandResponse
//!   GET  /analysis         → interactive strategy analysis page
//!   GET  /execution        → execution quality analysis dashboard
//!   GET  /ws               → WebSocket that pushes DashboardData every N seconds
//!
//! The server is spawned as a background tokio task inside the main bot binary.
//! It reads from shared Arc<RwLock<DashboardData>> that the bot's scoreboard
//! task populates every 5 seconds.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Query, State,
    },
    http::StatusCode,
    response::{Html, IntoResponse},
    routing::{get, post},
    Json, Router,
};
use tokio::sync::{mpsc, RwLock};
use tower_http::cors::CorsLayer;
use tower_http::compression::CompressionLayer;
use serde::Deserialize;
use tracing::{info, warn};

use crate::dashboard_types::{AlphaHistory, CommandResponse, DashboardCommand, DashboardData};
use crate::log_buffer::LogBuffer;

// ═══════════════════════════════════════════════════════════════════
// Shared server state
// ═══════════════════════════════════════════════════════════════════

/// State shared between the bot's main loop and the Axum handlers.
#[derive(Clone)]
pub struct ApiState {
    /// Latest dashboard snapshot (written by bot, read by API)
    pub dashboard: Arc<RwLock<DashboardData>>,
    /// Channel to send commands FROM the GUI TO the bot
    pub command_tx: mpsc::Sender<(DashboardCommand, mpsc::Sender<CommandResponse>)>,
    /// In-memory ring buffer of recent log lines
    pub log_buffer: LogBuffer,
}

// ═══════════════════════════════════════════════════════════════════
// Server lifecycle
// ═══════════════════════════════════════════════════════════════════

/// Spawn the API server on a background tokio task.
///
/// Returns:
/// - `Arc<RwLock<DashboardData>>` for the bot to update
/// - `mpsc::Receiver<(DashboardCommand, oneshot::Sender<CommandResponse>)>` for the bot to process commands
pub fn spawn_api_server(
    port: u16,
    log_buffer: LogBuffer,
) -> (
    Arc<RwLock<DashboardData>>,
    mpsc::Receiver<(DashboardCommand, mpsc::Sender<CommandResponse>)>,
) {
    let dashboard = Arc::new(RwLock::new(DashboardData::default()));
    let (cmd_tx, cmd_rx) = mpsc::channel(32);

    let state = ApiState {
        dashboard: Arc::clone(&dashboard),
        command_tx: cmd_tx,
        log_buffer,
    };

    tokio::spawn(async move {
        let app = Router::new()
            .route("/", get(handle_index))
            .route("/analysis", get(handle_analysis))
            .route("/execution", get(handle_execution))
            .route("/api/dashboard", get(handle_get_dashboard))
            .route("/api/history", get(handle_get_history))
            .route("/api/shadow_raw", get(handle_shadow_raw))
            .route("/api/trade_ledger", get(handle_trade_ledger))
            .route("/api/logs", get(handle_get_logs))
            .route("/api/command", post(handle_command))
            .route("/ws", get(handle_ws_upgrade))
            .layer(CorsLayer::permissive())
            .layer(CompressionLayer::new())  // gzip/br — shrinks 90MB shadow JSON to ~9MB
            .with_state(state);

        let bind_addr = format!("0.0.0.0:{}", port);
        info!("[API] Starting dashboard server on http://{}", bind_addr);

        let listener = tokio::net::TcpListener::bind(&bind_addr)
            .await
            .expect("Failed to bind API server port");

        if let Err(e) = axum::serve(listener, app).await {
            warn!("[API] Server error: {}", e);
        }
    });

    (dashboard, cmd_rx)
}

// ═══════════════════════════════════════════════════════════════════
// Handlers
// ═══════════════════════════════════════════════════════════════════

/// GET / — serve the dashboard HTML page
async fn handle_index() -> impl IntoResponse {
    // Read from static/index.html at runtime so edits don't require recompile
    match tokio::fs::read_to_string("static/index.html").await {
        Ok(html) => Html(html).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "Dashboard HTML not found. Place static/index.html in the working directory.").into_response(),
    }
}

/// GET /analysis — serve the interactive analysis page
async fn handle_analysis() -> impl IntoResponse {
    match tokio::fs::read_to_string("static/analysis.html").await {
        Ok(html) => Html(html).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "Analysis page not found. Place static/analysis.html in the working directory.").into_response(),
    }
}

/// GET /execution — serve the execution analysis dashboard
async fn handle_execution() -> impl IntoResponse {
    match tokio::fs::read_to_string("static/execution.html").await {
        Ok(html) => Html(html).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "Execution analysis page not found. Place static/execution.html in the working directory.").into_response(),
    }
}

/// GET /api/trade_ledger — return complete trade_ledger.jsonl as JSON array
async fn handle_trade_ledger() -> impl IntoResponse {
    match tokio::fs::read_to_string("data/trade_ledger.jsonl").await {
        Ok(contents) => {
            // Parse JSONL (one JSON object per line) into a JSON array
            let mut records = Vec::new();
            for line in contents.lines() {
                let line = line.trim();
                if line.is_empty() { continue; }
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(line) {
                    records.push(val);
                }
            }
            let json = serde_json::to_string(&records).unwrap_or_else(|_| "[]".to_string());
            (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                json,
            ).into_response()
        }
        Err(_) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            "[]".to_string(),
        ).into_response(),
    }
}
/// Query params for /api/shadow_raw
#[derive(Deserialize)]
struct ShadowQuery {
    /// Number of days of resolved data to return (default 10, 0 = all)
    #[serde(default = "default_shadow_days")]
    days: u32,
}
fn default_shadow_days() -> u32 { 10 }

async fn handle_shadow_raw(Query(params): Query<ShadowQuery>) -> impl IntoResponse {
    match tokio::fs::read_to_string("data/shadow_positions.json").await {
        Ok(contents) => {
            // If days=0 ("all"), return raw file as-is
            if params.days == 0 {
                return (
                    StatusCode::OK,
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    contents,
                ).into_response();
            }

            // Otherwise filter resolved to last N days
            match serde_json::from_str::<serde_json::Value>(&contents) {
                Ok(mut val) => {
                    let cutoff = chrono::Utc::now() - chrono::Duration::days(params.days as i64);
                    let cutoff_str = cutoff.to_rfc3339();

                    if let Some(resolved) = val.get_mut("resolved").and_then(|v| v.as_array_mut()) {
                        resolved.retain(|p| {
                            p.get("opened_at")
                                .and_then(|v| v.as_str())
                                .map(|s| s >= cutoff_str.as_str())
                                .unwrap_or(false)
                        });
                    }

                    let json = serde_json::to_string(&val).unwrap_or_else(|_| contents);
                    (
                        StatusCode::OK,
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        json,
                    ).into_response()
                }
                Err(_) => (
                    StatusCode::OK,
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    contents,
                ).into_response(),
            }
        }
        Err(_) => (StatusCode::NOT_FOUND, "shadow_positions.json not found").into_response(),
    }
}

/// GET /api/dashboard — return latest snapshot as JSON
async fn handle_get_dashboard(
    State(state): State<ApiState>,
) -> impl IntoResponse {
    let data = state.dashboard.read().await;
    Json(data.clone())
}

/// GET /api/history — return alpha run history from data/alpha_history.json
async fn handle_get_history() -> impl IntoResponse {
    match tokio::fs::read_to_string("data/alpha_history.json").await {
        Ok(contents) => match serde_json::from_str::<AlphaHistory>(&contents) {
            Ok(history) => (StatusCode::OK, Json(history)),
            Err(e) => {
                warn!("[API] Failed to parse alpha_history.json: {}", e);
                (StatusCode::OK, Json(AlphaHistory::default()))
            }
        },
        Err(_) => (StatusCode::OK, Json(AlphaHistory::default())),
    }
}

/// Query params for /api/logs
#[derive(Deserialize)]
struct LogsQuery {
    /// Number of lines the client already has (cursor for incremental fetch)
    #[serde(default)]
    after: usize,
}

/// GET /api/logs — return recent log lines for the terminal tab
async fn handle_get_logs(
    State(state): State<ApiState>,
    Query(params): Query<LogsQuery>,
) -> impl IntoResponse {
    let (lines, total) = state.log_buffer.lines_since(params.after);
    let body = serde_json::json!({
        "lines": lines,
        "total": total,
    });
    (StatusCode::OK, Json(body))
}

/// POST /api/command — accept a command from the GUI
async fn handle_command(
    State(state): State<ApiState>,
    Json(cmd): Json<DashboardCommand>,
) -> impl IntoResponse {
    info!("[API] Received command: {:?}", cmd);

    // Create a response channel
    let (resp_tx, mut resp_rx) = mpsc::channel(1);

    // Send the command to the bot's main loop
    match state.command_tx.send((cmd, resp_tx)).await {
        Ok(_) => {
            // Wait for response with timeout
            match tokio::time::timeout(Duration::from_secs(10), resp_rx.recv()).await {
                Ok(Some(resp)) => (StatusCode::OK, Json(resp)),
                Ok(None) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(CommandResponse {
                        success: false,
                        message: "Command handler closed".to_string(),
                    }),
                ),
                Err(_) => (
                    StatusCode::GATEWAY_TIMEOUT,
                    Json(CommandResponse {
                        success: false,
                        message: "Command timed out (10s)".to_string(),
                    }),
                ),
            }
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(CommandResponse {
                success: false,
                message: "Command channel closed".to_string(),
            }),
        ),
    }
}

/// GET /ws — upgrade to WebSocket, push dashboard data periodically
async fn handle_ws_upgrade(
    ws: WebSocketUpgrade,
    State(state): State<ApiState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws_connection(socket, state))
}

async fn handle_ws_connection(mut socket: WebSocket, state: ApiState) {
    info!("[API] WebSocket client connected");

    // Send dashboard snapshots every 2 seconds
    let mut interval = tokio::time::interval(Duration::from_secs(2));

    loop {
        interval.tick().await;

        let data = state.dashboard.read().await;
        let json = match serde_json::to_string(&*data) {
            Ok(j) => j,
            Err(e) => {
                warn!("[API] Failed to serialize dashboard: {}", e);
                continue;
            }
        };
        drop(data);

        if socket.send(Message::Text(json.into())).await.is_err() {
            info!("[API] WebSocket client disconnected");
            break;
        }
    }
}
