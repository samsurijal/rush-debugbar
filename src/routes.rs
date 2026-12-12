//! Dashboard, toolbar script and JSON API.
//!
//! | Method | Path (under the base path) | Purpose |
//! |---|---|---|
//! | GET | `` | Dashboard |
//! | GET | `/assets/toolbar.js?v={version}` | Toolbar and browser agent (cached for a year when `v` matches) |
//! | GET | `/requests` | Record summaries (filterable) |
//! | DELETE | `/requests` | Clear history |
//! | GET | `/requests/{id}` | Full record |
//! | GET | `/requests/{id}/export?format=har` | JSON or HAR download |
//! | POST | `/requests/{id}/explain` | EXPLAIN a captured statement |
//! | POST | `/events` | Browser telemetry |
//! | GET | `/stream` | Server-sent events with new records |
//! | GET | `/info` | Process and runtime details |

use crate::{
    access::{self, ID_HEADER, key_ok, token_ok, unauthorized},
    alloc, export,
    record::DebugEvent,
    state::{DebugState, RecordFilter},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware,
    response::{
        Html, IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{convert::Infallible, sync::LazyLock};
use tokio_stream::{StreamExt, wrappers::BroadcastStream};

const DASHBOARD: &str = include_str!("../web/index.html");
const TOOLBAR: &str = include_str!("../web/toolbar.js");

/// Content hash of the toolbar script. The middleware puts it in the
/// script URL, so a page can keep the script cached for good: a build with
/// a different script gets a different URL.
static TOOLBAR_VERSION: LazyLock<String> =
    LazyLock::new(|| format!("{:016x}", fnv1a(TOOLBAR.as_bytes())));

pub(crate) fn toolbar_version() -> &'static str {
    &TOOLBAR_VERSION
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[derive(Deserialize)]
struct AssetQuery {
    v: Option<String>,
}
const MAX_BROWSER_EVENTS: usize = 200;
const MAX_BROWSER_DETAIL: usize = 4096;

/// Debug routes for a router without state. Kept for 0.1 compatibility;
/// prefer [`DebugState::routes`] or [`DebugState::attach`].
pub fn routes(state: DebugState) -> Router {
    build(state)
}

pub(crate) fn build<S>(state: DebugState) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let base = state.config.base_path.clone();
    Router::new()
        .route(&base, get(dashboard))
        .route(&format!("{base}/assets/toolbar.js"), get(toolbar))
        .route(&format!("{base}/requests"), get(list).delete(clear))
        .route(&format!("{base}/requests/{{id}}"), get(show))
        .route(
            &format!("{base}/requests/{{id}}/export"),
            get(export_record),
        )
        .route(&format!("{base}/requests/{{id}}/explain"), post(explain))
        .route(
            &format!("{base}/events"),
            post(browser_event).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(&format!("{base}/stream"), get(stream))
        .route(&format!("{base}/info"), get(info))
        .layer(middleware::from_fn_with_state(state.clone(), access::guard))
        .with_state(state)
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn dashboard(State(state): State<DebugState>) -> Response {
    let page = DASHBOARD
        .replace("__DEBUGBAR_BASE__", &state.config.base_path)
        .replace(
            "__DEBUGBAR_TOKEN_REQUIRED__",
            if state.config.token.is_some() {
                "true"
            } else {
                "false"
            },
        );
    let mut response = Html(page).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'",
        ),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    no_store(response)
}

async fn toolbar(Query(query): Query<AssetQuery>) -> Response {
    // Only the URL that names the current version may be cached for good.
    // The plain URL (used before 0.3.1) and stale versions still work, but
    // the browser has to revalidate them.
    let cache = if query.v.as_deref() == Some(toolbar_version()) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [
            (
                header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            ),
            (header::CACHE_CONTROL, cache),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        TOOLBAR,
    )
        .into_response()
}

async fn list(
    State(state): State<DebugState>,
    headers: HeaderMap,
    Query(filter): Query<RecordFilter>,
) -> Response {
    if !token_ok(&state, &headers) {
        return unauthorized();
    }
    no_store(Json(state.summaries(&filter)).into_response())
}

async fn clear(State(state): State<DebugState>, headers: HeaderMap) -> Response {
    if !token_ok(&state, &headers) {
        return unauthorized();
    }
    state.clear();
    StatusCode::NO_CONTENT.into_response()
}

/// Full record. Accepts the bearer token or the record's own access key.
async fn show(
    State(state): State<DebugState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let token = token_ok(&state, &headers);
    match state.get(&id) {
        Some(record) if token || key_ok(&headers, &record.access_key) => {
            no_store(Json(record).into_response())
        }
        _ if !token => unauthorized(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct ExportQuery {
    format: Option<String>,
}

async fn export_record(
    State(state): State<DebugState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<ExportQuery>,
) -> Response {
    let token = token_ok(&state, &headers);
    let record = match state.get(&id) {
        Some(r) if token || key_ok(&headers, &r.access_key) => r,
        _ if !token => return unauthorized(),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let short = record.id.get(..8).unwrap_or(&record.id).to_owned();
    let (body, ext) = match q.format.as_deref() {
        Some("har") => (export::har(&record), "har"),
        _ => (serde_json::to_value(&record).unwrap_or(Value::Null), "json"),
    };
    let disposition = format!("attachment; filename=\"debugbar-{short}.{ext}\"");
    let mut response = Json(body).into_response();
    if let Ok(v) = HeaderValue::from_str(&disposition) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, v);
    }
    no_store(response)
}

/// Event sent by the browser agent.
#[derive(Deserialize, Debug)]
pub struct BrowserEvent {
    pub kind: String,
    pub label: String,
    pub duration_ms: Option<f64>,
    pub status: Option<u16>,
    pub detail: Option<Value>,
    pub at_ms: Option<f64>,
}

impl BrowserEvent {
    fn sanitize(self) -> DebugEvent {
        let kind: String = self
            .kind
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .take(40)
            .collect();
        let detail = self
            .detail
            .filter(|d| d.to_string().len() <= MAX_BROWSER_DETAIL);
        DebugEvent {
            at_ms: self.at_ms.unwrap_or(0.0).max(0.0),
            kind: if kind.is_empty() {
                "browser".into()
            } else {
                kind
            },
            label: self.label.chars().take(300).collect(),
            duration_ms: self.duration_ms.filter(|d| d.is_finite() && *d >= 0.0),
            status: self.status,
            detail,
        }
    }
}

/// Stores browser telemetry on the record named by `x-debugbar-request-id`.
/// Requires the bearer token or that record's access key.
async fn browser_event(
    State(state): State<DebugState>,
    headers: HeaderMap,
    Json(event): Json<BrowserEvent>,
) -> Response {
    let Some(id) = headers.get(ID_HEADER).and_then(|v| v.to_str().ok()) else {
        return (StatusCode::BAD_REQUEST, "missing x-debugbar-request-id").into_response();
    };
    let token = token_ok(&state, &headers);
    let outcome = state.update(id, |record| {
        if !(token || key_ok(&headers, &record.access_key)) {
            return StatusCode::UNAUTHORIZED;
        }
        if record.browser_events.len() >= MAX_BROWSER_EVENTS {
            return StatusCode::TOO_MANY_REQUESTS;
        }
        record.browser_events.push(event.sanitize());
        record.summary.browser_count = record.browser_events.len();
        StatusCode::ACCEPTED
    });
    match outcome {
        Some(StatusCode::UNAUTHORIZED) | None if !token => unauthorized(),
        Some(status) => status.into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn stream(State(state): State<DebugState>, headers: HeaderMap) -> Response {
    if !token_ok(&state, &headers) {
        return unauthorized();
    }
    let events = BroadcastStream::new(state.subscribe()).filter_map(|item| {
        let summary = item.ok()?;
        let event = Event::default().event("request").json_data(summary).ok()?;
        Some(Ok::<_, Infallible>(event))
    });
    no_store(
        Sse::new(events)
            .keep_alive(KeepAlive::default())
            .into_response(),
    )
}

async fn info(State(state): State<DebugState>, headers: HeaderMap) -> Response {
    if !token_ok(&state, &headers) {
        return unauthorized();
    }
    let config = &state.config;
    let runtime = tokio::runtime::Handle::try_current().ok().map(|h| {
        let m = h.metrics();
        json!({ "workers": m.num_workers(), "alive_tasks": m.num_alive_tasks() })
    });
    no_store(
        Json(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "environment": config.environment,
            "pid": std::process::id(),
            "started_at": state.started_at(),
            "uptime_secs": state.uptime_secs(),
            "records": state.len(),
            "max_requests": config.max_requests,
            "storage": config.storage_path.is_some(),
            "audit_log": config.audit_log.is_some(),
            "expires_at": config.expires_at,
            "inject_toolbar": config.inject_toolbar,
            "capture_bodies": config.capture_bodies,
            "slow_query_ms": config.slow_query_ms,
            "slow_request_ms": config.slow_request_ms,
            "n_plus_one_threshold": config.n_plus_one_threshold,
            "runtime": runtime,
            "allocator": alloc::stats(),
            "features": {
                "sqlx": cfg!(feature = "sqlx"),
                "reqwest": cfg!(feature = "reqwest"),
                "explain": explain_available(&state),
            },
        }))
        .into_response(),
    )
}

#[derive(Deserialize)]
struct ExplainRequest {
    /// Index of the `sql` event in the record's `events`.
    event: usize,
}

#[cfg(feature = "sqlx")]
fn explain_available(state: &DebugState) -> bool {
    state.config.is_development() && state.explain_pool().is_some()
}

#[cfg(not(feature = "sqlx"))]
fn explain_available(_: &DebugState) -> bool {
    false
}

/// Runs `EXPLAIN` for a statement that was captured in a record. Only
/// statements already present in the history can be explained, only in
/// development, and only inside a read-only transaction.
async fn explain(
    State(state): State<DebugState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<ExplainRequest>,
) -> Response {
    if !token_ok(&state, &headers) {
        return unauthorized();
    }
    if !state.config.is_development() {
        return (
            StatusCode::FORBIDDEN,
            "EXPLAIN is only available in development",
        )
            .into_response();
    }
    let Some(record) = state.get(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(event) = record.events.get(req.event).filter(|e| e.kind == "sql") else {
        return (
            StatusCode::BAD_REQUEST,
            "event is not a captured SQL statement",
        )
            .into_response();
    };
    let statement = event
        .detail
        .as_ref()
        .and_then(|d| d.get("statement"))
        .and_then(Value::as_str)
        .unwrap_or(&event.label);
    run_explain(&state, statement).await
}

#[cfg(feature = "sqlx")]
async fn run_explain(state: &DebugState, statement: &str) -> Response {
    let Some(pool) = state.explain_pool() else {
        return (StatusCode::NOT_IMPLEMENTED, "no EXPLAIN pool configured").into_response();
    };
    if let Err(rejection) = crate::explain::plan(statement) {
        return (StatusCode::BAD_REQUEST, rejection.to_string()).into_response();
    }
    match crate::explain::run(&pool.connect_options(), statement).await {
        Ok(output) => Json(output).into_response(),
        Err(error) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": error })),
        )
            .into_response(),
    }
}

#[cfg(not(feature = "sqlx"))]
async fn run_explain(_: &DebugState, _: &str) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        "EXPLAIN needs the `sqlx` feature and DebugState::set_explain_pool",
    )
        .into_response()
}
