//! Runtime configuration.
//!
//! Configuration can be read from environment variables with
//! [`DebugConfig::from_env`] or assembled in code with [`DebugConfig::builder`].

use crate::access::IpNet;
use chrono::{DateTime, Utc};
use std::{path::PathBuf, str::FromStr};
use thiserror::Error;

/// Default mount point for the dashboard and API.
pub const DEFAULT_BASE_PATH: &str = "/__debugbar";

/// Reasons a configuration is rejected by [`DebugConfig::validate`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("DEBUGBAR_TOKEN must contain at least 32 characters outside development")]
    WeakToken,
    #[error("DEBUGBAR_ALLOWED_IPS must be configured outside development")]
    MissingAllowlist,
    #[error("invalid IP address or network `{0}`")]
    InvalidNetwork(String),
    #[error(
        "the base path must start with `/`, must not end with `/`, and may only contain letters, digits, `/`, `_` and `-`"
    )]
    InvalidBasePath,
    #[error("invalid value for {name}: {reason}")]
    InvalidValue {
        name: &'static str,
        reason: &'static str,
    },
    #[error("could not open {what}: {message}")]
    Io { what: &'static str, message: String },
}

/// Debugbar settings.
///
/// Field defaults are listed in the README. Fields can be changed directly,
/// but [`DebugState::new`](crate::DebugState::new) always runs
/// [`validate`](Self::validate) before accepting a configuration.
#[derive(Clone, Debug)]
pub struct DebugConfig {
    /// Master switch for request capture and the debug routes.
    pub enabled: bool,
    /// `development`, `uat`, `production` or any other label. Anything other
    /// than `development` triggers the stricter validation rules.
    pub environment: String,
    /// Bearer token required by the data endpoints.
    pub token: Option<String>,
    /// Client addresses or CIDR networks allowed to reach the debug routes.
    pub allowed_ips: Vec<String>,
    /// Number of request records kept.
    pub max_requests: usize,
    /// Mount point of the dashboard and API, e.g. `/__debugbar`.
    pub base_path: String,
    /// Inject the toolbar into HTML responses.
    pub inject_toolbar: bool,
    /// Capture request and response bodies (textual content types only).
    pub capture_bodies: bool,
    /// Maximum number of body bytes stored per message after redaction.
    pub max_body_bytes: usize,
    /// Largest body that will be buffered for capture or toolbar injection.
    pub max_buffer_bytes: usize,
    /// Maximum number of events kept per request.
    pub max_events: usize,
    /// Queries at or above this duration are flagged as slow.
    pub slow_query_ms: f64,
    /// Requests at or above this duration are flagged as slow.
    pub slow_request_ms: f64,
    /// Number of similar statements in one request that triggers an N+1 warning.
    pub n_plus_one_threshold: usize,
    /// Convert handler panics into 500 responses and record them.
    pub catch_panics: bool,
    /// Reverse proxies whose `X-Forwarded-For` header is trusted.
    pub trusted_proxies: Vec<String>,
    /// Directory used to persist request history between restarts.
    pub storage_path: Option<PathBuf>,
    /// File that receives one JSON line per access to the debug routes.
    pub audit_log: Option<PathBuf>,
    /// After this instant capture stops and the debug routes return 404.
    pub expires_at: Option<DateTime<Utc>>,
    /// Path prefixes that are never captured, e.g. `/health`.
    pub ignore_paths: Vec<String>,
}

impl Default for DebugConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            environment: "development".into(),
            token: None,
            allowed_ips: Vec::new(),
            max_requests: 200,
            base_path: DEFAULT_BASE_PATH.into(),
            inject_toolbar: true,
            capture_bodies: true,
            max_body_bytes: 16 * 1024,
            max_buffer_bytes: 1024 * 1024,
            max_events: crate::context::DEFAULT_MAX_EVENTS,
            slow_query_ms: 100.0,
            slow_request_ms: 1000.0,
            n_plus_one_threshold: 3,
            catch_panics: true,
            trusted_proxies: Vec::new(),
            storage_path: None,
            audit_log: None,
            expires_at: None,
            ignore_paths: Vec::new(),
        }
    }
}

impl DebugConfig {
    /// Starts a builder from the development defaults.
    pub fn builder() -> DebugConfigBuilder {
        DebugConfigBuilder {
            config: Self::default(),
        }
    }

