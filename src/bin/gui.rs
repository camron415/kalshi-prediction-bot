//! Kalshi Bot Dashboard — egui/eframe GUI client
//!
//! Connects to the bot's Axum API server (localhost by default) and
//! displays live position data, stats, terminal output, and an interactive
//! command bar + notes scratchpad.
//!
//! Run with:  cargo run --release --bin kalshi-gui
//! Or:        cargo run --release --bin kalshi-gui -- --host 1.2.3.4 --port 9090
//!            --log data/logs/kalshi-bot-live-alpha-10

use eframe::egui;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ═══════════════════════════════════════════════════════════════════
// Shared types — synced with src/dashboard_types.rs
// ═══════════════════════════════════════════════════════════════════

mod types {
    use serde::{Deserialize, Serialize};
    use std::collections::HashMap;

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct DashboardData {
        pub last_updated: String,
        pub run_tag: String,
        pub resolved: Vec<ResolvedPosition>,
        pub open: Vec<OpenPosition>,
        pub parked: Vec<OpenPosition>,
        pub pending_orders: Vec<PendingOrderInfo>,
        pub fill_stats: FillStatsInfo,
        pub summary: RunSummary,
        /// Per-category performance breakdown (key = category name)
        #[serde(default)]
        pub category_stats: HashMap<String, CategoryStats>,
        /// Shadow trading system: open simulated positions
        #[serde(default)]
        pub shadow_open: Vec<ShadowOpenPositionDash>,
        /// Shadow trading system: resolved simulated positions
        #[serde(default)]
        pub shadow_resolved: Vec<ShadowResolvedPositionDash>,
        /// Shadow trading system: aggregate summary
        #[serde(default)]
        pub shadow_summary: Option<ShadowSummaryDash>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct ResolvedPosition {
        pub ticker: String,
        pub pnl: f64,
        pub pnl_pct: f64,
        pub fees: f64,
        pub closed_at: String,
        pub is_win: bool,
        pub in_current_run: bool,
        /// Market category (e.g. "Crypto", "Weather", "Economics")
        #[serde(default)]
        pub category: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct OpenPosition {
        pub ticker: String,
        pub side: String,
        pub qty: f64,
        pub entry_cents: f64,
        pub yes_cents: f64,
        pub no_cents: f64,
        pub pnl: f64,
        pub pnl_pct: f64,
        pub status_color: String,
        pub has_live_data: bool,
        /// Market category (e.g. "Crypto", "Weather", "Economics")
        #[serde(default)]
        pub category: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct PendingOrderInfo {
        pub ticker: String,
        pub action: String,
        pub side: String,
        pub price_cents: i64,
        pub total_count: i64,
        pub filled_count: i64,
        pub fill_pct: f64,
        pub age_str: String,
        pub status: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct FillStatsInfo {
        pub entry_placed: u64,
        pub entry_filled: u64,
        pub entry_fill_rate_pct: f64,
        pub entry_contracts_filled: u64,
        pub entry_contracts_requested: u64,
        pub entry_contract_fill_rate_pct: f64,
        pub exit_placed: u64,
        pub exit_filled: u64,
        pub exit_fill_rate_pct: f64,
        pub ioc_fallbacks: u64,
        #[serde(default)]
        pub ioc_entries: u64,
        #[serde(default)]
        pub ioc_spread_rejects: u64,
        pub orders_canceled: u64,
        pub partial_fill_cancels: u64,
        pub reprices: u64,
        pub avg_fill_time: String,
        pub ws_fills: u64,
        pub rest_fills: u64,
        pub maker_rejections: u64,
        pub total_fees: f64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct RunSummary {
        pub run_tag: String,
        pub run_trades: u32,
        pub run_wins: u32,
        pub run_losses: u32,
        pub run_win_rate: f64,
        pub run_pnl: f64,
        pub all_trades: u32,
        pub all_wins: u32,
        pub all_losses: u32,
        pub all_win_rate: f64,
        pub all_pnl: f64,
        pub open_cost: f64,
        pub open_count: usize,
        pub unrealized_pnl: f64,
        pub has_unrealized: bool,
        pub total_fees: f64,
        pub all_time_pnl: f64,
        pub daily_pnl: f64,
        pub trading_date: String,
        #[serde(default)]
        pub portfolio_value: f64,
    }

    /// Per-category performance stats
    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct CategoryStats {
        pub category: String,
        pub trades: u32,
        pub wins: u32,
        pub losses: u32,
        pub win_rate: f64,
        pub pnl: f64,
        pub avg_pnl: f64,
        pub fees: f64,
        pub open_count: u32,
        pub unrealized_pnl: f64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct DashboardCommand {
        pub command: String,
        pub args: Vec<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CommandResponse {
        pub success: bool,
        pub message: String,
    }

    // ── Shadow trading types ──

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct ShadowOpenPositionDash {
        pub ticker: String,
        pub side: String,
        pub category: String,
        pub entry_cents: i64,
        pub current_cents: i64,
        pub pnl: f64,
        pub pnl_pct: f64,
        pub edge: f64,
        pub blocked_by: String,
        pub is_also_live: bool,
        pub exit_crossings_count: u32,
        #[serde(default)]
        pub stat_model: bool,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct ShadowResolvedPositionDash {
        pub ticker: String,
        pub side: String,
        pub category: String,
        pub entry_cents: i64,
        pub pnl: f64,
        pub is_win: bool,
        pub was_also_live: bool,
        pub blocked_by: String,
        #[serde(default)]
        pub exit_crossings: Vec<String>,
        #[serde(default)]
        pub closed_at: String,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct ShadowSummaryDash {
        pub open_count: u32,
        pub total_opened: u64,
        pub total_resolved: u64,
        pub wins: u32,
        pub losses: u32,
        pub win_rate: f64,
        pub settlement_pnl: f64,
        pub best_exit_strategy: String,
        #[serde(default)]
        pub exit_strategy_pnl: HashMap<String, f64>,
    }

    // ── Alpha Run History types ──
    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct HistoryCategoryStats {
        pub trades: u32,
        pub wins: u32,
        pub losses: u32,
        pub pnl: f64,
        pub win_rate: f64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct AlphaRunSummary {
        pub run_tag: String,
        pub label: String,
        pub start_date: String,
        pub end_date: String,
        pub trades: u32,
        pub wins: u32,
        pub losses: u32,
        pub win_rate: f64,
        pub pnl: f64,
        pub fees: f64,
        pub avg_pnl: f64,
        pub avg_win: f64,
        pub avg_loss: f64,
        pub fill_rate: f64,
        pub entry_orders_placed: u32,
        pub entry_orders_filled: u32,
        pub notes: String,
        pub categories: std::collections::HashMap<String, HistoryCategoryStats>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct AlphaHistory {
        pub runs: Vec<AlphaRunSummary>,
    }
}

use types::*;

// ═══════════════════════════════════════════════════════════════════
// Application state
// ═══════════════════════════════════════════════════════════════════

/// Which tab is active in the central panel
#[derive(Debug, Clone, Copy, PartialEq)]
enum CentralTab {
    Positions,
    Shadow,
    History,
    Terminal,
    Notes,
}

struct KalshiDashboard {
    /// API base URL (e.g. "http://127.0.0.1:9090")
    api_url: String,
    /// Latest dashboard data from the server
    data: Arc<Mutex<DashboardData>>,
    /// Connection status message
    status: Arc<Mutex<String>>,
    /// Command input text
    command_input: String,
    /// Command response log (newest first)
    command_log: Vec<(String, bool)>,
    /// Last poll time
    last_poll: Instant,
    /// Poll interval
    poll_interval: Duration,
    /// HTTP client (reused)
    client: reqwest::Client,
    /// Whether a poll is in-flight
    polling: Arc<Mutex<bool>>,
    /// Dark mode
    dark_mode: bool,
    /// Active central tab
    central_tab: CentralTab,
    /// Notes scratchpad text (persisted across sessions via egui persistence)
    notes_text: String,
    /// Terminal output lines (tail of bot log)
    terminal_lines: Arc<Mutex<Vec<String>>>,
    /// Log file path
    log_file_path: String,
    /// Last log file size (for incremental reads)
    last_log_size: Arc<Mutex<u64>>,
    /// Last terminal poll time
    last_terminal_poll: Instant,
    /// Auto-scroll terminal to bottom
    terminal_auto_scroll: bool,
    /// Alpha run history data
    history: Arc<Mutex<AlphaHistory>>,
    /// Whether a history poll is in-flight
    history_polling: Arc<Mutex<bool>>,
    /// Last history poll time
    last_history_poll: Instant,
}

impl KalshiDashboard {
    fn new(api_url: String, log_file: String) -> Self {
        let data = Arc::new(Mutex::new(DashboardData::default()));
        let status = Arc::new(Mutex::new("Connecting...".to_string()));

        Self {
            api_url,
            data,
            status,
            command_input: String::new(),
            command_log: Vec::new(),
            last_poll: Instant::now() - Duration::from_secs(10),
            poll_interval: Duration::from_secs(2),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
            polling: Arc::new(Mutex::new(false)),
            dark_mode: true,
            central_tab: CentralTab::Positions,
            notes_text: String::new(),
            terminal_lines: Arc::new(Mutex::new(Vec::new())),
            log_file_path: log_file,
            last_log_size: Arc::new(Mutex::new(0)),
            last_terminal_poll: Instant::now() - Duration::from_secs(10),
            terminal_auto_scroll: true,
            history: Arc::new(Mutex::new(AlphaHistory::default())),
            history_polling: Arc::new(Mutex::new(false)),
            last_history_poll: Instant::now() - Duration::from_secs(60),
        }
    }

    /// Start an async poll for dashboard data
    fn start_poll(&self, ctx: &egui::Context) {
        {
            let mut p = self.polling.lock().unwrap();
            if *p {
                return;
            }
            *p = true;
        }

        let url = format!("{}/api/dashboard", self.api_url);
        let client = self.client.clone();
        let data = Arc::clone(&self.data);
        let status = Arc::clone(&self.status);
        let polling = Arc::clone(&self.polling);
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            rt.block_on(async {
                match client.get(&url).send().await {
                    Ok(resp) => match resp.json::<DashboardData>().await {
                        Ok(new_data) => {
                            *status.lock().unwrap() = format!(
                                "Connected — {}",
                                new_data.last_updated
                            );
                            *data.lock().unwrap() = new_data;
                        }
                        Err(e) => {
                            *status.lock().unwrap() = format!("Parse error: {}", e);
                        }
                    },
                    Err(e) => {
                        *status.lock().unwrap() =
                            format!("Connection failed: {} — is the bot running?", e);
                    }
                }
                *polling.lock().unwrap() = false;
                ctx.request_repaint();
            });
        });
    }

    /// Poll the log file for new lines (incremental tail)
    fn poll_terminal(&self, _ctx: &egui::Context) {
        if self.log_file_path.is_empty() {
            return;
        }

        let path = self.log_file_path.clone();
        let lines = Arc::clone(&self.terminal_lines);
        let last_size = Arc::clone(&self.last_log_size);

        std::thread::spawn(move || {
            use std::io::{Read, Seek, SeekFrom};

            let Ok(mut file) = std::fs::File::open(&path) else {
                return;
            };
            let Ok(metadata) = file.metadata() else {
                return;
            };
            let current_size = metadata.len();
            let mut prev_size = last_size.lock().unwrap();

            if current_size <= *prev_size {
                if current_size < *prev_size {
                    // File was truncated/rotated — reset
                    *prev_size = 0;
                    lines.lock().unwrap().clear();
                } else {
                    return; // No new data
                }
            }

            // On first read, only read last 50KB to avoid loading huge log files
            let read_from = if *prev_size == 0 {
                current_size.saturating_sub(50_000)
            } else {
                *prev_size
            };

            if file.seek(SeekFrom::Start(read_from)).is_err() {
                return;
            }

            let mut buf = String::new();
            let bytes_to_read = (current_size - read_from) as usize;
            buf.reserve(bytes_to_read.min(100_000));
            if file.take(100_000).read_to_string(&mut buf).is_err() {
                return;
            }

            *prev_size = current_size;

            let new_lines: Vec<String> = buf.lines().map(|l| l.to_string()).collect();
            if !new_lines.is_empty() {
                let mut existing = lines.lock().unwrap();
                existing.extend(new_lines);
                // Keep only last 500 lines to avoid memory bloat
                if existing.len() > 500 {
                    let drain_count = existing.len() - 500;
                    existing.drain(..drain_count);
                }
            }
        });
    }

    /// Poll the API for alpha run history (every 30s, or on first load)
    fn poll_history(&self, ctx: &egui::Context) {
        {
            let mut p = self.history_polling.lock().unwrap();
            if *p {
                return;
            }
            *p = true;
        }

        let url = format!("{}/api/history", self.api_url);
        let client = self.client.clone();
        let history = Arc::clone(&self.history);
        let polling = Arc::clone(&self.history_polling);
        let ctx = ctx.clone();

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            rt.block_on(async {
                if let Ok(resp) = client.get(&url).send().await {
                    if let Ok(data) = resp.json::<AlphaHistory>().await {
                        *history.lock().unwrap() = data;
                    }
                }
                *polling.lock().unwrap() = false;
                ctx.request_repaint();
            });
        });
    }

    /// Send a command to the server
    fn send_command(&mut self, ctx: &egui::Context) {
        let input = self.command_input.trim().to_string();
        if input.is_empty() {
            return;
        }

        let parts: Vec<&str> = input.split_whitespace().collect();
        let command = parts[0].to_string();
        let args: Vec<String> = parts[1..].iter().map(|s| s.to_string()).collect();

        let cmd = DashboardCommand { command, args };
        let url = format!("{}/api/command", self.api_url);
        let client = self.client.clone();
        let log_entry = input.clone();
        let command_log_ref = Arc::new(Mutex::new(None::<(String, bool)>));
        let log_ref = Arc::clone(&command_log_ref);
        let ctx2 = ctx.clone();

        self.command_input.clear();

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            rt.block_on(async {
                let result = match client.post(&url).json(&cmd).send().await {
                    Ok(resp) => match resp.json::<CommandResponse>().await {
                        Ok(r) => (
                            format!("> {} → {}", log_entry, r.message),
                            r.success,
                        ),
                        Err(e) => (format!("> {} → Parse error: {}", log_entry, e), false),
                    },
                    Err(e) => (format!("> {} → Error: {}", log_entry, e), false),
                };
                *log_ref.lock().unwrap() = Some(result);
                ctx2.request_repaint();
            });
        });

        self.command_log
            .insert(0, (format!("> {} (sending...)", input), true));
    }
}

// ═══════════════════════════════════════════════════════════════════
// Color helpers
// ═══════════════════════════════════════════════════════════════════

fn pnl_color(pnl: f64) -> egui::Color32 {
    if pnl > 0.01 {
        egui::Color32::from_rgb(80, 220, 100)
    } else if pnl < -0.01 {
        egui::Color32::from_rgb(240, 80, 80)
    } else {
        egui::Color32::from_rgb(180, 180, 180)
    }
}

fn pnl_color_pct(pct: f64) -> egui::Color32 {
    if pct > 0.5 {
        egui::Color32::from_rgb(80, 220, 100)
    } else if pct < -0.5 {
        egui::Color32::from_rgb(240, 80, 80)
    } else {
        egui::Color32::from_rgb(180, 180, 180)
    }
}

fn win_emoji(is_win: bool) -> &'static str {
    if is_win { "✅" } else { "❌" }
}

fn status_dot(color: &str) -> egui::Color32 {
    match color {
        "green" => egui::Color32::from_rgb(80, 220, 100),
        "red" => egui::Color32::from_rgb(240, 80, 80),
        "stale" => egui::Color32::from_rgb(200, 200, 50),
        "pending" => egui::Color32::from_rgb(100, 100, 100),
        _ => egui::Color32::from_rgb(180, 180, 180),
    }
}

fn category_color(cat: &str) -> egui::Color32 {
    match cat {
        "Crypto" => egui::Color32::from_rgb(255, 180, 50),
        "Finance" => egui::Color32::from_rgb(100, 180, 255),
        "Weather" => egui::Color32::from_rgb(100, 220, 200),
        "Economics" => egui::Color32::from_rgb(200, 150, 255),
        "Politics" => egui::Color32::from_rgb(255, 120, 120),
        "Sports" => egui::Color32::from_rgb(140, 220, 80),
        "Culture" => egui::Color32::from_rgb(220, 180, 140),
        _ => egui::Color32::from_rgb(150, 150, 150),
    }
}

fn category_short(cat: &str) -> &str {
    match cat {
        "Crypto" => "🪙",
        "Finance" => "📈",
        "Weather" => "🌤",
        "Economics" => "📊",
        "Politics" => "🏛",
        "Sports" => "⚽",
        "Culture" => "🎭",
        _ => "•",
    }
}

// ═══════════════════════════════════════════════════════════════════
// egui App implementation
// ═══════════════════════════════════════════════════════════════════

impl eframe::App for KalshiDashboard {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "notes_text", &self.notes_text);
        eframe::set_value(storage, "dark_mode", &self.dark_mode);
        eframe::set_value(storage, "log_file_path", &self.log_file_path);
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // ── Auto-poll for new data ──
        if self.last_poll.elapsed() >= self.poll_interval {
            self.last_poll = Instant::now();
            self.start_poll(ctx);
        }

        // ── Poll terminal log ──
        if self.last_terminal_poll.elapsed() >= Duration::from_secs(1) {
            self.last_terminal_poll = Instant::now();
            self.poll_terminal(ctx);
        }

        // ── Poll history (every 30s) ──
        if self.last_history_poll.elapsed() >= Duration::from_secs(30) {
            self.last_history_poll = Instant::now();
            self.poll_history(ctx);
        }

        ctx.request_repaint_after(Duration::from_millis(500));

        if self.dark_mode {
            ctx.set_visuals(egui::Visuals::dark());
        } else {
            ctx.set_visuals(egui::Visuals::light());
        }

        let data = self.data.lock().unwrap().clone();
        let status = self.status.lock().unwrap().clone();

        // ══════════════════════════════════════════════════════════
        // TOP PANEL — Header / Status Bar + Tabs
        // ══════════════════════════════════════════════════════════
        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("📊 Kalshi Bot Dashboard");
                ui.separator();
                ui.label(
                    egui::RichText::new(format!("[{}]", data.run_tag))
                        .color(egui::Color32::from_rgb(130, 180, 255))
                        .strong(),
                );
                ui.separator();

                // Tab bar
                let tab_btn = |ui: &mut egui::Ui, label: &str, tab: CentralTab, current: &mut CentralTab| {
                    let is_sel = *current == tab;
                    if ui.selectable_label(is_sel, egui::RichText::new(label).strong()).clicked() {
                        *current = tab;
                    }
                };
                tab_btn(ui, "📋 Positions", CentralTab::Positions, &mut self.central_tab);
                tab_btn(ui, "👻 Shadow", CentralTab::Shadow, &mut self.central_tab);
                tab_btn(ui, "� History", CentralTab::History, &mut self.central_tab);
                tab_btn(ui, "�🖥 Terminal", CentralTab::Terminal, &mut self.central_tab);
                tab_btn(ui, "📝 Notes", CentralTab::Notes, &mut self.central_tab);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let is_connected = status.starts_with("Connected");
                    let dot_color = if is_connected {
                        egui::Color32::from_rgb(80, 220, 100)
                    } else {
                        egui::Color32::from_rgb(240, 80, 80)
                    };
                    ui.colored_label(dot_color, "●");
                    ui.label(
                        egui::RichText::new(&status)
                            .small()
                            .color(egui::Color32::from_rgb(150, 150, 150)),
                    );
                });
            });
        });

        // ══════════════════════════════════════════════════════════
        // BOTTOM PANEL — Command Bar
        // ══════════════════════════════════════════════════════════
        egui::TopBottomPanel::bottom("command_bar")
            .min_height(60.0)
            .show(ctx, |ui| {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Command:");
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.command_input)
                            .desired_width(400.0)
                            .hint_text("e.g. close_position KXBTCD-... | status | help"),
                    );
                    if ui.button("Send").clicked()
                        || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        self.send_command(ctx);
                    }
                    ui.separator();
                    ui.checkbox(&mut self.dark_mode, "Dark");
                });

                // Command log (last 3, compact)
                if !self.command_log.is_empty() {
                    for (msg, ok) in self.command_log.iter().take(3) {
                        let color = if *ok {
                            egui::Color32::from_rgb(130, 200, 130)
                        } else {
                            egui::Color32::from_rgb(240, 120, 120)
                        };
                        ui.label(egui::RichText::new(msg).color(color).small());
                    }
                }
            });

        // ══════════════════════════════════════════════════════════
        // LEFT PANEL — Summary / Stats / Category Breakdown
        // ══════════════════════════════════════════════════════════
        egui::SidePanel::left("summary_panel")
            .default_width(260.0)
            .resizable(true)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("Run Summary");
                    ui.separator();

                    let s = &data.summary;

                    // Current run
                    if !s.run_tag.is_empty() {
                        ui.label(
                            egui::RichText::new(format!("Run: {}", s.run_tag))
                                .color(egui::Color32::from_rgb(130, 180, 255))
                                .strong(),
                        );
                        ui.horizontal(|ui| {
                            ui.label(format!("{} trades", s.run_trades));
                            ui.label(format!("{}W / {}L", s.run_wins, s.run_losses));
                        });
                        ui.horizontal(|ui| {
                            ui.label("Win rate:");
                            ui.label(
                                egui::RichText::new(format!("{:.0}%", s.run_win_rate))
                                    .color(pnl_color_pct(s.run_win_rate - 50.0))
                                    .strong(),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("P&L:");
                            ui.label(
                                egui::RichText::new(format!("${:+.2}", s.run_pnl))
                                    .color(pnl_color(s.run_pnl))
                                    .strong()
                                    .size(16.0),
                            );
                        });
                        ui.separator();
                    }

                    // All-runs
                    ui.label(egui::RichText::new("All Runs").strong());
                    ui.horizontal(|ui| {
                        ui.label(format!("{} trades", s.all_trades));
                        ui.label(format!("{}W / {}L", s.all_wins, s.all_losses));
                    });
                    ui.horizontal(|ui| {
                        ui.label("Win rate:");
                        ui.label(
                            egui::RichText::new(format!("{:.0}%", s.all_win_rate))
                                .color(pnl_color_pct(s.all_win_rate - 50.0))
                                .strong(),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("P&L:");
                        ui.label(
                            egui::RichText::new(format!("${:+.2}", s.all_pnl))
                                .color(pnl_color(s.all_pnl))
                                .strong()
                                .size(16.0),
                        );
                    });

                    ui.separator();
                    ui.label(egui::RichText::new("Portfolio").strong());
                    ui.horizontal(|ui| {
                        ui.label("Open cost:");
                        ui.label(format!("${:.2} ({} pos)", s.open_cost, s.open_count));
                    });
                    if s.has_unrealized {
                        ui.horizontal(|ui| {
                            ui.label("Unrealized:");
                            ui.label(
                                egui::RichText::new(format!("${:+.2}", s.unrealized_pnl))
                                    .color(pnl_color(s.unrealized_pnl))
                                    .strong(),
                            );
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.label("Fees:");
                        ui.label(format!("${:.2}", s.total_fees));
                    });
                    ui.horizontal(|ui| {
                        ui.label("All-time:");
                        ui.label(
                            egui::RichText::new(format!("${:+.2}", s.all_time_pnl))
                                .color(pnl_color(s.all_time_pnl))
                                .strong()
                                .size(18.0),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label(format!("Daily ({}):", s.trading_date));
                        ui.label(
                            egui::RichText::new(format!("${:+.2}", s.daily_pnl))
                                .color(pnl_color(s.daily_pnl))
                                .strong(),
                        );
                    });

                    // ── Category Breakdown ──
                    if !data.category_stats.is_empty() {
                        ui.separator();
                        ui.label(egui::RichText::new("Category Breakdown").strong());

                        let mut cats: Vec<_> = data.category_stats.values().collect();
                        cats.sort_by(|a, b| {
                            b.pnl.partial_cmp(&a.pnl).unwrap_or(std::cmp::Ordering::Equal)
                        });

                        for cs in &cats {
                            let color = category_color(&cs.category);
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} {}",
                                        category_short(&cs.category),
                                        cs.category
                                    ))
                                    .color(color)
                                    .strong(),
                                );
                            });
                            ui.indent(format!("cat_{}", cs.category), |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(format!("{} trades", cs.trades));
                                    if cs.trades > 0 {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{:.0}% WR",
                                                cs.win_rate * 100.0
                                            ))
                                            .color(pnl_color_pct(cs.win_rate * 100.0 - 50.0)),
                                        );
                                    }
                                });
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!("${:+.2}", cs.pnl))
                                            .color(pnl_color(cs.pnl))
                                            .strong(),
                                    );
                                    if cs.open_count > 0 {
                                        ui.label(format!("({} open)", cs.open_count));
                                    }
                                });
                            });
                        }
                    }

                    // ── Fill Stats (collapsible to save space) ──
                    ui.separator();
                    ui.collapsing("Maker Fill Stats", |ui| {
                        let f = &data.fill_stats;
                        if f.entry_placed > 0 || f.exit_placed > 0 {
                            ui.label(format!(
                                "Entries: {} → {} ({:.1}%)",
                                f.entry_placed, f.entry_filled, f.entry_fill_rate_pct
                            ));
                            ui.label(format!(
                                "Contracts: {}/{} ({:.1}%)",
                                f.entry_contracts_filled,
                                f.entry_contracts_requested,
                                f.entry_contract_fill_rate_pct
                            ));
                            ui.label(format!(
                                "Exits: {} → {} ({:.1}%)",
                                f.exit_placed, f.exit_filled, f.exit_fill_rate_pct
                            ));
                            ui.label(format!("IOC fallbacks: {}", f.ioc_fallbacks));
                            ui.label(format!(
                                "Canceled: {} (partial: {})",
                                f.orders_canceled, f.partial_fill_cancels
                            ));
                            ui.label(format!("Reprices: {}", f.reprices));
                            ui.label(format!("Avg fill: {}", f.avg_fill_time));
                            ui.label(format!(
                                "Fill src: WS {} / REST {}",
                                f.ws_fills, f.rest_fills
                            ));
                            ui.label(format!("Rejections: {}", f.maker_rejections));
                            ui.label(format!("Fees: ${:.2}", f.total_fees));
                        } else {
                            ui.label(
                                egui::RichText::new("No fills yet")
                                    .color(egui::Color32::from_rgb(120, 120, 120)),
                            );
                        }
                    });
                });
            });

        // ══════════════════════════════════════════════════════════
        // CENTRAL PANEL — Tabbed: Positions / History / Terminal / Notes
        // ══════════════════════════════════════════════════════════
        egui::CentralPanel::default().show(ctx, |ui| {
            match self.central_tab {
                CentralTab::Positions => self.render_positions_tab(ui, &data),
                CentralTab::Shadow => self.render_shadow_tab(ui, &data),
                CentralTab::History => self.render_history_tab(ui),
                CentralTab::Terminal => self.render_terminal_tab(ui),
                CentralTab::Notes => self.render_notes_tab(ui),
            }
        });
    }
}

