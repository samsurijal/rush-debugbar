//! The capture middleware.

use crate::{
    access::{self, ID_HEADER, KEY_HEADER},
    alloc,
    analysis::{AnalysisConfig, analyze},
    context::DebugContext,
    panic,
    record::{BodyCapture, DebugEvent, HttpMessage, PanicInfo, RequestRecord},
    redact,
    state::DebugState,
};
use axum::{
    body::{Body, to_bytes},
    extract::{MatchedPath, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use chrono::Utc;
use futures_util::FutureExt;
use http_body::Body as _;
use std::panic::AssertUnwindSafe;
use uuid::Uuid;

/// Axum middleware that records every request passing through it.
///
/// Add it with `axum::middleware::from_fn_with_state(state, capture)` or use
/// [`DebugState::attach`].
pub async fn capture(State(state): State<DebugState>, req: Request, next: Next) -> Response {
    if !state.is_active() || state.is_ignored(req.uri().path()) {
        return next.run(req).await;
    }
    let config = &state.config;

    let id = Uuid::new_v4().to_string();
    let access_key = if config.inject_toolbar {
        Uuid::new_v4().simple().to_string()
    } else {
        String::new()
    };
    let ctx = DebugContext::with_limit(id.clone(), config.max_events);
    let started_at = Utc::now();
    let alloc_before = alloc::stats();

    let method = req.method().to_string();
    let path = req.uri().path().to_owned();
    let uri = req
        .uri()
        .path_and_query()
        .map_or_else(|| path.clone(), |pq| pq.as_str().to_owned());
    let query = redact::redact_query(req.uri().query());
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_owned());
    let http_version = format!("{:?}", req.version());
    let remote_addr = access::client_ip(
        access::peer_addr(&req),
        req.headers(),
        state.trusted_proxies(),
    )
    .map(|ip| ip.to_string());
    let request_headers = redact::redact_headers(req.headers());

    let (mut req, request_body) = capture_request_body(req, &state).await;
    req.extensions_mut().insert(ctx.clone());

    let handler = ctx.scope(next.run(req));
    let (response, panic_info) = if config.catch_panics {
        match AssertUnwindSafe(handler).catch_unwind().await {
            Ok(response) => (response, None),
            Err(payload) => {
                let info = panic::take_last().unwrap_or_else(|| PanicInfo {
                    message: panic::payload_message(payload.as_ref()),
                    ..PanicInfo::default()
                });
                (panic_response(&state), Some(info))
            }
        }
    } else {
        (handler.await, None)
    };

    let duration_ms = ctx.elapsed_ms();
    let status = response.status().as_u16();
    ctx.push_unbounded(DebugEvent {
        at_ms: 0.0,
        kind: "request".into(),
        label: format!("{method} {path}"),
        duration_ms: Some(duration_ms),
        status: Some(status),
        detail: None,
    });

    let memory = crate::operation::memory_delta(alloc_before);

    // Everything the summary depends on (status, events, panic, duration)
    // is known now, so the record is analysed before the body is touched.
    // That lets the toolbar snippet carry the final summary and the bar can
    // draw it on first paint, without waiting for a fetch.
    let mut record = RequestRecord {
        id: id.clone(),
        kind: "http".into(),
        method,
        path,
        uri,
        query,
        route,
        status,
        started_at,
        duration_ms,
        http_version,
        remote_addr,
        request: HttpMessage {
            headers: request_headers,
            body: request_body,
        },
        events: ctx.snapshot(),
        dropped_events: ctx.dropped_events(),
        panic: panic_info,
        memory,
        access_key,
        ..RequestRecord::default()
    };
    analyze(&mut record, &AnalysisConfig::from(config));

    let snippet = toolbar_snippet(&config.base_path, &record);
    let (mut response, response_message) = process_response(response, &state, &snippet).await;
    record.response = response_message;

    if let Ok(v) = HeaderValue::from_str(&id) {
        response.headers_mut().insert(ID_HEADER, v);
    }
    if !record.access_key.is_empty() {
        if let Ok(v) = HeaderValue::from_str(&record.access_key) {
            response.headers_mut().insert(KEY_HEADER, v);
        }
    }

    state.push(record);
    response
}

fn content_type(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

async fn capture_request_body(req: Request, state: &DebugState) -> (Request, Option<BodyCapture>) {
    let config = &state.config;
    if !config.capture_bodies {
        return (req, None);
    }
    let ct = content_type(req.headers());
    let size = req.body().size_hint().upper();
    if size == Some(0) {
        return (req, None);
    }
    let ct_ref = ct.as_deref();
    match ct_ref {
        Some(c) if c.to_ascii_lowercase().starts_with("multipart/") => {
            return (
                req,
                Some(redact::skipped_body(
                    ct_ref,
                    size,
                    "multipart bodies are not captured",
                )),
            );
        }
        Some(c) if !redact::is_textual(c) => {
            return (
                req,
                Some(redact::skipped_body(ct_ref, size, "binary content type")),
            );
        }
        None if size.is_none() => return (req, None),
        _ => {}
    }
    match size {
        Some(n) if n as usize <= config.max_buffer_bytes => {}
        Some(n) => {
            return (
                req,
                Some(redact::skipped_body(
                    ct_ref,
                    Some(n),
                    "larger than the buffer limit",
                )),
            );
        }
        None => {
            return (
                req,
                Some(redact::skipped_body(
                    ct_ref,
                    None,
                    "streaming body without a known length",
                )),
            );
        }
    }

    let (parts, body) = req.into_parts();
    match to_bytes(body, config.max_buffer_bytes).await {
        Ok(bytes) => {
            let capture = redact::capture_body(&bytes, ct_ref, config.max_body_bytes);
            (Request::from_parts(parts, Body::from(bytes)), Some(capture))
        }
        Err(_) => (
            Request::from_parts(parts, Body::empty()),
            Some(redact::skipped_body(
                ct_ref,
                size,
                "the body could not be read",
            )),
        ),
    }
}

async fn process_response(
    response: Response,
    state: &DebugState,
    snippet: &str,
) -> (Response, HttpMessage) {
    let config = &state.config;
    let headers = redact::redact_headers(response.headers());
    let ct = content_type(response.headers());
    let ct_lower = ct.as_deref().unwrap_or("").to_ascii_lowercase();
    let encoded = response.headers().contains_key(header::CONTENT_ENCODING);

    let inject = config.inject_toolbar && !encoded && ct_lower.starts_with("text/html");
    let capture = config.capture_bodies && !encoded && redact::is_textual(&ct_lower);
    if !inject && !capture {
        let body = (config.capture_bodies && ct.is_some()).then(|| {
            let reason = if encoded {
                "compressed body"
            } else {
                "binary content type"
            };
            redact::skipped_body(ct.as_deref(), response.body().size_hint().exact(), reason)
        });
        return (response, HttpMessage { headers, body });
    }

    let size = response.body().size_hint().upper();
    match size {
        Some(n) if n as usize <= config.max_buffer_bytes => {}
        _ => {
            let reason = if size.is_some() {
                "larger than the buffer limit"
            } else {
                "streaming body without a known length"
            };
            let body = capture.then(|| redact::skipped_body(ct.as_deref(), size, reason));
            return (response, HttpMessage { headers, body });
        }
    }

    let (mut parts, body) = response.into_parts();
    let bytes = match to_bytes(body, config.max_buffer_bytes).await {
        Ok(bytes) => bytes,
        Err(_) => {
            let body = Some(redact::skipped_body(
                ct.as_deref(),
                size,
                "the body could not be read",
            ));
            return (
                Response::from_parts(parts, Body::empty()),
                HttpMessage { headers, body },
            );
        }
    };

    let captured =
        capture.then(|| redact::capture_body(&bytes, ct.as_deref(), config.max_body_bytes));

    let body = if inject {
        match std::str::from_utf8(&bytes)
            .ok()
            .and_then(|html| inject_toolbar(html, snippet))
        {
            Some(html) => {
                parts.headers.remove(header::CONTENT_LENGTH);
                Body::from(html)
            }
            None => Body::from(bytes),
        }
    } else {
        Body::from(bytes)
    };

    (
        Response::from_parts(parts, body),
        HttpMessage {
            headers,
            body: captured,
        },
    )
}

/// The `<script>` tag injected into HTML pages.
///
/// Besides the record id and access key it carries the record summary, so
/// the toolbar can draw its summary row before any fetch. Only data the
/// bar shows anyway goes in here: status, method, route or path, timings
/// and counts. Every value is escaped for a double-quoted attribute.
fn toolbar_snippet(base: &str, record: &RequestRecord) -> String {
    let s = &record.summary;
    let severity = if record
        .warnings
        .iter()
        .any(|w| w.kind == "panic" || w.kind == "server_error")
    {
        "err"
    } else {
        "warn"
    };
    let memory = record
        .memory
        .as_ref()
        .map_or_else(String::new, |m| m.allocated_bytes.to_string());
    let attrs: [(&str, String); 15] = [
        ("id", record.id.clone()),
        ("key", record.access_key.clone()),
        ("base", base.to_owned()),
        ("status", record.status.to_string()),
        ("method", record.method.clone()),
        (
            "path",
            record.route.clone().unwrap_or_else(|| record.path.clone()),
        ),
        ("duration", format!("{:.3}", record.duration_ms)),
        ("sql", s.sql_count.to_string()),
        ("sql-ms", format!("{:.3}", s.sql_ms)),
        ("logs", s.log_count.to_string()),
        ("http", s.http_count.to_string()),
        ("warnings", record.warnings.len().to_string()),
        ("severity", severity.to_owned()),
        ("memory", memory),
        ("version", crate::routes::toolbar_version().to_owned()),
    ];
    let mut out = format!(
        r#"<script src="{}/assets/toolbar.js?v={}""#,
        escape_attr(base),
        crate::routes::toolbar_version()
    );
    for (name, value) in attrs {
        out.push_str(" data-debugbar-");
        out.push_str(name);
        out.push_str("=\"");
        out.push_str(&escape_attr(&value));
        out.push('"');
    }
    out.push_str(" defer></script>");
    out
}

/// Escapes a value for use inside a double-quoted HTML attribute.
fn escape_attr(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

/// Inserts `snippet` before the last `</body>`. Returns `None` when the
/// document has no closing body tag.
pub(crate) fn inject_toolbar(html: &str, snippet: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let at = lower.rfind("</body>")?;
    let mut out = String::with_capacity(html.len() + snippet.len());
    out.push_str(&html[..at]);
    out.push_str(snippet);
    out.push_str(&html[at..]);
    Some(out)
}

fn panic_response(state: &DebugState) -> Response {
    if state.config.inject_toolbar {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            "<!doctype html><html><head><title>500 Internal Server Error</title></head><body>\
             <h1>Internal Server Error</h1><p>The handler panicked. The debug toolbar has the details.</p>\
             </body></html>",
        )
            .into_response()
    } else {
        (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injects_before_last_body_tag() {
        let html = "<html><body><p>&lt;/body&gt;</p></BODY></html>";
        let out = inject_toolbar(html, "<script></script>").unwrap();
        assert_eq!(
            out,
            "<html><body><p>&lt;/body&gt;</p><script></script></BODY></html>"
        );
        assert!(inject_toolbar("<p>fragment</p>", "x").is_none());
    }

    #[test]
    fn snippet_escapes_summary_attributes() {
        let mut record = RequestRecord {
            id: "rid".into(),
            access_key: "key".into(),
            method: "GET".into(),
            path: r#"/a"b<c>d&e'f"#.into(),
            status: 503,
            duration_ms: 12.3456,
            ..RequestRecord::default()
        };
        record.summary.sql_count = 7;
        record.warnings.push(crate::record::Warning {
            kind: "server_error".into(),
            ..Default::default()
        });
        let html = toolbar_snippet("/__debugbar", &record);

        assert!(html.contains(r#"data-debugbar-path="/a&quot;b&lt;c&gt;d&amp;e&#39;f""#));
        assert!(!html.contains("<c>"));
        assert_eq!(html.matches('<').count(), 2, "only the script tags: {html}");
        assert!(html.contains(r#"data-debugbar-status="503""#));
        assert!(html.contains(r#"data-debugbar-duration="12.346""#));
        assert!(html.contains(r#"data-debugbar-sql="7""#));
        assert!(html.contains(r#"data-debugbar-warnings="1""#));
        assert!(html.contains(r#"data-debugbar-severity="err""#));
        let src = format!(
            r#"src="/__debugbar/assets/toolbar.js?v={}""#,
            crate::routes::toolbar_version()
        );
        assert!(html.contains(&src), "{html}");
        assert!(html.ends_with(" defer></script>"));
    }

    #[test]
    fn escape_attr_covers_html_metacharacters() {
        assert_eq!(escape_attr(r#"<>&"'x"#), "&lt;&gt;&amp;&quot;&#39;x");
    }
}
