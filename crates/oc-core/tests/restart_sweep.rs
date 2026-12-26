//! The restart sweep on the durable doorbell (2.6.7, #67630, `session/execution/restart.ts`): Phase 1's
//! `abandonSubtrees`, cancelled children abandoned for good, reports for abandoned parents delivered quietly, and
//! Phase 4's pokes only after a sweep that completes (`session-execution.test.ts` "leaves an admitted report's
//! doorbell untouched when the restart sweep fails afterward", `subagent-join-restart.test.ts` "abandons a cancelled
//! suspended child on restart"), against an OpenAI-compatible mock provider. One test function: the scenarios share
//! one engine (the XDG environment is process-wide), each on its own sessions.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use axum::{body::Body, response::Response, routing::post, Router};
use oc_core::{app::App, doorbell, runner::Engine, session::{CreateInput, PromptInput, Sessions}};
use oc_schema::event::Delivery;
use oc_schema::types::LocationRef;
use oc_schema::Message;
use oc_tools::host::JobRecovery;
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

/// What the mock does with a turn's request.
#[derive(Clone)]
enum Reply {
    Text,
    /// Fail the next request with a 400, then answer.
    FailOnce,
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

impl Harness {
    async fn child(&self, title: &str, parent: &str) -> String {
        let input = CreateInput { parent_id: Some(parent.into()), title: Some(title.into()), agent: Some("general".into()), ..Default::default() };
        self.app.sessions.create(input).await.unwrap().id
    }

    fn set(&self, session: &str, sql: &str) {
        self.app.db.with(|c| c.execute(&format!("UPDATE session_v2 SET {sql} WHERE id = ?"), [session])).unwrap();
    }

    fn attempts(&self, session: &str) -> i64 {
        self.app.db.with(|c| c.query_row("SELECT resume_attempts FROM session_v2 WHERE id = ?", [session], |r| r.get(0))).unwrap()
    }

    fn job_rows(&self, session: &str) -> Vec<(String, String)> {
        self.app
            .db
            .with(|c| {
                let mut s = c.prepare("SELECT notification_id, status FROM job WHERE session_id = ?1 OR child_session_id = ?1")?;
                let r = s.query_map([session], |r| Ok((r.get(0)?, r.get(1)?)))?.collect();
                r
            })
            .unwrap()
    }

    fn insert_row(&self, nid: &str, owner: &str, child: Option<&str>, recovery: &Value, status: &str, output: Option<&str>) {
        self.app
            .db
            .with(|c| {
                c.execute(
                    "INSERT INTO job (notification_id, id, session_id, child_session_id, kind, title, status, output, error, recovery, time_created, time_updated) \
                     VALUES (?1, ?2, ?3, ?4, ?5, 'Job', ?6, ?7, NULL, ?8, 1, 1)",
                    rusqlite::params![nid, child.unwrap_or(nid), owner, child, recovery["kind"].as_str().unwrap(), status, output, recovery.to_string()],
                )
            })
            .unwrap();
    }

    fn subagent_row(&self, nid: &str, parent: &str, child: &str, status: &str, output: Option<&str>) {
        let recovery = JobRecovery::Subagent {
            parent_session_id: parent.into(),
            child_session_id: child.into(),
            agent: "general".into(),
            description: "Inspect".into(),
            outstanding: None,
            after_seq: None,
        };
        self.insert_row(nid, parent, Some(child), &serde_json::to_value(recovery).unwrap(), status, output);
    }

