//! EXPLAIN for captured PostgreSQL statements.
//!
//! Statements are planned without being executed:
//!
//! - Statements without parameters run as `EXPLAIN <statement>`.
//! - Statements with `$n` parameters are prepared and explained with
//!   `plan_cache_mode = force_generic_plan`, which gives the generic plan
//!   without needing parameter values. This works on PostgreSQL 12 and later
//!   (`EXPLAIN (GENERIC_PLAN)` would require 16).
//!
//! Each run opens a dedicated connection inside a read-only transaction with
//! a 5-second statement timeout, and closes it afterwards. Pool connections
//! and the SQLx statement cache are never touched, so a prepared statement
//! cannot leak into application queries.

use serde::Serialize;

/// The SQL that will be sent for a statement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExplainPlan {
    /// Statements run before the EXPLAIN (the `PREPARE`, if any).
    pub setup: Vec<String>,
    /// The EXPLAIN statement itself.
    pub explain: String,
    /// `plain` or `generic`.
    pub mode: &'static str,
}

/// Result of a successful EXPLAIN.
#[derive(Clone, Debug, Serialize)]
pub struct ExplainOutput {
    pub mode: &'static str,
    pub query: String,
    pub plan: String,
}

/// Why a statement cannot be explained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    Empty,
    MultipleStatements,
    NotARead,
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Empty => "the statement is empty",
            Self::MultipleStatements => "only a single statement can be explained",
            Self::NotARead => "only SELECT, WITH, TABLE and VALUES statements can be explained",
        })
    }
}

const PREPARED_NAME: &str = "debugbar_explain";

/// Builds the SQL used to explain `statement`, or says why it cannot be.
pub fn plan(statement: &str) -> Result<ExplainPlan, Rejection> {
    let sql = strip_leading_comments(statement)
        .trim()
        .trim_end_matches(';')
        .trim();
    if sql.is_empty() {
        return Err(Rejection::Empty);
    }
    if sql.contains(';') {
        return Err(Rejection::MultipleStatements);
    }
    let first = sql
        .trim_start_matches('(')
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(first.as_str(), "select" | "with" | "table" | "values") {
        return Err(Rejection::NotARead);
    }

    let params = param_count(sql);
    if params == 0 {
        return Ok(ExplainPlan {
            setup: Vec::new(),
            explain: format!("EXPLAIN {sql}"),
            mode: "plain",
        });
    }
    let nulls = vec!["NULL"; params].join(", ");
    Ok(ExplainPlan {
        setup: vec![format!("PREPARE {PREPARED_NAME} AS {sql}")],
        explain: format!("EXPLAIN EXECUTE {PREPARED_NAME}({nulls})"),
        mode: "generic",
    })
}

fn strip_leading_comments(sql: &str) -> &str {
    let mut rest = sql.trim_start();
    loop {
        if let Some(after) = rest.strip_prefix("--") {
            rest = after.split_once('\n').map_or("", |(_, r)| r).trim_start();
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/").map_or("", |(_, r)| r).trim_start();
        } else {
            return rest;
        }
    }
}

/// Highest `$n` placeholder outside string literals, quoted identifiers and
/// comments.
pub fn param_count(sql: &str) -> usize {
    let bytes = sql.as_bytes();
    let mut max = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            quote @ (b'\'' | b'"') => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == quote {
                        if bytes.get(i + 1) == Some(&quote) {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    i += 1;
                }
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b'$' => {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                if end > start {
                    if let Ok(n) = sql[start..end].parse::<usize>() {
                        max = max.max(n);
                    }
                    i = end - 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    max
}

/// Runs EXPLAIN on a new connection built from `options`.
#[cfg(feature = "sqlx")]
pub async fn run(
    options: &sqlx::postgres::PgConnectOptions,
    statement: &str,
) -> Result<ExplainOutput, String> {
    use sqlx::{Connection, PgConnection};

    let plan = plan(statement).map_err(|r| r.to_string())?;
    let mut conn = PgConnection::connect_with(options)
        .await
        .map_err(|e| format!("could not connect: {e}"))?;

    let setup = std::iter::once(
        "BEGIN READ ONLY; SET LOCAL statement_timeout = '5s'; SET LOCAL plan_cache_mode = force_generic_plan",
    )
    .chain(plan.setup.iter().map(String::as_str))
    .collect::<Vec<_>>()
    .join("; ");
    let result = explain_on(&mut conn, setup, plan.explain.clone()).await;

    // Closing the connection discards the transaction and the prepared
    // statement in one step.
    let _ = conn.close().await;

    let lines = result.map_err(|e| e.to_string())?;
    let query = plan
        .setup
        .iter()
        .chain(std::iter::once(&plan.explain))
        .cloned()
        .collect::<Vec<_>>()
        .join(";\n");
    Ok(ExplainOutput {
        mode: plan.mode,
        query,
        plan: lines.join("\n"),
    })
}

#[cfg(feature = "sqlx")]
async fn explain_on(
    conn: &mut sqlx::PgConnection,
    setup: String,
    explain: String,
) -> Result<Vec<String>, sqlx::Error> {
    use sqlx::{Executor, Row};

    // A plain &str without arguments is sent with the simple query
    // protocol, so the setup batch may hold several statements. The boxed
    // futures returned by Executor also keep the handler Send.
    conn.execute(setup.as_str()).await?;
    let rows = conn.fetch_all(explain.as_str()).await?;
    rows.iter().map(|r| r.try_get::<String, _>(0)).collect()
}

// Axum handlers must be Send; this fails to compile if `run` stops being so.
#[cfg(feature = "sqlx")]
#[allow(dead_code)]
fn assert_run_is_send(options: &sqlx::postgres::PgConnectOptions) {
    fn is_send<T: Send>(_: T) {}
    is_send(run(options, "select 1"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_statements() {
        let p = plan("  SELECT * FROM users;  ").unwrap();
        assert_eq!(p.explain, "EXPLAIN SELECT * FROM users");
        assert!(p.setup.is_empty());
        assert_eq!(p.mode, "plain");

        let p = plan("-- list\n/* all */ with x as (select 1) select * from x").unwrap();
        assert_eq!(p.explain, "EXPLAIN with x as (select 1) select * from x");
        assert!(plan("(select 1) union (select 2)").is_ok());
    }

    #[test]
    fn parameterized_statements_use_a_generic_plan() {
        let sql = "SELECT s.id FROM sessions s JOIN users u ON u.id = s.user_id \
                   WHERE s.token_hash = $1 AND s.expires_at > now() AND u.role = $2";
        let p = plan(sql).unwrap();
        assert_eq!(p.mode, "generic");
        assert_eq!(p.setup, [format!("PREPARE debugbar_explain AS {sql}")]);
        assert_eq!(p.explain, "EXPLAIN EXECUTE debugbar_explain(NULL, NULL)");
    }

    #[test]
    fn counts_parameters_outside_literals() {
        assert_eq!(param_count("select $1, $3"), 3);
        assert_eq!(param_count("select '$9', \"$8\", $2 -- $7\n /* $6 */"), 2);
        assert_eq!(param_count("select 'it''s $5', $1"), 1);
        assert_eq!(param_count("select $$body$$"), 0);
    }

    #[test]
    fn rejects_writes_and_batches() {
        assert_eq!(plan("DELETE FROM users"), Err(Rejection::NotARead));
        assert_eq!(plan("update t set a = 1"), Err(Rejection::NotARead));
        assert_eq!(
            plan("SELECT 1; DROP TABLE users"),
            Err(Rejection::MultipleStatements)
        );
        assert_eq!(plan(" -- only a comment"), Err(Rejection::Empty));
    }
}
