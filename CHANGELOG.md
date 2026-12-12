# Changelog

Notable changes to this project are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [0.3.1] - 2026-12-12

This release removes the toolbar flicker on page load and in pages that make many AJAX calls.

### Fixed

- The toolbar is drawn complete on first paint. Before, it was attached as an empty bar and filled in after fetching its record, so every page load showed an empty bar for a moment. The middleware now puts the request summary (status, method, route or path, duration, query, log, HTTP and warning counts) in `data-` attributes of the injected tag, all escaped for HTML attributes. The full record is fetched only when a panel is opened or another request is picked.
- A minimized toolbar is attached already minimized, instead of appearing full size first.
- Picking another request keeps the current summary on screen until the new one has loaded, instead of clearing the bar.
- The toolbar works under a strict Content-Security-Policy (`script-src 'self'; style-src 'self'`). Its styles moved from an inline `<style>` element to a constructed stylesheet, and the timeline no longer uses inline style attributes.
- The toolbar host element takes no box of its own (`display: contents`), so page CSS for `div` elements cannot make it shift the layout.
- The in-page toolbar no longer flickers while the page makes fetch or XHR calls. It used to rebuild all of its markup on every tracked call, which also closed the request picker and reset the panel scroll. It now builds its layout once, updates only the parts that changed, and batches redraws into one animation frame.
- An older request that finishes loading late can no longer overwrite the one currently selected in the toolbar.
- The dashboard request list updates rows in place instead of redrawing the whole table on each live update.

### Changed

- The toolbar script is requested as `/assets/toolbar.js?v={hash}`, where the hash is taken from the script itself, and that URL is served with `Cache-Control: public, max-age=31536000, immutable`. Pages after the first use the cached copy without a revalidation request. The plain URL still works and is served with `no-cache`, as before.
- The middleware analyses a request before it injects the toolbar, so the tag can carry the final summary. Records are unchanged.
- The demo page is served with a strict Content-Security-Policy and no longer uses inline styles or event handlers.

### Added

- Browser tests in `tests/browser` (Puppeteer): every frame with the bar shows the summary, layout shift is 0, host elements keep position, font and colour, no CSP violations, the script comes from the cache on the next visit, and a minimized bar stays minimized across a refresh.

## [0.3.0] - 2026-12-12

This release takes the debugbar beyond web servers, and makes EXPLAIN work on the PostgreSQL versions people actually run.

### Added

- Operations, which capture work that is not an HTTP request: desktop, mobile, CLI and background jobs. `DebugState::record` and `record_result` cover async work, `record_sync` covers synchronous code such as GUI handlers, and `begin` returns an `Operation` for callback-style code. Operations get the same timeline, warnings and panic details as requests.
- Standalone dashboard server. `DebugState::spawn_dashboard` runs on its own thread and runtime, so it also works in apps without Tokio. `DebugState::serve` runs inside an existing runtime.
- `DebugContext::scope_sync`, which makes `current()` available in synchronous code.
- `kind` field on records (`http` or `operation`), with a filter in the API and the dashboard.
- `explain` module. `explain::plan` shows the SQL that will be sent, and `explain::run` runs EXPLAIN outside the dashboard.
- The demo can run real queries against PostgreSQL (`--features sqlx` with `DATABASE_URL`) to try EXPLAIN.
- `examples/desktop.rs`, which uses the debugbar without a web server.

### Changed

- EXPLAIN for parameterized statements now uses `PREPARE` with `plan_cache_mode = force_generic_plan`, so it works on PostgreSQL 12 and later instead of requiring 16.
- EXPLAIN runs on a dedicated connection that is closed afterwards, so pool connections and the SQLx statement cache are never affected.
- EXPLAIN also accepts `TABLE` and `VALUES` statements, and statements that start with comments or a parenthesis.
- The dashboard highlights sequential scans in plans and says whether a plan is generic.

## [0.2.0] - 2026-12-12

This release turns the 0.1 scaffold into a complete debug toolbar.

### Added

- In-page toolbar, injected into HTML responses. It has panels for the timeline, queries, logs, HTTP calls, warnings, request, response and browser events, and tracks `fetch` and `XMLHttpRequest` calls made by the page.
- Dashboard rewrite: filters, live updates over server-sent events, waterfall timeline, JSON and HAR export, "Copy as cURL", comparison of two requests, and a process info panel.
- `DebugLayer`, a `tracing-subscriber` layer that attaches log events and spans to the current request and recognizes SQLx statements automatically.
- Query analysis: N+1 detection based on normalized statements, duplicate statements, slow queries and slow requests, reported as warnings.
- EXPLAIN for captured PostgreSQL statements (`sqlx` feature, development only, read-only transaction).
- Capture of request and response headers, query strings and textual bodies, with redaction of credentials and sensitive fields.
- Panic capture: a panicking handler now returns a 500 response, and the panic message, location and backtrace are stored.
- Timers: `DebugContext::measure`, `measure_async`, `timer`, and the `measure!` macro. `rust_debugbar::current()` gives access to the request context from anywhere in the handler's task.
- `CountingAllocator` for per-request allocation figures.
- Browser telemetry stored with the originating request: JavaScript errors, unhandled rejections and navigation timing.
- Optional persistent history (`DEBUGBAR_STORAGE_PATH`).
- Audit log for every access to the debug routes (`DEBUGBAR_AUDIT_LOG`).
- Time-limited access (`DEBUGBAR_EXPIRES_AT`).
- Ignored path prefixes (`DEBUGBAR_IGNORE_PATHS`) and a configurable mount point (`DEBUGBAR_PATH`).
- `DebugConfig::builder()`, `DebugState::attach()` and `DebugState::routes()` for any router state.
- `InstrumentedHttp::send_current`, URL redaction, and the `x-debugbar-parent-id` header for outgoing calls.
- `/info` endpoint, and `/requests` filters and limits.

### Changed

- The crate uses edition 2024 and requires Rust 1.85 or later.
- Licensed under MIT.

- `DEBUGBAR_ALLOWED_IPS` is now enforced and accepts CIDR networks. `X-Forwarded-For` is only trusted from `DEBUGBAR_TRUSTED_PROXIES`.
- In development with no allowlist, the debug routes only accept loopback clients.
- A configured token is now required in development too.
- The SQLx and Reqwest helpers moved behind the `sqlx` and `reqwest` features. The crate no longer pulls in a database driver by default.
- `DebugState::new` returns `ConfigError` instead of `String`.
- The debug routes are no longer captured as application requests.
- The dashboard is in English.

### Fixed

- The dashboard showed an EXPLAIN button that could only fail when EXPLAIN was not configured. It now appears only when the `sqlx` feature and an explain pool are present, with a hint otherwise.

- Browser events sent to `/events` were accepted and then discarded.
- `sql::count_users` replaced the original SQLx error with `sqlx::Error::Protocol`.
- The dashboard could not send the bearer token, so it was unusable outside development.
- `redact_headers` kept only the last value of repeated headers.

## [0.1.0]

- Initial Axum middleware and request context.
- Bounded in-memory request history and basic dashboard.
- Explicit SQLx timing helper and Reqwest wrapper.
- Initial browser instrumentation scaffold.

[0.3.1]: https://github.com/samsurijal/rush-debugbar/releases/tag/v0.3.1
[0.3.0]: https://github.com/samsurijal/rush-debugbar/releases/tag/v0.3.0
[0.2.0]: https://github.com/samsurijal/rush-debugbar/releases/tag/v0.2.0
