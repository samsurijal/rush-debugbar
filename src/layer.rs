//! `tracing` integration.
//!
//! [`DebugLayer`] attaches log events and spans emitted while a request is
//! being handled to that request's record. SQLx statements (target
//! `sqlx::query`) are recognized and stored as `sql` events, so queries are
//! captured without wrapping each call.
//!
//! ```no_run
//! use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Layer};
//!
//! tracing_subscriber::registry()
//!     // Keep the console filter on the fmt layer only; a global filter
//!     // would also hide debug events from the debugbar.
//!     .with(tracing_subscriber::fmt::layer().with_filter(EnvFilter::new("info")))
//!     .with(rust_debugbar::DebugLayer::new())
//!     .init();
//! ```

use crate::{
    context::{DebugContext, current},
    record::DebugEvent,
    redact,
};
use serde_json::{Map, Value, json};
use std::{fmt, time::Instant};
use tracing::{
    Event, Level, Metadata, Subscriber,
    field::{Field, Visit},
    span,
};
use tracing_subscriber::{Layer, layer::Context, registry::LookupSpan};

const MAX_LABEL: usize = 2000;
const SQLX_TARGET: &str = "sqlx::query";

/// `tracing_subscriber` layer that feeds the debugbar.
#[derive(Clone, Debug)]
pub struct DebugLayer {
    max_level: Level,
}

impl Default for DebugLayer {
    fn default() -> Self {
        Self::new()
    }
}

impl DebugLayer {
    /// Captures events and spans up to `DEBUG`.
    pub fn new() -> Self {
        Self {
            max_level: Level::DEBUG,
        }
    }

    /// Captures events and spans up to `level` (`TRACE` captures everything).
    pub fn with_max_level(level: Level) -> Self {
        Self { max_level: level }
    }

    fn wants(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= self.max_level || metadata.target().starts_with(SQLX_TARGET)
    }
}

struct SpanData {
    ctx: DebugContext,
    start_ms: f64,
    started: Instant,
    fields: Fields,
}

#[derive(Default)]
struct Fields {
    message: Option<String>,
    map: Map<String, Value>,
}

impl Fields {
    fn put(&mut self, field: &Field, value: Value) {
        if field.name() == "message" {
            self.message = Some(match value {
                Value::String(s) => s,
                other => other.to_string(),
            });
        } else if redact::is_sensitive_key(field.name()) {
            self.map
                .insert(field.name().into(), Value::String(redact::REDACTED.into()));
        } else {
            self.map.insert(field.name().into(), value);
        }
    }

    fn str(&self, name: &str) -> Option<&str> {
        self.map.get(name).and_then(Value::as_str)
    }
}

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.put(field, Value::String(format!("{value:?}")));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, Value::String(value.into()));
    }
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, json!(value));
    }
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, json!(value));
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.put(field, json!(value));
    }
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, json!(value));
    }
}

fn clip(mut text: String) -> String {
    redact::truncate(&mut text, MAX_LABEL);
    text
}

impl<S> Layer<S> for DebugLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn enabled(&self, metadata: &Metadata<'_>, _: Context<'_, S>) -> bool {
        self.wants(metadata)
    }

    fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
        if !self.wants(attrs.metadata()) {
            return;
        }
        let Some(debug) = current() else { return };
        let Some(span) = ctx.span(id) else { return };
        let mut fields = Fields::default();
        attrs.record(&mut fields);
        span.extensions_mut().insert(SpanData {
            start_ms: debug.elapsed_ms(),
            started: Instant::now(),
            ctx: debug,
            fields,
        });
    }

    fn on_record(&self, id: &span::Id, values: &span::Record<'_>, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id) {
            if let Some(data) = span.extensions_mut().get_mut::<SpanData>() {
                values.record(&mut data.fields);
            }
        }
    }

    fn on_close(&self, id: span::Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else { return };
        let Some(data) = span.extensions_mut().remove::<SpanData>() else {
            return;
        };
        let meta = span.metadata();
        data.ctx.push(DebugEvent {
            at_ms: data.start_ms,
            kind: "span".into(),
            label: meta.name().into(),
            duration_ms: Some(data.started.elapsed().as_secs_f64() * 1000.0),
            status: None,
            detail: Some(json!({
                "target": meta.target(),
                "level": meta.level().as_str(),
                "fields": data.fields.map,
            })),
        });
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let meta = event.metadata();
        if !self.wants(meta) {
            return;
        }
        let Some(debug) = current() else { return };
        let mut fields = Fields::default();
        event.record(&mut fields);

        if meta.target().starts_with(SQLX_TARGET) {
            record_sqlx(&debug, meta, fields);
            return;
        }

        let label = fields.message.take().unwrap_or_else(|| {
            fields
                .map
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        });
        let span = ctx.lookup_current().map(|s| s.name());
        debug.event(
            "log",
            &clip(label),
            None,
            None,
            Some(json!({
                "level": meta.level().as_str(),
                "target": meta.target(),
                "span": span,
                "file": meta.file(),
                "line": meta.line(),
                "fields": fields.map,
            })),
        );
    }
}

fn record_sqlx(debug: &DebugContext, meta: &Metadata<'_>, fields: Fields) {
    // sqlx leaves `db.statement` empty when the summary is the whole query.
    let statement = fields
        .str("db.statement")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| fields.str("summary"))
        .unwrap_or("<unknown statement>")
        .to_owned();
    let elapsed_ms = fields
        .map
        .get("elapsed_secs")
        .and_then(Value::as_f64)
        .map(|s| s * 1000.0);
    let slow = fields
        .message
        .as_deref()
        .is_some_and(|m| m.contains("slow statement"));
    debug.event(
        "sql",
        &clip(statement.clone()),
        elapsed_ms,
        None,
        Some(json!({
            "statement": statement,
            "rows_returned": fields.map.get("rows_returned"),
            "rows_affected": fields.map.get("rows_affected"),
            "source": "sqlx",
            "level": meta.level().as_str(),
            "sqlx_slow": slow,
        })),
    );
}
