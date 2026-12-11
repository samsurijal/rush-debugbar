use crate::debugbar::DebugContext;
use reqwest::{Client, RequestBuilder, Response};
use std::time::Instant;

#[derive(Clone)]
pub struct InstrumentedHttp { client: Client }
impl InstrumentedHttp {
    pub fn new() -> Self { Self { client: Client::new() } }
    pub fn request(&self, method: reqwest::Method, url: &str) -> RequestBuilder { self.client.request(method, url) }
    pub async fn send(&self, request: RequestBuilder, label: &str, ctx: &DebugContext) -> Result<Response, reqwest::Error> {
        let started = Instant::now();
        match request.send().await {
            Ok(response) => { let status = response.status().as_u16(); ctx.event("http", label, Some(started.elapsed().as_secs_f64()*1000.0), Some(status), None); Ok(response) }
            Err(error) => { ctx.event("http_error", label, Some(started.elapsed().as_secs_f64()*1000.0), None, Some(serde_json::json!({"error": error.to_string()}))); Err(error) }
        }
    }
}
impl Default for InstrumentedHttp { fn default() -> Self { Self::new() } }
