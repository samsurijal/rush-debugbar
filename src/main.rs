//! Demo application.
//!
//! `cargo run`, then open http://127.0.0.1:3000/ and the dashboard at
//! http://127.0.0.1:3000/__debugbar. The demo has no database: the queries
//! on `/api/users` are recorded by hand to show the N+1 detector.
//!
//! With a PostgreSQL server, `/api/db` runs real queries against the system
//! catalog (no schema needed) and the EXPLAIN button works:
//!
//! ```text
//! DATABASE_URL=postgres://user:pass@localhost/postgres cargo run --features sqlx
//! ```

use axum::{
    Json, Router,
    extract::Extension,
    http::{StatusCode, header},
    response::{Html, IntoResponse},
    routing::{get, post},
};
use rust_debugbar::{DebugContext, DebugLayer, DebugState, alloc::CountingAllocator, measure};
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use tower_http::trace::TraceLayer;
use tracing_subscriber::{EnvFilter, Layer, layer::SubscriberExt, util::SubscriberInitExt};

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator::system();

const INDEX: &str = r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Rust Debugbar demo</title>
<link rel="stylesheet" href="/demo.css">
<script src="/demo.js" defer></script>
</head>
<body>
<h1>Rust Debugbar demo</h1>
<p>The bar at the bottom of this page belongs to this request. Calls made by the buttons below
show up in its request picker. The full history is at <a href="/__debugbar">/__debugbar</a>.</p>
<p>
  <button data-call="/api/users">Users (N+1 example)</button>
  <button data-call="/api/slow">Slow request</button>
  <button data-call="/api/echo" data-method="POST">POST with a password</button>
  <button data-call="/api/fail">Server error</button>
  <button data-call="/api/panic">Panic</button>
  <button data-call="error">JavaScript error</button>
  <button data-call="/api/db">Real queries (needs --features sqlx and DATABASE_URL)</button>
</p>
<p>Everything except the last button is simulated; no database is needed.</p>
<p>The page is served with a strict Content-Security-Policy (no inline scripts or styles),
which the toolbar works under.</p>
</body>
</html>"#;

const DEMO_CSS: &str = "body{font:15px system-ui;max-width:720px;margin:40px auto;padding:0 16px}\
button{margin:4px 6px 4px 0;padding:6px 12px}\
code{background:#eee;padding:1px 4px;border-radius:4px}";

const DEMO_JS: &str = r#"document.addEventListener('click', (e) => {
  const call = e.target.closest('[data-call]')?.dataset.call;
  if (!call) return;
  if (call === 'error') return undefinedFunction();
  if (call === '/api/echo') {
    fetch(call, { method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ name: 'Ada', password: 'secret' }) });
  } else {
    fetch(call);
  }
});"#;

/// The policy a locked-down app would send. The toolbar has to work with it.
const DEMO_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'";

async fn index(Extension(ctx): Extension<DebugContext>) -> impl IntoResponse {
    ctx.log("info", "rendering the demo page");
    ([(header::CONTENT_SECURITY_POLICY, DEMO_CSP)], Html(INDEX))
}

async fn demo_css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        DEMO_CSS,
    )
}

async fn demo_js() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        DEMO_JS,
    )
}

#[tracing::instrument]
async fn load_orders(user_id: u32) -> usize {
    tokio::time::sleep(Duration::from_millis(3)).await;
    // Simulated query: real SQLx statements are captured by DebugLayer.
    if let Some(ctx) = rust_debugbar::current() {
        ctx.query("SELECT * FROM orders WHERE user_id = $1", 2.9, Some(2));
    }
    2
}

async fn users() -> Json<Value> {
    tracing::info!("listing users");
    if let Some(ctx) = rust_debugbar::current() {
        ctx.query(
            "SELECT id, name FROM users ORDER BY id LIMIT 5",
            4.2,
            Some(5),
        );
    }
    let mut users = Vec::new();
    for id in 1..=5 {
        let orders = load_orders(id).await;
        users.push(json!({ "id": id, "orders": orders }));
    }
    let payload = measure!("serialize", json!({ "users": users }));
    Json(payload)
}

