//! Turns raw events into totals and warnings: slow queries, N+1 patterns,
//! duplicated statements, slow requests and server errors.

use crate::{
    config::DebugConfig,
    record::{RequestRecord, Summary, Warning},
};
use serde_json::{json, Value};
use std::collections::HashMap;

/// Thresholds used by [`analyze`].
#[derive(Clone, Debug)]
pub struct AnalysisConfig {
    pub slow_query_ms: f64,
    pub slow_request_ms: f64,
    pub n_plus_one_threshold: usize,
}

impl From<&DebugConfig> for AnalysisConfig {
    fn from(c: &DebugConfig) -> Self {
        Self {
            slow_query_ms: c.slow_query_ms,
            slow_request_ms: c.slow_request_ms,
            n_plus_one_threshold: c.n_plus_one_threshold,
        }
    }
}

const MAX_SLOW_QUERY_WARNINGS: usize = 10;

/// Fills `record.summary` and `record.warnings` from `record.events`.
pub fn analyze(record: &mut RequestRecord, cfg: &AnalysisConfig) {
    let mut summary = Summary {
        browser_count: record.browser_events.len(),
        ..Summary::default()
    };
    // normalized statement -> (count, first raw statement)
    let mut shapes: HashMap<String, (usize, String)> = HashMap::new();
    // exact statement without placeholders -> count
    let mut exact: HashMap<String, usize> = HashMap::new();
    let mut slow = Vec::new();

    for event in &mut record.events {
        let duration = event.duration_ms.unwrap_or(0.0);
        match event.kind.as_str() {
            "sql" | "sql_error" => {
                summary.sql_count += 1;
                summary.sql_ms += duration;
                if event.kind == "sql_error" {
                    summary.error_count += 1;
                }
                let statement = statement_of(event.detail.as_ref(), &event.label);
                if duration >= cfg.slow_query_ms {
                    summary.slow_queries += 1;
                    mark_slow(&mut event.detail);
                    slow.push((statement.clone(), duration));
                }
                shapes
                    .entry(normalize_sql(&statement))
                    .or_insert_with(|| (0, statement.clone()))
                    .0 += 1;
                if !has_placeholder(&statement) {
                    *exact.entry(statement).or_default() += 1;
                }
            }
            "http" | "http_error" => {
                summary.http_count += 1;
                summary.http_ms += duration;
                if event.kind == "http_error" {
                    summary.error_count += 1;
                }
            }
            "log" => {
                summary.log_count += 1;
                let level = event
                    .detail
                    .as_ref()
                    .and_then(|d| d.get("level"))
                    .and_then(Value::as_str);
                if level == Some("ERROR") {
                    summary.error_count += 1;
                }
            }
            "span" => summary.span_count += 1,
            "timer" => summary.timer_count += 1,
            _ => {}
        }
    }

    let mut warnings = Vec::new();

    let mut patterns: Vec<_> = shapes
        .into_iter()
        .filter(|(_, (count, _))| {
            cfg.n_plus_one_threshold > 1 && *count >= cfg.n_plus_one_threshold
        })
        .collect();
    patterns.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then_with(|| a.0.cmp(&b.0)));
    for (shape, (count, _)) in &patterns {
        warnings.push(Warning {
            kind: "n_plus_one".into(),
            message: format!("{count} queries with the same shape; possible N+1"),
            count: Some(*count),
            sql: Some(shape.clone()),
        });
    }

    let mut duplicates: Vec<_> = exact
        .into_iter()
        .filter(|(stmt, count)| {
            *count > 1
                && !patterns
                    .iter()
                    .any(|(shape, _)| *shape == normalize_sql(stmt))
        })
        .collect();
    duplicates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (statement, count) in duplicates {
        warnings.push(Warning {
            kind: "duplicate_query".into(),
            message: format!("identical statement executed {count} times"),
            count: Some(count),
            sql: Some(statement),
        });
    }

    slow.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (statement, ms) in slow.into_iter().take(MAX_SLOW_QUERY_WARNINGS) {
        warnings.push(Warning {
            kind: "slow_query".into(),
            message: format!("query took {ms:.1} ms"),
            count: None,
            sql: Some(statement),
        });
    }

    if record.duration_ms >= cfg.slow_request_ms {
        warnings.push(Warning {
            kind: "slow_request".into(),
            message: format!("request took {:.0} ms", record.duration_ms),
            ..Warning::default()
        });
    }
    if let Some(panic) = &record.panic {
        summary.error_count += 1;
        warnings.push(Warning {
            kind: "panic".into(),
            message: format!("handler panicked: {}", panic.message),
            ..Warning::default()
        });
    } else if record.status >= 500 {
        summary.error_count += 1;
        warnings.push(Warning {
            kind: "server_error".into(),
            message: format!("response status {}", record.status),
            ..Warning::default()
        });
    }
    if record.dropped_events > 0 {
        warnings.push(Warning {
            kind: "events_dropped".into(),
            message: format!(
                "{} events were dropped; raise DEBUGBAR_MAX_EVENTS to keep them",
                record.dropped_events
            ),
            count: Some(record.dropped_events),
            sql: None,
        });
    }

    record.summary = summary;
    record.warnings = warnings;
}