    fn synthetic(&self, session: &str) -> Vec<String> {
        self.app
            .db
            .session_messages(session)
            .unwrap()
            .into_iter()
            .filter_map(|(_, m)| match m {
                Message::Synthetic { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    }

    fn inbox_texts(&self, session: &str) -> Vec<String> {
        oc_core::inbox::list(&self.app.bus, session).unwrap().into_iter().map(|item| serde_json::to_value(item).unwrap().to_string()).collect()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_sweep() {
    let root_dir = std::env::temp_dir().join(format!("oc-restart-sweep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root_dir);
    let project = root_dir.join("project");
    std::fs::create_dir_all(&project).unwrap();
    for (k, v) in [("XDG_DATA_HOME", "data"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache")] {
        unsafe { std::env::set_var(k, root_dir.join(v)) };
    }
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", root_dir.join("home"));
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
                match reply {
                    Reply::FailOnce => {
                        *r.lock() = Reply::Text;
                        let body = json!({"error": {"message": "bad request", "type": "invalid_request_error"}}).to_string();
                        return Response::builder().status(400).header("content-type", "application/json").body(Body::from(body)).unwrap();
                    }
                    Reply::Text => {}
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

    // `abandonSubtrees` as upstream's SQL: a subtree under a deleted parent loses its claims, resume accounting and
    // doorbells, and the running job rows it owns or is, while a kept session's subtree is left alone and a session
    // with nothing to clear doesn't count.
    let gone = h.session("Deleted root").await;
    let orphan = h.child("Orphan", &gone).await;
    let grandchild = h.child("Orphan's child", &orphan).await;
    let kept = h.child("Kept orphan", &gone).await;
    let quiet = h.child("Finished orphan", &gone).await;
    h.set(&orphan, "time_suspended = 1, resume_attempts = 3, doorbell = 1");
    h.set(&grandchild, "doorbell = 1");
    h.set(&kept, "doorbell = 1");
    let shell = json!({"kind": "shell", "sessionID": grandchild, "shellID": "sh_gone", "command": "sleep 9"});
    h.insert_row("msg_orphan_shell", &grandchild, None, &shell, "running", None);
    h.subagent_row("msg_orphan_report", &orphan, &grandchild, "completed", Some("settled"));
    h.app.db.with(|c| c.execute("DELETE FROM session_v2 WHERE id = ?", [&gone])).unwrap();
    let keep: HashSet<String> = [kept.clone()].into();
    let mut abandoned = h.app.db.transaction(|c| Ok(Sessions::abandon_subtrees(c, None, &keep)?)).unwrap();
    abandoned.sort();
    let mut expected = vec![orphan.clone(), grandchild.clone()];
    expected.sort();
    assert_eq!(abandoned, expected);
    assert!(!h.claimed(&orphan) && h.attempts(&orphan) == 0 && !h.rung(&orphan));
    assert!(!h.rung(&grandchild));
    assert!(h.rung(&kept), "a kept session's subtree is left alone");
    assert!(!abandoned.contains(&quiet));
    // The settled report stays for the caller to deliver; the running row is gone.
    assert_eq!(h.job_rows(&grandchild), [("msg_orphan_report".to_string(), "completed".to_string())]);
    h.set(&kept, "doorbell = 0");

    // The restart sweep delivers that report to its abandoned parent quietly: admitted, without ringing or draining it.
    h.engine.resume_suspended().await.unwrap();
    h.idle(&orphan).await;
    assert!(h.job_rows(&orphan).is_empty());
    let inbox = h.inbox_texts(&orphan);
    assert_eq!(inbox.len(), 1);
    assert!(inbox[0].contains("settled"), "{inbox:?}");
    assert!(!h.rung(&orphan));
    assert!(h.drained(&orphan).is_empty());

    // Phase 1b: a ringing `agent()` child whose run no boot resumed is abandoned with its doorbell; its work stays in
    // the inbox, unrun.
    let p = h.session("Agent parent").await;
    let agent = h.child("Dead agent() child", &p).await;
    let marker = json!({"codemodeAgent": {"childID": agent, "structured": false, "kind": "agent", "runID": "cm_gone"}});
    h.app.db.with(|c| c.execute("UPDATE session_v2 SET metadata = ? WHERE id = ?", rusqlite::params![marker.to_string(), agent])).unwrap();
    h.admit(&agent, "wake child", Delivery::Steer, true).await;
    assert!(h.rung(&agent));
    h.engine.resume_suspended().await.unwrap();
    h.idle(&agent).await;
    assert!(!h.rung(&agent));
    assert!(h.drained(&agent).is_empty());
    assert_eq!(h.inbox(&agent), 1);

    // A settled report owed to a dead worker reaches its inbox quietly instead of being dropped, and the worker is
    // marked closed.
    let p = h.session("Worker parent").await;
    let worker = h.child("Dead worker", &p).await;
    let marker = json!({"codemodeAgent": {"childID": worker, "structured": false, "kind": "worker"}});
    h.app.db.with(|c| c.execute("UPDATE session_v2 SET metadata = ? WHERE id = ?", rusqlite::params![marker.to_string(), worker])).unwrap();
    let helper = h.child("Worker's child", &worker).await;
    h.subagent_row("msg_worker_report", &worker, &helper, "completed", Some("worker report"));
    h.engine.resume_suspended().await.unwrap();
    h.idle(&worker).await;
    assert!(h.job_rows(&worker).is_empty());
    let inbox = h.inbox_texts(&worker);
    assert_eq!(inbox.len(), 1);
    assert!(inbox[0].contains("worker report"), "{inbox:?}");
    assert!(!h.rung(&worker));
    assert!(h.drained(&worker).is_empty());
    let closed = h.app.sessions.get(&worker).unwrap().metadata.unwrap()["codemodeAgent"]["closed"].clone();
    assert_eq!(closed, json!(true));

    // subagent-join-restart.test.ts "abandons a cancelled suspended child on restart": the cancel was persisted but
    // the child kept its claim (and its doorbell). It stops for good, unresumed, and its parent gets the cancelled
    // report.
    let p = h.session("Cancel parent").await;
    let cancelled = h.child("Cancelled child", &p).await;
    h.admit(&cancelled, "never run", Delivery::Steer, true).await;
    h.set(&cancelled, "time_suspended = 1");
    h.subagent_row("msg_cancelled_row", &p, &cancelled, "cancelled", None);
    assert_eq!(h.engine.resume_suspended().await.unwrap(), 0);
    h.until("the cancelled report", || h.synthetic(&p).iter().any(|t| t.contains("Subagent cancelled"))).await;
    h.idle(&p).await;
    h.idle(&cancelled).await;
    assert!(h.drained(&cancelled).is_empty());
    assert!(!h.claimed(&cancelled));
    assert!(!h.rung(&cancelled));
    assert!(h.job_rows(&cancelled).is_empty());
    assert!(h.synthetic(&cancelled).is_empty(), "no restart notice: it was never resumed");

    // session-execution.test.ts "leaves an admitted report's doorbell untouched when the restart sweep fails
    // afterward": the recovered report is admitted (ringing its parent's doorbell) before the unrelated root's
    // restart notice fails to project. The failed sweep pokes nobody; the next boot drains the parent.
    let parent = h.session("Report parent").await;
    let child = h.child("Reported child", &parent).await;
    let root = h.session("Failing root").await;
    h.admit(&root, "interrupted work", Delivery::Steer, false).await;
    oc_core::inbox::promote(&h.app.bus, &h.app.sessions.locks, &root, oc_core::inbox::Scope::Input).await.unwrap();
    h.set(&root, "time_suspended = 1");
    h.subagent_row("msg_failed_sweep_row", &parent, &child, "completed", Some("Recovered result"));
    h.app
        .db
        .with(|c| {
            c.execute(
                &format!(
                    "CREATE TRIGGER fail_restart_notice BEFORE INSERT ON session_message WHEN NEW.session_id = '{root}' \
                     BEGIN SELECT RAISE(ABORT, 'failed to project restart notice'); END"
                ),
                [],
            )
        })
        .unwrap();
    let failed = h.engine.resume_suspended().await;
    assert!(failed.is_err(), "the sweep failed");
    assert!(h.job_rows(&parent).is_empty(), "the report was admitted and its row acknowledged");
    tokio::time::sleep(Duration::from_millis(200)).await;
    h.idle(&parent).await;
    assert!(h.drained(&parent).is_empty());
    assert!(h.rung(&parent), "the failed sweep left the doorbell for the next boot");
    assert_eq!(h.inbox(&parent), 1);
    h.app.db.with(|c| c.execute("DROP TRIGGER fail_restart_notice", [])).unwrap();
    h.engine.resume_suspended().await.unwrap();
    h.until("the parent's drain", || !h.drained(&parent).is_empty()).await;
    h.idle(&parent).await;
    h.idle(&root).await;
    assert!(!h.rung(&parent));
    assert_eq!(h.inbox(&parent), 0);
    assert!(!h.claimed(&root));

    // session-execution.test.ts "a failed drain with remaining work re-arms the doorbell": the drain promotes the steer
    // and fails, leaving a queued prompt that rang nothing; the failed drain rings for it, so a successor drains it.
    let s = h.session("Failed drain").await;
    h.admit(&s, "first", Delivery::Steer, true).await;
    h.admit(&s, "second", Delivery::Queue, false).await;
    *h.reply.lock() = Reply::FailOnce;
    h.app.coordinator().poke(&s);
    h.until("the successor drain", || h.drained(&s).len() >= 2).await;
    h.idle(&s).await;
    assert_eq!(h.users(&s), ["first", "second"]);
    assert_eq!(h.drained(&s).len(), 2, "one failed request, then the successor's");
    let failed = h.app.db.session_messages(&s).unwrap().into_iter().any(|(_, m)| matches!(m, Message::Assistant(a) if a.error.is_some()));
    assert!(failed, "the first drain failed");
    assert_eq!(h.inbox(&s), 0);
    assert!(!h.rung(&s));
    assert!(!h.claimed(&s));

    let _ = std::fs::remove_dir_all(&root_dir);
}
