//! Paths used by 0.1. Everything here is also exported from the crate root.

pub use crate::{
    config::DebugConfig,
    context::DebugContext,
    middleware::capture,
    record::{DebugEvent, RequestRecord},
    redact::redact_headers,
    routes::{routes, BrowserEvent},
    state::DebugState,
};