impl KalshiDashboard {
    // ── Positions Tab ─────────────────────────────────────────────

    fn render_positions_tab(&self, ui: &mut egui::Ui, data: &DashboardData) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            // ── Open Positions ──
            ui.heading("Open Positions");
            if data.open.is_empty() {
                ui.label(
                    egui::RichText::new("No open positions")
                        .color(egui::Color32::from_rgb(120, 120, 120)),
                );
            } else {
                egui::Grid::new("open_positions_grid")
                    .striped(true)
                    .min_col_width(40.0)
                    .show(ui, |ui| {
                        // Header
                        ui.label(egui::RichText::new("").strong());
                        ui.label(egui::RichText::new("Cat").strong());
                        ui.label(egui::RichText::new("Ticker").strong());
                        ui.label(egui::RichText::new("Side").strong());
                        ui.label(egui::RichText::new("Qty").strong());
                        ui.label(egui::RichText::new("Entry").strong());
                        ui.label(egui::RichText::new("YES").strong());
                        ui.label(egui::RichText::new("NO").strong());
                        ui.label(egui::RichText::new("P&L").strong());
                        ui.label(egui::RichText::new("%").strong());
                        ui.end_row();

                        for pos in &data.open {
                            let color = status_dot(&pos.status_color);
                            ui.label(egui::RichText::new("●").color(color));
                            // Category
                            ui.label(
                                egui::RichText::new(category_short(&pos.category))
                                    .color(category_color(&pos.category)),
                            );
                            ui.label(&pos.ticker);
                            let side_color = if pos.side == "YES" {
                                egui::Color32::from_rgb(80, 200, 120)
                            } else {
                                egui::Color32::from_rgb(240, 140, 80)
                            };
                            ui.label(egui::RichText::new(&pos.side).color(side_color).strong());
                            ui.label(format!("{:.0}", pos.qty));
                            ui.label(format!("{:.0}¢", pos.entry_cents));
                            if pos.has_live_data {
                                ui.label(format!("{:.0}¢", pos.yes_cents));
                                ui.label(format!("{:.0}¢", pos.no_cents));
                                ui.label(
                                    egui::RichText::new(format!("${:+.2}", pos.pnl))
                                        .color(pnl_color(pos.pnl))
                                        .strong(),
                                );
                                ui.label(
                                    egui::RichText::new(format!("{:+.1}%", pos.pnl_pct))
                                        .color(pnl_color(pos.pnl)),
                                );
                            } else {
                                ui.label("--");
                                ui.label("--");
                                ui.label("--");
                                ui.label("--");
                            }
                            ui.end_row();
                        }
                    });
            }

