//! Recording work that is not an HTTP request.
//!
//! Desktop, mobile, CLI and background-job code has no request/response
//! cycle, so the capture middleware never sees it. An *operation* is the
//! equivalent unit: a button click, a sync run, a frame, a job. Each one is
//! stored like a request, with its own timeline, queries, logs, warnings and
//! panic details, and shows up in the dashboard.
//!
//! ```no_run
//! # async fn demo(debugbar: rust_debugbar::DebugState) {
//! // Async work
//! let total = debugbar.record("sync invoices", async { 42 }).await;
//!
//! // Synchronous work, e.g. a GUI event handler
//! let saved = debugbar.record_sync("save settings", || true);
//!
//! // Callback-style code
//! let mut op = debugbar.begin("import file").category("IMPORT");
//! op.context().log("info", "parsing");
//! op.finish();
//! # }
//! ```

use crate::{
    alloc::{self, AllocStats},
    analysis::{AnalysisConfig, analyze},
    context::DebugContext,
    panic,
    record::{DebugEvent, MemoryDelta, PanicInfo, RequestRecord},
    state::DebugState,
};
use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use serde_json::json;
use std::{fmt::Display, future::Future, panic::AssertUnwindSafe};
use uuid::Uuid;

/// Default category shown in the method column for operations.
pub const DEFAULT_CATEGORY: &str = "OP";

pub(crate) fn memory_delta(before: Option<AllocStats>) -> Option<MemoryDelta> {
    match (before, alloc::stats()) {
        (Some(before), Some(after)) => Some(MemoryDelta {
            allocations: after.allocations.saturating_sub(before.allocations),
            allocated_bytes: after.allocated_bytes.saturating_sub(before.allocated_bytes),
            net_bytes: after.current_bytes as i64 - before.current_bytes as i64,
            peak_bytes: after.peak_bytes as u64,
        }),
        _ => None,
    }
}

fn panic_info(payload: &(dyn std::any::Any + Send)) -> PanicInfo {
    panic::take_last().unwrap_or_else(|| PanicInfo {
        message: panic::payload_message(payload),
        ..PanicInfo::default()
    })
}

/// A unit of work being recorded. Finished explicitly with
/// [`finish`](Self::finish), or automatically when dropped.
#[must_use = "an operation is recorded when it is finished or dropped"]
pub struct Operation {
    state: DebugState,
    ctx: DebugContext,
    name: String,
    category: String,
    started_at: DateTime<Utc>,
    alloc_before: Option<AllocStats>,
    status: u16,
    panic: Option<PanicInfo>,
    active: bool,
    finished: bool,
}

impl Operation {
    /// Label shown in the method column, e.g. `JOB`, `CLICK`, `CMD`.
    pub fn category(mut self, category: impl Into<String>) -> Self {
        self.category = category.into();
        self
    }

    /// Context used to add events. It is not set as [`current`](crate::current)
    /// automatically; use [`DebugContext::scope`] or
    /// [`DebugContext::scope_sync`] for that.
    pub fn context(&self) -> &DebugContext {
        &self.ctx
    }

    /// Request-style status code. Defaults to 200.
    pub fn set_status(&mut self, status: u16) {
        self.status = status;
    }

    /// Marks the operation as failed (status 500) and logs the error.
    pub fn fail(&mut self, error: impl Display) {
        self.status = 500;
        self.ctx.event(
            "log",
            &error.to_string(),
            None,
            None,
            Some(json!({ "level": "ERROR", "target": "operation" })),
        );
    }

    /// Stores the operation.
    pub fn finish(mut self) {
        self.complete();
    }

