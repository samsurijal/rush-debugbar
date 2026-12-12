use axum::{
    Json, Router,
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode, header},
    response::Html,
    routing::{get, post},
};
use http_body_util::BodyExt;
use rust_debugbar::{
    DebugLayer, RequestRecord,
    debugbar::{DebugConfig, DebugState, capture},
};
use serde_json::{Value, json};
use std::net::SocketAddr;
use tower::ServiceExt;
use tracing_subscriber::layer::SubscriberExt;

fn state(config: DebugConfig) -> DebugState {
    DebugState::new(config).unwrap()
}

fn dev() -> DebugState {
    state(DebugConfig {
        max_requests: 20,
        ..DebugConfig::default()
    })
}

fn app(state: &DebugState) -> Router {
    let router = Router::new()
        .route("/", get(|| async { "ok" }))
        .route(
            "/page",
            get(|| async { Html("<html><body><h1>Hi</h1></body></html>") }),
        )
        .route("/users/{id}", get(|| async { "user" }))
        .route("/echo", post(|Json(v): Json<Value>| async move { Json(v) }))
        .route(
            "/logs",
            get(|| async {
                let span = tracing::info_span!("load", item = 7);
                let _g = span.enter();
                tracing::info!(user = "ada", "loaded user");
                tracing::error!("something failed");
                "logged"
            }),
        )
        .route(
            "/boom",
            get(|| async {
                if std::hint::black_box(true) {
                    panic!("kaboom");
                }
                "unreachable"
            }),
        );
    state.attach(router)
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn get_req(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

fn from(ip: &str, mut req: Request<Body>) -> Request<Body> {
    let addr: SocketAddr = format!("{ip}:5000").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    req
}

fn only(state: &DebugState) -> RequestRecord {
    let list = state.list();
    assert_eq!(list.len(), 1, "expected one record");
    list.into_iter().next().unwrap()
}

#[tokio::test]
async fn middleware_adds_request_id() {
    let state = dev();
    let app = Router::new()
        .route("/", get(|| async { "ok" }))
        .layer(axum::middleware::from_fn_with_state(state.clone(), capture));
    let response = app.oneshot(get_req("/")).await.unwrap();
    assert!(response.headers().contains_key("x-debugbar-request-id"));
    assert_eq!(state.list().len(), 1);
}

#[tokio::test]
async fn records_route_query_and_redacts() {
    let state = dev();
    let req = Request::builder()
        .uri("/users/42?page=2&api_key=secret")
        .header("authorization", "Bearer abc")
        .body(Body::empty())
        .unwrap();
    app(&state).oneshot(req).await.unwrap();
    let r = only(&state);
    assert_eq!(r.route.as_deref(), Some("/users/{id}"));
    assert_eq!(r.path, "/users/42");
    assert_eq!(r.query["page"], "2");
    assert_eq!(r.query["api_key"], "[REDACTED]");
    assert_eq!(r.request.headers["authorization"], "[REDACTED]");
}

#[tokio::test]
async fn captures_and_redacts_json_bodies() {
    let state = dev();
    let req = Request::builder()
        .method("POST")
        .uri("/echo")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"name":"Ada","password":"hunter2"}"#))
        .unwrap();
    let response = app(&state).oneshot(req).await.unwrap();
    // The handler still receives the original body.
    assert!(body_string(response).await.contains("hunter2"));

    let r = only(&state);
    let request_text = r.request.body.unwrap().text.unwrap();
    assert!(request_text.contains("Ada"));
    assert!(!request_text.contains("hunter2"));
    assert!(!r.response.body.unwrap().text.unwrap().contains("hunter2"));
}

#[tokio::test]
async fn injects_toolbar_into_html() {
    let state = dev();
    let response = app(&state).oneshot(get_req("/page")).await.unwrap();
    let key = response.headers()["x-debugbar-key"]
        .to_str()
        .unwrap()
        .to_owned();
    let html = body_string(response).await;
    assert!(html.contains("/__debugbar/assets/toolbar.js"));
    assert!(html.contains(&key));
    assert!(html.find("toolbar.js").unwrap() < html.find("</body>").unwrap());

    // Plain-text responses are left alone.
    let state = dev();
    let text = body_string(app(&state).oneshot(get_req("/")).await.unwrap()).await;
    assert_eq!(text, "ok");
}

/// Returns the value of `data-debugbar-{name}` in the injected tag.
fn snippet_attr<'a>(html: &'a str, name: &str) -> &'a str {
    let marker = format!(r#"data-debugbar-{name}=""#);
    let start = html.find(&marker).expect(name) + marker.len();
    let len = html[start..].find('"').unwrap();
    &html[start..start + len]
}

