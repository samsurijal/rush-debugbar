# Rust Debugbar

A request-inspection tool for applications built with Axum. The current implementation records HTTP request metadata and timing, keeps a bounded in-memory request history, and provides a small browser dashboard. It also includes optional helpers for timing SQLx queries and outgoing Reqwest calls.

The project is under active development. It is not a drop-in replacement for Laravel Debugbar. Review the limitations and security notes before connecting it to an application.

## Current scope

- Axum middleware for request ID, status code, path, and elapsed time.
- Request-scoped event collection.
- Bounded in-memory request history.
- Basic HTML dashboard for recent requests.
- SQLx query timing helper. Instrumentation is explicit; queries are not intercepted automatically.
- Reqwest wrapper for outgoing request timing.
- Header redaction helper.

Browser telemetry is an early scaffold. Events are not yet attached to stored request records. The sample does not provide persistent history, a complete authentication system, or enforced IP allowlisting. See [Security](SECURITY.md) and [Limitations](#limitations).

## Requirements

- Rust stable
- Cargo
- PostgreSQL when integrating the SQLx example with an application database

## Run the example

```bash
git clone https://github.com/your-account/rust-debugbar.git
cd rust-debugbar
cargo run
```

The example binds to `127.0.0.1:3000` by default.

- Application: <http://127.0.0.1:3000/>
- Dashboard: <http://127.0.0.1:3000/__debugbar>

The application reads configuration from environment variables. It does not load `.env` automatically.

PowerShell:

```powershell
$env:APP_ENV = "development"
$env:DEBUGBAR_ENABLED = "true"
cargo run
```

Linux/macOS:

```bash
APP_ENV=development DEBUGBAR_ENABLED=true cargo run
```

See `.env.example` for the available settings. Copy it to `.env` for your own reference, then export the values using your preferred environment loader.

## Add it to an Axum application

Create one `DebugState` during application startup and add the `capture` middleware to the router you want to inspect.

```rust
use axum::{middleware, routing::get, Router};
use rust_debugbar::debugbar::{capture, DebugConfig, DebugState};

let config = DebugConfig::from_env();
let debug_state = DebugState::new(config)?;

let app = Router::new()
    .route("/", get(|| async { "ok" }))
    .layer(middleware::from_fn_with_state(
        debug_state.clone(),
        capture,
    ));
```

Handlers can receive `DebugContext` through Axum's request extensions and add events where useful. SQLx and Reqwest calls must be instrumented explicitly; see `src/sql.rs` and `src/http_client.rs`.

Mount the debug routes only on a private or administrator-only router. Do not expose them through the public application router without an access-control layer.

## Configuration

| Variable | Description |
|---|---|
| `APP_ENV` | Environment name: `development`, `uat`, or `production` |
| `BIND_ADDR` | Listener address; defaults to `127.0.0.1:3000` |
| `DATABASE_URL` | PostgreSQL connection string for application integration |
| `DEBUGBAR_ENABLED` | Enables request capture |
| `DEBUGBAR_TOKEN` | Bearer token used by the sample debug endpoints outside development |
| `DEBUGBAR_ALLOWED_IPS` | Reserved configuration; not enforced by the current implementation |
| `DEBUGBAR_MAX_REQUESTS` | Maximum number of request records kept in memory |

## Environment guidance

| Environment | Guidance |
|---|---|
| Development | Enable on a local machine. Prefer loopback binding. |
| UAT | Keep disabled unless access is temporary and protected by VPN or an authenticated reverse proxy. |
| Production | Keep disabled. If exceptional access is required, use a private administrative route, strong authentication, network restrictions, audit logging, and a time limit. |

A bearer token alone is not a complete production access-control design. Do not rely on `DEBUGBAR_ALLOWED_IPS`; the current sample does not enforce it. Do not trust `X-Forwarded-For` unless the trusted proxy chain is explicitly configured.

## Checks

Run these commands before submitting changes:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets --all-features
```

The GitHub Actions workflow runs the same checks on pushes and pull requests.

## Limitations

- Browser events are not yet correlated with and stored alongside the originating request.
- The JavaScript agent is not automatically served by the example application.
- SQLx instrumentation is explicit and does not intercept every query automatically.
- Request history is held in process memory and is lost when the application restarts.
- IP allowlisting, persistent audit logs, and role-based access control are not implemented.
- SQLx/PostgreSQL and Reqwest integration tests need to be added before relying on those integrations.
- Instrumentation overhead has not been benchmarked.

Contributions and focused bug reports are welcome. Please do not include credentials, production logs, or personal data in issues.
