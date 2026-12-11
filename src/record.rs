//! Data stored for every captured request.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A single entry on a request's timeline.
///
/// `at_ms` is the start of the event, in milliseconds from the start of the
/// request. Common kinds are `request`, `log`, `span`, `timer`, `sql`,
/// `sql_error`, `http` and `http_error`.
#[derive(Clone, Serialize, Deserialize, Debug, Default, PartialEq)]
#[serde(default)]
pub struct DebugEvent {
    pub at_ms: f64,
    pub kind: String,
    pub label: String,
    pub duration_ms: Option<f64>,
    pub status: Option<u16>,
    pub detail: Option<Value>,
}

/// Captured (and redacted) body of a request or response.
#[derive(Clone, Serialize, Deserialize, Debug, Default, PartialEq)]
#[serde(default)]
pub struct BodyCapture {
    pub content_type: Option<String>,
    /// Size of the original body in bytes, when known.
    pub size: Option<u64>,
    /// `text` was cut at `max_body_bytes`.
    pub truncated: bool,
    pub text: Option<String>,
    /// Why the body was not captured, if it was not.
    pub note: Option<String>,
}

/// Headers and body of a request or response.
#[derive(Clone, Serialize, Deserialize, Debug, Default, PartialEq)]
#[serde(default)]
pub struct HttpMessage {
    pub headers: Value,
    pub body: Option<BodyCapture>,
}

/// Panic caught while the handler was running.
#[derive(Clone, Serialize, Deserialize, Debug, Default, PartialEq)]
#[serde(default)]
pub struct PanicInfo {
    pub message: String,
    pub location: Option<String>,
    pub backtrace: Option<String>,
}

/// Allocation counters measured around the request.
///
/// The counters are process-wide: concurrent requests are included.
#[derive(Clone, Serialize, Deserialize, Debug, Default, PartialEq)]
#[serde(default)]
pub struct MemoryDelta {
    pub allocations: u64,
    pub allocated_bytes: u64,
    pub net_bytes: i64,
    pub peak_bytes: u64,
}

/// Totals computed from the events of a request.
#[derive(Clone, Serialize, Deserialize, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Summary {
    pub sql_count: usize,
    pub sql_ms: f64,
    pub slow_queries: usize,
    pub http_count: usize,
    pub http_ms: f64,
    pub log_count: usize,
    pub error_count: usize,
    pub span_count: usize,
    pub timer_count: usize,
    pub browser_count: usize,
}

/// A problem detected by the analyzer, e.g. an N+1 query pattern.
#[derive(Clone, Serialize, Deserialize, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Warning {
    /// `n_plus_one`, `duplicate_query`, `slow_query`, `slow_request`,
    /// `panic`, `server_error` or `events_dropped`.
    pub kind: String,
    pub message: String,
    pub count: Option<usize>,
    pub sql: Option<String>,
}

/// Everything captured for one request.
#[derive(Clone, Serialize, Deserialize, Debug, Default)]
#[serde(default)]
pub struct RequestRecord {
    pub id: String,
    /// `http` for requests, `operation` for work recorded with
    /// [`DebugState::record`](crate::DebugState::record). Empty in 0.2 data.
    pub kind: String,
    pub method: String,
    pub path: String,
    /// Path and query string.
    pub uri: String,
    /// Redacted query parameters.
    pub query: Value,
    /// Matched Axum route pattern, e.g. `/users/{id}`.
    pub route: Option<String>,
    pub status: u16,
    pub started_at: DateTime<Utc>,
    pub duration_ms: f64,
    pub http_version: String,
    pub remote_addr: Option<String>,
    pub request: HttpMessage,
    pub response: HttpMessage,
    pub events: Vec<DebugEvent>,
    pub dropped_events: usize,
    pub summary: Summary,
    pub warnings: Vec<Warning>,
    pub panic: Option<PanicInfo>,
    pub memory: Option<MemoryDelta>,
    pub browser_events: Vec<DebugEvent>,
    /// Capability key handed to the injected toolbar. Never serialized.
    #[serde(skip)]
    pub(crate) access_key: String,
}

/// Compact form of a record used by the list endpoint and the live stream.
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
pub struct RecordSummary {
    pub id: String,
    pub kind: String,
    pub method: String,
    pub path: String,
    pub route: Option<String>,
    pub status: u16,
    pub started_at: DateTime<Utc>,
    pub duration_ms: f64,
    pub sql_count: usize,
    pub sql_ms: f64,
    pub error_count: usize,
    pub warning_count: usize,
    pub panicked: bool,
}

impl From<&RequestRecord> for RecordSummary {
    fn from(r: &RequestRecord) -> Self {
        Self {
            id: r.id.clone(),
            kind: if r.kind.is_empty() {
                "http".into()
            } else {
                r.kind.clone()
            },
            method: r.method.clone(),
            path: r.path.clone(),
            route: r.route.clone(),
            status: r.status,
            started_at: r.started_at,
            duration_ms: r.duration_ms,
            sql_count: r.summary.sql_count,
            sql_ms: r.summary.sql_ms,
            error_count: r.summary.error_count,
            warning_count: r.warnings.len(),
            panicked: r.panic.is_some(),
        }
    }
}