#[tokio::test]
async fn snippet_carries_the_escaped_summary() {
    let state = dev();
    let router = state.attach(Router::new().fallback(|| async {
        (
            StatusCode::NOT_FOUND,
            Html("<html><body><p>missing</p></body></html>"),
        )
    }));
    let response = router
        .oneshot(get_req("/a&b'c%22%3C%3E?q=1"))
        .await
        .unwrap();
    let html = body_string(response).await;
    let record = only(&state);

    assert_eq!(snippet_attr(&html, "id"), record.id);
    assert_eq!(snippet_attr(&html, "status"), "404");
    assert_eq!(snippet_attr(&html, "method"), "GET");
    assert_eq!(snippet_attr(&html, "path"), "/a&amp;b&#39;c%22%3C%3E");
    assert_eq!(
        snippet_attr(&html, "warnings"),
        record.warnings.len().to_string()
    );
    assert_eq!(snippet_attr(&html, "sql"), "0");
    // The tag is a single element: nothing in the values opened a new one.
    let tag = &html[html.find("<script").unwrap()..html.find("</script>").unwrap()];
    assert_eq!(tag.matches('<').count(), 1, "{tag}");
}

#[tokio::test]
async fn toolbar_script_is_cached_by_version() {
    let state = dev();
    let html = body_string(app(&state).oneshot(get_req("/page")).await.unwrap()).await;
    let start = html.find(r#"src=""#).unwrap() + 5;
    let src = &html[start..start + html[start..].find('"').unwrap()];
    assert!(src.starts_with("/__debugbar/assets/toolbar.js?v="), "{src}");
    assert_eq!(
        &src[src.find("?v=").unwrap() + 3..],
        snippet_attr(&html, "version")
    );

    let fetch = |uri: String| {
        let router = app(&state);
        async move { router.oneshot(get_req(&uri)).await.unwrap() }
    };
    let cache = |r: &axum::response::Response| {
        r.headers()[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .to_owned()
    };

    let versioned = fetch(src.to_owned()).await;
    assert_eq!(versioned.status(), StatusCode::OK);
    assert_eq!(cache(&versioned), "public, max-age=31536000, immutable");
    assert!(
        versioned.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/javascript")
    );
    let body = body_string(versioned).await;
    assert!(body.contains("rust-debugbar"));

    // The URL used before 0.3.1 keeps working, without the long cache.
    let plain = fetch("/__debugbar/assets/toolbar.js".into()).await;
    assert_eq!(plain.status(), StatusCode::OK);
    assert_eq!(cache(&plain), "no-cache");
    assert_eq!(body_string(plain).await, body);

    // A version that does not match this build must not be pinned.
    let stale = fetch("/__debugbar/assets/toolbar.js?v=0123".into()).await;
    assert_eq!(stale.status(), StatusCode::OK);
    assert_eq!(cache(&stale), "no-cache");
}

#[tokio::test]
async fn no_injection_when_disabled() {
    let state = state(DebugConfig {
        inject_toolbar: false,
        ..DebugConfig::default()
    });
    let response = app(&state).oneshot(get_req("/page")).await.unwrap();
    assert!(!response.headers().contains_key("x-debugbar-key"));
    assert!(!body_string(response).await.contains("toolbar.js"));
}

#[tokio::test]
async fn debug_routes_are_not_captured() {
    let state = dev();
    let response = app(&state)
        .oneshot(get_req("/__debugbar/requests"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(state.list().is_empty());
}

#[tokio::test]
async fn tracing_layer_attaches_logs_and_spans() {
    let subscriber = tracing_subscriber::registry().with(DebugLayer::new());
    let _guard = tracing::subscriber::set_default(subscriber);

    let state = dev();
    app(&state).oneshot(get_req("/logs")).await.unwrap();
    let r = only(&state);
    let logs: Vec<_> = r.events.iter().filter(|e| e.kind == "log").collect();
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0].label, "loaded user");
    assert_eq!(logs[0].detail.as_ref().unwrap()["fields"]["user"], "ada");
    assert_eq!(logs[0].detail.as_ref().unwrap()["span"], "load");
    assert!(
        r.events
            .iter()
            .any(|e| e.kind == "span" && e.label == "load")
    );
    assert_eq!(r.summary.error_count, 1);
}

#[tokio::test]
async fn tracing_layer_parses_sqlx_events() {
    let subscriber = tracing_subscriber::registry().with(DebugLayer::new());
    let _guard = tracing::subscriber::set_default(subscriber);

    let state = dev();
    let router = state.attach(Router::new().route(
        "/q",
        get(|| async {
            for _ in 0..3 {
                // Same fields sqlx-core 0.8 emits for a statement.
                tracing::debug!(
                    target: "sqlx::query",
                    summary = "select * from orders …",
                    db.statement = "\n\nselect * from orders where user_id = $1\n",
                    rows_affected = 0u64,
                    rows_returned = 2u64,
                    elapsed_secs = 0.004f64,
                );
            }
            "ok"
        }),
    ));
    router.oneshot(get_req("/q")).await.unwrap();
    let r = only(&state);
    assert_eq!(r.summary.sql_count, 3);
    let sql = r.events.iter().find(|e| e.kind == "sql").unwrap();
    assert_eq!(sql.label, "select * from orders where user_id = $1");
    assert!((sql.duration_ms.unwrap() - 4.0).abs() < 1e-9);
    assert_eq!(r.warnings[0].kind, "n_plus_one");
}

#[tokio::test]
async fn panics_become_500_and_are_recorded() {
    let state = dev();
    let response = app(&state).oneshot(get_req("/boom")).await.unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let r = only(&state);
    let panic = r.panic.unwrap();
    assert_eq!(panic.message, "kaboom");
    assert!(panic.location.unwrap().contains("http.rs"));
    assert!(r.warnings.iter().any(|w| w.kind == "panic"));
}

#[tokio::test]
async fn record_access_needs_token_or_key() {
    let token = "t".repeat(32);
    let state = state(DebugConfig {
        environment: "uat".into(),
        token: Some(token.clone()),
        allowed_ips: vec!["10.0.0.0/8".into()],
        inject_toolbar: true,
        ..DebugConfig::default()
    });
    let response = app(&state)
        .oneshot(from("10.1.2.3", get_req("/page")))
        .await
        .unwrap();
    let id = response.headers()["x-debugbar-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let key = response.headers()["x-debugbar-key"]
        .to_str()
        .unwrap()
        .to_owned();
    let path = format!("/__debugbar/requests/{id}");

    let anonymous = app(&state)
        .oneshot(from("10.1.2.3", get_req(&path)))
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let with_key = Request::builder()
        .uri(&path)
        .header("x-debugbar-key", &key)
        .body(Body::empty())
        .unwrap();
    let response = app(&state)
        .oneshot(from("10.1.2.3", with_key))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // A key does not open the list endpoint.
    let list = Request::builder()
        .uri("/__debugbar/requests")
        .header("x-debugbar-key", &key)
        .body(Body::empty())
        .unwrap();
    let response = app(&state).oneshot(from("10.1.2.3", list)).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let with_token = Request::builder()
        .uri("/__debugbar/requests")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app(&state)
        .oneshot(from("10.1.2.3", with_token))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn allowlist_is_enforced() {
    let token = "t".repeat(32);
    let state = state(DebugConfig {
        environment: "uat".into(),
        token: Some(token.clone()),
        allowed_ips: vec!["10.0.0.0/8".into()],
        ..DebugConfig::default()
    });
    let req = |ip| {
        from(
            ip,
            Request::builder()
                .uri("/__debugbar/requests")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
    };
    assert_eq!(
        app(&state)
            .oneshot(req("192.168.1.9"))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app(&state).oneshot(req("10.9.9.9")).await.unwrap().status(),
        StatusCode::OK
    );

    // Without ConnectInfo the client is unknown and denied.
    let unknown = Request::builder()
        .uri("/__debugbar/requests")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app(&state).oneshot(unknown).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn development_blocks_remote_clients_by_default() {
    let state = dev();
    let remote = app(&state)
        .oneshot(from("192.168.1.50", get_req("/__debugbar/requests")))
        .await
        .unwrap();
    assert_eq!(remote.status(), StatusCode::FORBIDDEN);
    let local = app(&state)
        .oneshot(from("127.0.0.1", get_req("/__debugbar/requests")))
        .await
        .unwrap();
    assert_eq!(local.status(), StatusCode::OK);
}

#[tokio::test]
async fn browser_events_attach_to_their_record() {
    let state = dev();
    let response = app(&state).oneshot(get_req("/page")).await.unwrap();
    let id = response.headers()["x-debugbar-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let key = response.headers()["x-debugbar-key"]
        .to_str()
        .unwrap()
        .to_owned();

    let event = |key: &str| {
        Request::builder()
            .method("POST")
            .uri("/__debugbar/events")
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-debugbar-request-id", &id)
            .header("x-debugbar-key", key)
            .body(Body::from(
                json!({ "kind": "js_error", "label": "x is undefined" }).to_string(),
            ))
            .unwrap()
    };
    let response = app(&state).oneshot(event(&key)).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let r = state.get(&id).unwrap();
    assert_eq!(r.browser_events.len(), 1);
    assert_eq!(r.browser_events[0].kind, "js_error");
}

#[tokio::test]
async fn exports_har_and_filters_list() {
    let state = dev();
    app(&state).oneshot(get_req("/users/1?x=1")).await.unwrap();
    app(&state).oneshot(get_req("/nope")).await.unwrap();

    let list = body_string(
        app(&state)
            .oneshot(get_req("/__debugbar/requests?status=4xx"))
            .await
            .unwrap(),
    )
    .await;
    let list: Vec<Value> = serde_json::from_str(&list).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["status"], 404);

    let id = state
        .list()
        .into_iter()
        .find(|r| r.status == 200)
        .unwrap()
        .id;
    let response = app(&state)
        .oneshot(get_req(&format!(
            "/__debugbar/requests/{id}/export?format=har"
        )))
        .await
        .unwrap();
    assert!(
        response.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .ends_with(".har\"")
    );
    let har: Value = serde_json::from_str(&body_string(response).await).unwrap();
    let entry = &har["log"]["entries"][0];
    assert_eq!(entry["request"]["method"], "GET");
    assert_eq!(entry["request"]["queryString"][0]["name"], "x");
    assert_eq!(entry["response"]["status"], 200);
}

#[tokio::test]
async fn info_and_dashboard_are_served() {
    let state = dev();
    let page = body_string(app(&state).oneshot(get_req("/__debugbar")).await.unwrap()).await;
    assert!(page.contains(r#"content="/__debugbar""#));
    assert!(!page.contains("__DEBUGBAR_BASE__"));
    let info: Value = serde_json::from_str(
        &body_string(
            app(&state)
                .oneshot(get_req("/__debugbar/info"))
                .await
                .unwrap(),
        )
        .await,
    )
    .unwrap();
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn expired_debugbar_is_closed() {
    let state = state(DebugConfig {
        expires_at: Some(chrono::Utc::now() - chrono::Duration::minutes(1)),
        ..DebugConfig::default()
    });
    let response = app(&state).oneshot(get_req("/")).await.unwrap();
    assert!(!response.headers().contains_key("x-debugbar-request-id"));
    assert_eq!(
        app(&state)
            .oneshot(get_req("/__debugbar"))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn history_survives_restart() {
    let dir = std::env::temp_dir().join(format!("debugbar-test-{}", uuid::Uuid::new_v4()));
    let config = DebugConfig {
        storage_path: Some(dir.clone()),
        max_requests: 10,
        ..DebugConfig::default()
    };
    {
        let first = state(config.clone());
        for _ in 0..25 {
            app(&first).oneshot(get_req("/")).await.unwrap();
        }
        first.flush();
    }
    let second = state(config);
    assert_eq!(second.list().len(), 10);
    std::fs::remove_dir_all(dir).ok();
}
