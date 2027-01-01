//! Continuing after an empty stop response (`session-runner.test.ts` and `session-step.test.ts` in 2.6.7, #73539): a
//! step that finishes `stop` with no non-whitespace text and no tool call gets a synthetic nudge and runs again, and a
//! third empty stop in a row fails the turn with `empty-response`. Against a scripted OpenAI-compatible mock.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use axum::{Router, body::Body, response::Response, routing::post};
use oc_core::runner::CONTINUE_AFTER_EMPTY_RESPONSE;
use oc_core::{
    app::App,
    coordinator::Exit,
    runner::Engine,
    session::{CreateInput, PromptInput},
};
use oc_schema::Message;
use oc_schema::message::AssistantContent;
use oc_schema::types::{FinishReason, LocationRef};
use parking_lot::Mutex;
use serde_json::{Value, json};

fn sse(chunks: &[Value]) -> Response {
    let mut body = String::new();
    for c in chunks {
        body.push_str(&format!("data: {c}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from(body))
        .unwrap()
}

fn finish(reason: &str) -> Value {
    json!({"id":"c","choices":[{"index":0,"delta":{},"finish_reason":reason}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}})
}

fn text(t: &str, reason: &str) -> Vec<Value> {
    vec![
        json!({"id":"c","choices":[{"index":0,"delta":{"role":"assistant","content":t}}]}),
        finish(reason),
    ]
}

struct NoStore;
#[async_trait::async_trait]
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

struct Harness {
    app: Arc<App>,
    _engine: Arc<Engine>,
    session: String,
    script: Arc<Mutex<VecDeque<Vec<Value>>>>,
    requests: Arc<Mutex<Vec<Value>>>,
    root: std::path::PathBuf,
}

impl Harness {
    async fn new() -> Harness {
        let root = std::env::temp_dir().join(format!("oc-empty-response-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        for (k, v) in [
            ("XDG_DATA_HOME", "data"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_CACHE_HOME", "cache"),
        ] {
            unsafe { std::env::set_var(k, root.join(v)) };
        }
        unsafe {
            std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
            std::env::set_var("OPENCODE_TEST_HOME", root.join("home"));
        }
        let script: Arc<Mutex<VecDeque<Vec<Value>>>> = Arc::default();
        let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
        let (s2, r2) = (script.clone(), requests.clone());
        let mock = Router::new().route(
            "/v1/chat/completions",
            post(move |body: axum::Json<Value>| {
                let chunks = if body.0.to_string().contains("You name conversations") {
                    text("Title", "stop")
                } else {
                    r2.lock().push(body.0.clone());
                    s2.lock()
                        .pop_front()
                        .unwrap_or_else(|| text("unscripted", "stop"))
                };
                async move { sse(&chunks) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        std::fs::write(
            project.join("opencode.json"),
            json!({
                "model": "mock/m1",
                "small_model": "mock/m1",
                "agents": {"reviewer": {"mode": "primary", "model": "mock/m2"}},
                "providers": {"mock": {
                    "name": "Mock",
                    "package": "@opencode/ai/providers/openai-compatible",
                    "settings": {"baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "test"},
                    "models": {
                        "m1": {"name": "Mock One", "limit": {"context": 100000, "output": 4096}},
                        "m2": {"name": "Mock Two", "limit": {"context": 100000, "output": 4096}}
                    }
                }}
            })
            .to_string(),
        )
        .unwrap();
        let global = oc_util::Global::acquire().unwrap();
        let db = oc_storage::Database::open(&global.database("latest"), &global.data).unwrap();
        let app = App::new(global, db, "2.1.4");
        let services = oc_tools::tools::Services {
            formatter: Arc::new(oc_tools::formatter::Formatter::new()),
            ripgrep: Arc::new(oc_tools::ripgrep::Ripgrep::new(
                app.global.bin.clone(),
                reqwest::Client::new(),
            )),
            shell: oc_tools::shell::service::ShellService::new(app.global.data.clone(), None),
            websearch: Arc::new(oc_tools::websearch::WebSearch::new(
                Arc::new(NoStore),
                reqwest::Client::new(),
            )),
            http: reqwest::Client::new(),
        };
        let engine = Engine::new(app.clone(), &services);
        engine.install();
        let s = app
            .sessions
            .create(CreateInput {
                location: Some(LocationRef {
                    directory: project.display().to_string(),
                    workspace_id: None,
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        Harness {
            app,
            _engine: engine,
            session: s.id,
            script,
            requests,
            root,
        }
    }

    fn push(&self, responses: Vec<Vec<Value>>) {
        self.script.lock().extend(responses);
    }

    async fn prompt(&self, text: &str) {
        self.app
            .sessions
            .prompt(
                &self.session,
                PromptInput {
                    text: text.into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        self.app.coordinator().wake(&self.session);
        tokio::time::sleep(Duration::from_millis(50)).await;
        tokio::time::timeout(
            Duration::from_secs(30),
            self.app.coordinator().await_idle(&self.session),
        )
        .await
        .unwrap();
    }

    fn messages(&self) -> Vec<Message> {
        self.app
            .db
            .session_messages(&self.session)
            .unwrap()
            .into_iter()
            .map(|(_, m)| m)
            .collect()
    }

    fn synthetic(&self) -> usize {
        self.messages()
            .iter()
            .filter(|m| matches!(m, Message::Synthetic { .. }))
            .count()
    }
}

fn reasoning(t: &str) -> Vec<Value> {
    vec![
        json!({"id":"c","choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":t}}]}),
        finish("stop"),
    ]
}

fn content_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(""),
        _ => String::new(),
    }
}

/// The session's messages as kinds, with each assistant's finish and content.
fn shape(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::User { .. } => Some("user".into()),
            Message::Assistant(a) => {
                let parts: Vec<String> = a
                    .content
                    .iter()
                    .map(|c| match c {
                        AssistantContent::Text { text, .. } => format!("text:{text:?}"),
                        AssistantContent::Reasoning { text, .. } => format!("reasoning:{text:?}"),
                        _ => "tool".into(),
                    })
                    .collect();
                Some(format!("assistant:{:?}:[{}]", a.finish, parts.join(",")))
            }
            Message::Synthetic { text, .. } => Some(format!("synthetic:{}", text == CONTINUE_AFTER_EMPTY_RESPONSE)),
            _ => None,
        })
        .collect()
}

fn failure(messages: &[Message]) -> Option<oc_schema::types::SessionError> {
    messages.iter().rev().find_map(|m| match m {
        Message::Idle { error, .. } => error.clone(),
        _ => None,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn continues_after_empty_stop_responses() {
    let h = Harness::new().await;
    let stop = format!("{:?}", Some(FinishReason::Stop));
    let calls = format!("{:?}", Some(FinishReason::ToolCalls));

    // "continues after a stop response with no visible output (reasoning | empty | whitespace)"
    for (kind, empty, part) in [
        ("reasoning", reasoning("Thinking through the change"), "reasoning:\"Thinking through the change\""),
        ("empty", vec![finish("stop")], ""),
        ("whitespace", text("  \n\t ", "stop"), "text:\"  \\n\\t \""),
        // A `tool-calls` finish without a tool call is as empty (2.7.0).
        ("tool-calls", vec![finish("tool_calls")], ""),
    ] {
        h.requests.lock().clear();
        let before = h.messages().len();
        h.push(vec![empty, text("Finished", "stop")]);
        h.prompt("Do the work").await;
        {
            let requests = h.requests.lock();
            assert_eq!(requests.len(), 2, "{kind}");
            let messages = requests[1]["messages"].as_array().unwrap();
            let nudge = messages.last().unwrap();
            assert_eq!(nudge["role"], "user", "{kind}");
            assert_eq!(content_text(nudge), CONTINUE_AFTER_EMPTY_RESPONSE, "{kind}");
        }
        let messages = h.messages();
        assert_eq!(
            shape(&messages[before..]),
            vec![
                "user".to_string(),
                format!("assistant:{}:[{part}]", if kind == "tool-calls" { &calls } else { &stop }),
                "synthetic:true".into(),
                format!("assistant:{stop}:[text:\"Finished\"]"),
            ],
            "{kind}: {messages:#?}"
        );
        assert_eq!(failure(&messages[before..]), None, "{kind}");
    }

    // "caps empty stop continuations and resets for new input"
    h.requests.lock().clear();
    let before = h.synthetic();
    h.push(vec![reasoning("Still thinking"), vec![finish("tool_calls")], reasoning("Still thinking")]);
    h.prompt("Keep going").await;
    assert_eq!(h.requests.lock().len(), 3);
    assert_eq!(h.synthetic() - before, 2);
    let failed = failure(&h.messages()).expect("the run settles as failed");
    assert_eq!(failed.kind, "empty-response");
    assert_eq!(failed.message, "Response remained empty after two continuations");

    // Resuming without new input keeps the streak: one more empty response fails at once.
    h.push(vec![reasoning("Still thinking")]);
    let exit = tokio::time::timeout(Duration::from_secs(30), h.app.coordinator().run(&h.session)).await.unwrap();
    assert!(matches!(exit, Exit::Failure(_)), "{exit:?}");
    assert_eq!(h.requests.lock().len(), 4);
    assert_eq!(h.synthetic() - before, 2);

    // New input breaks the streak.
    h.push(vec![reasoning("Still thinking"), text("Finished", "stop")]);
    h.prompt("Try a new response").await;
    assert_eq!(h.requests.lock().len(), 6);
    assert_eq!(h.synthetic() - before, 3);

    std::fs::remove_dir_all(&h.root).ok();
}
