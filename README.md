# Rust Debugbar

A debug toolbar and request inspector for Rust: [Axum](https://github.com/tokio-rs/axum) web apps, plus desktop, mobile, CLI and background-job code.

Every request gets a timeline of its logs, `tracing` spans, SQL statements, outgoing HTTP calls and custom timers. Problems are flagged as they happen: N+1 queries, duplicated statements, slow queries, slow requests, server errors and panics. In development, a toolbar is injected at the bottom of each HTML page, and a dashboard keeps the recent history.

It is inspired by PHP's Laravel Debugbar, but built for Rust: it hooks into `tracing`, so most data is collected without changing handler code. Outside the web, the same timeline is recorded per *operation* (a button click, a sync run, a job), and the dashboard runs on its own small server.

## Features

- **In-page toolbar.** Injected into HTML responses. It shows status, duration, query count and warnings, with panels for the timeline, queries, logs, HTTP calls, request, response and browser events. AJAX requests (`fetch` and `XMLHttpRequest`) made by the page appear in a picker. The summary row is drawn on first paint from data in the injected tag, so the bar does not flash empty, and it works under a strict Content-Security-Policy (`script-src 'self'; style-src 'self'`).
- **Dashboard** at `/__debugbar`, with:
  - filters (method, status class, path, minimum duration, warnings only) and live updates over server-sent events
  - a waterfall timeline
  - JSON and HAR export, and "Copy as cURL"
  - side-by-side comparison of two requests
  - process info (uptime, Tokio workers and tasks, allocator counters)
- **Non-web applications.** `record`, `record_sync` and `begin` capture operations in desktop (Tauri, egui, iced, Slint), mobile, CLI and worker code. `spawn_dashboard` serves the dashboard without needing a Tokio runtime in the app.
- **`tracing` integration.** `DebugLayer` attaches events and spans to the request that produced them. SQLx statements are recognized automatically, with no wrapping needed.
- **Query analysis.** Flags N+1 patterns (statements normalized to their shape), exact duplicates and slow queries. With the `sqlx` feature, the dashboard can run `EXPLAIN` in development, on PostgreSQL 12 or later, including for parameterized statements.
- **Request and response capture.** Headers, query string and textual bodies, with credentials and sensitive fields redacted before anything is stored.
- **Panic capture.** A panicking handler returns a 500 response, and its message, location and backtrace are recorded.
- **Timers.** `ctx.measure(..)`, `ctx.timer(..)` and the `measure!` macro.
- **Allocation counters.** Optional, through `CountingAllocator`.
- **Browser telemetry.** JavaScript errors, unhandled rejections and navigation timing, stored with the page's request.
- **Persistent history.** Optional JSON-lines storage that survives restarts.
- **Access control.** IP and CIDR allowlist with trusted-proxy handling, bearer token, per-record access keys for the toolbar, an audit log and an expiry time.

## Installation

Requires Rust 1.85 or later (edition 2024).

```toml
[dependencies]
rust-debugbar = { git = "https://github.com/samsurijal/rush-debugbar", tag = "v0.3.1" }
# Optional integrations:
# rust-debugbar = { ..., features = ["sqlx", "reqwest"] }
```

| Feature | Adds |
|---|---|
| `sqlx` | `sql::measure_query`, `DebugState::set_explain_pool` and the EXPLAIN endpoint (PostgreSQL) |
| `reqwest` | `http_client::InstrumentedHttp`, which records outgoing calls and propagates the request id |

## Quick start

```rust
use axum::{routing::get, Router};
use rust_debugbar::{DebugLayer, DebugState};
use std::net::SocketAddr;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Layer};

#[tokio::main]
async fn main() {
    tracing_subscriber::registry()
        // Put the console filter on the fmt layer only. A global filter
        // would also hide debug events from the debugbar.
        .with(tracing_subscriber::fmt::layer().with_filter(EnvFilter::new("info")))
        .with(DebugLayer::new())
        .init();

    let debugbar = DebugState::from_env().expect("invalid debugbar configuration");

    let app = Router::new().route("/", get(|| async { "hello" }));
    // Adds the debug routes and wraps every route with the capture
    // middleware. Call it after all routes are registered.
    let app = debugbar.attach(app);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await.unwrap();
    // ConnectInfo is required for the IP allowlist.
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .await
        .unwrap();
}
```

Then open <http://127.0.0.1:3000/__debugbar>.

### Run the demo

```bash
git clone https://github.com/samsurijal/rush-debugbar.git
cd rush-debugbar
cargo run
```

Open <http://127.0.0.1:3000/>. Its buttons trigger an N+1 pattern, a slow request, a redacted POST body, a server error, a panic and a JavaScript error.

To try EXPLAIN on real queries, point the demo at any PostgreSQL 12+ server. It only reads the system catalog:

```bash
DATABASE_URL=postgres://user:pass@localhost/postgres cargo run --features sqlx
```

Then click **Real queries** and open the request's Queries tab.

For a non-web example, run `cargo run --example desktop`.

## Recording data from handlers

Most data arrives through `tracing`. For anything else, use the request context:

```rust
use axum::Extension;
use rust_debugbar::{measure, DebugContext};

async fn handler(Extension(ctx): Extension<DebugContext>) -> String {
    ctx.log("info", "starting report");

    let rows = ctx.measure("build rows", || build_rows());
    let report = measure!("render", render(&rows).await);   // works anywhere inside a request

    let _t = ctx.timer("cleanup");                          // recorded when dropped
    report
}
```

`rust_debugbar::current()` returns the context from anywhere in the handler's task. For spawned tasks, keep it with `tokio::spawn(ctx.scope(async { ... }))`.

### SQLx

With `DebugLayer` installed, SQLx statements are captured from the `sqlx::query` target, including duration and row counts. Bind values are never recorded.

To enable the EXPLAIN button, all three of these must be true:

1. The `sqlx` feature is on: `rust-debugbar = { ..., features = ["sqlx"] }`.
2. The pool is registered: `debugbar.set_explain_pool(pool.clone());`.
3. `APP_ENV` is `development`.

When any of them is missing, the dashboard hides the button and says what is needed.

How it runs:

- Only statements already present in the history can be explained, and only single `SELECT`, `WITH`, `TABLE` or `VALUES` statements.
- Each EXPLAIN opens its own connection (same settings as the pool), starts a read-only transaction with a 5-second timeout, and closes the connection afterwards. Application connections and the SQLx statement cache are never touched.
- Statements with `$1`, `$2`, ... parameters are prepared and planned with `plan_cache_mode = force_generic_plan`. That gives the generic plan without parameter values, on PostgreSQL 12 or later.
- Nothing is executed: plain `EXPLAIN`, never `EXPLAIN ANALYZE`. Sequential scans are highlighted in the result.

`rust_debugbar::explain::run(&options, sql)` is also available directly, e.g. from a test or a CLI tool.

### Reqwest

```rust
use rust_debugbar::http_client::InstrumentedHttp;

let http = InstrumentedHttp::new();
let res = http.send_current(http.get("https://api.example.com/items"), "list items").await?;
```

Calls are recorded with method, redacted URL, status and duration. The `x-debugbar-parent-id` header lets a downstream service that also runs the debugbar be correlated with the caller.

### Allocation counters

```rust
use rust_debugbar::alloc::CountingAllocator;

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator::system();
```

The counters are process-wide, so a request's figures include work done by concurrent requests.

## Desktop, mobile and other non-web apps

Without HTTP requests there is nothing for the middleware to capture, so the unit of work becomes an **operation**. Each operation gets the same record as a request: a timeline, `tracing` events and spans, SQLx statements, timers, warnings, and panic details. Operations appear in the dashboard with an `op` badge and can be filtered.

```rust
use rust_debugbar::{DebugConfig, DebugLayer, DebugState};

let debugbar = DebugState::new(DebugConfig {
    inject_toolbar: false, // no HTML pages to inject into
    ..DebugConfig::default()
})?;

// Dashboard on its own thread and runtime; works in apps without Tokio.
let dashboard = debugbar.spawn_dashboard("127.0.0.1:9900")?;
println!("{}", dashboard.url());

// Async work
let contacts = debugbar.record("sync contacts", sync_contacts()).await;

// Errors mark the operation as failed (status 500)
let saved = debugbar.record_result("upload", upload(file)).await?;

// Synchronous code, e.g. a GUI event handler or a frame
let ok = debugbar.record_sync("click: save", || save(&doc));

// Callback-style code
let mut op = debugbar.begin("import photos").category("JOB");
op.context().log("warn", "3 files skipped");
op.finish(); // or just drop it
```

Inside `record`, `record_result` and `record_sync`, `rust_debugbar::current()` and `measure!` work as they do in a request handler. Panics are recorded and then passed on to the caller unchanged. Inside an async app, `debugbar.serve("127.0.0.1:9900").await` runs the dashboard in the existing runtime instead of on a new thread.

Platform notes:

- **Tauri (desktop and mobile).** Wrap commands with `record`. Keep the `DebugState` in Tauri's managed state:
  ```rust
  #[tauri::command]
  async fn load_invoices(debug: tauri::State<'_, DebugState>) -> Result<Vec<Invoice>, String> {
      debug.record_result("load_invoices", repo::invoices()).await
  }
  ```
- **egui, iced, Slint.** Wrap event handlers or expensive frames in `record_sync`. The dashboard opens in a regular browser while the app runs.
- **iOS and Android (Rust core through UniFFI or similar).** Bind the dashboard to `0.0.0.0` and reach it from your laptop on the same network. Set `allowed_ips` to your laptop's address and a `token`, because an empty allowlist only accepts loopback clients. Only do this on development builds.
- **CLI tools and workers.** Wrap each job or command in `record`. Use `DEBUGBAR_STORAGE_PATH` to keep the history after the process exits.

A runnable example: `cargo run --example desktop`.

## Configuration

`DebugConfig::from_env()` reads the variables below. `DebugConfig::builder()` offers the same settings in code.

| Variable | Default | Description |
|---|---|---|
| `APP_ENV` | `development` | Anything other than `development` enables strict validation |
| `DEBUGBAR_ENABLED` | `true` in development | Master switch |
| `DEBUGBAR_TOKEN` | – | Bearer token for the API. Required (32+ characters) outside development |
| `DEBUGBAR_ALLOWED_IPS` | – | Comma-separated addresses or CIDR networks. Required outside development. When empty in development, only loopback clients are accepted |
| `DEBUGBAR_TRUSTED_PROXIES` | – | Proxies whose `X-Forwarded-For` is trusted |
| `DEBUGBAR_EXPIRES_AT` | – | RFC 3339 time after which capture stops and the routes return 404 |
| `DEBUGBAR_PATH` | `/__debugbar` | Mount point |
| `DEBUGBAR_INJECT` | `true` in development | Inject the toolbar into HTML responses |
| `DEBUGBAR_CAPTURE_BODIES` | `true` | Capture textual request and response bodies |
| `DEBUGBAR_MAX_BODY_BYTES` | `16384` | Stored body size after redaction |
| `DEBUGBAR_MAX_REQUESTS` | `200` | Records kept (10–5000) |
| `DEBUGBAR_MAX_EVENTS` | `1000` | Events kept per request |
| `DEBUGBAR_SLOW_QUERY_MS` | `100` | Slow query threshold |
| `DEBUGBAR_SLOW_REQUEST_MS` | `1000` | Slow request threshold |
| `DEBUGBAR_N_PLUS_ONE_THRESHOLD` | `3` | Similar statements per request that trigger an N+1 warning |
| `DEBUGBAR_CATCH_PANICS` | `true` | Turn handler panics into recorded 500 responses |
| `DEBUGBAR_STORAGE_PATH` | – | Directory for persistent history |
| `DEBUGBAR_AUDIT_LOG` | – | File that receives one JSON line per access to the debug routes |
| `DEBUGBAR_IGNORE_PATHS` | – | Path prefixes that are never captured, e.g. `/health,/metrics` |
| `BIND_ADDR` | `127.0.0.1:3000` | Demo server only |

## HTTP API

All paths are relative to `DEBUGBAR_PATH`. Data endpoints require the bearer token when one is configured. A single record can also be read with its own `x-debugbar-key`, which is how the toolbar works.

| Method | Path | Description |
|---|---|---|
| GET | `/` | Dashboard |
| GET | `/requests?method=&status=5xx&path=&min_ms=&warnings=true&limit=` | Record summaries |
| DELETE | `/requests` | Clear history |
| GET | `/requests/{id}` | Full record |
| GET | `/requests/{id}/export?format=json\|har` | Download |
| POST | `/requests/{id}/explain` | `{"event": <index>}`, development only |
| POST | `/events` | Browser telemetry |
| GET | `/stream` | Server-sent events, one per new record |
| GET | `/info` | Process and configuration details |
| GET | `/assets/toolbar.js?v={hash}` | Toolbar script. With the current `v` it is cached for a year (`immutable`); without `v` it is revalidated on each use |

## Environments

| Environment | Recommendation |
|---|---|
| Development | Enable. Bind to loopback. |
| UAT | Enable only temporarily: set a token, an allowlist, an audit log and `DEBUGBAR_EXPIRES_AT`, and keep it behind a VPN or an authenticated proxy. Leave toolbar injection off unless testers need it. |
| Production | Keep disabled. |

See [SECURITY.md](SECURITY.md) before enabling it anywhere other than a developer machine.

## Upgrading from 0.2

- Records have a new `kind` field (`http` or `operation`), and the list endpoint accepts `kind=`. Stored 0.2 history still loads; it is treated as `http`.
- EXPLAIN no longer needs PostgreSQL 16 for parameterized statements. It now opens a dedicated connection per run instead of borrowing one from the pool.

## Upgrading from 0.1

- `rust_debugbar::debugbar::*` paths still work. Everything is also exported from the crate root.
- `DebugConfig` has new fields. Build it with `..DebugConfig::default()` or `DebugConfig::builder()`.
- `DebugState::new` returns `Result<_, ConfigError>` instead of `Result<_, String>`.
- The SQLx and Reqwest helpers are behind the `sqlx` and `reqwest` features.
- `DEBUGBAR_ALLOWED_IPS` is now enforced. Serve the app with `into_make_service_with_connect_info::<SocketAddr>()`, or outside development every client is denied.
- The `sql::count_users` example now returns the original SQLx error.

## Limitations

- Allocation counters are process-wide, not per request.
- Events from tasks spawned without `ctx.scope(..)` are not attached to the request.
- The toolbar needs the page to allow scripts from the app's own origin (`script-src 'self'`). It needs no inline scripts or styles: its styles use a constructed stylesheet, so `style-src 'self'` is enough. Browsers without constructable stylesheets (Safari before 16.4, Firefox before 101) fall back to a `<style>` element, which a policy without `'unsafe-inline'` blocks.
- The injected tag carries the request summary (status, method, route or path, timings and counts) in `data-` attributes. That is the same data the bar shows.
- Responses larger than 1 MiB, compressed responses and streaming bodies are passed through without capture or injection.
- Instrumentation overhead has not been benchmarked. The debugbar is a development tool.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets --all-features
```

Browser checks for the toolbar (first paint, layout shift, CSP, caching and the minimized state) run against the demo with Puppeteer and a local Chrome:

```bash
cargo build --bin rust-debugbar
cd tests/browser && npm ci && npm test   # CHROME_PATH=... if Chrome is not found
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## Author

Maintained by [Sam Rijal](https://github.com/samsurijal).

## License

Released under the [MIT License](LICENSE).
