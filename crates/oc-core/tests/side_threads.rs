//! `/btw` side threads (2.7.0, #69799) end to end against an OpenAI-compatible mock: session-runner.test.ts "a side
//! thread repeats the main session's request and offers handoff after the copied history" (as a route that cannot
//! change tools in place sends it: `handoff` after the main session's tools), permission.test.ts "refuses edits and
//! agents other than explore in a side thread, whatever the rules allow", and tool-handoff.test.ts ("asks, then
//! queues the message on the main session with the thread's own questions as the authority", "fails outside a side
//! thread without asking").

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::{body::Body, response::Response, routing::post, Router};
use oc_core::{app::App, runner::Engine, session::{CreateInput, PromptInput, SessionError}};
use oc_schema::message::{AssistantContent, ToolState};
use oc_schema::types::LocationRef;
use oc_schema::Message;
use oc_tools::host::{PermissionError, PermissionRequest, ToolHost};
use oc_tools::tool::ToolConfig;
use oc_tools::ToolContext;
use parking_lot::Mutex;
use serde_json::{json, Value};

fn sse(chunks: &[Value]) -> Response {
    let mut body = String::new();
    for c in chunks {
        body.push_str(&format!("data: {c}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    Response::builder().header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
}

fn tool_call(id: &str, name: &str, args: Value) -> Response {
    sse(&[
        json!({"id":"c","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]}),
        json!({"id":"c","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}),
    ])
}

fn text(t: &str) -> Response {
    sse(&[
        json!({"id":"c","choices":[{"index":0,"delta":{"role":"assistant","content":t}}]}),
        json!({"id":"c","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}),
    ])
}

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

/// Records what a tool asks; refuses when told to.
#[derive(Default)]
struct Recorder {
    asked: Mutex<Vec<PermissionRequest>>,
    reject: Mutex<bool>,
}

#[async_trait]
impl ToolHost for Recorder {
    async fn ask_permission(&self, request: PermissionRequest) -> Result<(), PermissionError> {
        self.asked.lock().push(request);
        if *self.reject.lock() { Err(PermissionError::Declined) } else { Ok(()) }
    }
}

fn context(dir: &Path, session: &str, host: Arc<Recorder>) -> ToolContext {
    ToolContext {
        codemode: false,
        parent_call_id: None,
        calls: None,
        session_id: session.into(),
        message_id: "msg_handoff".into(),
        call_id: "call-handoff".into(),
        agent: "build".into(),
        directory: dir.to_path_buf(),
        worktree: dir.to_path_buf(),
        project_id: "prj".into(),
        workspace_id: None,
        global: Arc::new(oc_util::Global::resolve()),
        cancel: tokio_util::sync::CancellationToken::new(),
        stop: Default::default(),
        progress: Arc::new(|_| {}),
        config: Arc::new(ToolConfig::default()),
        host,
    }
}

fn messages(app: &App, session: &str) -> Vec<Message> {
    app.db.session_messages(session).unwrap().into_iter().map(|(_, m)| m).collect()
}

/// The hand-offs a session read: each synthetic message a side thread sent it.
fn handoffs(app: &App, session: &str) -> Vec<(String, Option<String>, Value)> {
    messages(app, session)
        .into_iter()
        .filter_map(|message| match message {
            Message::Synthetic { text, description, metadata, .. } => {
                let metadata = serde_json::to_value(&metadata).unwrap();
                (metadata["source"] == json!("btw")).then_some((text, description, metadata))
            }
            _ => None,
        })
        .collect()
}

fn tools_of(request: &Value) -> Vec<String> {
    request["tools"].as_array().into_iter().flatten().map(|tool| tool["function"]["name"].as_str().unwrap_or_default().to_string()).collect()
}

fn system_of(request: &Value) -> Vec<Value> {
    request["messages"].as_array().into_iter().flatten().filter(|message| message["role"] == json!("system")).cloned().collect()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_side_thread_start_to_end() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let project = root_path.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("notes.txt"), "one\n").unwrap();
    for (k, v) in [("XDG_DATA_HOME", "data"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache")] {
        // SAFETY: the only test in this binary.
        unsafe { std::env::set_var(k, root_path.join(v)) };
    }
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", root_path.join("home"));
    }

    // The thread's requests carry its notice; the main session's, after a hand-off, the hand-off.
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let side_requests = Arc::new(AtomicUsize::new(0));
    let made = project.join("made.txt").display().to_string();
    let (b2, s2) = (bodies.clone(), side_requests.clone());
    let mock = Router::new().route(
        "/v1/chat/completions",
        post(move |body: axum::Json<Value>| {
            let raw = body.0.to_string();
            let title = raw.contains("You name conversations");
            if !title {
                b2.lock().push(body.0.clone());
            }
            let side = !title && raw.contains("<side-thread>");
            let n = if side { s2.fetch_add(1, Ordering::SeqCst) + 1 } else { 0 };
            let made = made.clone();
            async move {
                match (title, side, n) {
                    (true, ..) => text("Title"),
                    (_, true, 1) => tool_call("call_handoff", "handoff", json!({ "message": "Use the other approach" })),
                    (_, true, 2) => tool_call("call_write", "write", json!({ "path": made, "content": "made\n" })),
                    (_, true, 3) => tool_call("call_general", "subagent", json!({ "agent": "general", "description": "Change it", "prompt": "Change the file" })),
                    (_, true, _) => text("Passed on"),
                    _ if raw.contains("<handoff>") => text("Taking the other approach."),
                    _ => text("First answer"),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    std::fs::write(
        project.join("opencode.json"),
        json!({
            "model": "mock/m1",
            // Everything allowed, and the hand-off by name (a blanket allow alone would ask).
            "permission": { "*": "allow", "handoff": "allow" },
            "providers": {"mock": {
                "name": "Mock",
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": {"baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "test"},
                "models": {"m1": {"name": "Mock One", "limit": {"context": 100000, "output": 4096}}}
            }}
        })
        .to_string(),
    )
    .unwrap();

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
    let location = LocationRef { directory: project.display().to_string(), workspace_id: None };
    let run = |session: &str, prompt: &str| {
        let (app, session, prompt) = (app.clone(), session.to_string(), prompt.to_string());
        async move {
            app.sessions.prompt(&session, PromptInput { text: prompt, ..Default::default() }).await.unwrap();
            app.coordinator().wake(&session);
            tokio::time::sleep(Duration::from_millis(50)).await;
            tokio::time::timeout(Duration::from_secs(60), app.coordinator().await_idle(&session)).await.expect("the session went idle");
        }
    };

    let main = app.sessions.create(CreateInput { location: Some(location.clone()), ..Default::default() }).await.unwrap();
    // A session with nothing to copy has no thread to open.
    let empty = app.sessions.open_side(&main.id, "Anything?").await.unwrap_err();
    assert!(matches!(empty, oc_core::session::ForkError::Empty), "{empty:?}");
    assert!(app.sessions.list_sides(&main.id).unwrap().is_empty());
    run(&main.id, "First question").await;
    // The thread's own messages are the ones created once it exists; a copy keeps its original's time.
    tokio::time::sleep(Duration::from_millis(20)).await;

    // `Session.createSide`: a side fork titled with the question on one line, the notice, then the question.
    let thread = app.sessions.open_side(&main.id, "Why that\n  approach?").await.unwrap();
    assert_eq!(thread.fork.as_ref().map(|fork| fork.session_id.as_str()), Some(main.id.as_str()));
    run(&thread.id, "Why that approach?").await;
    let thread = app.sessions.get(&thread.id).unwrap();
    assert_eq!(thread.title.as_deref(), Some("Why that approach?"));
    assert_eq!(thread.metadata, None);
    assert!(!serde_json::to_value(&thread).unwrap()["fork"].as_object().unwrap().contains_key("side"));
    assert_eq!(app.sessions.side_parent(&thread.id).as_deref(), Some(main.id.as_str()));
    assert_eq!(app.sessions.side_parent(&main.id), None);
    assert!(app.sessions.is_side(&thread) && !app.sessions.is_side(&main));

    // The hand-off woke the main session, which answered it.
    until("the main session to answer the hand-off", || {
        messages(&app, &main.id).iter().any(|m| matches!(m, Message::Assistant(a) if a.content.iter().any(|c| matches!(c, AssistantContent::Text { text, .. } if text == "Taking the other approach."))))
    })
    .await;
    tokio::time::timeout(Duration::from_secs(60), app.coordinator().await_idle(&main.id)).await.expect("the main session went idle");

    // What the model was sent. The thread's request repeats the main session's tools and system prompt, then adds
    // `handoff`; the main session is never offered it.
    let sent = bodies.lock().clone();
    let first = &sent[0];
    let side: Vec<&Value> = sent.iter().filter(|body| body.to_string().contains("<side-thread>")).collect();
    let after = sent.iter().find(|body| !body.to_string().contains("<side-thread>") && body.to_string().contains("<handoff>")).expect("the main session's request after the hand-off");
    assert_eq!(side.len(), 4, "{side:#?}");
    let main_tools = tools_of(first);
    assert!(!main_tools.is_empty() && !main_tools.contains(&"handoff".to_string()), "{main_tools:?}");
    assert_eq!(tools_of(after), main_tools);
    for request in &side {
        let mut expected = main_tools.clone();
        expected.push("handoff".into());
        assert_eq!(tools_of(request), expected);
        assert_eq!(request["tools"].as_array().unwrap()[..main_tools.len()], first["tools"].as_array().unwrap()[..]);
        assert_eq!(system_of(request), system_of(after));
        assert!(!serde_json::to_string(&system_of(request)).unwrap().contains("handoff"));
    }
    let offered = side[0]["tools"].as_array().unwrap().last().unwrap();
    assert_eq!(offered["function"]["description"], json!(oc_core::handoff_tool::DESCRIPTION));
    assert_eq!(
        offered["function"]["parameters"]["properties"]["message"],
        json!({ "type": "string", "description": "What the main agent should do or know" })
    );
    // The copied history matches the main session's, so its cached prefix holds; the notice and the question follow.
    let copied: Vec<Value> = after["messages"].as_array().unwrap().iter().filter(|m| m["role"] != json!("system")).cloned().collect();
    let copied = &copied[..copied.len() - 1];
    let thread_sent: Vec<Value> = side[0]["messages"].as_array().unwrap().iter().filter(|m| m["role"] != json!("system")).cloned().collect();
    assert_eq!(&thread_sent[..copied.len()], copied);
    assert!(thread_sent[copied.len()].to_string().contains("<side-thread>"), "{thread_sent:#?}");
    assert!(thread_sent.last().unwrap().to_string().contains("Why that approach?"));

    // The thread: its notice, its question, the hand-off that ran, and what it is refused whatever the rules allow.
    let own = messages(&app, &thread.id);
    let start = oc_core::side::own_start(&own);
    assert!(matches!(&own[start], Message::Synthetic { text, description, .. } if text == oc_core::side::NOTICE && description.as_deref() == Some("/btw side thread")));
    assert!(matches!(&own[start + 1], Message::User { text, .. } if text == "Why that approach?"));
    let state = |call: &str| -> ToolState {
        own.iter()
            .find_map(|m| match m {
                Message::Assistant(a) => a.content.iter().find_map(|c| match c {
                    AssistantContent::Tool { id, state, .. } if id == call => Some(state.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no call {call}: {own:#?}"))
    };
    let ran = serde_json::to_value(state("call_handoff")).unwrap();
    assert_eq!(ran["status"], json!("completed"), "{ran}");
    assert!(ran.to_string().contains(oc_core::handoff_tool::SENT), "{ran}");
    for call in ["call_write", "call_general"] {
        let refused = serde_json::to_value(state(call)).unwrap();
        assert_eq!(refused["status"], json!("error"), "{refused}");
        assert!(refused.to_string().contains("This is a /btw side thread, which blocks edit tools and agents other than explore."), "{refused}");
    }
    assert!(!project.join("made.txt").exists());

    // The main session read the message beside the thread's own question.
    let passed = handoffs(&app, &main.id);
    assert_eq!(passed.len(), 1, "{passed:#?}");
    let (passed_text, description, metadata) = &passed[0];
    assert_eq!(description.as_deref(), Some("/btw · Use the other approach"));
    assert_eq!(metadata, &json!({ "source": "btw", "sideID": thread.id }));
    assert_eq!(passed_text, &oc_core::side::handoff_text("Use the other approach", &["Why that approach?".to_string()]));

    // tool-handoff.test.ts "asks, then queues the message on the main session with the thread's own questions as the
    // authority".
    let tool = oc_core::handoff_tool::HandoffTool::new(&app);
    assert!(!tool.options().codemode && tool.options().namespace.is_none());
    let host = Arc::new(Recorder::default());
    let call = |session: &str| {
        let (tool, ctx) = (tool.clone(), context(&project, session, host.clone()));
        async move { tool.execute(json!({ "message": "Rename foo to render" }), ctx).await }
    };
    let queued_before = oc_core::inbox::list(&app.bus, &main.id).unwrap().len();
    let result = call(&thread.id).await.unwrap();
    assert_eq!(result.output, Some(json!({ "sent": true })));
    {
        let asked = host.asked.lock();
        assert_eq!(asked.len(), 1);
        assert_eq!((asked[0].action.as_str(), &asked[0].resources, &asked[0].save), ("handoff", &vec!["*".to_string()], &None));
        assert_eq!(serde_json::to_value(&asked[0].metadata).unwrap(), json!({ "message": "Rename foo to render", "required": true }));
    }
    let queued = oc_core::inbox::list(&app.bus, &main.id).unwrap();
    assert!(queued.len() <= queued_before + 1);
    until("the second hand-off to reach the main session", || handoffs(&app, &main.id).len() == 2).await;
    let (second, _, metadata) = handoffs(&app, &main.id).pop().unwrap();
    assert_eq!(metadata, json!({ "source": "btw", "sideID": thread.id }));
    assert!(second.contains("<user-messages>\nWhy that approach?\n</user-messages>"), "{second}");
    assert!(second.contains("<handoff>\nRename foo to render\n</handoff>"), "{second}");
    assert!(!second.contains("First question"), "{second}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    tokio::time::timeout(Duration::from_secs(60), app.coordinator().await_idle(&main.id)).await.expect("the main session went idle");

    // A hand-off the user turns down sends nothing.
    *host.reject.lock() = true;
    assert!(call(&thread.id).await.is_err());
    assert_eq!(host.asked.lock().len(), 2);
    *host.reject.lock() = false;
    // "fails outside a side thread without asking".
    let outside = call(&main.id).await.unwrap_err();
    assert_eq!(outside.model_message(), "handoff only works in a /btw side thread");
    assert_eq!(host.asked.lock().len(), 2);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(handoffs(&app, &main.id).len(), 2);

    // The mark is out of reach of metadata, and a fork of a thread is an ordinary session.
    let key = oc_storage::session::SIDE_METADATA_KEY;
    let metadata = |value: Value| value.as_object().cloned().unwrap();
    app.sessions.set_metadata(&thread.id, metadata(json!({ "note": "keep", key: false }))).unwrap();
    assert_eq!(serde_json::to_value(&app.sessions.get(&thread.id).unwrap().metadata).unwrap(), json!({ "note": "keep" }));
    assert_eq!(app.sessions.side_parent(&thread.id).as_deref(), Some(main.id.as_str()));
    let promoted = app.sessions.fork(&thread.id, None).unwrap();
    assert_eq!(app.sessions.side_parent(&promoted.id), None);
    assert_eq!(serde_json::to_value(&promoted.metadata).unwrap(), json!({ "note": "keep" }));
    app.sessions.set_metadata(&promoted.id, metadata(json!({ "note": "keep", key: true }))).unwrap();
    assert_eq!(app.sessions.side_parent(&promoted.id), None);
    assert_eq!(serde_json::to_value(&app.sessions.get(&promoted.id).unwrap().metadata).unwrap(), json!({ "note": "keep" }));
    // The promoted fork copied the thread's history, hand-off call and all, but is offered no `handoff` itself.
    let selected = engine.select(&promoted.id).await.unwrap();
    assert!(selected.snapshot.added.is_empty());
    assert!(selected.snapshot.direct_tool("handoff").is_none());
    let selected = engine.select(&thread.id).await.unwrap();
    assert_eq!(selected.snapshot.added, ["handoff"]);
    assert!(selected.snapshot.direct_tool("handoff").is_some());

    // "a side thread ... is listed only with its session", and is deleted with it.
    assert_eq!(app.sessions.list_sides(&main.id).unwrap().iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), [thread.id.as_str()]);
    assert!(app.sessions.list_sides(&thread.id).unwrap().is_empty());
    assert!(matches!(app.sessions.list_sides("ses_missing"), Err(SessionError::NotFound(_))));
    app.sessions.remove(&main.id).unwrap();
    assert!(matches!(app.sessions.get(&thread.id), Err(SessionError::NotFound(_))));
    assert!(app.sessions.get(&promoted.id).is_ok());
}
