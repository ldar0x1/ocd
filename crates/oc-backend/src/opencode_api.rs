//! The server's side of Code Mode's `opencode:///api/...` requests (2.7.0 #76688): the script's checked request goes to
//! this process's own router, in memory.

use std::sync::Arc;

use futures::StreamExt;
use futures::future::BoxFuture;
use oc_codemode::host::{HttpClient, HttpRequest, HttpResponse, HttpStreamingResponse};

/// The curated list the server checks the resolved route against once more.
pub const ALLOWLIST: oc_server::Allowlist =
    oc_server::Allowlist { allows: oc_codemode::opencode_api::allows_route, disallowed: oc_codemode::opencode_api::disallowed };

/// Gives the app's scripts this server's API.
pub fn install(app: &Arc<oc_core::app::App>, api: oc_server::InternalApi) {
    let _ = app.opencode_api.set(Arc::new(Client(api)));
}

struct Client(oc_server::InternalApi);

impl HttpClient for Client {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpResponse, String>> {
        let sent = self.send_streaming(request);
        Box::pin(async move {
            let mut response = sent.await?;
            let mut body = Vec::new();
            while let Some(chunk) = response.body.next().await {
                body.extend(chunk?);
            }
            let HttpStreamingResponse { url, status, status_text, redirected, headers, .. } = response;
            Ok(HttpResponse { url, status, status_text, redirected, headers, body })
        })
    }

    fn send_streaming(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpStreamingResponse, String>> {
        let api = self.0.clone();
        Box::pin(async move {
            // The router reads a request's path and query alone, as on a connection.
            let target = request.url.strip_prefix(oc_codemode::opencode_api::ORIGIN).unwrap_or(&request.url);
            let mut builder = axum::http::Request::builder().method(request.method.as_str()).uri(target);
            for (name, value) in &request.headers {
                builder = builder.header(name, latin1(value));
            }
            let built = builder.body(axum::body::Body::from(request.body.unwrap_or_default())).map_err(|e| e.to_string())?;
            let (head, body) = api.handle(built).await.into_parts();
            // The router counts the bytes of an answer that has no body, where upstream's names no length.
            let bodiless = !head.headers.contains_key(axum::http::header::CONTENT_TYPE);
            let headers = head
                .headers
                .iter()
                .filter(|(name, _)| !(bodiless && *name == axum::http::header::CONTENT_LENGTH))
                .map(|(name, value)| (name.to_string(), value.as_bytes().iter().map(|&b| b as char).collect()))
                .collect();
            Ok(HttpStreamingResponse {
                // A response made in this process has neither.
                url: String::new(),
                status_text: String::new(),
                status: head.status.as_u16(),
                redirected: false,
                headers,
                body: body.into_data_stream().map(|chunk| chunk.map(|b| b.to_vec()).map_err(|e| e.to_string())).boxed(),
            })
        })
    }
}

/// A header value's bytes: a script's holds no code unit above 0xFF.
fn latin1(value: &str) -> Vec<u8> {
    value.chars().map(|c| u8::try_from(c as u32).unwrap_or(b'?')).collect()
}
