//! tool-shell.test.ts (2.6.7) "ShellTool.notify persistent shells": a shell command taken over from a previous
//! server (`ShellTool.reattach`) reports with a normal `<background-result kind="shell">` notice that wakes its
//! session, whether that is a subagent that already reported (its report settling while its own work goes on), a
//! live subagent or a main session, and whether or not the shell is marked persistent. Against the in-process fake
//! daemon, as restart_daemon.rs.

#![cfg(unix)]

use std::sync::Arc;
use std::time::Duration;

use oc_core::app::App;
use oc_core::job::{StartInput, SubagentReportState};
use oc_core::runner::Engine;
use oc_core::session::CreateInput;
use oc_persistent_pty::testing::FakeDaemon;
use oc_persistent_pty::{BinaryFn, Options, PersistentPty};
use oc_schema::Message;
use oc_schema::types::LocationRef;
use oc_tools::host::{JobRecovery, ShellInvocation};
use oc_tools::shell::daemon::Placement;
use serde_json::{Value, json};

/// The synthetic messages of a session, admitted or still in its inbox: text and metadata.
fn synthetics(app: &App, session: &str) -> Vec<(String, Value)> {
    let mut out: Vec<(String, Value)> = app
        .db
        .session_messages(session)
        .unwrap()
        .into_iter()
        .filter_map(|(_, m)| match m {
            Message::Synthetic { text, metadata, .. } => Some((text, json!(metadata))),
            _ => None,
        })
        .collect();
    for (_, kind, payload, ..) in app.db.session_inbox(session).unwrap() {
        if kind == "synthetic" {
            out.push((payload["text"].as_str().unwrap_or_default().to_string(), payload["metadata"].clone()));
        }
    }
    out.into_iter().filter(|(text, _)| text.starts_with("<background-result kind=\"shell\" ")).collect()
}

