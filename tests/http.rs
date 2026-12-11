use axum::{routing::get, Router};
use rust_debugbar::debugbar::{capture, DebugConfig, DebugState};
use tower::ServiceExt;

#[tokio::test]
async fn middleware_adds_request_id() {
    let state = DebugState::new(DebugConfig { enabled:true, environment:"development".into(), token:None, allowed_ips:vec![], max_requests:20 }).unwrap();
    let app = Router::new().route("/", get(|| async { "ok" })).layer(axum::middleware::from_fn_with_state(state.clone(), capture));
    let response = app.oneshot(axum::http::Request::builder().uri("/").body(axum::body::Body::empty()).unwrap()).await.unwrap();
    assert!(response.headers().contains_key("x-debugbar-request-id"));
    assert_eq!(state.list().len(), 1);
}