            // ── Parked Positions ──
            if !data.parked.is_empty() {
                ui.separator();
                ui.heading("Parked Positions");
                egui::Grid::new("parked_positions_grid")
                    .striped(true)
                    .min_col_width(40.0)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new("").strong());
                        ui.label(egui::RichText::new("Cat").strong());
                        ui.label(egui::RichText::new("Ticker").strong());
                        ui.label(egui::RichText::new("Side").strong());
                        ui.label(egui::RichText::new("Qty").strong());
                        ui.label(egui::RichText::new("Entry").strong());
                        ui.label(egui::RichText::new("YES").strong());
                        ui.label(egui::RichText::new("NO").strong());
                        ui.label(egui::RichText::new("P&L").strong());
                        ui.label(egui::RichText::new("%").strong());
                        ui.end_row();

                        for pos in &data.parked {
                            ui.label(
                                egui::RichText::new("🅿")
                                    .color(egui::Color32::from_rgb(100, 150, 255)),
                            );
                            ui.label(
                                egui::RichText::new(category_short(&pos.category))
                                    .color(category_color(&pos.category)),
                            );
                            ui.label(&pos.ticker);
                            ui.label(&pos.side);
                            ui.label(format!("{:.0}", pos.qty));
                            ui.label(format!("{:.0}¢", pos.entry_cents));
                            if pos.has_live_data {
                                ui.label(format!("{:.0}¢", pos.yes_cents));
                                ui.label(format!("{:.0}¢", pos.no_cents));
                                ui.label(
                                    egui::RichText::new(format!("${:+.2}", pos.pnl))
                                        .color(pnl_color(pos.pnl))
                                        .strong(),
                                );
                                ui.label(
                                    egui::RichText::new(format!("{:+.1}%", pos.pnl_pct))
                                        .color(pnl_color(pos.pnl)),
                                );
                            } else {
                                ui.label("--");
                                ui.label("--");
                                ui.label("--");
                                ui.label("--");
                            }
                            ui.end_row();
                        }
                    });
            }

            // ── Pending Orders ──
            if !data.pending_orders.is_empty() {
                ui.separator();
                ui.heading("Pending Maker Orders");
                egui::Grid::new("pending_orders_grid")
                    .striped(true)
                    .min_col_width(40.0)
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new("Ticker").strong());
                        ui.label(egui::RichText::new("Act").strong());
                        ui.label(egui::RichText::new("Side").strong());
                        ui.label(egui::RichText::new("Price").strong());
                        ui.label(egui::RichText::new("Qty").strong());
                        ui.label(egui::RichText::new("Fill%").strong());
                        ui.label(egui::RichText::new("Age").strong());
                        ui.label(egui::RichText::new("Status").strong());
                        ui.end_row();

                        for o in &data.pending_orders {
                            ui.label(&o.ticker);
                            ui.label(o.action.to_uppercase());
                            ui.label(o.side.to_uppercase());
                            ui.label(format!("{}¢", o.price_cents));
                            ui.label(format!("{}", o.total_count));
                            ui.label(format!("{:.0}%", o.fill_pct));
                            ui.label(&o.age_str);
                            ui.label(&o.status);
                            ui.end_row();
                        }
                    });
            }

            // ── Resolved Positions (scrollable with fixed max height) ──
            ui.separator();
            let resolved_count = data.resolved.len();
            let current_run_count = data.resolved.iter().filter(|p| p.in_current_run).count();
            ui.heading(format!(
                "Resolved Positions ({} total, {} this run)",
                resolved_count, current_run_count
            ));

            if data.resolved.is_empty() {
                ui.label(
                    egui::RichText::new("No resolved positions yet")
                        .color(egui::Color32::from_rgb(120, 120, 120)),
                );
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("resolved_scroll")
                    .max_height(300.0)
                    .show(ui, |ui| {
                        egui::Grid::new("resolved_positions_grid")
                            .striped(true)
                            .min_col_width(40.0)
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new("").strong());
                                ui.label(egui::RichText::new("Cat").strong());
                                ui.label(egui::RichText::new("Ticker").strong());
                                ui.label(egui::RichText::new("P&L").strong());
                                ui.label(egui::RichText::new("%").strong());
                                ui.label(egui::RichText::new("Fees").strong());
                                ui.label(egui::RichText::new("Closed").strong());
                                ui.end_row();

                                for pos in &data.resolved {
                                    let alpha = if pos.in_current_run { 255 } else { 120 };
                                    ui.label(
                                        egui::RichText::new(win_emoji(pos.is_win))
                                            .color(egui::Color32::from_white_alpha(alpha)),
                                    );
                                    ui.label(
                                        egui::RichText::new(category_short(&pos.category))
                                            .color(category_color(&pos.category)),
                                    );
                                    ui.label(
                                        egui::RichText::new(&pos.ticker)
                                            .color(egui::Color32::from_white_alpha(alpha)),
                                    );
                                    ui.label(
                                        egui::RichText::new(format!("${:+.2}", pos.pnl))
                                            .color(pnl_color(pos.pnl))
                                            .strong(),
                                    );
                                    ui.label(
                                        egui::RichText::new(format!("{:+.1}%", pos.pnl_pct))
                                            .color(pnl_color(pos.pnl)),
                                    );
                                    ui.label(format!("${:.2}", pos.fees));
                                    ui.label(&pos.closed_at);
                                    ui.end_row();
                                }
                            });
                    });
            }
        });
    }

    // ── Shadow Tab ────────────────────────────────────────────────

    fn render_shadow_tab(&self, ui: &mut egui::Ui, data: &DashboardData) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            // ── Summary Stats ──
            ui.heading("👻 Shadow Trading System");
            ui.add_space(4.0);

            if let Some(ref summary) = data.shadow_summary {
                egui::Grid::new("shadow_summary_grid")
                    .num_columns(2)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new("Open positions:").strong());
                        ui.label(format!("{}", summary.open_count));
                        ui.end_row();

                        ui.label(egui::RichText::new("Total opened:").strong());
                        ui.label(format!("{}", summary.total_opened));
                        ui.end_row();

                        ui.label(egui::RichText::new("Total resolved:").strong());
                        ui.label(format!("{}", summary.total_resolved));
                        ui.end_row();

                        ui.label(egui::RichText::new("Win / Loss:").strong());
                        ui.label(format!("{}W / {}L", summary.wins, summary.losses));
                        ui.end_row();

                        ui.label(egui::RichText::new("Win rate:").strong());
                        let wr_color = if summary.win_rate >= 50.0 {
                            egui::Color32::from_rgb(80, 220, 100)
                        } else if summary.total_resolved > 0 {
                            egui::Color32::from_rgb(240, 80, 80)
                        } else {
                            egui::Color32::from_rgb(180, 180, 180)
                        };
                        ui.label(
                            egui::RichText::new(format!("{:.1}%", summary.win_rate))
                                .color(wr_color)
                                .strong(),
                        );
                        ui.end_row();

                        ui.label(egui::RichText::new("Settlement P&L:").strong());
                        ui.label(
                            egui::RichText::new(format!("${:+.2}", summary.settlement_pnl))
                                .color(pnl_color(summary.settlement_pnl))
                                .strong()
                                .size(16.0),
                        );
                        ui.end_row();

                        if !summary.best_exit_strategy.is_empty() {
                            ui.label(egui::RichText::new("Best exit strategy:").strong());
                            ui.label(
                                egui::RichText::new(&summary.best_exit_strategy)
                                    .color(egui::Color32::from_rgb(130, 180, 255))
                                    .strong(),
                            );
                            ui.end_row();
                        }
                    });

                // ── Exit Strategy P&L Breakdown (collapsible) ──
                if !summary.exit_strategy_pnl.is_empty() {
                    ui.add_space(8.0);
                    ui.separator();

                    let best_pnl = summary.exit_strategy_pnl.values()
                        .cloned().fold(f64::NEG_INFINITY, f64::max);
                    let header_text = format!(
                        "Exit Strategy P&L  ({} strategies, best ${:+.2})",
                        summary.exit_strategy_pnl.len(), best_pnl
                    );

                    egui::CollapsingHeader::new(
                        egui::RichText::new(header_text).strong().size(15.0)
                    )
                    .id_salt("exit_strategy_pnl_collapse")
                    .default_open(false)
                    .show(ui, |ui| {
                        let mut strategies: Vec<(&String, &f64)> =
                            summary.exit_strategy_pnl.iter().collect();
                        strategies.sort_by(|a, b| {
                            b.1.partial_cmp(a.1).unwrap_or(std::cmp::Ordering::Equal)
                        });

                        let max_abs = strategies
                            .iter()
                            .map(|(_, v)| v.abs())
                            .fold(0.0f64, f64::max)
                            .max(1.0);

                        for (name, pnl) in &strategies {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(format!("{:>20}", name))
                                        .monospace()
                                        .color(egui::Color32::from_rgb(180, 180, 220)),
                                );

                                let bar_width = (pnl.abs() / max_abs * 200.0) as f32;
                                let bar_color = if **pnl >= 0.0 {
                                    egui::Color32::from_rgb(80, 220, 100)
                                } else {
                                    egui::Color32::from_rgb(240, 80, 80)
                                };
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(bar_width.max(2.0), 14.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter()
                                    .rect_filled(rect, egui::Rounding::same(2.0), bar_color);

                                ui.label(
                                    egui::RichText::new(format!("${:+.2}", pnl))
                                        .color(pnl_color(**pnl))
                                        .strong(),
                                );
                            });
                        }
                    });
                }
            } else {
                ui.label(
                    egui::RichText::new("No shadow summary data yet — waiting for positions to resolve...")
                        .color(egui::Color32::from_rgb(120, 120, 120)),
                );
            }

            // ── Open Shadow Positions ──
            ui.add_space(8.0);
            ui.separator();
            ui.heading(format!(
                "Open Shadow Positions ({})",
                data.shadow_open.len()
            ));

            if data.shadow_open.is_empty() {
                ui.label(
                    egui::RichText::new("No open shadow positions")
                        .color(egui::Color32::from_rgb(120, 120, 120)),
                );
            } else {
                // Category summary line
                let mut cat_counts: std::collections::HashMap<&str, usize> =
                    std::collections::HashMap::new();
                for p in &data.shadow_open {
                    *cat_counts.entry(p.category.as_str()).or_insert(0) += 1;
                }
                let mut cats: Vec<(&&str, &usize)> = cat_counts.iter().collect();
                cats.sort_by(|a, b| b.1.cmp(a.1));
                let cat_line: String = cats
                    .iter()
                    .map(|(c, n)| format!("{} {} {}", category_short(c), c, n))
                    .collect::<Vec<_>>()
                    .join("  ");
                ui.label(
                    egui::RichText::new(cat_line)
                        .small()
                        .color(egui::Color32::from_rgb(150, 150, 150)),
                );
                ui.add_space(4.0);

                egui::ScrollArea::vertical()
                    .id_salt("shadow_open_scroll")
                    .max_height(500.0)
                    .show(ui, |ui| {
                        egui::Grid::new("shadow_open_grid")
                            .striped(true)
                            .min_col_width(35.0)
                            .show(ui, |ui| {
                                // Header
                                ui.label(egui::RichText::new("Cat").strong());
                                ui.label(egui::RichText::new("Ticker").strong());
                                ui.label(egui::RichText::new("Side").strong());
                                ui.label(egui::RichText::new("Entry").strong());
                                ui.label(egui::RichText::new("Now").strong());
                                ui.label(egui::RichText::new("P&L").strong());
                                ui.label(egui::RichText::new("%").strong());
                                ui.label(egui::RichText::new("Edge").strong());
                                ui.label(egui::RichText::new("Exits").strong());
                                ui.label(egui::RichText::new("Blocked By").strong());
                                ui.end_row();

                                for pos in &data.shadow_open {
                                    ui.label(
                                        egui::RichText::new(category_short(&pos.category))
                                            .color(category_color(&pos.category)),
                                    );
                                    // Ticker: highlight if also live
                                    let ticker_color = if pos.is_also_live {
                                        egui::Color32::from_rgb(80, 220, 100)
                                    } else {
                                        egui::Color32::from_rgb(200, 200, 200)
                                    };
                                    ui.label(egui::RichText::new(&pos.ticker).color(ticker_color));
                                    let side_color = if pos.side == "YES" {
                                        egui::Color32::from_rgb(80, 200, 120)
                                    } else {
                                        egui::Color32::from_rgb(240, 140, 80)
                                    };
                                    ui.label(
                                        egui::RichText::new(&pos.side).color(side_color).strong(),
                                    );
                                    ui.label(format!("{}¢", pos.entry_cents));
                                    ui.label(format!("{}¢", pos.current_cents));
                                    ui.label(
                                        egui::RichText::new(format!("${:+.2}", pos.pnl))
                                            .color(pnl_color(pos.pnl))
                                            .strong(),
                                    );
                                    ui.label(
                                        egui::RichText::new(format!("{:+.1}%", pos.pnl_pct))
                                            .color(pnl_color(pos.pnl)),
                                    );
                                    ui.label(
                                        egui::RichText::new(format!("{:.1}%", pos.edge * 100.0))
                                            .color(egui::Color32::from_rgb(130, 180, 255)),
                                    );
                                    ui.label(format!("{}", pos.exit_crossings_count));
                                    if pos.blocked_by.is_empty() {
                                        ui.label(
                                            egui::RichText::new("(live)")
                                                .color(egui::Color32::from_rgb(80, 220, 100))
                                                .small(),
                                        );
                                    } else {
                                        ui.label(
                                            egui::RichText::new(&pos.blocked_by)
                                                .color(egui::Color32::from_rgb(240, 180, 80))
                                                .small(),
                                        );
                                    }
                                    ui.end_row();
                                }
                            });
                    });
            }

            // ── Resolved Shadow Positions ──
            ui.add_space(8.0);
            ui.separator();
            let total_resolved_label = if let Some(ref s) = data.shadow_summary {
                format!("Resolved Shadow Positions ({} of {} total)", data.shadow_resolved.len(), s.total_resolved)
            } else {
                format!("Resolved Shadow Positions ({})", data.shadow_resolved.len())
            };
            ui.heading(total_resolved_label);

            if data.shadow_resolved.is_empty() {
                ui.label(
                    egui::RichText::new("No resolved shadow positions yet")
                        .color(egui::Color32::from_rgb(120, 120, 120)),
                );
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("shadow_resolved_scroll")
                    .max_height(500.0)
                    .show(ui, |ui| {
                        egui::Grid::new("shadow_resolved_grid")
                            .striped(true)
                            .min_col_width(35.0)
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new("").strong());
                                ui.label(egui::RichText::new("Cat").strong());
                                ui.label(egui::RichText::new("Ticker").strong());
                                ui.label(egui::RichText::new("Side").strong());
                                ui.label(egui::RichText::new("Entry").strong());
                                ui.label(egui::RichText::new("P&L").strong());
                                ui.label(egui::RichText::new("Blocked By").strong());
                                ui.label(egui::RichText::new("Exits Hit").strong());
                                ui.label(egui::RichText::new("Closed").strong());
                                ui.end_row();

                                for pos in &data.shadow_resolved {
                                    ui.label(win_emoji(pos.is_win));
                                    ui.label(
                                        egui::RichText::new(category_short(&pos.category))
                                            .color(category_color(&pos.category)),
                                    );
                                    let ticker_color = if pos.was_also_live {
                                        egui::Color32::from_rgb(80, 220, 100)
                                    } else {
                                        egui::Color32::from_rgb(200, 200, 200)
                                    };
                                    ui.label(egui::RichText::new(&pos.ticker).color(ticker_color));
                                    ui.label(&pos.side);
                                    ui.label(format!("{}¢", pos.entry_cents));
                                    ui.label(
                                        egui::RichText::new(format!("${:+.2}", pos.pnl))
                                            .color(pnl_color(pos.pnl))
                                            .strong(),
                                    );
                                    if pos.blocked_by.is_empty() {
                                        ui.label(
                                            egui::RichText::new("(live)")
                                                .color(egui::Color32::from_rgb(80, 220, 100))
                                                .small(),
                                        );
                                    } else {
                                        ui.label(
                                            egui::RichText::new(&pos.blocked_by)
                                                .color(egui::Color32::from_rgb(240, 180, 80))
                                                .small(),
                                        );
                                    }
                                    // Exit crossings summary
                                    let exits_str = if pos.exit_crossings.is_empty() {
                                        "—".to_string()
                                    } else {
                                        format!("{} hits", pos.exit_crossings.len())
                                    };
                                    ui.label(
                                        egui::RichText::new(exits_str)
                                            .small()
                                            .color(egui::Color32::from_rgb(150, 150, 150)),
                                    );
                                    ui.label(
                                        egui::RichText::new(&pos.closed_at)
                                            .small()
                                            .color(egui::Color32::from_rgb(150, 150, 150)),
                                    );
                                    ui.end_row();
                                }
                            });
                    });
            }
        });
    }

    // ── History Tab ───────────────────────────────────────────────

    fn render_history_tab(&self, ui: &mut egui::Ui) {
        let history = self.history.lock().unwrap().clone();

        if history.runs.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    egui::RichText::new("No history data yet — waiting for data from API...")
                        .color(egui::Color32::from_rgb(120, 120, 120))
                        .size(14.0),
                );
            });
            return;
        }

        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.heading("📜 Alpha Run History");
            ui.label(
                egui::RichText::new(format!("{} runs tracked", history.runs.len()))
                    .small()
                    .color(egui::Color32::from_rgb(150, 150, 150)),
            );
            ui.add_space(8.0);

            // ── Comparison Table ──
            ui.label(egui::RichText::new("Run Comparison").strong().size(16.0));
            ui.add_space(4.0);

            egui::Grid::new("history_comparison_grid")
                .striped(true)
                .min_col_width(60.0)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    // Header
                    ui.label(egui::RichText::new("Run").strong());
                    ui.label(egui::RichText::new("Dates").strong());
                    ui.label(egui::RichText::new("Trades").strong());
                    ui.label(egui::RichText::new("W/L").strong());
                    ui.label(egui::RichText::new("Win%").strong());
                    ui.label(egui::RichText::new("P&L").strong());
                    ui.label(egui::RichText::new("Avg P&L").strong());
                    ui.label(egui::RichText::new("Avg Win").strong());
                    ui.label(egui::RichText::new("Avg Loss").strong());
                    ui.label(egui::RichText::new("Fill%").strong());
                    ui.label(egui::RichText::new("Fees").strong());
                    ui.end_row();

                    for run in &history.runs {
                        ui.label(
                            egui::RichText::new(&run.run_tag)
                                .color(egui::Color32::from_rgb(130, 180, 255))
                                .strong(),
                        );
                        ui.label(format!("{} → {}", run.start_date, run.end_date));
                        ui.label(format!("{}", run.trades));
                        ui.label(format!("{}W/{}L", run.wins, run.losses));
                        ui.label(
                            egui::RichText::new(format!("{:.1}%", run.win_rate))
                                .color(pnl_color_pct(run.win_rate - 50.0)),
                        );
                        ui.label(
                            egui::RichText::new(format!("${:+.2}", run.pnl))
                                .color(pnl_color(run.pnl))
                                .strong(),
                        );
                        ui.label(
                            egui::RichText::new(format!("${:+.2}", run.avg_pnl))
                                .color(pnl_color(run.avg_pnl)),
                        );
                        ui.label(
                            egui::RichText::new(format!("${:+.2}", run.avg_win))
                                .color(egui::Color32::from_rgb(80, 220, 100)),
                        );
                        ui.label(
                            egui::RichText::new(format!("${:+.2}", run.avg_loss))
                                .color(egui::Color32::from_rgb(240, 80, 80)),
                        );
                        if run.fill_rate > 0.0 {
                            ui.label(format!("{:.1}%", run.fill_rate));
                        } else {
                            ui.label("--");
                        }
                        ui.label(format!("${:.2}", run.fees));
                        ui.end_row();
                    }
                });

            ui.add_space(16.0);
            ui.separator();

            // ── P&L Bar Chart ──
            ui.add_space(8.0);
            ui.label(egui::RichText::new("P&L by Run").strong().size(16.0));
            ui.add_space(4.0);

            let max_pnl = history
                .runs
                .iter()
                .map(|r| r.pnl.abs())
                .fold(0.0f64, f64::max)
                .max(1.0);

            for run in &history.runs {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{:>10}", run.run_tag))
                            .monospace()
                            .color(egui::Color32::from_rgb(130, 180, 255)),
                    );

                    let bar_width = (run.pnl.abs() / max_pnl * 300.0) as f32;
                    let bar_color = if run.pnl >= 0.0 {
                        egui::Color32::from_rgb(80, 220, 100)
                    } else {
                        egui::Color32::from_rgb(240, 80, 80)
                    };

                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(bar_width.max(2.0), 16.0),
                        egui::Sense::hover(),
                    );
                    ui.painter()
                        .rect_filled(rect, egui::Rounding::same(3.0), bar_color);

                    ui.label(
                        egui::RichText::new(format!("${:+.2}", run.pnl))
                            .color(pnl_color(run.pnl))
                            .strong(),
                    );
                });
            }

            ui.add_space(16.0);
            ui.separator();

            // ── Win Rate Bar Chart ──
            ui.add_space(8.0);
            ui.label(egui::RichText::new("Win Rate by Run").strong().size(16.0));
            ui.add_space(4.0);

            for run in &history.runs {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{:>10}", run.run_tag))
                            .monospace()
                            .color(egui::Color32::from_rgb(130, 180, 255)),
                    );

                    let bar_width = (run.win_rate / 100.0 * 300.0) as f32;
                    let bar_color = if run.win_rate >= 50.0 {
                        egui::Color32::from_rgb(80, 220, 100)
                    } else {
                        egui::Color32::from_rgb(240, 180, 80)
                    };

                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(bar_width.max(2.0), 16.0),
                        egui::Sense::hover(),
                    );
                    ui.painter()
                        .rect_filled(rect, egui::Rounding::same(3.0), bar_color);

                    ui.label(
                        egui::RichText::new(format!("{:.1}%", run.win_rate))
                            .color(pnl_color_pct(run.win_rate - 50.0))
                            .strong(),
                    );
                });
            }

            ui.add_space(16.0);
            ui.separator();

            // ── Fill Rate Bar Chart (only for runs with fill data) ──
            let fill_runs: Vec<&AlphaRunSummary> =
                history.runs.iter().filter(|r| r.fill_rate > 0.0).collect();
            if !fill_runs.is_empty() {
                ui.add_space(8.0);
                ui.label(egui::RichText::new("Fill Rate by Run").strong().size(16.0));
                ui.add_space(4.0);

                for run in &fill_runs {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("{:>10}", run.run_tag))
                                .monospace()
                                .color(egui::Color32::from_rgb(130, 180, 255)),
                        );

                        let bar_width = (run.fill_rate / 100.0 * 300.0) as f32;
                        let bar_color = egui::Color32::from_rgb(100, 180, 255);

                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(bar_width.max(2.0), 16.0),
                            egui::Sense::hover(),
                        );
                        ui.painter()
                            .rect_filled(rect, egui::Rounding::same(3.0), bar_color);

                        ui.label(format!(
                            "{:.1}% ({}/{})",
                            run.fill_rate, run.entry_orders_filled, run.entry_orders_placed
                        ));
                    });
                }

                ui.add_space(16.0);
                ui.separator();
            }

            // ── Category Breakdown per Run ──
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new("Category Breakdown by Run")
                    .strong()
                    .size(16.0),
            );
            ui.add_space(4.0);

            for run in &history.runs {
                if run.categories.is_empty() {
                    continue;
                }

                ui.collapsing(
                    egui::RichText::new(format!("{} — {}", run.run_tag, run.label))
                        .color(egui::Color32::from_rgb(130, 180, 255))
                        .strong(),
                    |ui| {
                        if !run.notes.is_empty() {
                            ui.label(
                                egui::RichText::new(&run.notes)
                                    .small()
                                    .color(egui::Color32::from_rgb(150, 150, 150))
                                    .italics(),
                            );
                            ui.add_space(4.0);
                        }

                        egui::Grid::new(format!("cat_grid_{}", run.run_tag))
                            .striped(true)
                            .min_col_width(50.0)
                            .spacing([10.0, 2.0])
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new("Category").strong());
                                ui.label(egui::RichText::new("Trades").strong());
                                ui.label(egui::RichText::new("W/L").strong());
                                ui.label(egui::RichText::new("Win%").strong());
                                ui.label(egui::RichText::new("P&L").strong());
                                ui.end_row();

                                let mut cats: Vec<(&String, &HistoryCategoryStats)> =
                                    run.categories.iter().collect();
                                cats.sort_by(|a, b| {
                                    b.1.pnl
                                        .partial_cmp(&a.1.pnl)
                                        .unwrap_or(std::cmp::Ordering::Equal)
                                });

                                for (name, cs) in &cats {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{} {}",
                                            category_short(name),
                                            name
                                        ))
                                        .color(category_color(name)),
                                    );
                                    ui.label(format!("{}", cs.trades));
                                    ui.label(format!("{}W/{}L", cs.wins, cs.losses));
                                    ui.label(
                                        egui::RichText::new(format!("{:.0}%", cs.win_rate))
                                            .color(pnl_color_pct(cs.win_rate - 50.0)),
                                    );
                                    ui.label(
                                        egui::RichText::new(format!("${:+.2}", cs.pnl))
                                            .color(pnl_color(cs.pnl))
                                            .strong(),
                                    );
                                    ui.end_row();
                                }
                            });
                    },
                );
            }

            // ── Cumulative P&L ──
            ui.add_space(16.0);
            ui.separator();
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new("Cumulative P&L Progression")
                    .strong()
                    .size(16.0),
            );
            ui.add_space(4.0);

            let mut cumulative = 0.0f64;
            for run in &history.runs {
                cumulative += run.pnl;
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{:>10}", run.run_tag))
                            .monospace()
                            .color(egui::Color32::from_rgb(130, 180, 255)),
                    );
                    ui.label(
                        egui::RichText::new(format!("${:+.2}", run.pnl))
                            .color(pnl_color(run.pnl)),
                    );
                    ui.label("→");
                    ui.label(
                        egui::RichText::new(format!("${:+.2} cumulative", cumulative))
                            .color(pnl_color(cumulative))
                            .strong(),
                    );
                });
            }
        });
    }

    // ── Terminal Tab ───────────────────────────────────────────────

    fn render_terminal_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("🖥 Bot Terminal Output");
            ui.separator();
            ui.checkbox(&mut self.terminal_auto_scroll, "Auto-scroll");
            ui.separator();
            if ui.button("Clear").clicked() {
                self.terminal_lines.lock().unwrap().clear();
            }
            ui.separator();
            ui.label("Log:");
            ui.add(
                egui::TextEdit::singleline(&mut self.log_file_path)
                    .desired_width(300.0)
                    .hint_text("path to bot log file"),
            );
        });
        ui.separator();

        let lines = self.terminal_lines.lock().unwrap().clone();
        if lines.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    egui::RichText::new(if self.log_file_path.is_empty() {
                        "Set the log file path above to see terminal output"
                    } else {
                        "Waiting for log output..."
                    })
                    .color(egui::Color32::from_rgb(120, 120, 120))
                    .size(14.0),
                );
            });
        } else {
            let scroll = egui::ScrollArea::vertical()
                .id_salt("terminal_scroll")
                .stick_to_bottom(self.terminal_auto_scroll)
                .auto_shrink([false; 2]);

            scroll.show(ui, |ui| {
                ui.style_mut().override_text_style = Some(egui::TextStyle::Monospace);
                for line in &lines {
                    let color = if line.contains("[Engine]") || line.contains("INFO") {
                        egui::Color32::from_rgb(180, 220, 180)
                    } else if line.contains("WARN") || line.contains("warn") {
                        egui::Color32::from_rgb(255, 200, 80)
                    } else if line.contains("ERROR") || line.contains("error") {
                        egui::Color32::from_rgb(255, 100, 100)
                    } else if line.contains("[Trade]") || line.contains("FILLED") {
                        egui::Color32::from_rgb(100, 200, 255)
                    } else if line.contains("weather") || line.contains("Weather") {
                        egui::Color32::from_rgb(100, 220, 200)
                    } else {
                        egui::Color32::from_rgb(190, 190, 190)
                    };
                    ui.label(egui::RichText::new(line).color(color).size(11.0));
                }
            });
        }
    }

    // ── Notes Tab ─────────────────────────────────────────────────

    fn render_notes_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("📝 Notes & Scratchpad");
            ui.separator();
            if ui.button("Copy All").clicked() {
                ui.output_mut(|o| o.copied_text = self.notes_text.clone());
            }
            if ui.button("Clear").clicked() {
                self.notes_text.clear();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(format!("{} chars", self.notes_text.len()))
                        .small()
                        .color(egui::Color32::from_rgb(120, 120, 120)),
                );
            });
        });
        ui.separator();
        ui.label(
            egui::RichText::new(
                "Type notes here — they persist across sessions. Use 'Copy All' to copy to clipboard.",
            )
            .small()
            .color(egui::Color32::from_rgb(150, 150, 150)),
        );
        ui.add_space(4.0);

        egui::ScrollArea::vertical()
            .id_salt("notes_scroll")
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.notes_text)
                        .desired_width(f32::INFINITY)
                        .desired_rows(30)
                        .font(egui::TextStyle::Monospace)
                        .hint_text(
                            "Write your notes, prompts, observations here...\n\n\
                             Examples:\n\
                             - Alpha10 observations\n\
                             - Copilot prompt snippets\n\
                             - Trade ideas\n\
                             - Strategy notes",
                        ),
                );
            });
    }
}

