//! Redaction of headers, query strings and bodies before they are stored.

use crate::record::BodyCapture;
use axum::http::HeaderMap;
use serde_json::{Map, Value};

/// Replacement text for removed values.
pub const REDACTED: &str = "[REDACTED]";

const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
    "x-csrf-token",
    "x-xsrf-token",
    "x-debugbar-key",
];

/// Keys that are redacted when they match exactly (after normalization).
const EXACT_KEYS: &[&str] = &[
    "pin", "otp", "cvv", "cvc", "ssn", "pwd", "auth", "jwt", "sid",
];
/// Keys that are redacted when they contain one of these fragments.
const KEY_FRAGMENTS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "authorization",
    "credential",
    "privatekey",
    "cardnumber",
    "creditcard",
    "session",
    "cookie",
    "signature",
];

/// Converts headers to a JSON object, replacing credentials with
/// `[REDACTED]`. Repeated headers are joined with `, `.
pub fn redact_headers(headers: &HeaderMap) -> Value {
    let mut out = Map::new();
    for name in headers.keys() {
        let value = if SENSITIVE_HEADERS.contains(&name.as_str()) {
            REDACTED.to_owned()
        } else {
            headers
                .get_all(name)
                .iter()
                .map(|v| v.to_str().unwrap_or("[BINARY]"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        out.insert(name.as_str().to_owned(), Value::String(value));
    }
    Value::Object(out)
}

/// `true` for field names that usually hold secrets or personal data.
pub fn is_sensitive_key(key: &str) -> bool {
    let key: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    EXACT_KEYS.contains(&key.as_str()) || KEY_FRAGMENTS.iter().any(|f| key.contains(f))
}

/// Redacts sensitive keys anywhere inside a JSON value.
pub fn redact_json(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                if is_sensitive_key(key) {
                    *v = Value::String(REDACTED.into());
                } else {
                    redact_json(v);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_json),
        _ => {}
    }
}

/// Builds a JSON object from key/value pairs, redacting sensitive keys.
/// Repeated keys become arrays.
pub fn redact_pairs(pairs: Vec<(String, String)>) -> Value {
    let mut out = Map::new();
    for (key, value) in pairs {
        let value = if is_sensitive_key(&key) {
            Value::String(REDACTED.into())
        } else {
            Value::String(value)
        };
        match out.get_mut(&key) {
            Some(Value::Array(items)) => items.push(value),
            Some(existing) => *existing = Value::Array(vec![existing.take(), value]),
            None => {
                out.insert(key, value);
            }
        }
    }
    Value::Object(out)
}

/// Parses and redacts a query string.
pub fn redact_query(query: Option<&str>) -> Value {
    match query {
        None | Some("") => Value::Object(Map::new()),
        Some(q) => match serde_urlencoded::from_str::<Vec<(String, String)>>(q) {
            Ok(pairs) => redact_pairs(pairs),
            Err(_) => serde_json::json!({ "_raw": "[unparseable query string]" }),
        },
    }
}

/// `true` for content types that are stored as text.
pub(crate) fn is_textual(content_type: &str) -> bool {
    let ct = content_type.to_ascii_lowercase();
    !ct.starts_with("text/event-stream")
        && (ct.starts_with("text/")
            || ct.contains("json")
            || ct.contains("xml")
            || ct.contains("x-www-form-urlencoded")
            || ct.contains("javascript")
            || ct.contains("graphql"))
}

/// Builds a [`BodyCapture`] from a fully buffered body. JSON and form bodies
/// are parsed and redacted before they are truncated.
pub(crate) fn capture_body(bytes: &[u8], content_type: Option<&str>, max: usize) -> BodyCapture {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    let mut note = None;
    let text = if ct.contains("json") {
        match serde_json::from_slice::<Value>(bytes) {
            Ok(mut value) => {
                redact_json(&mut value);
                serde_json::to_string_pretty(&value).ok()
            }
            Err(_) => {
                note = Some("body is not valid JSON; stored as received".to_owned());
                Some(String::from_utf8_lossy(bytes).into_owned())
            }
        }
    } else if ct.contains("x-www-form-urlencoded") {
        Some(
            serde_urlencoded::from_bytes::<Vec<(String, String)>>(bytes)
                .map(|pairs| serde_json::to_string_pretty(&redact_pairs(pairs)).unwrap_or_default())
                .unwrap_or_else(|_| "[unparseable form body]".into()),
        )
    } else {
        Some(String::from_utf8_lossy(bytes).into_owned())
    };

    let mut truncated = false;
    let text = text.map(|mut t| {
        truncated = truncate(&mut t, max);
        t
    });
    BodyCapture {
        content_type: content_type.map(str::to_owned),
        size: Some(bytes.len() as u64),
        truncated,
        text,
        note,
    }
}

/// A body that was seen but not stored.
pub(crate) fn skipped_body(
    content_type: Option<&str>,
    size: Option<u64>,
    reason: &str,
) -> BodyCapture {
    BodyCapture {
        content_type: content_type.map(str::to_owned),
        size,
        truncated: false,
        text: None,
        note: Some(reason.to_owned()),
    }
}

/// Truncates at a character boundary. Returns `true` when text was removed.
pub(crate) fn truncate(text: &mut String, max: usize) -> bool {
    if text.len() <= max {
        return false;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn masks_sensitive_headers() {
        let mut h = HeaderMap::new();
        h.insert("authorization", "Bearer abc".parse().unwrap());
        h.insert("content-type", "application/json".parse().unwrap());
        h.append("accept", "text/html".parse().unwrap());
        h.append("accept", "application/json".parse().unwrap());
        let v = redact_headers(&h);
        assert_eq!(v["authorization"], REDACTED);
        assert_eq!(v["content-type"], "application/json");
        assert_eq!(v["accept"], "text/html, application/json");
    }

    #[test]
    fn sensitive_keys() {
        for key in [
            "password",
            "newPassword",
            "api_key",
            "X-Api-Key",
            "csrf_token",
            "pin",
            "sessionId",
        ] {
            assert!(is_sensitive_key(key), "{key}");
        }
        for key in ["author", "shipping", "username", "email_opt_in", "spinner"] {
            assert!(!is_sensitive_key(key), "{key}");
        }
    }

    #[test]
    fn redacts_nested_json_and_forms() {
        let mut v =
            json!({ "user": { "name": "a", "password": "p" }, "items": [{ "token": "t" }] });
        redact_json(&mut v);
        assert_eq!(v["user"]["password"], REDACTED);
        assert_eq!(v["user"]["name"], "a");
        assert_eq!(v["items"][0]["token"], REDACTED);

        let q = redact_query(Some("page=2&tag=a&tag=b&access_token=xyz"));
        assert_eq!(q["page"], "2");
        assert_eq!(q["tag"], json!(["a", "b"]));
        assert_eq!(q["access_token"], REDACTED);
    }

    #[test]
    fn captures_and_truncates_bodies() {
        let body = capture_body(
            br#"{"password":"hunter2","note":"hello"}"#,
            Some("application/json"),
            1000,
        );
        let text = body.text.unwrap();
        assert!(!text.contains("hunter2"));
        assert!(text.contains("hello"));

        let body = capture_body("héllo wörld".as_bytes(), Some("text/plain"), 2);
        assert!(body.truncated);
        assert_eq!(body.text.as_deref(), Some("h"));
    }
}
