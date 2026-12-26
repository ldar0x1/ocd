//! Code Mode `llm()` in 2.6.7 (#73209, `codemode-agents-e2e.test.ts` "keeps provider routing and usage without running
//! session prompt hooks"), with a real plugin in the Bun sidecar: a stateless call runs the `model.request` and
//! `http.*` hooks, scoped to the parent session, but not its `generate` prompt hook; it carries only the caller's
//! system text, a fresh session header and no affinity headers, and its usage is recorded on the parent.
//!
//! Bun: `OCD_BUN_PATH`, else `OCD_TEST_BUN`, else `$OCD_SCRATCH/bun144/bun-linux-x64/bun`; the test is skipped (with a
//! message) when none exists.

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::{Router, body::Body, http::HeaderMap, response::Response, routing::post};
use common::*;
use parking_lot::Mutex;
use serde_json::{Value, json};

fn bun() -> Option<PathBuf> {
    static BUN: OnceLock<Option<PathBuf>> = OnceLock::new();
    BUN.get_or_init(|| {
        let scratch = std::env::var_os("OCD_SCRATCH").map(|dir| PathBuf::from(dir).join("bun144/bun-linux-x64/bun"));
        let path = std::env::var_os("OCD_BUN_PATH")
            .or_else(|| std::env::var_os("OCD_TEST_BUN"))
            .map(PathBuf::from)
            .or_else(|| scratch.filter(|p| p.exists()))?;
        // SAFETY: set once, before any sidecar is spawned, to the same value in every test.
        unsafe { std::env::set_var("OCD_BUN_PATH", &path) };
        Some(path)
    })
    .clone()
}

fn fixture(name: &str) -> String {
    oc_util::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../oc-plugin/tests/fixtures").join(name)).unwrap().display().to_string()
}

