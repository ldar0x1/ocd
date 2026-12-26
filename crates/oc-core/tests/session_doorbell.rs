//! The durable session doorbell (2.6.7, #67630): `session-execution.test.ts` "SessionDoorbell" and the interrupt
//! continuation cases, against an OpenAI-compatible mock provider. One test function: the scenarios share one engine
//! (the XDG environment is process-wide), each on its own sessions.

use std::sync::Arc;
use std::time::Duration;

use axum::{body::Body, response::Response, routing::post, Router};
use oc_core::coordinator::Reason;
use oc_core::{app::App, doorbell, runner::Engine, session::{CreateInput, PromptInput}};
use oc_schema::event::Delivery;
use oc_schema::types::LocationRef;
use oc_schema::Message;
use parking_lot::Mutex;
use serde_json::{json, Value};

fn text(t: &str) -> Response {
    let body = [
        json!({"id": "r", "choices": [{"index": 0, "delta": {"role": "assistant", "content": t}}]}),
        json!({"id": "r", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
    ]
    .iter()
    .map(|c| format!("data: {c}\n\n"))
    .collect::<String>()
        + "data: [DONE]\n\n";
    Response::builder().header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
}

/// What the mock does with a turn's request: answer, or hold the answer until the gate opens.
#[derive(Clone)]
enum Reply {
    Text,
    Gated(Arc<tokio::sync::Notify>),
}

struct Harness {
    app: Arc<App>,
    engine: Arc<Engine>,
    project: std::path::PathBuf,
    reply: Arc<Mutex<Reply>>,
    /// The last user text of every turn request, per session (`drained`).
    turns: Arc<Mutex<Vec<(String, String)>>>,
}

impl Harness {
    async fn session(&self, title: &str) -> String {
        let location = Some(LocationRef { directory: self.project.display().to_string(), workspace_id: None });
        self.app.sessions.create(CreateInput { location, title: Some(title.into()), ..Default::default() }).await.unwrap().id
    }

    /// Admits a prompt; `ring` rings the doorbell in the admission's commit (`resume` left unset), otherwise it is
    /// admitted with `resume: false`.
    async fn admit(&self, session: &str, text: &str, delivery: Delivery, ring: bool) {
        let input = PromptInput { text: text.into(), delivery: Some(delivery), resume: (!ring).then_some(false), ..Default::default() };
        self.app.sessions.prompt(session, input).await.unwrap();
    }

    fn rung(&self, session: &str) -> bool {
        self.app.db.with(|c| doorbell::rung(c, session)).unwrap()
    }

    fn claimed(&self, session: &str) -> bool {
        self.app.db.with(|c| c.query_row("SELECT time_suspended IS NOT NULL FROM session_v2 WHERE id = ?", [session], |r| r.get(0))).unwrap()
    }

    fn inbox(&self, session: &str) -> usize {
        oc_core::inbox::list(&self.app.bus, session).unwrap().len()
    }

    fn drained(&self, session: &str) -> Vec<String> {
        self.turns.lock().iter().filter(|(s, _)| s == session).map(|(_, t)| t.clone()).collect()
    }

    fn users(&self, session: &str) -> Vec<String> {
        self.app
            .db
            .session_messages(session)
            .unwrap()
            .into_iter()
            .filter_map(|(_, m)| match m {
                Message::User { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    }

    async fn idle(&self, session: &str) {
        tokio::time::sleep(Duration::from_millis(30)).await;
        tokio::time::timeout(Duration::from_secs(30), self.app.coordinator().await_idle(session)).await.expect("session went idle");
    }

    async fn until(&self, what: &str, f: impl Fn() -> bool) {
        for _ in 0..1500 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_doorbell() {
    let root = std::env::temp_dir().join(format!("oc-doorbell-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    for (k, v) in [("XDG_DATA_HOME", "data"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache")] {
        unsafe { std::env::set_var(k, root.join(v)) };
    }
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", root.join("home"));
        std::env::set_var("OPENCODE_DISABLE_FILEWATCHER", "1");
    }

    let reply = Arc::new(Mutex::new(Reply::Text));
    let turns: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let (r, t) = (reply.clone(), turns.clone());
    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: axum::http::HeaderMap, body: axum::Json<Value>| {
            let (r, t) = (r.clone(), t.clone());
            async move {
                let raw = body.0.to_string();
                if raw.contains("You name conversations") {
                    return text("Title");
                }
                let session = headers.get("x-opencode-session-id").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
                let last = body.0["messages"]
                    .as_array()
                    .and_then(|m| m.iter().rev().find(|m| m["role"] == "user"))
                    .map(|m| m["content"].to_string())
                    .unwrap_or_default();
                t.lock().push((session, last));
                let reply = r.lock().clone();
                if let Reply::Gated(gate) = reply {
                    gate.notified().await;
                }
                text("done")
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    std::fs::write(
        project.join("opencode.json"),
        json!({
            "model": "mock/m1",
            "permissions": [{"action": "*", "resource": "*", "effect": "allow"}],
            "providers": {"mock": {
                "name": "Mock",
                "package": "@opencode/ai/providers/openai-compatible",
                "settings": {"baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "test"},
                "models": {"m1": {"name": "Mock One", "limit": {"context": 200000, "output": 32000}}}
            }}
        })
        .to_string(),
    )
    .unwrap();

    let global = oc_util::Global::acquire().unwrap();
    let db = oc_storage::Database::open(&global.database("latest"), &global.data).unwrap();
    let app = App::new(global, db, "2.6.7");
    let engine = Engine::new(app.clone(), &oc_core::services::default_services(&app));
    engine.install();
    let h = Harness { app, engine, project, reply, turns };

    // "drains admitted work and one coalesced wake, then settles idle": the claim takes the doorbell when the busy
    // period starts, work admitted during the drain rings it again, and the follow-up drain takes it.
    let s = h.session("Lifecycle").await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *h.reply.lock() = Reply::Gated(gate.clone());
    h.admit(&s, "first", Delivery::Steer, true).await;
    assert!(h.rung(&s));
    h.app.coordinator().poke(&s);
    h.until("the first drain", || !h.drained(&s).is_empty()).await;
    assert!(!h.rung(&s), "the start took the doorbell");
    assert!(h.claimed(&s));
    *h.reply.lock() = Reply::Text;
    h.admit(&s, "second", Delivery::Queue, true).await;
    assert!(h.rung(&s));
    gate.notify_one();
    h.idle(&s).await;
    assert_eq!(h.users(&s), ["first", "second"]);
    assert!(!h.rung(&s));
    assert!(!h.claimed(&s));
    assert!(h.app.coordinator().active().is_empty());

    // An admission with `resume: false` rings nothing, so a poke leaves it in the inbox.
    let s = h.session("Admit only").await;
    h.admit(&s, "parked", Delivery::Steer, false).await;
    assert!(!h.rung(&s));
    h.app.coordinator().poke(&s);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!h.app.coordinator().is_active(&s));
    assert_eq!(h.inbox(&s), 1);

    // "a user interrupt silences a ringing doorbell so it never revives": not even the restart sweep revives it.
    let s = h.session("Interrupt ringing").await;
    h.admit(&s, "owed", Delivery::Steer, false).await;
    h.app.db.with(|c| doorbell::ring(c, &s)).unwrap();
    assert!(!h.app.interrupt_execution(&s, Some(Reason::User), false));
    assert!(!h.rung(&s));
    h.app.coordinator().poke(&s);
    h.engine.resume_suspended().await.unwrap();
    h.idle(&s).await;
    assert!(h.drained(&s).is_empty());
    assert_eq!(h.inbox(&s), 1);

    // "restart pokes ringing sessions but leaves a reverted one quiet until the revert clears".
    let ringing = h.session("Restart ringing").await;
    let reverted = h.session("Restart reverted").await;
    for id in [&ringing, &reverted] {
        h.admit(id, "owed", Delivery::Steer, true).await;
    }
    h.app
        .db
        .with(|c| c.execute("UPDATE session_v2 SET revert = ? WHERE id = ?", rusqlite::params![json!({"messageID": "msg_reverted"}).to_string(), reverted]))
        .unwrap();
    h.engine.resume_suspended().await.unwrap();
    h.idle(&ringing).await;
    h.idle(&reverted).await;
    assert_eq!(h.users(&ringing), ["owed"]);
    assert!(h.drained(&reverted).is_empty());
    assert!(h.rung(&reverted), "a reverted session's doorbell is muted, not silenced");
    h.app.db.with(|c| c.execute("UPDATE session_v2 SET revert = NULL WHERE id = ?", [&reverted])).unwrap();
    h.app.coordinator().poke(&reverted);
    h.idle(&reverted).await;
    assert_eq!(h.users(&reverted), ["owed"]);

    // The restart moves `wake_on_restart` marks an older binary wrote into doorbells, and drains them.
    let marked = h.session("Marked by an older binary").await;
    h.admit(&marked, "owed", Delivery::Steer, false).await;
    h.app.db.with(|c| c.execute("UPDATE session_inbox SET wake_on_restart = 1 WHERE session_id = ?", [&marked])).unwrap();
    h.engine.resume_suspended().await.unwrap();
    h.idle(&marked).await;
    assert_eq!(h.users(&marked), ["owed"]);
    let marks: i64 = h.app.db.with(|c| c.query_row("SELECT count(*) FROM session_inbox WHERE wake_on_restart = 1", [], |r| r.get(0))).unwrap();
    assert_eq!(marks, 0);

    // A stale doorbell whose work is gone is silenced at restart instead of starting an empty turn.
    let stale = h.session("Stale doorbell").await;
    h.app.db.with(|c| doorbell::ring(c, &stale)).unwrap();
    h.engine.resume_suspended().await.unwrap();
    h.idle(&stale).await;
    assert!(h.drained(&stale).is_empty());
    assert!(!h.rung(&stale));

    // "resumes input after an interrupt with continue": the successor drains with `input`, so a queued prompt goes
    // too, behind the steer.
    let s = h.session("Continue").await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *h.reply.lock() = Reply::Gated(gate.clone());
    h.admit(&s, "long work", Delivery::Steer, true).await;
    h.app.coordinator().poke(&s);
    h.until("the first drain", || !h.drained(&s).is_empty()).await;
    *h.reply.lock() = Reply::Text;
    h.admit(&s, "queued", Delivery::Queue, true).await;
    h.admit(&s, "steer", Delivery::Steer, true).await;
    assert!(h.app.interrupt_execution(&s, Some(Reason::User), true));
    gate.notify_one();
    h.idle(&s).await;
    assert_eq!(h.users(&s), ["long work", "steer", "queued"]);
    assert_eq!(h.inbox(&s), 0);
    assert!(!h.rung(&s));

    // An interrupt with continue and only queued work left: the control boundary has nothing to drain, so the stop
    // silences the doorbell and the queued prompt waits.
    let s = h.session("Continue parked").await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *h.reply.lock() = Reply::Gated(gate.clone());
    h.admit(&s, "long work", Delivery::Steer, true).await;
    h.app.coordinator().poke(&s);
    h.until("the first drain", || !h.drained(&s).is_empty()).await;
    *h.reply.lock() = Reply::Text;
    h.admit(&s, "queued", Delivery::Queue, true).await;
    assert!(h.app.interrupt_execution(&s, Some(Reason::User), true));
    gate.notify_one();
    h.idle(&s).await;
    assert_eq!(h.users(&s), ["long work"]);
    assert_eq!(h.inbox(&s), 1);
    assert!(!h.rung(&s));

    let _ = std::fs::remove_dir_all(&root);
}