async fn until(check: impl Fn() -> bool) {
    for _ in 0..1000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition never held");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reattached_shell_wakes_a_reported_subagent_a_live_one_and_a_main_session_with_a_normal_notice() {
    let root = std::env::temp_dir().join(format!("oc-restart-shell-notify-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let project = project.canonicalize().unwrap();
    for (k, v) in [("XDG_DATA_HOME", "data"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache")] {
        unsafe { std::env::set_var(k, root.join(v)) };
    }
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", root.join("home"));
        std::env::set_var("OPENCODE_DISABLE_FILEWATCHER", "1");
    }
    let global = oc_util::Global::acquire().unwrap();
    let db = oc_storage::Database::open(&global.database("latest"), &global.data).unwrap();
    let app = App::new(global.clone(), db, "2.6.7");
    // Every doorbell ring, kept even after a drain takes it.
    app.db
        .with(|c| {
            c.execute_batch(
                "CREATE TABLE test_rang (session TEXT NOT NULL);
                 CREATE TRIGGER test_rang AFTER UPDATE OF doorbell ON session_v2 WHEN NEW.doorbell = 1
                 BEGIN INSERT INTO test_rang (session) VALUES (NEW.id); END;",
            )
        })
        .unwrap();
    let rang = |session: &str| -> bool {
        app.db
            .with(|c| c.query_row("SELECT COUNT(*) FROM test_rang WHERE session = ?", [session], |r| r.get::<_, i64>(0)))
            .unwrap()
            > 0
    };
    let fake = FakeDaemon::start(root.join("pty/inherited")).await;
    let no_spawn: BinaryFn = Arc::new(|| Box::pin(async { Err("spawning disabled in tests".to_string()) }));
    let pty = |handoff| {
        PersistentPty::new(&global, Options { root: Some(root.join("pty")), handoff, binary: Some(no_spawn.clone()), ..Default::default() })
    };

    let directory = project.display().to_string();
    let location = || Some(LocationRef { directory: directory.clone(), workspace_id: None });
    let create = |parent: Option<String>, title: &str| {
        app.sessions.create(CreateInput { parent_id: parent, location: location(), title: Some(title.into()), ..Default::default() })
    };
    let parent = create(None, "notify-parent").await.unwrap();
    let reported = create(Some(parent.id.clone()), "reported-child").await.unwrap();
    let live = create(Some(parent.id.clone()), "notify-live-child").await.unwrap();
    let main = create(None, "notify-main").await.unwrap();

    // Two subagent jobs of this server, still at work; one has already reported.
    let (gate_tx, gate_rx) = tokio::sync::watch::channel(false);
    let subagent = |child: &str, description: &str| {
        let mut gate = gate_rx.clone();
        app.jobs.start_input(StartInput {
            id: child.to_string(),
            kind: "subagent".into(),
            title: Some(description.into()),
            metadata_session: None,
            recovery: Some(JobRecovery::Subagent {
                parent_session_id: parent.id.clone(),
                child_session_id: child.to_string(),
                agent: "explore".into(),
                description: description.into(),
                outstanding: None,
                after_seq: None,
            }),
            notification_id: None,
            background: true,
            run: Box::pin(async move {
                let _ = gate.wait_for(|open| *open).await;
                Ok(String::new())
            }),
        })
    };
    let reported_job = subagent(&reported.id, "reported child");
    let live_job = subagent(&live.id, "live child");
    tokio::task::yield_now().await;
    assert!(matches!(app.jobs.prepare_subagent_report(&reported_job.id, None), SubagentReportState::Background { .. }));

    // The previous server: one shell per session, each a background job still running in the daemon. All but one are
    // marked persistent.
    let previous = oc_tools::shell::service::ShellService::new(app.global.data.clone(), None);
    previous.attach_daemon(pty(Some(fake.handoff())).await);
    let cases = [(&reported.id, "serve", true), (&reported.id, "watch", false), (&live.id, "serve", true), (&main.id, "serve", true)];
    let mut shells = Vec::new();
    for (index, (session, command, persistent)) in cases.iter().enumerate() {
        let invocation = ShellInvocation { command: command.to_string(), cwd: directory.clone(), timeout: 0, shell: "/bin/sh".into(), env: Default::default() };
        let placement = Placement { project_id: parent.project_id.clone(), directory: directory.clone(), workspace_id: None, tool_call: None, waited: false };
        let mut metadata = json!({"sessionID": session}).as_object().cloned().unwrap();
        if *persistent {
            metadata.insert("persistent".into(), json!(true));
        }
        let info = previous.create(&invocation, metadata, &placement).await.unwrap();
        let mut recovery = json!({"kind": "shell", "sessionID": session, "shellID": info.id, "command": command});
        if *persistent {
            recovery["persistent"] = json!(true);
        }
        app.db
            .with(|c| {
                c.execute(
                    "INSERT INTO job (notification_id, id, session_id, child_session_id, kind, title, status, output, error, recovery, time_created, time_updated) VALUES (?, ?, ?, NULL, 'shell', ?, 'running', NULL, NULL, ?, 1, 1)",
                    rusqlite::params![format!("msg_shellnotice{index}"), info.id, session, command, recovery.to_string()],
                )
            })
            .unwrap();
        shells.push(info);
    }
    drop(previous);

    // The next server adopts the daemon and recovers; then every command ends.
    let engine = Engine::new(app.clone(), &oc_core::services::default_services(&app));
    engine.install();
    engine.shell.attach_daemon(pty(Some(fake.handoff())).await);
    engine.resume_suspended().await.unwrap();
    for pid in 1..=shells.len() as u64 {
        fake.output(pid, "done\n");
        fake.exit(pid, Some(0), None);
    }

    // The reported subagent: a normal notice per shell, without the persistent marker, that wakes it.
    until(|| synthetics(&app, &reported.id).len() == 2).await;
    let notices = synthetics(&app, &reported.id);
    // The two commands end together, so their notices may come in either order.
    for info in &shells[..2] {
        let (text, metadata) = notices.iter().find(|(_, metadata)| metadata["shellID"] == json!(info.id)).unwrap();
        assert_eq!(
            text,
            &format!("<background-result kind=\"shell\" id=\"{}\" state=\"completed\" command=\"{}\">\ndone\n\n</background-result>", info.id, info.command)
        );
        assert_eq!((metadata["source"].clone(), metadata["state"].clone(), metadata["shellID"].clone()), (json!("shell"), json!("completed"), json!(info.id)));
        assert!(metadata.get("persistent").is_none(), "{metadata}");
    }
    assert!(rang(&reported.id));
    // A live subagent and a main session hear the same way.
    for (session, info) in [(&live.id, &shells[2]), (&main.id, &shells[3])] {
        until(|| synthetics(&app, session).len() == 1).await;
        let (text, _) = &synthetics(&app, session)[0];
        assert!(text.contains(&format!("id=\"{}\" state=\"completed\" command=\"serve\"", info.id)), "{text}");
        assert!(rang(session));
    }
    // Each shell's background row is done.
    until(|| {
        let pending = app.jobs.pending_background();
        shells.iter().all(|info| pending.iter().all(|row| row["id"] != json!(info.id)))
    })
    .await;

    gate_tx.send(true).unwrap();
    let _ = (reported_job, live_job);
    std::fs::remove_dir_all(&root).ok();
}