fn sse(chunks: &[Value]) -> Response {
    let mut body = String::new();
    for c in chunks {
        body.push_str(&format!("data: {c}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    Response::builder().header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
}

fn text(text: &str, input: u64) -> Response {
    sse(&[
        json!({"id":"t","choices":[{"index":0,"delta":{"role":"assistant","content":text}}]}),
        json!({"id":"t","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":input,"completion_tokens":1,"total_tokens":input + 1}}),
    ])
}

fn last_user(body: &Value) -> String {
    let message = body["messages"].as_array().into_iter().flatten().rev().find(|m| m["role"] == "user");
    match message.map(|m| &m["content"]) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

const SCRIPT: &str = r#"return JSON.stringify([await llm("Save crashes.", { system: "Classify the issue." }), await llm("Say ok")])"#;

type Seen = Arc<Mutex<Vec<(HashMap<String, String>, Value)>>>;

#[tokio::test]
async fn llm_keeps_provider_routing_and_usage_without_session_prompt_hooks() {
    if bun().is_none() {
        eprintln!("skipping: set OCD_BUN_PATH or OCD_TEST_BUN to a bun 1.4.4 binary");
        return;
    }
    // The main session runs the script, then finishes; llm() calls (no session id header) answer with 42 input tokens.
    let seen: Seen = Arc::default();
    let recorded = seen.clone();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap, body: axum::Json<Value>| {
            let recorded = recorded.clone();
            async move {
                let body = body.0;
                if body.to_string().contains("You name conversations") {
                    return text("Title", 0);
                }
                let map: HashMap<String, String> =
                    headers.iter().map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or_default().to_string())).collect();
                recorded.lock().push((map, body.clone()));
                if !headers.contains_key("x-opencode-session-id") {
                    return text(if last_user(&body).contains("Save crashes") { "bug" } else { "ok" }, 42);
                }
                if body["messages"].as_array().is_some_and(|m| m.last().is_some_and(|m| m["role"] == "tool")) {
                    return text("done", 10);
                }
                sse(&[
                    json!({"id":"c","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_llm","type":"function","function":{"name":"execute","arguments":json!({"code": SCRIPT}).to_string()}}]}}]}),
                    json!({"id":"c","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}),
                ])
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    // SAFETY: tests only ever set this to the same value.
    unsafe { std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1") };
    let root = tempfile::tempdir().unwrap();
    let root_path = oc_util::fs::canonicalize(root.path()).unwrap();
    let cwd = root_path.join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let config = json!({
        "model": "mock/m1",
        "plugins": [fixture("llm267-plugin")],
        "experimental": { "codemode_agents": true },
        "providers": {"mock": {
            "name": "Mock",
            "package": "@opencode/ai/providers/openai-compatible",
            "settings": {"baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "test"},
            "models": {"m1": {"name": "Mock One", "limit": {"context": 100000, "output": 4096}}}
        }}
    });
    std::fs::write(cwd.join("opencode.json"), config.to_string()).unwrap();
    let db = oc_storage::Database::memory().unwrap();
    let app = oc_core::app::App::new(global(&root_path), db, "1.2.3");
    let services = oc_core::services::default_services(&app);
    let runner = oc_core::runner::Engine::new(app.clone(), &services);
    let opts = oc_server::ServerOptions { cwd: Some(cwd.display().to_string()), version: "1.2.3".into(), ready: true, ..Default::default() };
    let (router, _) = oc_backend::router(app.clone(), Some(runner), &opts).unwrap();
    let engine = oc_backend::Engine::new(app.clone());
    let h = Harness { app, engine, router, root, cwd };
    assert_eq!(h.get("/api/location").await.status, 200);
    h.app.plugins.await_activation(&h.dir()).await;

    let session = h.session().await;
    let r = h.post(&format!("/api/session/{session}/prompt"), json!({ "text": "run the script" })).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    tokio::time::sleep(Duration::from_millis(50)).await;
    tokio::time::timeout(Duration::from_secs(120), h.app.coordinator().await_idle(&session)).await.unwrap();

    let messages = h.app.db.session_messages(&session).unwrap();
    let output = serde_json::to_string(&messages.iter().map(|(_, m)| m).collect::<Vec<_>>()).unwrap();
    assert!(output.contains(r#"[\"bug\",\"ok\"]"#), "{output}");

    let parent = h.app.sessions.get(&session).unwrap();
    let calls: Vec<(HashMap<String, String>, Value)> =
        seen.lock().iter().filter(|(headers, _)| headers.get("x-test-provider").map(String::as_str) == Some("routed")).cloned().collect();
    assert_eq!(calls.len(), 2, "{:?}", seen.lock());
    // Only the caller's system text, without the `generate` hook's.
    let systems: Vec<Vec<String>> = calls
        .iter()
        .map(|(_, b)| b["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "system").map(|m| m["content"].as_str().unwrap_or_default().to_string()).collect())
        .collect();
    assert_eq!(systems, [vec!["Classify the issue.".to_string()], vec![]]);
    let ids: Vec<&str> = calls.iter().map(|(h, _)| h["x-opencode-session"].as_str()).collect();
    assert!(!ids.contains(&session.as_str()), "{ids:?}");
    assert_ne!(ids[0], ids[1]);
    for (headers, body) in &calls {
        assert_eq!(body["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "user").count(), 1, "{body}");
        assert!(body.get("tools").is_none_or(|t| t.as_array().is_some_and(|t| t.is_empty())), "{body}");
        assert!(headers["x-opencode-session"].starts_with("ses_"), "{headers:?}");
        assert!(headers["user-agent"].starts_with("opencode/") && headers["user-agent"].contains("/1.2.3/"), "{headers:?}");
        assert_eq!(headers["x-opencode-project"], parent.project_id, "{headers:?}");
        assert_eq!(headers["x-opencode-client"], "cli", "{headers:?}");
        assert_eq!(headers.get("x-test-http").map(String::as_str), Some("wrapped"), "{headers:?}");
        for affinity in ["x-opencode-session-id", "x-opencode-parent-session-id", "x-session-affinity", "x-session-id", "x-parent-session-id"] {
            assert!(!headers.contains_key(affinity), "{affinity}: {headers:?}");
        }
        // The hook's scope is the parent session; it saw the fresh session header, then the client headers.
        let id = &headers["x-opencode-session"];
        assert_eq!(headers["x-test-seen"], format!("{session}|build|x-opencode-session,User-Agent,x-opencode-project,x-opencode-client"));
        assert_ne!(id, &session);
    }
    // The two llm() calls, plus the main session's two turns (the title has none).
    assert_eq!(parent.tokens.input, 42 * 2 + 10 * 2);
    h.app.plugins.shutdown().await;
}
