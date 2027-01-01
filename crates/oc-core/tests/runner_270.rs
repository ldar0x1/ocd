//! The runner's 2.7.0 changes against a scripted OpenAI-compatible mock: a location reload during a request or a
//! permission ask (`session-permission-decline.test.ts` "location reload during a model request", #76358), no title
//! request when the session's model is unavailable (`session-runner.test.ts`), and the output limit of stateless and
//! session generation (#75506); and where a job's end is announced, as the 2.7.0 binary orders it.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use axum::{Router, body::Body, http::HeaderMap, response::Response, routing::post};
use oc_core::permission::Reply;
use oc_core::runner::CONTINUE_AFTER_RELOAD;
use oc_core::{
    app::App,
    runner::Engine,
    session::{CreateInput, PromptInput},
};
use oc_schema::Message;
use oc_schema::types::{Effect, LocationRef, ModelRef, Outcome, PermissionRule};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

const CANCELLED: &str = "Permission request cancelled because the location shut down.";

fn sse(chunks: &[Value]) -> Response {
    let mut body = String::new();
    for c in chunks {
        body.push_str(&format!("data: {c}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    Response::builder().header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
}

fn finish(reason: &str) -> Value {
    json!({"id":"c","choices":[{"index":0,"delta":{},"finish_reason":reason}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}})
}

fn text(t: &str) -> Vec<Value> {
    vec![json!({"id":"c","choices":[{"index":0,"delta":{"role":"assistant","content":t}}]}), finish("stop")]
}

fn tool_call(id: &str, name: &str, args: Value) -> Vec<Value> {
    vec![
        json!({"id":"c","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]}),
        finish("tool_calls"),
    ]
}

fn content(message: &Value) -> String {
    match &message["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(""),
        _ => String::new(),
    }
}

#[derive(Default)]
struct Mock {
    /// What each session's requests are answered with, in order.
    scripts: Mutex<HashMap<String, VecDeque<Vec<Value>>>>,
    /// Sessions whose requests wait for a permit before they are answered.
    gates: Mutex<HashMap<String, Arc<Semaphore>>>,
    /// Every request but the titles', with its session (empty for a stateless one).
    requests: Mutex<Vec<(String, Value)>>,
    titles: Mutex<usize>,
}

impl Mock {
    fn of(&self, session: &str) -> Vec<Value> {
        self.requests.lock().iter().filter(|(s, _)| s == session).map(|(_, b)| b.clone()).collect()
    }
}

async fn eventually(label: &str, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {label}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runner_follows_2_7_0() {
    let root = std::env::temp_dir().join(format!("oc-runner-270-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (k, v) in [("XDG_DATA_HOME", "data"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache")] {
        unsafe { std::env::set_var(k, root.join(v)) };
    }
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", root.join("home"));
    }

    let mock = Arc::new(Mock::default());
    let m = mock.clone();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap, body: axum::Json<Value>| {
            let m = m.clone();
            async move {
                if body.0.to_string().contains("You name conversations") {
                    *m.titles.lock() += 1;
                    return sse(&text("Title"));
                }
                let session = headers.get("x-opencode-session-id").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
                m.requests.lock().push((session.clone(), body.0));
                let gate = m.gates.lock().get(&session).cloned();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                let chunks = m.scripts.lock().get_mut(&session).and_then(VecDeque::pop_front);
                sse(&chunks.unwrap_or_else(|| text("unscripted")))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let project = |name: &str, full: bool| {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let provider = |models: Value| {
            json!({
                "name": "Mock",
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": {"baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "test"},
                "models": models
            })
        };
        let config = json!({
            "model": "mock/m1",
            "experimental": {"full_codemode": full},
            "providers": {
                "mock": provider(json!({
                    "m1": {"name": "Mock One", "limit": {"context": 200_000, "output": 32_000}},
                    "small": {"name": "Small window", "limit": {"context": 10_000, "output": 8_000}},
                    "unlimited": {"name": "No limits", "limit": {"context": 0, "output": 0}}
                })),
                "openai": provider(json!({"m1": {"name": "OpenAI", "limit": {"context": 200_000, "output": 32_000}}}))
            }
        });
        std::fs::write(dir.join("opencode.json"), config.to_string()).unwrap();
        dir
    };
    let plain = project("plain", false);
    let full = project("full", true);

    let global = oc_util::Global::acquire().unwrap();
    let db = oc_storage::Database::open(&global.database("latest"), &global.data).unwrap();
    let app = App::new(global, db, "2.7.0");
    let engine = Engine::new(app.clone(), &oc_core::services::default_services(&app));
    engine.install();
    let create = async |dir: &std::path::Path, title: Option<&str>, model: Option<ModelRef>| {
        app.sessions
            .create(CreateInput {
                location: Some(LocationRef { directory: dir.display().to_string(), workspace_id: None }),
                title: title.map(String::from),
                model,
                ..Default::default()
            })
            .await
            .unwrap()
            .id
    };
    let prompt = async |session: &str| {
        app.sessions.prompt(session, PromptInput { text: "Run it".into(), ..Default::default() }).await.unwrap();
        app.coordinator().wake(session);
    };
    let idle = async |session: &str| {
        tokio::time::timeout(Duration::from_secs(60), app.coordinator().await_idle(session)).await.expect("the session goes idle");
    };
    let rule = |effect| vec![PermissionRule { action: "shell".into(), resource: "*".into(), effect }];
    let notices = |session: &str| -> Vec<Message> {
        app.db.session_messages(session).unwrap().into_iter().map(|(_, m)| m).filter(|m| matches!(m, Message::Synthetic { text, .. } if text == CONTINUE_AFTER_RELOAD)).collect()
    };

    // ---- "handles ${mode} with ${effect} permission": the location reloads while the provider is answering. ----
    for mode in ["shell", "execute", "full_codemode"] {
        for effect in [Effect::Allow, Effect::Ask] {
            let label = format!("{mode} {effect:?}");
            let dir = if mode == "full_codemode" { &full } else { &plain };
            let s = create(dir, Some("Reload"), None).await;
            app.sessions.set_permissions(&s, rule(effect)).unwrap();
            let call = if mode == "shell" {
                tool_call("call-shell", "shell", json!({"command": "echo hello"}))
            } else {
                tool_call("call-shell", "execute", json!({"code": "return (await tools.shell({command:\"echo hello\"})).output.trim()"}))
            };
            mock.scripts.lock().insert(s.clone(), VecDeque::from([call, text("done")]));
            let gate = Arc::new(Semaphore::new(0));
            mock.gates.lock().insert(s.clone(), gate.clone());
            prompt(&s).await;
            eventually(&label, || mock.of(&s).len() == 1).await;
            engine.close_location(&dir.display().to_string()).await;
            gate.add_permits(10);
            idle(&s).await;

            let requests = mock.of(&s);
            assert_eq!(requests.len(), 2, "{label}");
            let messages = requests[1]["messages"].as_array().unwrap();
            let (result, rest) = if effect == Effect::Ask && mode == "shell" {
                let notice = messages.last().unwrap();
                assert_eq!((notice["role"].as_str(), content(notice).as_str()), (Some("user"), CONTINUE_AFTER_RELOAD), "{label}");
                (&messages[messages.len() - 2], 1)
            } else {
                (messages.last().unwrap(), 0)
            };
            assert_eq!(result["role"], "tool", "{label}: {messages:#?}");
            let result = content(result);
            match (effect, mode) {
                (Effect::Allow, _) => assert!(result.trim_start().starts_with("hello"), "{label}: {result}"),
                (_, "shell") => {
                    assert!(result.contains("tool.interrupted") && result.contains(CANCELLED), "{label}: {result}");
                }
                _ => assert!(result.contains("location shut down"), "{label}: {result}"),
            }
            assert_eq!(notices(&s).len(), rest, "{label}");
            assert_eq!(app.sessions.get(&s).unwrap().outcome, Some(Outcome::Succeeded), "{label}");
        }
    }

    // ---- "can retry a shell call after reload cancels its pending prompt" ----
    let s = create(&plain, Some("Retry"), None).await;
    app.sessions.set_permissions(&s, rule(Effect::Ask)).unwrap();
    mock.scripts.lock().insert(
        s.clone(),
        VecDeque::from([
            tool_call("call-shell", "shell", json!({"command": "echo hello"})),
            tool_call("retry", "shell", json!({"command": "echo hello"})),
            text("done"),
        ]),
    );
    prompt(&s).await;
    eventually("the first ask", || !app.permissions.for_session(&s).is_empty()).await;
    let first = app.permissions.for_session(&s)[0].id.clone();
    engine.close_location(&plain.display().to_string()).await;
    eventually("the second ask", || app.permissions.for_session(&s).first().is_some_and(|r| r.id != first)).await;
    let retry = app.permissions.for_session(&s)[0].id.clone();
    app.permissions.reply(&retry, Reply::Once, None).await.unwrap();
    idle(&s).await;
    let requests = mock.of(&s);
    assert_eq!(requests.len(), 3);
    let messages = requests[1]["messages"].as_array().unwrap();
    let [result, notice] = &messages[messages.len() - 2..] else { unreachable!() };
    assert!(content(result).contains("tool.interrupted") && content(result).contains(CANCELLED), "{result}");
    assert_eq!(content(notice), CONTINUE_AFTER_RELOAD);
    match notices(&s).as_slice() {
        [Message::Synthetic { description, metadata, .. }] => {
            assert_eq!(description.as_deref(), Some("Continuing after reload"));
            assert_eq!(metadata.clone().map(Value::Object), Some(json!({"notice": "reload"})));
        }
        other => panic!("{other:?}"),
    }
    let last = requests[2]["messages"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["tool_call_id"], "retry");
    assert!(content(&last).trim_start().starts_with("hello"), "{last}");

    // ---- "does not generate a title when the session model is unavailable" ----
    let titles = *mock.titles.lock();
    let s = create(&plain, None, Some(ModelRef { id: "missing".into(), provider_id: "mock".into(), variant: None })).await;
    prompt(&s).await;
    idle(&s).await;
    assert_eq!(app.sessions.get(&s).unwrap().outcome, Some(Outcome::Failed));
    // Let a title the drain forked run before checking.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(*mock.titles.lock(), titles);
    assert!(mock.of(&s).is_empty());
    // One whose model resolves still gets its title.
    let s = create(&plain, None, None).await;
    prompt(&s).await;
    idle(&s).await;
    eventually("the title", || app.sessions.get(&s).unwrap().title.as_deref() == Some("Title")).await;

    // ---- a configured formatter runs on what `write` wrote, and the result shows its text (#74327) ----
    #[cfg(unix)]
    {
        let dir = project("formatted", false);
        let path = dir.join("opencode.json");
        let mut config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let upper = "tr a-z A-Z < \"$1\" > \"$1.t\" && mv \"$1.t\" \"$1\"";
        config["formatter"] = json!({"upper": {"command": ["sh", "-c", upper, "sh", "$FILE"], "extensions": [".up"]}});
        std::fs::write(&path, config.to_string()).unwrap();
        let s = create(&dir, Some("Format"), None).await;
        let call = tool_call("call-write", "write", json!({"path": "a.up", "content": "format me\n"}));
        mock.scripts.lock().insert(s.clone(), VecDeque::from([call, text("done")]));
        prompt(&s).await;
        idle(&s).await;
        assert_eq!(std::fs::read_to_string(dir.join("a.up")).unwrap(), "FORMAT ME\n");
        let stored = serde_json::to_string(&app.db.session_messages(&s).unwrap().into_iter().map(|(_, m)| m).collect::<Vec<_>>()).unwrap();
        assert!(stored.contains("+FORMAT ME"), "{stored}");
    }

    // ---- `Generate.text`'s output limit (`defaultMaxTokens`) ----
    let max = async |provider: &str, model: &str, prompt: &str| {
        mock.requests.lock().clear();
        let model = ModelRef { id: model.into(), provider_id: provider.into(), variant: None };
        engine.generate_text(&plain.display().to_string(), prompt, Some(model)).await.unwrap();
        let requests = mock.requests.lock();
        assert_eq!(requests.len(), 1);
        let body = &requests[0].1;
        body.get("max_tokens").or_else(|| body.get("max_completion_tokens")).cloned()
    };
    assert_eq!(max("mock", "m1", "Say ok").await, Some(json!(32_000)));
    // 1,000 tokens of prompt leave 9,900 - 1,150 of the window; a full window still asks for 1,024.
    assert_eq!(max("mock", "small", &"x".repeat(4_000)).await, Some(json!(8_000)));
    assert_eq!(max("mock", "small", &"x".repeat(8_000)).await, Some(json!(7_600)));
    assert_eq!(max("mock", "small", &"x".repeat(80_000)).await, Some(json!(1_024)));
    assert_eq!(max("mock", "unlimited", "Say ok").await, Some(json!(32_000)));
    assert_eq!(max("openai", "m1", "Say ok").await, None);

    // ---- a session's generate request is fitted like a primary one, and OpenAI's carries no limit ----
    let model = |provider: &str, id: &str| Some(ModelRef { id: id.into(), provider_id: provider.into(), variant: None });
    let mut seen = Vec::new();
    for (provider, id) in [("mock", "m1"), ("openai", "m1")] {
        let s = create(&plain, Some("Generate"), model(provider, id)).await;
        mock.requests.lock().clear();
        engine.session_generate(&s, "Summarize privately").await.unwrap();
        let body = mock.of(&s).remove(0);
        seen.push(body.get("max_tokens").or_else(|| body.get("max_completion_tokens")).cloned());
    }
    assert_eq!(seen, [Some(json!(32_000)), None]);
    // The prompt itself counts against the room left.
    let s = create(&plain, Some("Generate"), model("mock", "m1")).await;
    mock.requests.lock().clear();
    engine.session_generate(&s, &"x".repeat(600_000)).await.unwrap();
    let limit = mock.of(&s)[0]["max_completion_tokens"].as_u64().unwrap();
    // 198,000 less 150,000 tokens and 15%, less the system prompt and tools.
    assert!((1_024..25_500).contains(&limit), "{limit}");

    // ---- the end of a job a step waits for is announced once the step has gone on from it ----
    let repo = project("repo", false);
    let git = std::process::Command::new("git").args(["init", "-q"]).current_dir(&repo).status().unwrap();
    assert!(git.success());
    let shells = |commands: &[&str]| {
        let mut chunks: Vec<Value> = commands
            .iter()
            .enumerate()
            .map(|(i, command)| {
                let function = json!({"name": "shell", "arguments": json!({"command": command}).to_string()});
                json!({"id":"c","choices":[{"index":0,"delta":{"tool_calls":[{"index":i,"id":format!("call-{i}"),"type":"function","function":function}]}}]})
            })
            .collect();
        chunks.push(finish("tool_calls"));
        chunks
    };
    let order_with = async |dir: &std::path::Path, answer: Vec<Value>, permissions: Vec<PermissionRule>| {
        let s = create(dir, Some("Order"), None).await;
        app.sessions.set_permissions(&s, permissions).unwrap();
        mock.scripts.lock().insert(s.clone(), VecDeque::from([answer, text("done")]));
        let mut events = app.bus.subscribe();
        prompt(&s).await;
        idle(&s).await;
        let mut seen = Vec::new();
        while let Ok(event) = events.try_recv() {
            match event.kind.as_str() {
                "session.tool.success" => seen.push("result"),
                "session.usage.updated" => seen.push("usage"),
                "experimental.job.updated" => seen.push("job"),
                _ => {}
            }
        }
        seen
    };
    let order = async |dir: &std::path::Path, answer: Vec<Value>| order_with(dir, answer, rule(Effect::Allow)).await;
    // Nothing else left to do: the step ends first. The last `usage` is the answer's own step.
    assert_eq!(order(&plain, shells(&["echo hello"])).await, ["result", "usage", "job", "usage"]);
    // Another call still runs: the first job's end follows its call's result.
    assert_eq!(order(&plain, shells(&["echo one", "sleep 3; echo two"])).await, ["result", "job", "result", "usage", "job", "usage"]);
    // A Git project's step takes a snapshot first.
    assert_eq!(order(&repo, shells(&["echo hello"])).await, ["result", "job", "usage", "usage"]);
    // A script's job, and the command it runs, which is announced at once.
    let script = tool_call("call-script", "execute", json!({"code": "return (await tools.shell({command:\"echo hello\"})).output.trim()"}));
    assert_eq!(order(&full, script).await, ["job", "result", "usage", "job", "usage"]);
    // A direct command while `full_codemode` is on is released before its call returns.
    let mut direct = rule(Effect::Allow);
    direct.push(PermissionRule { action: "execute".into(), resource: "*".into(), effect: Effect::Deny });
    assert_eq!(order_with(&full, shells(&["echo hello"]), direct).await, ["job", "result", "usage", "usage"]);

    std::fs::remove_dir_all(&root).ok();
}
