//! In-memory ring buffer that captures tracing log lines for the dashboard
//! "Terminal" tab.  The buffer is bounded (default 2 000 lines) and drops
//! the oldest entries when full.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::Context;
use tracing_subscriber::Layer;

// ═══════════════════════════════════════════════════════════════
// Shared buffer
// ═══════════════════════════════════════════════════════════════

/// A fixed-capacity ring buffer of formatted log lines.
#[derive(Clone)]
pub struct LogBuffer {
    inner: Arc<Mutex<VecDeque<String>>>,
    capacity: usize,
}

impl LogBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(capacity))),
            capacity,
        }
    }

    /// Push a formatted log line. Drops the oldest line if at capacity.
    pub fn push(&self, line: String) {
        if let Ok(mut buf) = self.inner.lock() {
            if buf.len() >= self.capacity {
                buf.pop_front();
            }
            buf.push_back(line);
        }
    }

    /// Return all buffered lines as a single newline-joined string.
    pub fn snapshot(&self) -> String {
        match self.inner.lock() {
            Ok(buf) => {
                let mut out = String::with_capacity(buf.len() * 120);
                for line in buf.iter() {
                    out.push_str(line);
                    out.push('\n');
                }
                out
            }
            Err(_) => String::new(),
        }
    }

    /// Return lines added after `after_index` (0-based global index).
    /// Clients track their cursor so they only receive new lines.
    pub fn lines_since(&self, after_count: usize) -> (Vec<String>, usize) {
        match self.inner.lock() {
            Ok(buf) => {
                let total = buf.len();
                if after_count >= total {
                    return (Vec::new(), total);
                }
                let new_lines: Vec<String> = buf.iter().skip(after_count).cloned().collect();
                (new_lines, total)
            }
            Err(_) => (Vec::new(), after_count),
        }
    }
}

// ═══════════════════════════════════════════════════════════════
// Tracing layer
// ═══════════════════════════════════════════════════════════════

/// A tracing [`Layer`] that formats each event as a compact one-liner
/// and pushes it into a [`LogBuffer`].
pub struct BufferLayer {
    buffer: LogBuffer,
}

impl BufferLayer {
    pub fn new(buffer: LogBuffer) -> Self {
        Self { buffer }
    }
}

/// Visitor that collects the `message` field from a tracing event.
struct MessageVisitor {
    message: String,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{:?}", value);
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        }
    }
}

impl<S: Subscriber> Layer<S> for BufferLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let level = *meta.level();

        // Only capture info/warn/error for the dashboard — skip debug/trace
        if level == Level::DEBUG || level == Level::TRACE {
            return;
        }

        let mut visitor = MessageVisitor {
            message: String::new(),
        };
        event.record(&mut visitor);

        let now = chrono::Local::now().format("%H:%M:%S");
        let level_tag = match level {
            Level::ERROR => "ERR",
            Level::WARN => "WRN",
            Level::INFO => "INF",
            _ => "DBG",
        };

        let line = format!("{} {} {}", now, level_tag, visitor.message);
        self.buffer.push(line);
    }
}
