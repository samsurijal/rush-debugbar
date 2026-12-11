//! Demo application.
//!
//! `cargo run`, then open http://127.0.0.1:3000/ and the dashboard at
//! http://127.0.0.1:3000/__debugbar. The demo has no database: the queries
//! on `/api/users` are recorded by hand to show the N+1 detector.

use axum::{
    extract::Extension,
    http::StatusCode,
    response::Html,
    routing::{get, post},
    Json, Router,
};
use rust_debugbar::{alloc::CountingAllocator, measure, DebugContext, DebugLayer, DebugState};
use serde_json::{json, Value};
use std::{net::SocketAddr, time::Duration};
use tower_http::trace::TraceLayer;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Layer};

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator::system();

const INDEX: &str = r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Rust Debugbar demo</title>
<style>body{font:15px system-ui;max-width:720px;margin:40px auto;padding:0 16px}button{margin:4px 6px 4px 0;padding:6px 12px}code{background:#eee;padding:1px 4px;border-radius:4px}</style>
</head>
<body>
<h1>Rust Debugbar demo</h1>
<p>The bar at the bottom of this page belongs to this request. Calls made by the buttons below
show up in its request picker. The full history is at <a href="/__debugbar">/__debugbar</a>.</p>
<p>
  <button onclick="fetch('/api/users')">Users (N+1 example)</button>
  <button onclick="fetch('/api/slow')">Slow request</button>
  <button onclick="fetch('/api/echo',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({name:'Ada',password:'secret'})})">POST with a password</button>
  <button onclick="fetch('/api/fail')">Server error</button>
  <button onclick="fetch('/api/panic')">Panic</button>
  <button onclick="undefinedFunction()">JavaScript error</button>
</p>
<p>Everything here is simulated; no database is needed.</p>
</body>
</html>"#;

async fn index(Extension(ctx): Extension<DebugContext>) -> Html<&'static str> {
    ctx.log("info", "rendering the demo page");
    Html(INDEX)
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

    let app = Router::new()
        .route("/", get(index))
        .route("/api/users", get(users))
        .route("/api/slow", get(slow))
        .route("/api/echo", post(echo))
        .route("/api/fail", get(fail))
        .route("/api/panic", get(panic_route));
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