fn statement_of(detail: Option<&Value>, label: &str) -> String {
    detail
        .and_then(|d| d.get("statement"))
        .and_then(Value::as_str)
        .unwrap_or(label)
        .trim()
        .to_owned()
}

fn mark_slow(detail: &mut Option<Value>) {
    match detail {
        Some(Value::Object(map)) => {
            map.insert("slow".into(), Value::Bool(true));
        }
        None => *detail = Some(json!({ "slow": true })),
        Some(_) => {}
    }
}

/// Reduces a statement to its shape: literals and placeholders become `?`,
/// `IN` lists collapse to a single `?`, whitespace is collapsed and the text
/// is lowercased.
pub fn normalize_sql(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                while let Some(n) = chars.next() {
                    if n == '\'' {
                        if chars.peek() == Some(&'\'') {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                }
                out.push('?');
            }
            '$' if chars.peek().is_some_and(char::is_ascii_digit) => {
                while chars.peek().is_some_and(char::is_ascii_digit) {
                    chars.next();
                }
                out.push('?');
            }
            c if c.is_ascii_digit()
                && !out
                    .chars()
                    .next_back()
                    .is_some_and(|p| p.is_alphanumeric() || p == '_') =>
            {
                while chars
                    .peek()
                    .is_some_and(|n| n.is_ascii_digit() || *n == '.')
                {
                    chars.next();
                }
                out.push('?');
            }
            c if c.is_whitespace() => {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            c => out.extend(c.to_lowercase()),
        }
    }
    let mut out = out.trim().trim_end_matches(';').trim_end().to_owned();
    loop {
        let next = out.replace("?, ?", "?").replace("?,?", "?");
        if next == out {
            return out;
        }
        out = next;
    }
}

fn has_placeholder(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    bytes.contains(&b'?')
        || bytes
            .windows(2)
            .any(|w| w[0] == b'$' && w[1].is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::DebugEvent;

    fn sql(statement: &str, ms: f64) -> DebugEvent {
        DebugEvent {
            kind: "sql".into(),
            label: statement.into(),
            duration_ms: Some(ms),
            ..DebugEvent::default()
        }
    }

    fn cfg() -> AnalysisConfig {
        AnalysisConfig {
            slow_query_ms: 50.0,
            slow_request_ms: 500.0,
            n_plus_one_threshold: 3,
        }
    }

    #[test]
    fn normalizes_literals_and_lists() {
        assert_eq!(
            normalize_sql("SELECT *  FROM t1 WHERE id = 42 AND name = 'O''Brien'"),
            "select * from t1 where id = ? and name = ?"
        );
        assert_eq!(
            normalize_sql("select * from users where id in ($1, $2, $3);"),
            "select * from users where id in (?)"
        );
        assert_eq!(normalize_sql("SELECT 1.5"), normalize_sql("select   2.75"));
    }

    #[test]
    fn detects_n_plus_one_duplicates_and_slow_queries() {
        let mut record = RequestRecord {
            duration_ms: 800.0,
            status: 200,
            events: vec![
                sql("SELECT * FROM users", 2.0),
                sql("SELECT * FROM orders WHERE user_id = $1", 1.0),
                sql("SELECT * FROM orders WHERE user_id = $1", 1.0),
                sql("SELECT * FROM orders WHERE user_id = $1", 1.0),
                sql("SELECT count(*) FROM audit", 1.0),
                sql("SELECT count(*) FROM audit", 1.0),
                sql("SELECT pg_sleep(0.1)", 120.0),
            ],
            ..RequestRecord::default()
        };
        analyze(&mut record, &cfg());

        assert_eq!(record.summary.sql_count, 7);
        assert_eq!(record.summary.slow_queries, 1);
        let kinds: Vec<_> = record.warnings.iter().map(|w| w.kind.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "n_plus_one",
                "duplicate_query",
                "slow_query",
                "slow_request"
            ]
        );
        assert_eq!(record.warnings[0].count, Some(3));
        assert_eq!(record.events[6].detail.as_ref().unwrap()["slow"], true);
    }

    #[test]
    fn counts_errors() {
        let mut record = RequestRecord {
            status: 503,
            events: vec![DebugEvent {
                kind: "log".into(),
                detail: Some(json!({ "level": "ERROR" })),
                ..DebugEvent::default()
            }],
            ..RequestRecord::default()
        };
        analyze(&mut record, &cfg());
        assert_eq!(record.summary.error_count, 2);
        assert_eq!(record.warnings[0].kind, "server_error");
    }
}
