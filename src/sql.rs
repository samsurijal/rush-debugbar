use crate::debugbar::DebugContext;
use serde_json::json;
use sqlx::{PgPool, Row};
use std::time::Instant;

/// Minimal measured SQLx example. Keep SQL values parameterized and never record bind values by default.
pub async fn count_users(pool: &PgPool, ctx: &DebugContext) -> Result<i64, sqlx::Error> {
    let started = Instant::now();
    let result = sqlx::query("SELECT COUNT(*) AS total FROM users")
        .fetch_one(pool).await;
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    match &result {
        Ok(row) => {
            let count: i64 = row.try_get("total")?;
            ctx.event("sql", "SELECT COUNT(*) AS total FROM users", Some(elapsed), Some(200), Some(json!({"rows":1,"slow":elapsed>100.0})));
            Ok(count)
        }
        Err(e) => { ctx.event("sql_error", "SELECT COUNT(*) AS total FROM users", Some(elapsed), None, Some(json!({"error": e.to_string()}))); Err(sqlx::Error::Protocol(e.to_string())) }
    }
}