    /// Reads the configuration from `APP_ENV` and the `DEBUGBAR_*` variables.
    ///
    /// Malformed numbers fall back to their defaults. A malformed
    /// `DEBUGBAR_EXPIRES_AT` is treated as already expired so that a typo
    /// never leaves the debugbar open indefinitely.
    pub fn from_env() -> Self {
        let defaults = Self::default();
        let environment = env("APP_ENV").unwrap_or_else(|| "development".into());
        let development = environment == "development";

        let expires_at = env("DEBUGBAR_EXPIRES_AT").map(|raw| {
            DateTime::parse_from_rfc3339(&raw)
                .map(|t| t.with_timezone(&Utc))
                .unwrap_or_else(|_| {
                    tracing::warn!(value = %raw, "DEBUGBAR_EXPIRES_AT is not RFC 3339; the debugbar stays closed");
                    DateTime::<Utc>::UNIX_EPOCH
                })
        });

        Self {
            enabled: env_bool("DEBUGBAR_ENABLED").unwrap_or(development),
            token: env("DEBUGBAR_TOKEN"),
            allowed_ips: env_list("DEBUGBAR_ALLOWED_IPS"),
            max_requests: env_parse("DEBUGBAR_MAX_REQUESTS")
                .unwrap_or(defaults.max_requests)
                .clamp(10, 5000),
            base_path: env("DEBUGBAR_PATH").unwrap_or(defaults.base_path),
            inject_toolbar: env_bool("DEBUGBAR_INJECT").unwrap_or(development),
            capture_bodies: env_bool("DEBUGBAR_CAPTURE_BODIES").unwrap_or(defaults.capture_bodies),
            max_body_bytes: env_parse("DEBUGBAR_MAX_BODY_BYTES").unwrap_or(defaults.max_body_bytes),
            max_events: env_parse("DEBUGBAR_MAX_EVENTS").unwrap_or(defaults.max_events),
            slow_query_ms: env_parse("DEBUGBAR_SLOW_QUERY_MS").unwrap_or(defaults.slow_query_ms),
            slow_request_ms: env_parse("DEBUGBAR_SLOW_REQUEST_MS")
                .unwrap_or(defaults.slow_request_ms),
            n_plus_one_threshold: env_parse("DEBUGBAR_N_PLUS_ONE_THRESHOLD")
                .unwrap_or(defaults.n_plus_one_threshold),
            catch_panics: env_bool("DEBUGBAR_CATCH_PANICS").unwrap_or(defaults.catch_panics),
            trusted_proxies: env_list("DEBUGBAR_TRUSTED_PROXIES"),
            storage_path: env("DEBUGBAR_STORAGE_PATH").map(PathBuf::from),
            audit_log: env("DEBUGBAR_AUDIT_LOG").map(PathBuf::from),
            ignore_paths: env_list("DEBUGBAR_IGNORE_PATHS"),
            expires_at,
            environment,
            ..defaults
        }
    }

    /// `true` when `environment` is `development`.
    pub fn is_development(&self) -> bool {
        self.environment == "development"
    }

    /// `true` when enabled and not past `expires_at`.
    pub fn is_active(&self) -> bool {
        self.enabled && self.expires_at.is_none_or(|t| Utc::now() < t)
    }

    /// Checks the configuration for unsafe or inconsistent values.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !valid_base_path(&self.base_path) {
            return Err(ConfigError::InvalidBasePath);
        }
        for net in self.allowed_ips.iter().chain(&self.trusted_proxies) {
            IpNet::from_str(net).map_err(|_| ConfigError::InvalidNetwork(net.clone()))?;
        }
        if self.max_requests == 0 {
            return Err(ConfigError::InvalidValue {
                name: "max_requests",
                reason: "must be greater than zero",
            });
        }
        if self.max_body_bytes > self.max_buffer_bytes {
            return Err(ConfigError::InvalidValue {
                name: "max_body_bytes",
                reason: "must not exceed max_buffer_bytes",
            });
        }
        if self.enabled && !self.is_development() {
            if self.token.as_deref().unwrap_or("").len() < 32 {
                return Err(ConfigError::WeakToken);
            }
            if self.allowed_ips.is_empty() {
                return Err(ConfigError::MissingAllowlist);
            }
        }
        Ok(())
    }
}

