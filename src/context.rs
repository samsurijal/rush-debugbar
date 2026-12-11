//! Per-request event collector.

use crate::record::DebugEvent;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

/// Default number of events kept per request.
pub const DEFAULT_MAX_EVENTS: usize = 1000;

tokio::task_local! {
    static CURRENT: DebugContext;
}

/// Returns the context of the request being handled by the current task.
///
/// The capture middleware sets it for the handler's task. Work moved to a
/// spawned task needs [`DebugContext::scope`] to keep it.
pub fn current() -> Option<DebugContext> {
    CURRENT.try_with(Clone::clone).ok()
}

/// Collects events for a single request.
///
/// Handlers can take it from the request extensions
/// (`Extension<DebugContext>`) or call [`current`].
#[derive(Clone, Debug)]
pub struct DebugContext {
    pub id: String,
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    started: Instant,
    events: Mutex<Vec<DebugEvent>>,
    dropped: AtomicUsize,
    max_events: usize,
}

impl DebugContext {
    pub fn new(id: String) -> Self {
        Self::with_limit(id, DEFAULT_MAX_EVENTS)
    }

    pub fn with_limit(id: String, max_events: usize) -> Self {
        Self {
            id,
            inner: Arc::new(Inner {
                started: Instant::now(),
                events: Mutex::new(Vec::new()),
                dropped: AtomicUsize::new(0),
                max_events,
            }),
        }
    }

    /// Milliseconds since the request started.
    pub fn elapsed_ms(&self) -> f64 {
        self.inner.started.elapsed().as_secs_f64() * 1000.0
    }

    /// Records an event that has just finished. When `duration_ms` is given,
    /// the event is placed on the timeline at its start time.
    pub fn event(
        &self,
        kind: &str,
        label: &str,
        duration_ms: Option<f64>,
        status: Option<u16>,
        detail: Option<Value>,
    ) {
        let now = self.elapsed_ms();
        let at_ms = duration_ms.map_or(now, |d| (now - d).max(0.0));
        self.push(DebugEvent {
            at_ms,
            kind: kind.into(),
            label: label.into(),
            duration_ms,
            status,
            detail,
        });
    }

    /// Appends a fully built event, subject to the per-request limit.
    pub fn push(&self, event: DebugEvent) {
        let mut events = self.inner.events.lock();
        if events.len() >= self.inner.max_events {
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        events.push(event);
    }

    pub(crate) fn push_unbounded(&self, event: DebugEvent) {
        self.inner.events.lock().push(event);
    }

    /// Adds a log message without going through `tracing`.
    pub fn log(&self, level: &str, message: impl Into<String>) {
        let message = message.into();
        self.event(
            "log",
            &message,
            None,
            None,
            Some(json!({ "level": level.to_ascii_uppercase(), "target": "app" })),
        );
    }

    /// Records a database statement that was timed by the caller.
    pub fn query(&self, sql: &str, duration_ms: f64, rows: Option<u64>) {
        self.event(
            "sql",
            sql,
            Some(duration_ms),
            None,
            Some(json!({ "statement": sql, "rows_returned": rows, "source": "manual" })),
        );
    }

    /// Times a closure and records it on the timeline.
    pub fn measure<T>(&self, label: &str, f: impl FnOnce() -> T) -> T {
        let _timer = self.timer(label);
        f()
    }

    /// Times a future and records it on the timeline.
    pub async fn measure_async<T>(&self, label: &str, fut: impl Future<Output = T>) -> T {
        let _timer = self.timer(label);
        fut.await
    }

    /// Starts a timer that is recorded when dropped or stopped.
    pub fn timer(&self, label: impl Into<String>) -> Timer {
        Timer {
            ctx: self.clone(),
            label: label.into(),
            start_ms: self.elapsed_ms(),
            started: Instant::now(),
        }
    }

    /// Runs `fut` with this context as the [`current`] one. Use it for
    /// spawned tasks: `tokio::spawn(ctx.scope(async { ... }))`.
    pub fn scope<F: Future>(&self, fut: F) -> impl Future<Output = F::Output> {
        CURRENT.scope(self.clone(), fut)
    }

    /// Runs `f` with this context as the [`current`] one, for synchronous
    /// code such as GUI event handlers.
    pub fn scope_sync<R>(&self, f: impl FnOnce() -> R) -> R {
        CURRENT.sync_scope(self.clone(), f)
    }

    /// Copy of the events recorded so far.
    pub fn snapshot(&self) -> Vec<DebugEvent> {
        self.inner.events.lock().clone()
    }

    /// Number of events discarded because of the per-request limit.
    pub fn dropped_events(&self) -> usize {
        self.inner.dropped.load(Ordering::Relaxed)
    }
}

/// Timer returned by [`DebugContext::timer`].
#[must_use = "the timer is recorded when it is dropped"]
pub struct Timer {
    ctx: DebugContext,
    label: String,
    start_ms: f64,
    started: Instant,
}

impl Timer {
    /// Stops the timer now. Dropping it has the same effect.
    pub fn stop(self) {}
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.ctx.push(DebugEvent {
            at_ms: self.start_ms,
            kind: "timer".into(),
            label: std::mem::take(&mut self.label),
            duration_ms: Some(self.started.elapsed().as_secs_f64() * 1000.0),
            status: None,
            detail: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_bounded() {
        let ctx = DebugContext::with_limit("x".into(), 2);
        for i in 0..5 {
            ctx.log("info", format!("line {i}"));
        }
        assert_eq!(ctx.snapshot().len(), 2);
        assert_eq!(ctx.dropped_events(), 3);
    }

    #[test]
    fn timers_record_on_drop() {
        let ctx = DebugContext::new("x".into());
        let value = ctx.measure("work", || 41 + 1);
        assert_eq!(value, 42);
        {
            let _t = ctx.timer("block");
        }
        let kinds: Vec<_> = ctx.snapshot().into_iter().map(|e| e.label).collect();
        assert_eq!(kinds, ["work", "block"]);
    }

    #[tokio::test]
    async fn scope_sets_current() {
        assert!(current().is_none());
        let ctx = DebugContext::new("abc".into());
        let id = ctx.scope(async { current().map(|c| c.id) }).await;
        assert_eq!(id.as_deref(), Some("abc"));
    }
}
