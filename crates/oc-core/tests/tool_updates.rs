//! Tool lists updated in place through the runner (opencode 2.7.0, opt-in `tool_updates`), against an Anthropic
//! Messages mock: session-runner.test.ts "a side thread repeats the main session's request and offers handoff after
//! the copied history", and a session whose tools change between turns. The same steps run in a project with the flag
//! and in one without it.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use oc_core::app::App;
use oc_core::runner::Engine;
use oc_core::session::{CreateInput, PromptInput};
use oc_schema::types::LocationRef;
use parking_lot::Mutex;
use serde_json::{json, Value};

struct NoStore;

#[async_trait]
impl oc_tools::websearch::WebSearchStore for NoStore {
    async fn kv_get(&self, _: &str) -> Option<Value> {
        None
    }
    async fn kv_set(&self, _: &str, _: Value) {}
    async fn kv_remove(&self, _: &str) {}
    async fn api_key(&self, _: &str) -> Option<String> {
        None
    }
}

fn reply(block: Value, delta: Value, stop: &str) -> Response {
    let events = [
        json!({"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "model": "m", "content": [], "usage": {"input_tokens": 10, "output_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": block}),
        json!({"type": "content_block_delta", "index": 0, "delta": delta}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": stop}, "usage": {"output_tokens": 5}}),
        json!({"type": "message_stop"}),
    ];
    let body: String = events.iter().map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap())).collect();
    Response::builder().header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
}

fn text(text: &str) -> Response {
    reply(json!({"type": "text", "text": ""}), json!({"type": "text_delta", "text": text}), "end_turn")
}

fn config(port: u16, flag: bool) -> Value {
    json!({
        "model": "anth/claude-opus-5",
        "experimental": { "tool_updates": flag },
        "permissions": [{ "action": "*", "resource": "*", "effect": "allow" }, { "action": "handoff", "resource": "*", "effect": "allow" }],
        "agents": { "lean": { "mode": "primary", "system": "You are lean.", "permissions": [
            { "action": "grep", "resource": "*", "effect": "deny" }, { "action": "glob", "resource": "*", "effect": "deny" },
        ] } },
        "providers": { "anth": {
            "name": "Anth",
            "package": "@opencode/ai/providers/anthropic",
            "settings": { "baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "test" },
            "models": { "claude-opus-5": {
                "name": "Model", "limit": { "context": 100000, "output": 4096 },
                "compatibility": { "supportsToolUpdates": ["add", "remove", "replace"] },
            } },
        } },
    })
}

fn names(tools: &Value) -> Vec<&str> {
    tools.as_array().into_iter().flatten().map(|tool| tool["name"].as_str().unwrap()).collect()
}

/// A request's conversation without cache breakpoints, which move with its end.
fn conversation(request: &Value) -> Vec<Value> {
    let mut messages = request["messages"].as_array().unwrap().clone();
    for block in messages.iter_mut().filter_map(|message| message["content"].as_array_mut()).flatten() {
        block.as_object_mut().unwrap().shift_remove("cache_control");
    }
    messages
}

/// What a conversation adds and removes in place, in order.
fn changes(request: &Value) -> Vec<String> {
    let blocks = conversation(request);
    let blocks = blocks.iter().filter_map(|message| message["content"].as_array()).flatten();
    blocks
        .filter_map(|block| match block["type"].as_str()? {
            "tool_addition" => Some(format!("+{}", block["tool"]["definition"]["name"].as_str()?)),
            "tool_removal" => Some(format!("-{}", block["tool"]["name"].as_str()?)),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tools_change_in_place_while_the_flag_is_on() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    for (k, v) in [("XDG_DATA_HOME", "data"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache")] {
        // SAFETY: the only test in this binary.
        unsafe { std::env::set_var(k, root.join(v)) };
    }
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", root.join("home"));
    }

    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sent = bodies.clone();
    let mock = Router::new().route(
        "/v1/messages",
        post(move |body: axum::Json<Value>| {
            let raw = body.0.to_string();
            let title = raw.contains("You name conversations");
            if !title {
                sent.lock().push(body.0);
            }
            async move {
                // The thread's first step hands its work over; the step after it has the call's result.
                if !title && raw.contains("<side-thread>") && !raw.contains("call-handoff") {
                    return reply(
                        json!({"type": "tool_use", "id": "call-handoff", "name": "handoff", "input": {}}),
                        json!({"type": "input_json_delta", "partial_json": r#"{"message":"Use the other approach"}"#}),
                        "tool_use",
                    );
                }
                text(if title { "Title" } else { "Answer" })
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    let global = oc_util::Global::acquire().unwrap();
    let db = oc_storage::Database::open(&global.database("latest"), &global.data).unwrap();
    let app = App::new(global, db, "2.7.0");
    let services = oc_tools::tools::Services {
        formatter: Arc::new(oc_tools::formatter::Formatter::new()),
        ripgrep: Arc::new(oc_tools::ripgrep::Ripgrep::new(app.global.bin.clone(), reqwest::Client::new())),
        shell: oc_tools::shell::service::ShellService::new(app.global.data.clone(), None),
        websearch: Arc::new(oc_tools::websearch::WebSearch::new(Arc::new(NoStore), reqwest::Client::new())),
        http: reqwest::Client::new(),
    };
    let engine = Engine::new(app.clone(), &services);
    engine.install();
    let project = |name: &str, flag: bool| {
        let directory = root.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("opencode.json"), config(port, flag).to_string()).unwrap();
        LocationRef { directory: directory.display().to_string(), workspace_id: None }
    };
    // Prompts a session, waits for it, and returns what it sent.
    let run = |session: &str, prompt: &str| {
        let (app, bodies, session, prompt) = (app.clone(), bodies.clone(), session.to_string(), prompt.to_string());
        async move {
            let before = bodies.lock().len();
            app.sessions.prompt(&session, PromptInput { text: prompt, ..Default::default() }).await.unwrap();
            app.coordinator().wake(&session);
            tokio::time::sleep(Duration::from_millis(50)).await;
            tokio::time::timeout(Duration::from_secs(60), app.coordinator().await_idle(&session)).await.expect("the session went idle");
            bodies.lock()[before..].to_vec()
        }
    };
    let state = |session: &str| app.db.transaction(|c| oc_storage::tool_state::find(c, session)).unwrap();

    for flag in [true, false] {
        let location = project(if flag { "on" } else { "off" }, flag);
        let create = CreateInput { location: Some(location), title: Some("Fixed".into()), ..Default::default() };
        let main = app.sessions.create(create).await.unwrap();

        // Two tools go with the agent that may not use them, and come back with the first agent.
        let first = run(&main.id, "First question").await.remove(0);
        app.sessions.switch_agent(&main.id, "lean").unwrap();
        let lean = run(&main.id, "Second question").await.remove(0);
        app.sessions.switch_agent(&main.id, "build").unwrap();
        let back = run(&main.id, "Third question").await.remove(0);
        let all = names(&first["tools"]);
        assert!(all.contains(&"grep") && all.contains(&"glob") && !all.contains(&"handoff"), "{all:?}");
        let mut expected: Vec<String> = vec![];
        if flag {
            assert_eq!(names(&lean["tools"]), all);
            assert_eq!(names(&back["tools"]), all);
            assert_eq!(changes(&lean), ["-glob", "-grep"]);
            assert_eq!(changes(&back), ["-glob", "-grep", "+glob", "+grep"]);
            // Everything the earlier request sent is still the start of the later one.
            let (earlier, later) = (conversation(&lean), conversation(&back));
            assert_eq!(later[..earlier.len()], earlier[..]);
            expected = changes(&back);
            assert_eq!(state(&main.id).unwrap().changes.len(), 2);
        } else {
            let kept: Vec<&str> = all.iter().copied().filter(|name| !["grep", "glob"].contains(name)).collect();
            assert_eq!(names(&lean["tools"]), kept);
            assert_eq!(names(&back["tools"]), all);
            assert!(changes(&back).is_empty());
            assert!(state(&main.id).is_none());
        }

        // A side thread repeats the main session's request: its tools, its changes and its history; then `handoff`.
        let before = bodies.lock().len();
        let thread = app.sessions.open_side(&main.id, "Why that approach?").await.unwrap();
        run(&thread.id, "Why that approach?").await;
        tokio::time::timeout(Duration::from_secs(60), app.coordinator().await_idle(&main.id)).await.expect("the main session went idle");
        let follow = run(&main.id, "Main follow-up").await.remove(0);
        let all_sent = bodies.lock()[before..].to_vec();
        let side = all_sent.iter().find(|body| body.to_string().contains("<side-thread>")).expect("the thread's request");
        assert_eq!(side["system"], follow["system"]);
        let (own, shared) = (conversation(side), conversation(&back));
        assert_eq!(own[..shared.len()], shared[..]);
        if flag {
            assert_eq!(side["tools"], follow["tools"]);
            expected.push("+handoff".into());
            assert_eq!(changes(side), expected);
        } else {
            let mut offered = all.clone();
            offered.push("handoff");
            assert_eq!(names(&side["tools"]), offered);
            assert!(changes(side).is_empty());
        }
        assert!(!changes(&follow).contains(&"+handoff".to_string()) && !names(&follow["tools"]).contains(&"handoff"));
        // The added tool ran, though the leading list leaves it out.
        let ran = all_sent.iter().any(|body| body.to_string().contains(oc_core::handoff_tool::SENT));
        assert!(ran, "the hand-off's result");
        assert!(follow.to_string().contains("<handoff>"));
        // Its fork copied the main session's record.
        assert_eq!(state(&thread.id).map(|state| state.changes), state(&main.id).map(|state| state.changes));
    }
}