fn valid_base_path(path: &str) -> bool {
    path.len() > 1
        && path.starts_with('/')
        && !path.ends_with('/')
        && !path.contains("//")
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-'))
}

/// Fluent builder returned by [`DebugConfig::builder`].
#[derive(Clone, Debug)]
pub struct DebugConfigBuilder {
    config: DebugConfig,
}

macro_rules! setters {
    ($($(#[$doc:meta])* $name:ident: $ty:ty),* $(,)?) => {
        $(
            $(#[$doc])*
            pub fn $name(mut self, value: $ty) -> Self {
                self.config.$name = value;
                self
            }
        )*
    };
}

impl DebugConfigBuilder {
    setters! {
        enabled: bool,
        max_requests: usize,
        inject_toolbar: bool,
        capture_bodies: bool,
        max_body_bytes: usize,
        max_buffer_bytes: usize,
        max_events: usize,
        slow_query_ms: f64,
        slow_request_ms: f64,
        n_plus_one_threshold: usize,
        catch_panics: bool,
    }

    pub fn environment(mut self, value: impl Into<String>) -> Self {
        self.config.environment = value.into();
        self
    }

    pub fn token(mut self, value: impl Into<String>) -> Self {
        self.config.token = Some(value.into());
        self
    }

    pub fn base_path(mut self, value: impl Into<String>) -> Self {
        self.config.base_path = value.into();
        self
    }

    pub fn allow_ip(mut self, net: impl Into<String>) -> Self {
        self.config.allowed_ips.push(net.into());
        self
    }

    pub fn trust_proxy(mut self, net: impl Into<String>) -> Self {
        self.config.trusted_proxies.push(net.into());
        self
    }

    pub fn ignore_path(mut self, prefix: impl Into<String>) -> Self {
        self.config.ignore_paths.push(prefix.into());
        self
    }

    pub fn storage_path(mut self, dir: impl Into<PathBuf>) -> Self {
        self.config.storage_path = Some(dir.into());
        self
    }

    pub fn audit_log(mut self, file: impl Into<PathBuf>) -> Self {
        self.config.audit_log = Some(file.into());
        self
    }

    pub fn expires_at(mut self, at: DateTime<Utc>) -> Self {
        self.config.expires_at = Some(at);
        self
    }

    /// Validates and returns the configuration.
    pub fn build(self) -> Result<DebugConfig, ConfigError> {
        self.config.validate()?;
        Ok(self.config)
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn env_bool(name: &str) -> Option<bool> {
    env(name).map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

fn env_parse<T: FromStr>(name: &str) -> Option<T> {
    env(name).and_then(|v| v.parse().ok())
}

fn env_list(name: &str) -> Vec<String> {
    env(name)
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_requires_token_and_allowlist() {
        let mut c = DebugConfig {
            environment: "production".into(),
            ..DebugConfig::default()
        };
        assert_eq!(c.validate(), Err(ConfigError::WeakToken));
        c.token = Some("x".repeat(32));
        assert_eq!(c.validate(), Err(ConfigError::MissingAllowlist));
        c.allowed_ips = vec!["10.0.0.0/8".into()];
        assert!(c.validate().is_ok());
    }

    #[test]
    fn rejects_bad_networks_and_paths() {
        let c = DebugConfig {
            allowed_ips: vec!["10.0.0.300".into()],
            ..DebugConfig::default()
        };
        assert!(matches!(c.validate(), Err(ConfigError::InvalidNetwork(_))));
        for path in ["", "/", "debug", "/debug/", "/de bug", "/a//b", "/x\"y"] {
            let c = DebugConfig {
                base_path: path.into(),
                ..DebugConfig::default()
            };
            assert_eq!(c.validate(), Err(ConfigError::InvalidBasePath), "{path}");
        }
    }

    #[test]
    fn builder_validates() {
        let c = DebugConfig::builder()
            .max_requests(50)
            .base_path("/_debug")
            .allow_ip("127.0.0.1")
            .build()
            .unwrap();
        assert_eq!(c.max_requests, 50);
        assert_eq!(c.base_path, "/_debug");
        assert!(DebugConfig::builder().environment("uat").build().is_err());
    }

    #[test]
    fn expiry_disables_capture() {
        let c = DebugConfig {
            expires_at: Some(Utc::now() - chrono::Duration::seconds(1)),
            ..DebugConfig::default()
        };
        assert!(!c.is_active());
    }
}
