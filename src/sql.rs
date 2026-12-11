//! SQLx helpers (feature `sqlx`).
//!
//! With [`DebugLayer`](crate::DebugLayer) installed, every SQLx statement is
//! captured automatically and these helpers are not needed. They are useful
//! when `tracing` is not set up, or to give a statement a custom label.
//! Do not combine both for the same query, or it is counted twice.

use crate::context::DebugContext;
use serde_json::json;
use sqlx::{PgPool, Row};
use std::{fmt::Display, future::Future, time::Instant};

/// Times a query future and records it as `sql` or `sql_error`.
///
/// ```no_run
/// # async fn demo(pool: sqlx::PgPool, ctx: rust_debugbar::DebugContext) -> Result<(), sqlx::Error> {
/// const SQL: &str = "SELECT id FROM users WHERE email = $1";
/// let row = rust_debugbar::sql::measure_query(&ctx, SQL, sqlx::query(SQL).bind("a@b.c").fetch_optional(&pool)).await?;
/// # Ok(()) }
/// ```
///
/// Bind values are never recorded.
pub async fn measure_query<T, E, F>(ctx: &DebugContext, sql: &str, fut: F) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
    E: Display,
{
    let started = Instant::now();
    let result = fut.await;
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    match &result {
        Ok(_) => ctx.event(
            "sql",
            sql,
            Some(elapsed),
            None,
            Some(json!({ "statement": sql, "source": "measure_query" })),
        ),
        Err(e) => ctx.event(
            "sql_error",
            sql,
            Some(elapsed),
            None,
            Some(json!({ "statement": sql, "source": "measure_query", "error": e.to_string() })),
        ),
    }
    result
}

/// Example query kept from 0.1. Returns the original SQLx error on failure.
pub async fn count_users(pool: &PgPool, ctx: &DebugContext) -> Result<i64, sqlx::Error> {
    const SQL: &str = "SELECT COUNT(*) AS total FROM users";
    let row = measure_query(ctx, SQL, sqlx::query(SQL).fetch_one(pool)).await?;
    row.try_get("total")
}
