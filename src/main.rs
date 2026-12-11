use axum::{extract::Extension, response::Html, routing::get, Router};
use rust_debugbar::debugbar::{capture, routes, DebugConfig, DebugContext, DebugState};
use tower_http::trace::TraceLayer;
use tracing_subscriber::EnvFilter;

async fn index(Extension(ctx): Extension<DebugContext>) -> Html<&'static str> {
    ctx.event("handler", "index handler", Some(0.2), Some(200), None);
    Html("<!doctype html><html><head><title>Axum app</title></head><body><h1>Axum + Rust Debugbar</h1><script src='/debugbar.js'></script></body></html>")
}
#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))).init();
    let config = DebugConfig::from_env();
    let debug_state = DebugState::new(config.clone()).expect("invalid Debugbar security configuration");
    let debug_routes = routes(debug_state.clone());
    let app = Router::new().route("/", get(index)).merge(debug_routes)
        .layer(axum::middleware::from_fn_with_state(debug_state, capture))
        .layer(TraceLayer::new_for_http());
    let addr = std::env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:3000".into());
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind failed");
    tracing::info!(%addr, "server started");
    axum::serve(listener, app).await.expect("server failed");
}
