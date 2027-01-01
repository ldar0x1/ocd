//! Checkpoint lists (2.4.3 #65136, #66254; the `compaction_jobs` flag until 2.7.0 made them unconditional, #75467):
//! a checkpoint lists the session's subagents and its own running background jobs, read when the compaction lands.
//! Ports the cases of `session-compaction.test.ts` against an OpenAI-compatible mock provider on 127.0.0.1.

use std::sync::Arc;
use std::time::Duration;

use axum::{body::Body, response::Response, routing::post, Router};
use oc_core::compaction::{build_prompt, CompactOutcome, Trigger};
use oc_core::compaction_lists::{MAX_COMMAND_CHARS, MAX_IDLE, MAX_SUBAGENTS};
use oc_core::job::StartInput;
use oc_core::{app::App, runner::Engine, session::{CreateInput, PromptInput}};
use oc_schema::event::SessionEvent;
use oc_schema::message::CompactionReason;
use oc_schema::types::LocationRef;
use oc_schema::Message;
use oc_tools::host::JobRecovery;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

const SUMMARY: &str = "## Objective\n- Answer questions\n\n## Next Move\n1. (none)";

fn sse(id: &str, text: &str) -> Response {
    let chunks = [
        json!({"id": id, "choices": [{"index": 0, "delta": {"role": "assistant", "content": text}}]}),
        json!({"id": id, "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
               "usage": {"prompt_tokens": 10, "completion_tokens": 7, "total_tokens": 17}}),
    ];
    let mut body = String::new();
    for c in chunks {
        body.push_str(&format!("data: {c}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    Response::builder().header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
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

struct H {
    app: Arc<App>,
    engine: Arc<Engine>,
    prompts: Arc<parking_lot::Mutex<Vec<String>>>,
}

impl H {
    async fn session(&self, project: &std::path::Path) -> String {
        let location = LocationRef { directory: project.display().to_string(), workspace_id: None };
        let s = self.app.sessions.create(CreateInput { location: Some(location), ..Default::default() }).await.unwrap();
        self.turn(&s.id).await;
        s.id
    }

    async fn turn(&self, session: &str) {
        self.app.sessions.prompt(session, PromptInput { text: "Question".into(), ..Default::default() }).await.unwrap();
        self.app.coordinator().wake(session);
        tokio::time::sleep(Duration::from_millis(50)).await;
        tokio::time::timeout(Duration::from_secs(60), self.app.coordinator().await_idle(session)).await.unwrap();
    }

    /// A direct child of `parent`; `busy` with no later idle marks it running.
    fn child(&self, parent: &str, id: &str, updated: i64, extra: &[(&str, Value)]) {
        let directory: String =
            self.app.db.with(|c| c.query_row("SELECT directory FROM session_v2 WHERE id = ?", [parent], |r| r.get(0))).unwrap();
        let project: String =
            self.app.db.with(|c| c.query_row("SELECT project_id FROM session_v2 WHERE id = ?", [parent], |r| r.get(0))).unwrap();
        self.app
            .db
            .with(|c| {
                c.execute(
                    "INSERT INTO session_v2 (id, project_id, parent_id, slug, directory, version, agent, title, time_created, time_updated) \
                     VALUES (?1, ?2, ?3, ?1, ?4, 'test', 'explore', ?1, ?5, ?5)",
                    rusqlite::params![id, project, parent, directory, updated],
                )?;
                for (column, value) in extra {
                    let value = match value {
                        Value::Number(n) => rusqlite::types::Value::Integer(n.as_i64().unwrap()),
                        other => rusqlite::types::Value::Text(other.to_string()),
                    };
                    c.execute(&format!("UPDATE session_v2 SET {column} = ? WHERE id = ?"), rusqlite::params![value, id])?;
                }
                Ok(())
            })
            .unwrap();
    }

    /// Keeps a background job running until the test ends.
    fn running(&self, id: &str, recovery: JobRecovery) {
        let kind = match &recovery {
            JobRecovery::Shell { .. } => "shell",
            JobRecovery::Subagent { .. } => "subagent",
            _ => "job",
        };
        self.app.jobs.start_input(StartInput {
            id: id.into(),
            kind: kind.into(),
            title: None,
            metadata_session: None,
            recovery: Some(recovery),
            notification_id: None,
            background: true,
            run: Box::pin(futures::future::pending()),
        });
    }

    fn shell(&self, session: &str, shell: &str, command: &str) {
        self.running(shell, JobRecovery::Shell { session_id: session.into(), shell_id: shell.into(), command: command.into(), persistent: None });
    }

    fn subagent(&self, parent: &str, child: &str) {
        self.running(
            child,
            JobRecovery::Subagent {
                parent_session_id: parent.into(),
                child_session_id: child.into(),
                agent: "explore".into(),
                description: "Run".into(),
                outstanding: None,
                after_seq: None,
            },
        );
    }

    async fn compact(&self, session: &str) -> serde_json::Map<String, Value> {
        let input_id = oc_schema::id::message();
        self.app
            .bus
            .commit_one(SessionEvent::CompactionStarted {
                session_id: session.into(),
                reason: CompactionReason::Manual,
                input_id: Some(input_id.clone()),
            })
            .unwrap();
        let loaded = self.engine.load(self.engine.select(session).await.unwrap()).await.unwrap();
        let out = self.engine.compact(&loaded, Trigger::Manual { input_id }, CancellationToken::new()).await.unwrap();
        assert_eq!(out, CompactOutcome::Completed);
        let last = self.app.db.session_messages(session).unwrap().into_iter().map(|(_, m)| m).next_back().unwrap();
        let Message::Compaction(c) = last else { panic!("{last:#?}") };
        c.metadata.unwrap_or_default()
    }
}

fn ids(list: Option<&Value>) -> Vec<(String, String)> {
    list.and_then(Value::as_array)
        .map(|items| {
            items.iter().map(|i| (i["id"].as_str().unwrap().to_string(), i["status"].as_str().unwrap().to_string())).collect()
        })
        .unwrap_or_default()
}

fn pair(id: &str, status: &str) -> (String, String) {
    (id.into(), status.into())
}

/// `experimental`: what a config written for an older release may still say about the graduated flag.
fn write_config(dir: &std::path::Path, port: u16, experimental: Option<Value>) {
    std::fs::create_dir_all(dir).unwrap();
    let mut config = json!({
        "model": "mock/m1",
        "providers": {"mock": {
            "name": "Mock",
            "package": "@opencode/ai/providers/openai-compatible",
            "settings": {"baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "test"},
            "models": {"m1": {"name": "Mock One", "limit": {"context": 100000, "output": 4096}}}
        }}
    });
    if let Some(experimental) = experimental {
        config["experimental"] = experimental;
    }
    std::fs::write(dir.join("opencode.json"), config.to_string()).unwrap();
}

/// "compaction update prompt tells the model not to repeat subagents or background-work tags" (2.7.0; before, "…only
/// under the compaction_jobs flag").
#[test]
fn update_prompt_tells_the_model_not_to_repeat_the_list_tags() {
    let prompt = build_prompt(true, false);
    assert!(prompt.contains("<subagents>"));
    assert!(prompt.contains("<background-work>"));
    assert!(prompt.contains(
        "Do not reproduce the `<conversation-checkpoint>`, `<summary>`, `<recent-context>`, `<subagents>`, or `<background-work>` wrapper tags"
    ));
    for update in [false, true] {
        assert!(build_prompt(update, false).contains("environment details like this session's ID."));
        assert!(!build_prompt(update, false).contains("the session ID"));
    }
}

#[tokio::test]
async fn checkpoint_lists_subagents_and_background_jobs() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for (k, v) in [("XDG_DATA_HOME", "data"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache")] {
        unsafe { std::env::set_var(k, root.join(v)) };
    }
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", root.join("home"));
        std::env::remove_var("OPENCODE_FLAGS");
    }
    let prompts = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let p2 = prompts.clone();
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |body: axum::Json<Value>| {
            let raw = body.0.to_string();
            let reply = if raw.contains("You MUST summarize the conversation above") || raw.contains("Update the existing checkpoint") {
                let last = body.0["messages"].as_array().and_then(|m| m.last()).cloned().unwrap_or_default();
                p2.lock().push(last["content"].as_str().map(str::to_string).unwrap_or_else(|| last["content"].to_string()));
                sse("s", SUMMARY)
            } else if raw.contains("You name conversations") {
                sse("t", "Title")
            } else {
                sse("c", "answer")
            };
            async move { reply }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    // The flag graduated in 2.7.0 (#75467): a config without the key, and one that still turns it off, both list.
    let off = root.join("off");
    let on = root.join("on");
    write_config(&off, port, Some(json!({"compaction_jobs": false})));
    write_config(&on, port, None);

    let global = oc_util::Global::acquire().unwrap();
    let db = oc_storage::Database::open(&global.database("latest"), &global.data).unwrap();
    let app = App::new(global, db, "2.4.5");
    let services = oc_tools::tools::Services {
        formatter: Arc::new(oc_tools::formatter::Formatter::new()),
        ripgrep: Arc::new(oc_tools::ripgrep::Ripgrep::new(app.global.bin.clone(), reqwest::Client::new())),
        shell: oc_tools::shell::service::ShellService::new(app.global.data.clone(), None),
        websearch: Arc::new(oc_tools::websearch::WebSearch::new(Arc::new(NoStore), reqwest::Client::new())),
        http: reqwest::Client::new(),
    };
    let engine = Engine::new(app.clone(), &services);
    engine.install();
    let h = H { app: app.clone(), engine, prompts };

    // 2.7.0 removed "compaction lists no subagents while the compaction_jobs flag is off": a leftover
    // `experimental.compaction_jobs: false` is an unknown key and changes nothing.
    let parent = h.session(&off).await;
    h.child(&parent, "ses_subagents_off_child", 100, &[]);
    h.shell(&parent, "sh_off", "run sh_off");
    let metadata = h.compact(&parent).await;
    assert_eq!(ids(metadata.get("subagents")), vec![pair("ses_subagents_off_child", "idle")]);
    assert_eq!(metadata["background"], json!([{ "kind": "shell", "sessionID": parent, "shellID": "sh_off", "command": "run sh_off" }]));
    assert_eq!(h.prompts.lock().last().unwrap(), &build_prompt(false, false));
    // A session with neither stores neither list.
    let plain = h.session(&off).await;
    let metadata = h.compact(&plain).await;
    assert!(metadata.get("subagents").is_none() && metadata.get("background").is_none(), "{metadata:?}");

    // "compaction lists running children first, then the newest idle direct children"
    let parent = h.session(&on).await;
    h.child(&parent, "ses_sub_running", 1, &[("time_busy", json!(1))]);
    let idle: Vec<String> = (0..=MAX_IDLE).map(|i| format!("ses_sub_idle_{}", i + 10)).collect();
    for (i, id) in idle.iter().enumerate() {
        h.child(&parent, id, 10 + i as i64, &[]);
    }
    h.child(&parent, "ses_sub_archived", 100, &[("time_archived", json!(100))]);
    h.child("ses_sub_idle_10", "ses_sub_grandchild", 100, &[]);
    let metadata = h.compact(&parent).await;
    assert_eq!(h.prompts.lock().last().unwrap(), &build_prompt(false, false));
    let mut expected = vec![pair("ses_sub_running", "running")];
    expected.extend(idle[1..].iter().rev().map(|id| pair(id, "idle")));
    assert_eq!(ids(metadata.get("subagents")), expected);
    assert_eq!(metadata["subagents"][0], json!({"id": "ses_sub_running", "agent": "explore", "title": "ses_sub_running", "status": "running"}));
    assert!(metadata.get("background").is_none());
    // The update prompt names the list tags.
    h.turn(&parent).await;
    let _ = h.compact(&parent).await;
    assert_eq!(h.prompts.lock().last().unwrap(), &build_prompt(true, false));

    // "compaction lists at most MAX subagents, even when more are running"
    let parent = h.session(&on).await;
    for i in 0..=MAX_SUBAGENTS {
        h.child(&parent, &format!("ses_sub_cap_{i}"), i as i64, &[("time_busy", json!(i))]);
    }
    assert_eq!(ids(h.compact(&parent).await.get("subagents")).len(), MAX_SUBAGENTS);

    // "compaction lists the session's own running background jobs, and counts a subagent with its own as running"
    let parent = h.session(&on).await;
    h.child(&parent, "ses_background_child", 100, &[]);
    h.shell(&parent, "sh_background_parent", "run sh_background_parent");
    h.shell("ses_background_child", "sh_background_child", "run sh_background_child");
    let metadata = h.compact(&parent).await;
    assert_eq!(
        metadata["background"],
        json!([{ "kind": "shell", "sessionID": parent, "shellID": "sh_background_parent", "command": "run sh_background_parent" }])
    );
    assert_eq!(ids(metadata.get("subagents")), vec![pair("ses_background_child", "running")]);
    // Both lists sit beside the summary's own metadata.
    assert!(metadata.contains_key("keepID") || metadata.len() == 2, "{metadata:?}");

    // "compaction lists an automation run's child only while the parent continues it as a subagent"
    let parent = h.session(&on).await;
    h.child(&parent, "ses_sub_real", 1, &[]);
    for i in 0..MAX_IDLE {
        h.child(&parent, &format!("ses_aut_idle_{i}"), 10 + i as i64, &[]);
    }
    h.child(&parent, "ses_aut_shell_1", 100, &[]);
    h.shell("ses_aut_shell_1", "sh_automation", "run sh_automation");
    h.child(&parent, "ses_aut_continued_1", 100, &[]);
    h.subagent(&parent, "ses_aut_continued_1");
    assert_eq!(
        ids(h.compact(&parent).await.get("subagents")),
        vec![pair("ses_aut_continued_1", "running"), pair("ses_sub_real", "idle")]
    );

    // "compaction lists a Code Mode agent() child only while the parent continues it as a subagent"
    let parent = h.session(&on).await;
    h.child(&parent, "ses_sub_real_cm", 1, &[]);
    let marker = |id: &str| json!({ "codemodeAgent": { "childID": id, "structured": false } });
    for i in 0..MAX_IDLE {
        let id = format!("ses_cm_idle_{i}");
        h.child(&parent, &id, 10 + i as i64, &[("metadata", marker(&id))]);
    }
    h.child(&parent, "ses_cm_continued_1", 100, &[("metadata", marker("ses_cm_continued_1"))]);
    h.subagent(&parent, "ses_cm_continued_1");
    assert_eq!(
        ids(h.compact(&parent).await.get("subagents")),
        vec![pair("ses_cm_continued_1", "running"), pair("ses_sub_real_cm", "idle")]
    );

    // "compaction cuts a long background shell command"
    let parent = h.session(&on).await;
    h.shell(&parent, "sh_long", &format!("python - <<'EOF'\n{}EOF", "print(1)\n".repeat(500)));
    let metadata = h.compact(&parent).await;
    let command = format!("python - <<'EOF'{} pr…", " print(1)".repeat(20));
    assert_eq!(command.chars().count(), MAX_COMMAND_CHARS);
    assert_eq!(metadata["background"], json!([{ "kind": "shell", "sessionID": parent, "shellID": "sh_long", "command": command }]));

    // The next request renders both lists in the checkpoint.
    let history = oc_core::runner::history_for_runner(
        &app.bus,
        &parent,
        &oc_schema::types::ModelRef { id: "m1".into(), provider_id: "mock".into(), variant: None },
        None,
    )
    .unwrap();
    let model = oc_schema::types::ModelRef { id: "m1".into(), provider_id: "mock".into(), variant: None };
    let rendered = oc_core::lower::to_llm_messages(&history, &model, None);
    let text = serde_json::to_string(&rendered).unwrap();
    assert!(text.contains("<background-work>\\n- shell (sh_long): python"), "{text}");

    // "a fork drops the subagents and background jobs its parent's checkpoint listed"
    let parent = h.session(&on).await;
    h.child(&parent, "ses_fork_child", 100, &[]);
    h.shell(&parent, "sh_fork", "run sh_fork");
    let metadata = h.compact(&parent).await;
    assert_eq!(ids(metadata.get("subagents")), vec![pair("ses_fork_child", "idle")]);
    assert!(metadata.get("background").is_some());
    let fork = app.sessions.fork(&parent, None).unwrap();
    let checkpoints: Vec<_> = app
        .db
        .session_messages(&fork.id)
        .unwrap()
        .into_iter()
        .filter_map(|(_, m)| match m {
            Message::Compaction(c) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(checkpoints.len(), 1);
    assert!(matches!(&checkpoints[0].status, oc_schema::message::CompactionStatus::Completed { summary, .. } if summary == SUMMARY));
    let kept = checkpoints[0].metadata.clone().unwrap_or_default();
    assert!(kept.get("subagents").is_none() && kept.get("background").is_none(), "{kept:?}");
    // The parent's own checkpoint keeps both.
    let last = app.db.session_messages(&parent).unwrap().into_iter().map(|(_, m)| m).next_back().unwrap();
    let Message::Compaction(original) = last else { panic!("{last:#?}") };
    assert_eq!(original.metadata.unwrap_or_default(), metadata);
}
