# Rust Debugbar

A debug toolbar and request inspector for [Axum](https://github.com/tokio-rs/axum) applications.

Every request gets a timeline of its logs, `tracing` spans, SQL statements, outgoing HTTP calls and custom timers. Problems are flagged as they happen: N+1 queries, duplicated statements, slow queries, slow requests, server errors and panics. In development, a toolbar is injected at the bottom of each HTML page, and a dashboard keeps the recent history.

It is inspired by PHP's Laravel Debugbar, but built for Rust: it hooks into `tracing`, so most data is collected without changing handler code.

## Features

- **In-page toolbar.** Injected into HTML responses. It shows status, duration, query count and warnings, with panels for the timeline, queries, logs, HTTP calls, request, response and browser events. AJAX requests (`fetch` and `XMLHttpRequest`) made by the page appear in a picker.
- **Dashboard** at `/__debugbar`, with:
  - filters (method, status class, path, minimum duration, warnings only) and live updates over server-sent events
  - a waterfall timeline
  - JSON and HAR export, and "Copy as cURL"
  - side-by-side comparison of two requests
  - process info (uptime, Tokio workers and tasks, allocator counters)
- **`tracing` integration.** `DebugLayer` attaches events and spans to the request that produced them. SQLx statements are recognized automatically, with no wrapping needed.
- **Query analysis.** Flags N+1 patterns (statements normalized to their shape), exact duplicates and slow queries. With the `sqlx` feature, it can run `EXPLAIN` from the dashboard in development, inside a read-only transaction.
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
rust-debugbar = { git = "https://github.com/samsurijal/rush-debugbar", tag = "v0.2.0" }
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

With `DebugLayer` installed, SQLx statements are captured from the `sqlx::query` target, including duration and row counts. Bind values are never recorded. To enable the EXPLAIN button (development only):

```rust
debugbar.set_explain_pool(pool.clone());
```

Only statements already present in the history can be explained. They must be single `SELECT` or `WITH` statements, and they run inside a read-only transaction with a 5-second timeout. Parameterized statements use `EXPLAIN (GENERIC_PLAN)`, which requires PostgreSQL 16 or later.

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
| GET | `/assets/toolbar.js` | Toolbar script |

## Environments

| Environment | Recommendation |
|---|---|
| Development | Enable. Bind to loopback. |
| UAT | Enable only temporarily: set a token, an allowlist, an audit log and `DEBUGBAR_EXPIRES_AT`, and keep it behind a VPN or an authenticated proxy. Leave toolbar injection off unless testers need it. |
| Production | Keep disabled. |

See [SECURITY.md](SECURITY.md) before enabling it anywhere other than a developer machine.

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
- The toolbar needs the page to allow scripts from the app's own origin. A strict CSP without `'self'` blocks it.
- Responses larger than 1 MiB, compressed responses and streaming bodies are passed through without capture or injection.
- Instrumentation overhead has not been benchmarked. The debugbar is a development tool.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets --all-features
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## Author

Maintained by [Sam Rijal](https://github.com/samsurijal).

## License

Released under the [MIT License](LICENSE).
