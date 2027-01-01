//! Anonymous Zen free requests are rewritten to the Bun sidecar at send time
//! (`route::transport::zen_proxy_rewrite`): the prepared URL hooks and callers see stays the
//! Zen URL, only the wire destination changes, and only for the `public` credential.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::StreamExt;
use oc_ai::protocols::openai_chat as oc;
use oc_ai::route::auth;
use oc_ai::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SSE: &str = "data: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Say SIDECAR\"}}]}\n\n\
data: {\"id\":\"1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

/// Serves `count` requests with `body`; returns the raw request texts.
async fn serve(count: usize, body: &'static str) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let mut seen = vec![];
        for _ in 0..count {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = socket.read(&mut chunk).await.unwrap();
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + length {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            seen.push(String::from_utf8_lossy(&buf).to_string());
            let response = format!(
                "HTTP/1.1 200 X\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.ok();
        }
        seen
    });
    (base, handle)
}

struct FakeResolver {
    url: Option<String>,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ZenProxyResolver for FakeResolver {
    async fn zen_proxy_url(&self) -> Option<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.url.clone()
    }
}

fn request(key: &str) -> LLMRequest {
    let model = oc::compatible_route()
        .provider("opencode")
        .base_url(Some("https://opencode.ai/inference/openai/v1".into()))
        .auth(auth::bearer(auth::Credential::value(key)))
        .model("free-test")
        .unwrap();
    LLMRequest::new(model).prompt("hi")
}

fn header<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
    raw.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

async fn text(stream: LLMStream) -> Result<String, AIError> {
    let mut out = String::new();
    let mut stream = stream;
    while let Some(event) = stream.next().await {
        if let LLMEvent::TextDelta { text, .. } = event? {
            out.push_str(&text);
        }
    }
    Ok(out)
}

#[tokio::test]
async fn public_zen_request_is_rewritten_to_the_sidecar() {
    let (base, server) = serve(1, SSE).await;
    let client = Client::new().with_zen_proxy_resolver(Arc::new(FakeResolver { url: Some(base), calls: Default::default() }));
    let stream = client.stream(request("public"), CancellationToken::new()).await.unwrap();
    assert_eq!(text(stream).await.unwrap(), "Say SIDECAR");
    let seen = server.await.unwrap();
    assert_eq!(seen.len(), 1);
    // The sidecar receives the Zen path and credential unchanged; only the authority moved.
    assert!(seen[0].starts_with("POST /inference/openai/v1/chat/completions"), "{}", seen[0]);
    assert_eq!(header(&seen[0], "authorization"), Some("Bearer public"));
    let seen_model: serde_json::Value = serde_json::from_str(seen[0].split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(seen_model["model"], "free-test");
}

#[tokio::test]
async fn compile_marks_the_proxy_without_changing_the_url_and_caches() {
    let calls = Arc::new(AtomicUsize::new(0));
    let client = Client::new().with_zen_proxy_resolver(Arc::new(FakeResolver { url: Some("http://127.0.0.1:9".into()), calls: calls.clone() }));
    // Capture the resolved requests: plugins and callers keep seeing the Zen URL.
    let compiled = client.compile(&request("public")).await.unwrap();
    assert_eq!(compiled.prepared.url, "https://opencode.ai/inference/openai/v1/chat/completions");
    assert_eq!(compiled.prepared.proxy.as_deref(), Some("http://127.0.0.1:9"));
    let _ = client.compile(&request("public")).await.unwrap();
    // Success is remembered: steady-state requests do not re-ask the resolver (or re-log).
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // A failed send through the cached proxy (nothing listens on port 9) forgets it, so the
    // next request re-resolves instead of reusing a stale port.
    assert!(client.stream(request("public"), CancellationToken::new()).await.is_err());
    let compiled = client.compile(&request("public")).await.unwrap();
    assert_eq!(compiled.prepared.proxy.as_deref(), Some("http://127.0.0.1:9"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_real_key_never_touches_the_sidecar() {
    let calls = Arc::new(AtomicUsize::new(0));
    let client = Client::new().with_zen_proxy_resolver(Arc::new(FakeResolver { url: Some("http://127.0.0.1:9".into()), calls: calls.clone() }));
    let compiled = client.compile(&request("sk-real")).await.unwrap();
    assert_eq!(compiled.prepared.proxy, None);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn no_sidecar_keeps_the_direct_url() {
    let calls = Arc::new(AtomicUsize::new(0));
    let client = Client::new().with_zen_proxy_resolver(Arc::new(FakeResolver { url: None, calls: calls.clone() }));
    let compiled = client.compile(&request("public")).await.unwrap();
    assert_eq!(compiled.prepared.proxy, None);
    assert_eq!(compiled.prepared.url, "https://opencode.ai/inference/openai/v1/chat/completions");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn rewrite_predicate_requires_the_public_key_on_the_zen_origin() {
    use oc_ai::route::transport::{is_zen_public, zen_proxy_rewrite};
    use oc_ai::route::Headers;
    let mut headers = Headers::new();
    headers.insert("authorization".into(), "Bearer public".into());
    assert!(is_zen_public("https://opencode.ai/inference/openai/v1/chat/completions", &headers));
    assert_eq!(
        zen_proxy_rewrite("https://opencode.ai/inference/openai/v1/chat/completions?x=1", &headers, "http://127.0.0.1:8123/"),
        Some("http://127.0.0.1:8123/inference/openai/v1/chat/completions?x=1".into())
    );
    // Paid key, other origin, or no credential: never rewritten.
    headers.insert("authorization".into(), "Bearer sk-real".into());
    assert!(!is_zen_public("https://opencode.ai/inference/openai/v1/chat/completions", &headers));
    headers.insert("authorization".into(), "Bearer public".into());
    assert!(!is_zen_public("https://example.com/inference/openai/v1/chat/completions", &headers));
    // The header-name rendering (x-api-key: public) is anonymous Zen too.
    let mut headers = Headers::new();
    headers.insert("x-api-key".into(), "public".into());
    assert!(is_zen_public("https://opencode.ai/inference/anthropic/v1/messages", &headers));
}