async fn slow() -> &'static str {
    tracing::warn!("this endpoint is deliberately slow");
    measure!(
        "sleep",
        tokio::time::sleep(Duration::from_millis(1200)).await
    );
    "done"
}

async fn echo(Json(body): Json<Value>) -> Json<Value> {
    tracing::debug!(?body, "echoing request body");
    Json(json!({ "received": body, "session_token": "abc123" }))
}

async fn fail() -> (StatusCode, &'static str) {
    tracing::error!(code = "E_UPSTREAM", "payment provider returned an error");
    (StatusCode::BAD_GATEWAY, "upstream failed")
}

#[cfg(feature = "sqlx")]
async fn db(
    axum::extract::State(pool): axum::extract::State<Option<sqlx::PgPool>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    use sqlx::Row;

    let Some(pool) = pool else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "set DATABASE_URL to use this endpoint".into(),
        ));
    };
    let fail = |e: sqlx::Error| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());

    let tables: Vec<String> = sqlx::query(
        "SELECT c.relname FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'pg_catalog' AND c.relkind = 'r' ORDER BY c.relname LIMIT 5",
    )
    .fetch_all(&pool)
    .await
    .map_err(fail)?
    .iter()
    .map(|r| r.get(0))
    .collect();

    // One query per table on purpose: the debugbar flags it as N+1.
    let mut out = Vec::new();
    for table in &tables {
        let columns: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_catalog.pg_attribute a \
             JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
             WHERE c.relname = $1 AND a.attnum > 0",
        )
        .bind(table)
        .fetch_one(&pool)
        .await
        .map_err(fail)?;
        out.push(json!({ "table": table, "columns": columns }));
    }
    Ok(Json(json!({ "tables": out })))
}

#[cfg(not(feature = "sqlx"))]
async fn db() -> (StatusCode, &'static str) {
    (
        StatusCode::NOT_IMPLEMENTED,
        "run the demo with --features sqlx and DATABASE_URL",
    )
}

async fn panic_route() -> &'static str {
    let items: Vec<u32> = Vec::new();
    let first = items.first().copied();
    panic!("demo panic: expected an item, got {first:?}");
}

#[tokio::main]
async fn main() {
    let console = tracing_subscriber::fmt::layer()
        .with_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")));
    tracing_subscriber::registry()
        .with(console)
        .with(DebugLayer::new())
        .init();

    let debugbar = DebugState::from_env().expect("invalid debugbar configuration");

    #[cfg(feature = "sqlx")]
    let pool = match std::env::var("DATABASE_URL") {
        Ok(url) => match sqlx::postgres::PgPoolOptions::new()
            .max_connections(5)
            .connect(&url)
            .await
        {
            Ok(pool) => {
                debugbar.set_explain_pool(pool.clone());
                tracing::info!("connected to PostgreSQL; EXPLAIN is enabled");
                Some(pool)
            }
            Err(error) => {
                tracing::warn!(%error, "could not connect to DATABASE_URL; /api/db is disabled");
                None
            }
        },
        Err(_) => None,
    };

    let app = Router::new()
        .route("/", get(index))
        .route("/demo.css", get(demo_css))
        .route("/demo.js", get(demo_js))
        .route("/api/users", get(users))
        .route("/api/slow", get(slow))
        .route("/api/echo", post(echo))
        .route("/api/fail", get(fail))
        .route("/api/panic", get(panic_route))
        .route("/api/db", get(db));
    #[cfg(feature = "sqlx")]
    let app = app.with_state(pool);
    let app = debugbar.attach(app).layer(TraceLayer::new_for_http());

    let addr = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:3000".into());
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("bind failed");
    tracing::info!(%addr, dashboard = %debugbar.config.base_path, "server started");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .expect("server failed");
}