// ═══════════════════════════════════════════════════════════════════
// CLI argument parsing & entry point
// ═══════════════════════════════════════════════════════════════════

fn main() {
    let args: Vec<String> = std::env::args().collect();

    let mut host = "127.0.0.1".to_string();
    let mut port = "9090".to_string();
    let mut log_file = String::new();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--host" | "-h" => {
                if i + 1 < args.len() {
                    host = args[i + 1].clone();
                    i += 1;
                }
            }
            "--port" | "-p" => {
                if i + 1 < args.len() {
                    port = args[i + 1].clone();
                    i += 1;
                }
            }
            "--log" | "-l" => {
                if i + 1 < args.len() {
                    log_file = args[i + 1].clone();
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    // Auto-detect log file if not specified
    if log_file.is_empty() {
        if let Ok(entries) = std::fs::read_dir("data/logs") {
            let mut files: Vec<_> = entries
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_str()
                        .map(|n| n.starts_with("kalshi-bot-live-alpha"))
                        .unwrap_or(false)
                })
                .collect();
            files.sort_by_key(|f| f.metadata().ok().and_then(|m| m.modified().ok()));
            if let Some(latest) = files.last() {
                log_file = latest.path().to_string_lossy().to_string();
            }
        }
    }

    let api_url = format!("http://{}:{}", host, port);
    println!("Kalshi Dashboard GUI — connecting to {}", api_url);
    if !log_file.is_empty() {
        println!("Tailing log file: {}", log_file);
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1400.0, 900.0])
            .with_min_inner_size([1000.0, 650.0])
            .with_title("Kalshi Bot Dashboard"),
        ..Default::default()
    };

    eframe::run_native(
        "Kalshi Dashboard",
        options,
        Box::new(move |cc| {
            let mut app = KalshiDashboard::new(api_url, log_file);

            // Restore persisted state
            if let Some(storage) = cc.storage {
                if let Some(notes) = eframe::get_value::<String>(storage, "notes_text") {
                    app.notes_text = notes;
                }
                if let Some(dm) = eframe::get_value::<bool>(storage, "dark_mode") {
                    app.dark_mode = dm;
                }
                if let Some(lf) = eframe::get_value::<String>(storage, "log_file_path") {
                    if !lf.is_empty() && app.log_file_path.is_empty() {
                        app.log_file_path = lf;
                    }
                }
            }

            Ok(Box::new(app))
        }),
    )
    .expect("Failed to start eframe");
}
