//! Shared debugbar state: configuration, request history and live feed.

use crate::{
    access::IpNet,
    config::{ConfigError, DebugConfig},
    record::{RecordSummary, RequestRecord},
    storage::Storage,
};
use axum::{Router, http::Method, http::StatusCode};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::Write,
    net::IpAddr,
    str::FromStr,
    sync::Arc,
    time::Instant,
};
use tokio::sync::broadcast;

/// Handle shared by the middleware and the debug routes. Cheap to clone.
#[derive(Clone)]
pub struct DebugState {
    pub config: DebugConfig,
    inner: Arc<Inner>,
}

struct Inner {
    records: Mutex<VecDeque<RequestRecord>>,
    allowed: Vec<IpNet>,
    trusted: Vec<IpNet>,
    feed: broadcast::Sender<RecordSummary>,
    storage: Option<Storage>,
    audit: Option<Mutex<File>>,
    started: Instant,
    started_at: DateTime<Utc>,
    #[cfg(feature = "sqlx")]
    explain_pool: std::sync::OnceLock<sqlx::PgPool>,
}

/// Filters accepted by the list endpoint.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct RecordFilter {
    /// `http` or `operation`.
    pub kind: Option<String>,
    pub method: Option<String>,
    /// Exact code (`404`) or class (`5xx`).
    pub status: Option<String>,
    /// Case-insensitive substring of the path.
    pub path: Option<String>,
    pub min_ms: Option<f64>,
    /// Only records with at least one warning.
    pub warnings: Option<bool>,
    pub limit: Option<usize>,
}

impl RecordFilter {
    pub fn matches(&self, r: &RequestRecord) -> bool {
        if let Some(k) = self.kind.as_deref().filter(|k| !k.is_empty()) {
            let kind = if r.kind.is_empty() {
                "http"
            } else {
                r.kind.as_str()
            };
            if kind != k {
                return false;
            }
        }
        if let Some(m) = self.method.as_deref().filter(|m| !m.is_empty()) {
            if !r.method.eq_ignore_ascii_case(m) {
                return false;
            }
        }
        if let Some(s) = self.status.as_deref().filter(|s| !s.is_empty()) {
            let code = r.status.to_string();
            let ok = match s.strip_suffix("xx") {
                Some(class) => code.starts_with(class),
                None => code == s,
            };
            if !ok {
                return false;
            }
        }
        if let Some(p) = self.path.as_deref().filter(|p| !p.is_empty()) {
            if !r
                .path
                .to_ascii_lowercase()
                .contains(&p.to_ascii_lowercase())
            {
                return false;
            }
        }
        if self.min_ms.is_some_and(|min| r.duration_ms < min) {
            return false;
        }
        if self.warnings == Some(true) && r.warnings.is_empty() {
            return false;
        }
        true
    }
}

fn parse_nets(list: &[String]) -> Result<Vec<IpNet>, ConfigError> {
    list.iter()
        .map(|n| IpNet::from_str(n).map_err(|_| ConfigError::InvalidNetwork(n.clone())))
        .collect()
}

impl DebugState {
    /// Validates the configuration and prepares storage and the audit log.
    pub fn new(config: DebugConfig) -> Result<Self, ConfigError> {
        config.validate()?;
        let allowed = parse_nets(&config.allowed_ips)?;
        let trusted = parse_nets(&config.trusted_proxies)?;

        let (storage, records) = match &config.storage_path {
            Some(dir) if config.enabled => {
                let (storage, records) =
                    Storage::open(dir, config.max_requests).map_err(|e| ConfigError::Io {
                        what: "DEBUGBAR_STORAGE_PATH",
                        message: e.to_string(),
                    })?;
                (Some(storage), records)
            }
            _ => (None, VecDeque::new()),
        };

        let audit = match &config.audit_log {
            Some(path) if config.enabled => Some(Mutex::new(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .map_err(|e| ConfigError::Io {
                        what: "DEBUGBAR_AUDIT_LOG",
                        message: e.to_string(),
                    })?,
            )),
            _ => None,
        };

        if config.enabled && config.catch_panics {
            crate::panic::install_hook();
        }

        let (feed, _) = broadcast::channel(256);
        Ok(Self {
            config,
            inner: Arc::new(Inner {
                records: Mutex::new(records),
                allowed,
                trusted,
                feed,
                storage,
                audit,
                started: Instant::now(),
                started_at: Utc::now(),
                #[cfg(feature = "sqlx")]
                explain_pool: std::sync::OnceLock::new(),
            }),
        })
    }

