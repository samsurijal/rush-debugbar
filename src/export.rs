//! HAR 1.2 export.

use crate::record::{HttpMessage, RequestRecord};
use axum::http::StatusCode;
use serde_json::{Value, json};

fn header_list(message: &HttpMessage) -> Vec<Value> {
    message
        .headers
        .as_object()
        .map(|map| {
            map.iter()
                .map(|(name, value)| json!({ "name": name, "value": value.as_str().unwrap_or_default() }))
                .collect()
        })
        .unwrap_or_default()
}

fn query_list(query: &Value) -> Vec<Value> {
    let Some(map) = query.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, value) in map {
        match value {
            Value::Array(items) => out.extend(
                items
                    .iter()
                    .map(|v| json!({ "name": name, "value": v.as_str().unwrap_or_default() })),
            ),
            v => out.push(json!({ "name": name, "value": v.as_str().unwrap_or_default() })),
        }
    }
    out
}

/// Builds a HAR document with a single entry for `record`. Values are the
/// redacted ones stored in the record.
pub fn har(record: &RequestRecord) -> Value {
    let host = record
        .request
        .headers
        .get("host")
        .and_then(Value::as_str)
        .unwrap_or("localhost");
    let request_body = record.request.body.as_ref();
    let response_body = record.response.body.as_ref();
    let response_type = response_body
        .and_then(|b| b.content_type.clone())
        .unwrap_or_default();

    let mut request = json!({
        "method": record.method,
        "url": format!("http://{host}{}", record.uri),
        "httpVersion": record.http_version,
        "cookies": [],
        "headers": header_list(&record.request),
        "queryString": query_list(&record.query),
        "headersSize": -1,
        "bodySize": request_body.and_then(|b| b.size).map_or(-1, |s| s as i64),
    });
    if let Some(body) = request_body.filter(|b| b.text.is_some()) {
        request["postData"] = json!({
            "mimeType": body.content_type.clone().unwrap_or_default(),
            "text": body.text,
        });
    }

    json!({
        "log": {
            "version": "1.2",
            "creator": { "name": "rust-debugbar", "version": env!("CARGO_PKG_VERSION") },
            "entries": [{
                "startedDateTime": record.started_at.to_rfc3339(),
                "time": record.duration_ms,
                "request": request,
                "response": {
                    "status": record.status,
                    "statusText": StatusCode::from_u16(record.status).ok().and_then(|s| s.canonical_reason()).unwrap_or(""),
                    "httpVersion": record.http_version,
                    "cookies": [],
                    "headers": header_list(&record.response),
                    "content": {
                        "size": response_body.and_then(|b| b.size).map_or(-1, |s| s as i64),
                        "mimeType": response_type,
                        "text": response_body.and_then(|b| b.text.clone()),
                    },
                    "redirectURL": "",
                    "headersSize": -1,
                    "bodySize": response_body.and_then(|b| b.size).map_or(-1, |s| s as i64),
                },
                "cache": {},
                "timings": { "send": 0, "wait": record.duration_ms, "receive": 0 },
                "_debugbar": {
                    "id": record.id,
                    "route": record.route,
                    "summary": record.summary,
                    "warnings": record.warnings,
                },
            }],
        }
    })
}
