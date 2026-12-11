//! Instrumented `reqwest` client (feature `reqwest`).

use crate::{
    context::{current, DebugContext},
    redact,
};
use reqwest::{Client, Method, RequestBuilder, Response, Url};
use serde_json::json;
use std::time::Instant;

/// Header added to outgoing requests so a downstream service that also runs
/// the debugbar can be correlated with the calling request.
pub const PARENT_HEADER: &str = "x-debugbar-parent-id";

/// Wrapper around [`reqwest::Client`] that records outgoing calls.
#[derive(Clone, Default)]
pub struct InstrumentedHttp {
    client: Client,
}

impl InstrumentedHttp {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wraps an existing, configured client.
    pub fn from_client(client: Client) -> Self {
        Self { client }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn request(&self, method: Method, url: &str) -> RequestBuilder {
        self.client.request(method, url)
    }

    pub fn get(&self, url: &str) -> RequestBuilder {
        self.client.get(url)
    }

    pub fn post(&self, url: &str) -> RequestBuilder {
        self.client.post(url)
    }

    /// Sends the request and records it on `ctx`.
    pub async fn send(
        &self,
        request: RequestBuilder,
        label: &str,
        ctx: &DebugContext,
    ) -> Result<Response, reqwest::Error> {
        self.execute(request, label, Some(ctx)).await
    }

    /// Sends the request and records it on the current request, if any.
    pub async fn send_current(
        &self,
        request: RequestBuilder,
        label: &str,
    ) -> Result<Response, reqwest::Error> {
        let ctx = current();
        self.execute(request, label, ctx.as_ref()).await
    }

    async fn execute(
        &self,
        request: RequestBuilder,
        label: &str,
        ctx: Option<&DebugContext>,
    ) -> Result<Response, reqwest::Error> {
        let mut request = request.build()?;
        let Some(ctx) = ctx else {
            return self.client.execute(request).await;
        };
        if let Ok(value) = ctx.id.parse() {
            request.headers_mut().insert(PARENT_HEADER, value);
        }
        let method = request.method().to_string();
        let url = redact_url(request.url());

        let started = Instant::now();
        let result = self.client.execute(request).await;
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        match &result {
            Ok(response) => ctx.event(
                "http",
                label,
                Some(elapsed),
                Some(response.status().as_u16()),
                Some(json!({ "method": method, "url": url })),
            ),
            Err(error) => ctx.event(
                "http_error",
                label,
                Some(elapsed),
                None,
                Some(json!({ "method": method, "url": url, "error": error.to_string() })),
            ),
        }
        result
    }
}

/// Removes credentials and sensitive query values from a URL.
pub fn redact_url(url: &Url) -> String {
    let mut url = url.clone();
    let _ = url.set_password(None);
    if !url.username().is_empty() {
        let _ = url.set_username(redact::REDACTED);
    }
    if url.query().is_some() {
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| {
                let v = if redact::is_sensitive_key(&k) {
                    redact::REDACTED.to_owned()
                } else {
                    v.into_owned()
                };
                (k.into_owned(), v)
            })
            .collect();
        url.query_pairs_mut().clear().extend_pairs(pairs);
    }
    url.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_urls() {
        let url = Url::parse("https://user:pw@api.example.com/v1?page=2&api_key=abc").unwrap();
        let out = redact_url(&url);
        assert!(!out.contains("pw@"));
        assert!(!out.contains("abc"));
        assert!(out.contains("page=2"));
    }
}