    fn complete(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if !self.active {
            return;
        }
        if self.panic.is_none() && std::thread::panicking() {
            self.status = 500;
            self.panic = Some(PanicInfo {
                message: "operation dropped while the thread was panicking".into(),
                ..panic::take_last().unwrap_or_default()
            });
        }
        let duration_ms = self.ctx.elapsed_ms();
        self.ctx.push_unbounded(DebugEvent {
            at_ms: 0.0,
            kind: "operation".into(),
            label: format!("{} {}", self.category, self.name),
            duration_ms: Some(duration_ms),
            status: Some(self.status),
            detail: None,
        });
        let mut record = RequestRecord {
            id: self.ctx.id.clone(),
            kind: "operation".into(),
            method: std::mem::take(&mut self.category),
            path: self.name.clone(),
            uri: std::mem::take(&mut self.name),
            status: self.status,
            started_at: self.started_at,
            duration_ms,
            events: self.ctx.snapshot(),
            dropped_events: self.ctx.dropped_events(),
            panic: self.panic.take(),
            memory: memory_delta(self.alloc_before),
            ..RequestRecord::default()
        };
        analyze(&mut record, &AnalysisConfig::from(&self.state.config));
        self.state.push(record);
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        self.complete();
    }
}

impl DebugState {
    /// Starts recording an operation by hand. Prefer [`record`](Self::record)
    /// or [`record_sync`](Self::record_sync) when the work fits in one call.
    pub fn begin(&self, name: impl Into<String>) -> Operation {
        let id = Uuid::new_v4().to_string();
        Operation {
            ctx: DebugContext::with_limit(id, self.config.max_events),
            state: self.clone(),
            name: name.into(),
            category: DEFAULT_CATEGORY.into(),
            started_at: Utc::now(),
            alloc_before: alloc::stats(),
            status: 200,
            panic: None,
            active: self.is_active(),
            finished: false,
        }
    }

    /// Records an async operation. Events emitted inside `fut` (logs, spans,
    /// SQLx statements, timers) are attached to it. A panic is recorded and
    /// then resumed, so the caller sees it as usual.
    pub async fn record<F: Future>(&self, name: impl Into<String>, fut: F) -> F::Output {
        if !self.is_active() {
            return fut.await;
        }
        let mut op = self.begin(name);
        let scoped = op.ctx.scope(fut);
        match AssertUnwindSafe(scoped).catch_unwind().await {
            Ok(value) => {
                op.finish();
                value
            }
            Err(payload) => {
                op.status = 500;
                op.panic = Some(panic_info(payload.as_ref()));
                op.finish();
                std::panic::resume_unwind(payload)
            }
        }
    }

    /// Like [`record`](Self::record), but an `Err` marks the operation as
    /// failed (status 500) and logs the error.
    pub async fn record_result<T, E, F>(&self, name: impl Into<String>, fut: F) -> Result<T, E>
    where
        F: Future<Output = Result<T, E>>,
        E: Display,
    {
        if !self.is_active() {
            return fut.await;
        }
        let mut op = self.begin(name);
        let scoped = op.ctx.scope(fut);
        match AssertUnwindSafe(scoped).catch_unwind().await {
            Ok(result) => {
                if let Err(error) = &result {
                    op.fail(error);
                }
                op.finish();
                result
            }
            Err(payload) => {
                op.status = 500;
                op.panic = Some(panic_info(payload.as_ref()));
                op.finish();
                std::panic::resume_unwind(payload)
            }
        }
    }

    /// Records synchronous work, such as a GUI event handler or a frame.
    pub fn record_sync<T>(&self, name: impl Into<String>, f: impl FnOnce() -> T) -> T {
        if !self.is_active() {
            return f();
        }
        let mut op = self.begin(name);
        let ctx = op.ctx.clone();
        match std::panic::catch_unwind(AssertUnwindSafe(|| ctx.scope_sync(f))) {
            Ok(value) => {
                op.finish();
                value
            }
            Err(payload) => {
                op.status = 500;
                op.panic = Some(panic_info(payload.as_ref()));
                op.finish();
                std::panic::resume_unwind(payload)
            }
        }
    }
}
