use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::Next,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, net::SocketAddr, sync::Arc, time::Instant};
use subtle::ConstantTimeEq;
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct DebugEvent {
    pub at_ms: f64,
    pub kind: String,
    pub label: String,
    pub duration_ms: Option<f64>,
    pub status: Option<u16>,
    pub detail: Option<serde_json::Value>,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct RequestRecord {
    pub id: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub started_at: DateTime<Utc>,
    pub duration_ms: f64,
    pub events: Vec<DebugEvent>,
}

#[derive(Clone)]
pub struct DebugContext {
    pub id: String,
    started: Instant,
    events: Arc<Mutex<Vec<DebugEvent>>>,
}
impl DebugContext {
    pub fn new(id: String) -> Self { Self { id, started: Instant::now(), events: Arc::new(Mutex::new(Vec::new())) } }
    pub fn event(&self, kind: &str, label: &str, duration_ms: Option<f64>, status: Option<u16>, detail: Option<serde_json::Value>) {
        self.events.lock().push(DebugEvent { at_ms: self.started.elapsed().as_secs_f64()*1000.0, kind: kind.into(), label: label.into(), duration_ms, status, detail });
    }
    pub fn snapshot(&self) -> Vec<DebugEvent> { self.events.lock().clone() }
}

#[derive(Clone)]
pub struct DebugConfig {
    pub enabled: bool,
    pub environment: String,
    pub token: Option<String>,
    pub allowed_ips: Vec<String>,
    pub max_requests: usize,
}
impl DebugConfig {
    pub fn from_env() -> Self {
        let environment = std::env::var("APP_ENV").unwrap_or_else(|_| "development".into());
        let enabled = std::env::var("DEBUGBAR_ENABLED").map(|v| v == "true").unwrap_or(environment == "development");
        let token = std::env::var("DEBUGBAR_TOKEN").ok();
        let allowed_ips = std::env::var("DEBUGBAR_ALLOWED_IPS").unwrap_or_default().split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
        let max_requests = std::env::var("DEBUGBAR_MAX_REQUESTS").ok().and_then(|v| v.parse().ok()).unwrap_or(200).clamp(10, 2000);
        Self { enabled, environment, token, allowed_ips, max_requests }
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.enabled && self.environment != "development" {
            let t = self.token.as_deref().unwrap_or("");
            if t.len() < 32 { return Err("DEBUGBAR_TOKEN must contain at least 32 characters outside development".into()); }
            if self.allowed_ips.is_empty() { return Err("DEBUGBAR_ALLOWED_IPS must be configured outside development".into()); }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct DebugState { pub config: DebugConfig, records: Arc<Mutex<VecDeque<RequestRecord>>> }
impl DebugState {
    pub fn new(config: DebugConfig) -> Result<Self, String> { config.validate()?; Ok(Self { config, records: Arc::new(Mutex::new(VecDeque::new())) }) }
    pub fn push(&self, record: RequestRecord) {
        let mut q = self.records.lock(); q.push_front(record);
        while q.len() > self.config.max_requests { q.pop_back(); }
    }
    pub fn list(&self) -> Vec<RequestRecord> { self.records.lock().iter().cloned().collect() }
    pub fn get(&self, id: &str) -> Option<RequestRecord> { self.records.lock().iter().find(|r| r.id == id).cloned() }
}

pub async fn capture(State(state): State<DebugState>, mut req: Request, next: Next) -> Response {
    if !state.config.enabled { return next.run(req).await; }
    let id = Uuid::new_v4().to_string();
    let method = req.method().to_string();
    let path = req.uri().path().to_string();
    let ctx = DebugContext::new(id.clone());
    req.extensions_mut().insert(ctx.clone());
    let started_at = Utc::now();
    let response = next.run(req).await;
    let status = response.status().as_u16();
    let duration_ms = ctx.started.elapsed().as_secs_f64() * 1000.0;
    ctx.event("request", &format!("{} {}", method, path), Some(duration_ms), Some(status), None);
    state.push(RequestRecord { id: id.clone(), method, path, status, started_at, duration_ms, events: ctx.snapshot() });
    let mut response = response;
    if let Ok(v) = HeaderValue::from_str(&id) { response.headers_mut().insert("x-debugbar-request-id", v); }
    response
}

fn authorized(headers: &HeaderMap, config: &DebugConfig, peer: Option<SocketAddr>) -> bool {
    if config.environment == "development" && config.token.is_none() { return true; }
    // IP allowlisting must be enforced by the trusted reverse proxy/firewall.
    // Do not trust X-Forwarded-For here because this handler has no trusted-proxy configuration.
    let _peer = peer;
    let token_ok = match (headers.get(header::AUTHORIZATION), config.token.as_deref()) {
        (Some(h), Some(t)) => h.to_str().ok().and_then(|s| s.strip_prefix("Bearer ")).map(|v| bool::from(v.as_bytes().ct_eq(t.as_bytes()))).unwrap_or(false),
        _ => false,
    };
    token_ok
}

async fn dashboard(State(state): State<DebugState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &state.config, None) && state.config.environment != "development" { return StatusCode::UNAUTHORIZED.into_response(); }
    Html(include_str!("../web/index.html")).into_response()
}
async fn list_records(State(state): State<DebugState>, headers: HeaderMap) -> Response {
    if state.config.environment != "development" && !authorized(&headers, &state.config, None) { return StatusCode::UNAUTHORIZED.into_response(); }
    Json(state.list()).into_response()
}
async fn get_record(State(state): State<DebugState>, headers: HeaderMap, axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    if state.config.environment != "development" && !authorized(&headers, &state.config, None) { return StatusCode::UNAUTHORIZED.into_response(); }
    match state.get(&id) { Some(r) => Json(r).into_response(), None => StatusCode::NOT_FOUND.into_response() }
}
#[derive(Deserialize)]
pub struct BrowserEvent { pub kind: String, pub label: String, pub duration_ms: Option<f64>, pub status: Option<u16>, pub detail: Option<serde_json::Value> }
async fn browser_event(State(state): State<DebugState>, headers: HeaderMap, Json(_event): Json<BrowserEvent>) -> Response {
    if state.config.environment != "development" && !authorized(&headers, &state.config, None) { return StatusCode::UNAUTHORIZED.into_response(); }
    // Browser telemetry ingestion should be tied to a signed session/request id before enabling cross-user collection.
    if headers.get("x-debugbar-request-id").is_none() { return StatusCode::BAD_REQUEST.into_response(); }
    StatusCode::ACCEPTED.into_response()
}
pub fn routes(state: DebugState) -> Router {
    Router::new().route("/__debugbar", get(dashboard)).route("/__debugbar/requests", get(list_records))
        .route("/__debugbar/requests/{id}", get(get_record)).route("/__debugbar/events", post(browser_event)).with_state(state)
}

pub fn redact_headers(headers: &HeaderMap) -> serde_json::Value {
    let sensitive = ["authorization", "cookie", "set-cookie", "x-api-key"];
    let mut out = serde_json::Map::new();
    for (k, v) in headers { let name = k.as_str(); let value = if sensitive.contains(&name.to_ascii_lowercase().as_str()) { "[REDACTED]".to_string() } else { v.to_str().unwrap_or("[BINARY]").to_string() }; out.insert(name.to_string(), value.into()); }
    serde_json::Value::Object(out)
}

#[cfg(test)] mod tests {
    use super::*;
    #[test] fn production_requires_token_and_allowlist() {
        let c = DebugConfig { enabled: true, environment: "production".into(), token: None, allowed_ips: vec![], max_requests: 100 };
        assert!(c.validate().is_err());
    }
    #[test] fn record_buffer_is_bounded() {
        let s = DebugState::new(DebugConfig { enabled: true, environment: "development".into(), token: None, allowed_ips: vec![], max_requests: 10 }).unwrap();
        for i in 0..12 { s.push(RequestRecord { id:i.to_string(), method:"GET".into(), path:"/".into(), status:200, started_at:Utc::now(), duration_ms:1.0, events:vec![] }); }
        assert_eq!(s.list().len(), 10);
    }
    #[test] fn masks_sensitive_headers() {
        let mut h = HeaderMap::new(); h.insert("authorization", "Bearer abc".parse().unwrap()); h.insert("content-type", "application/json".parse().unwrap());
        let v = redact_headers(&h); assert_eq!(v["authorization"], "[REDACTED]"); assert_eq!(v["content-type"], "application/json");
    }
}