    /// Shorthand for `DebugState::new(DebugConfig::from_env())`.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::new(DebugConfig::from_env())
    }

    /// Debug routes (dashboard, API, toolbar script) for any router state.
    pub fn routes<S>(&self) -> Router<S>
    where
        S: Clone + Send + Sync + 'static,
    {
        crate::routes::build(self.clone())
    }

    /// Merges the debug routes into `router` and wraps every route with the
    /// capture middleware. Call it after all application routes are added.
    pub fn attach<S>(&self, router: Router<S>) -> Router<S>
    where
        S: Clone + Send + Sync + 'static,
    {
        router
            .merge(self.routes())
            .layer(axum::middleware::from_fn_with_state(
                self.clone(),
                crate::middleware::capture,
            ))
    }

    /// Stores a finished record and publishes it to live subscribers.
    pub fn push(&self, record: RequestRecord) {
        let summary = RecordSummary::from(&record);
        {
            let mut records = self.inner.records.lock();
            if let Some(storage) = &self.inner.storage {
                let records_ref = &*records;
                storage.append(&record, || {
                    std::iter::once(record.clone())
                        .chain(
                            records_ref
                                .iter()
                                .take(self.config.max_requests - 1)
                                .cloned(),
                        )
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect()
                });
            }
            records.push_front(record);
            while records.len() > self.config.max_requests {
                records.pop_back();
            }
        }
        let _ = self.inner.feed.send(summary);
    }

    /// All records, newest first.
    pub fn list(&self) -> Vec<RequestRecord> {
        self.inner.records.lock().iter().cloned().collect()
    }

    /// Summaries of the records that match `filter`, newest first.
    pub fn summaries(&self, filter: &RecordFilter) -> Vec<RecordSummary> {
        self.inner
            .records
            .lock()
            .iter()
            .filter(|r| filter.matches(r))
            .take(filter.limit.unwrap_or(usize::MAX))
            .map(RecordSummary::from)
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<RequestRecord> {
        self.inner
            .records
            .lock()
            .iter()
            .find(|r| r.id == id)
            .cloned()
    }

    /// Removes every record, including the stored history.
    pub fn clear(&self) {
        self.inner.records.lock().clear();
        if let Some(storage) = &self.inner.storage {
            storage.clear();
        }
    }

    /// Waits until queued history writes are on disk. Useful before shutdown.
    pub fn flush(&self) {
        if let Some(storage) = &self.inner.storage {
            storage.flush();
        }
    }

    /// Receives a summary of every new record.
    pub fn subscribe(&self) -> broadcast::Receiver<RecordSummary> {
        self.inner.feed.subscribe()
    }

    pub(crate) fn update<R>(&self, id: &str, f: impl FnOnce(&mut RequestRecord) -> R) -> Option<R> {
        self.inner
            .records
            .lock()
            .iter_mut()
            .find(|r| r.id == id)
            .map(f)
    }

    /// Enabled and not expired.
    pub fn is_active(&self) -> bool {
        self.config.is_active()
    }

    /// Debug routes and ignored prefixes are not captured.
    pub fn is_ignored(&self, path: &str) -> bool {
        let base = self.config.base_path.as_str();
        let under = |prefix: &str| {
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/') || prefix.ends_with('/'))
        };
        under(base) || self.config.ignore_paths.iter().any(|p| under(p))
    }

    pub(crate) fn trusted_proxies(&self) -> &[IpNet] {
        &self.inner.trusted
    }

    /// Applies `DEBUGBAR_ALLOWED_IPS`. With an empty allowlist, development
    /// only accepts loopback clients (or connections whose peer is unknown,
    /// e.g. in tests that do not provide `ConnectInfo`).
    pub(crate) fn ip_allowed(&self, client: Option<IpAddr>) -> bool {
        if self.inner.allowed.is_empty() {
            return self.config.is_development() && client.is_none_or(|ip| ip.is_loopback());
        }
        client.is_some_and(|ip| self.inner.allowed.iter().any(|n| n.contains(ip)))
    }

    pub(crate) fn audit(
        &self,
        client: Option<IpAddr>,
        method: &Method,
        path: &str,
        status: StatusCode,
    ) {
        let client = client.map_or_else(|| "unknown".to_owned(), |ip| ip.to_string());
        if status.is_client_error() {
            tracing::warn!(target: "debugbar::audit", %client, %method, path, status = status.as_u16(), "debugbar access denied");
        } else {
            tracing::debug!(target: "debugbar::audit", %client, %method, path, status = status.as_u16(), "debugbar access");
        }
        if let Some(file) = &self.inner.audit {
            let line = json!({
                "at": Utc::now(),
                "client": client,
                "method": method.as_str(),
                "path": path,
                "status": status.as_u16(),
            });
            let _ = writeln!(file.lock(), "{line}");
        }
    }

    pub(crate) fn uptime_secs(&self) -> u64 {
        self.inner.started.elapsed().as_secs()
    }

    pub(crate) fn started_at(&self) -> DateTime<Utc> {
        self.inner.started_at
    }

    pub(crate) fn len(&self) -> usize {
        self.inner.records.lock().len()
    }

    /// Connection pool used by the EXPLAIN endpoint (development only).
    #[cfg(feature = "sqlx")]
    pub fn set_explain_pool(&self, pool: sqlx::PgPool) {
        let _ = self.inner.explain_pool.set(pool);
    }

    #[cfg(feature = "sqlx")]
    pub(crate) fn explain_pool(&self) -> Option<&sqlx::PgPool> {
        self.inner.explain_pool.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(max: usize) -> DebugState {
        DebugState::new(DebugConfig {
            max_requests: max,
            ignore_paths: vec!["/health".into()],
            ..DebugConfig::default()
        })
        .unwrap()
    }

    fn record(id: &str, status: u16) -> RequestRecord {
        RequestRecord {
            id: id.into(),
            method: "GET".into(),
            path: format!("/items/{id}"),
            status,
            ..RequestRecord::default()
        }
    }

    #[test]
    fn record_buffer_is_bounded() {
        let s = state(10);
        for i in 0..12 {
            s.push(record(&i.to_string(), 200));
        }
        assert_eq!(s.list().len(), 10);
        assert_eq!(s.list()[0].id, "11");
    }

    #[test]
    fn filters() {
        let s = state(10);
        s.push(record("a", 200));
        s.push(record("b", 404));
        s.push(record("c", 503));
        let f = |status: &str| RecordFilter {
            status: Some(status.into()),
            ..RecordFilter::default()
        };
        assert_eq!(s.summaries(&f("4xx")).len(), 1);
        assert_eq!(s.summaries(&f("503")).len(), 1);
        assert_eq!(s.summaries(&f("2xx"))[0].id, "a");
        let by_path = RecordFilter {
            path: Some("ITEMS/B".into()),
            ..RecordFilter::default()
        };
        assert_eq!(s.summaries(&by_path)[0].id, "b");
    }

    #[test]
    fn ignored_paths() {
        let s = state(10);
        assert!(s.is_ignored("/__debugbar"));
        assert!(s.is_ignored("/__debugbar/requests"));
        assert!(!s.is_ignored("/__debugbarx"));
        assert!(s.is_ignored("/health/live"));
        assert!(!s.is_ignored("/healthy"));
        assert!(!s.is_ignored("/"));
    }

    #[test]
    fn development_allows_loopback_only_by_default() {
        let s = state(10);
        assert!(s.ip_allowed(Some("127.0.0.1".parse().unwrap())));
        assert!(s.ip_allowed(Some("::1".parse().unwrap())));
        assert!(!s.ip_allowed(Some("192.168.1.20".parse().unwrap())));
    }
}
