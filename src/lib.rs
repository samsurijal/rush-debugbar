//! Request inspection for Axum: a capture middleware, an in-page toolbar, a
//! dashboard, `tracing` integration and query analysis.
//!
//! ```no_run
//! use axum::{routing::get, Router};
//! use rust_debugbar::{DebugLayer, DebugState};
//! use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};
//!
//! # async fn run() {
//! tracing_subscriber::registry().with(DebugLayer::new()).init();
//!
//! let debugbar = DebugState::from_env().expect("invalid debugbar configuration");
//! let app = Router::new().route("/", get(|| async { "ok" }));
//! let app = debugbar.attach(app);
//!
//! let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await.unwrap();
//! axum::serve(
//!     listener,
//!     app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
//! )
//! .await
//! .unwrap();
//! # }
//! ```

pub mod access;
pub mod alloc;
pub mod analysis;
pub mod config;
pub mod context;
pub mod debugbar;
pub mod explain;
pub mod export;
pub mod layer;
pub mod middleware;
pub mod operation;
mod panic;
pub mod record;
pub mod redact;
pub mod routes;
pub mod server;
pub mod state;
mod storage;

#[cfg(feature = "reqwest")]
pub mod http_client;
#[cfg(feature = "sqlx")]
pub mod sql;

pub use config::{ConfigError, DebugConfig, DebugConfigBuilder};
pub use context::{DebugContext, Timer, current};
pub use layer::DebugLayer;
pub use middleware::capture;
pub use operation::Operation;
pub use record::{DebugEvent, RecordSummary, RequestRecord, Warning};
pub use server::DashboardServer;
pub use state::{DebugState, RecordFilter};

/// Times an expression and records it on the current request's timeline.
/// Outside a captured request the expression simply runs.
///
/// ```
/// let total = rust_debugbar::measure!("sum", (1..=10).sum::<u32>());
/// assert_eq!(total, 55);
/// ```
///
/// It also works with `.await` inside async code:
/// `measure!("load user", repo.find(id).await)`.
#[macro_export]
macro_rules! measure {
    ($label:expr, $body:expr) => {{
        let __debugbar_timer = $crate::current().map(|ctx| ctx.timer($label));
        let __debugbar_value = $body;
        ::std::mem::drop(__debugbar_timer);
        __debugbar_value
    }};
}
