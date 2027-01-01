//! `opencode.tool.cross-session` (`tool/plugin/cross-session.ts`, 2.6.4): `opencode.session.create` and
//! `opencode.session.prompt` (tool-cross-session.test.ts), and `Session.FolderNotFoundError` for a child of a session
//! whose folder is gone (session-create.test.ts, #70244).

use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use oc_core::app::App;
use oc_core::session::{CreateInput, SessionError};
use oc_schema::types::LocationRef;
use oc_storage::Database;
use oc_tools::host::{PermissionError, PermissionRequest, ToolHost};
use oc_tools::tool::{Tool, ToolConfig};
use oc_tools::ToolContext;
use serde_json::{json, Value};

/// Allows every permission but the actions in `denied`, and keeps what was asked.
#[derive(Default)]
struct Asked {
    requests: Mutex<Vec<PermissionRequest>>,
    denied: Mutex<Vec<&'static str>>,
}

impl Asked {
    /// What was asked since the last call: action, resources, save patterns and metadata.
    fn take(&self) -> Vec<Value> {
        std::mem::take(&mut *self.requests.lock().unwrap())
            .into_iter()
            .map(|r| json!({ "action": r.action, "resources": r.resources, "save": r.save, "metadata": r.metadata }))
            .collect()
    }
}

#[async_trait]
impl ToolHost for Asked {
    async fn ask_permission(&self, request: PermissionRequest) -> Result<(), PermissionError> {
        let denied = self.denied.lock().unwrap().contains(&request.action.as_str());
        self.requests.lock().unwrap().push(request);
        if denied { Err(PermissionError::Declined) } else { Ok(()) }
    }

    async fn worktree_list(&self, _project_id: &str) -> Result<Value, String> {
        Ok(json!([]))
    }
}

fn context(dir: &Path, session: &str, depth: Option<u64>, host: &Arc<Asked>) -> ToolContext {
    ToolContext {
        codemode: true,
        parent_call_id: None,
        calls: None,
        session_id: session.into(),
        message_id: "msg_cross".into(),
        call_id: "call_cross".into(),
        agent: "build".into(),
        directory: dir.to_path_buf(),
        worktree: dir.to_path_buf(),
        project_id: "prj".into(),
        workspace_id: None,
        global: Arc::new(oc_util::Global::resolve()),
        cancel: tokio_util::sync::CancellationToken::new(),
        stop: Default::default(),
        progress: Arc::new(|_| {}),
        config: Arc::new(ToolConfig { subagent_depth: depth, ..Default::default() }),
        host: host.clone(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cross_session_tools() {
    let root = tempfile::tempdir().unwrap();
    for (k, v) in [("XDG_DATA_HOME", "data"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache")] {
        // SAFETY: the only test in this binary.
        unsafe { std::env::set_var(k, root.path().join(v)) };
    }
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", root.path().join("home"));
    }
    let dir = root.path().join("project");
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let global = oc_util::Global::acquire().unwrap();
    let db = Database::open(&global.database("latest"), &global.data).unwrap();
    let app = App::new(global, db, "2.6.4");
    let tools = oc_core::cross_session::tools(&app);
    let (create, prompt) = (tools[0].clone(), tools[1].clone());
    assert!(create.options().pinned && create.options().codemode);
    assert!(!prompt.options().pinned && prompt.options().codemode);

    let host = Arc::new(Asked::default());
    let session = |parent: Option<&str>| {
        let app = app.clone();
        let location = parent.is_none().then(|| LocationRef { directory: dir.display().to_string(), workspace_id: None });
        let parent_id = parent.map(str::to_string);
        async move { app.sessions.create(CreateInput { parent_id, location, ..Default::default() }).await.unwrap().id }
    };
    let run = |tool: &Arc<dyn Tool>, caller: &str, input: Value, depth: Option<u64>| {
        let tool = tool.clone();
        let ctx = context(&dir, caller, depth, &host);
        async move { tool.execute(input, ctx).await.map(|r| r.output.unwrap()).map_err(|e| e.model_message()) }
    };
    let origin = |session: &str| -> Vec<Value> {
        oc_core::inbox::list(&app.bus, session).unwrap().into_iter().map(|row| row.payload["metadata"]["sessionOrigin"].clone()).collect()
    };

    // "create delivers its prompt with the calling session as the origin"
    let caller = session(None).await;
    let created = run(&create, &caller, json!({ "prompt": "hi" }), None).await.unwrap();
    assert_eq!(created["directory"], json!(dir.display().to_string()));
    let new = created["sessionID"].as_str().unwrap().to_string();
    assert_eq!(origin(&new), [json!({ "sessionID": caller })]);
    assert_eq!(app.sessions.get(&new).unwrap().agent.as_deref(), Some("build"));
    // 2.7.0 (#77044): creating a session is asked, for its directory, with what the call gave and `*` to save.
    let here = dir.display().to_string();
    let ask = |action: &str, resource: &str, input: Value| json!({ "action": action, "resources": [resource], "save": ["*"], "metadata": { "input": input } });
    assert_eq!(host.take(), [ask("opencode_session_create", &here, json!({ "directory": here, "prompt": "hi" }))]);
    let full = json!({ "directory": ".", "title": "side", "agent": "build", "model": { "providerID": "none", "id": "none" }, "prompt": "go" });
    let _ = run(&create, &caller, full, None).await;
    let asked = host.take();
    assert_eq!(asked.len(), 1);
    assert_eq!(
        serde_json::to_string(&asked[0]["metadata"]["input"]).unwrap(),
        serde_json::to_string(&json!({ "directory": here, "title": "side", "agent": "build", "model": { "providerID": "none", "id": "none" }, "prompt": "go" })).unwrap()
    );
    // A directory that doesn't exist is refused, after the ask.
    let missing = run(&create, &caller, json!({ "directory": "nowhere" }), None).await.unwrap_err();
    let nowhere = dir.join("nowhere").display().to_string();
    assert_eq!(missing, format!("Directory does not exist: {nowhere}"));
    assert_eq!(host.take(), [ask("opencode_session_create", &nowhere, json!({ "directory": nowhere }))]);
    // 2.7.0 (#77050): a directory outside the project asks `external_directory` first; a refusal of either stops it.
    let outside = root.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    // The folder as the session will name it (a temporary folder is often behind a link).
    #[cfg(unix)]
    let outside = outside.canonicalize().unwrap();
    let outside = outside.display().to_string();
    let made = run(&create, &caller, json!({ "directory": outside }), None).await.unwrap();
    let asked = host.take();
    assert_eq!(asked.iter().map(|r| r["action"].as_str().unwrap()).collect::<Vec<_>>(), ["external_directory", "opencode_session_create"]);
    // The request names the directory the session gets.
    let directory = made["directory"].as_str().unwrap();
    assert_eq!(asked[1], ask("opencode_session_create", directory, json!({ "directory": directory })));
    if cfg!(unix) {
        assert_eq!(directory, outside);
    }
    for (denied, asks) in [("external_directory", 1), ("opencode_session_create", 2)] {
        *host.denied.lock().unwrap() = vec![denied];
        let refused = run(&create, &caller, json!({ "directory": outside }), None).await.unwrap_err();
        assert_eq!(refused, "The user declined this tool call", "{denied}");
        assert_eq!(host.take().len(), asks, "{denied}");
    }
    host.denied.lock().unwrap().clear();

    // "create refuses an agent that can't run a session"
    let refused = run(&create, &caller, json!({ "agent": "compaction" }), None).await.unwrap_err();
    assert!(refused.contains("Agent compaction can't run a session."), "{refused}");
    let refused = run(&create, &caller, json!({ "agent": "explore" }), None).await.unwrap_err();
    assert!(refused.contains("Agent explore can't run a session."), "{refused}");

    // "prompt delivers to the caller itself and to a subagent"
    let caller = session(None).await;
    let subagent = session(Some(&caller)).await;
    let to = |target: &str| json!({ "sessionID": target, "text": "hi" });
    host.take();
    assert_eq!(run(&prompt, &caller, to(&caller), None).await, Ok(json!({ "delivered": true })));
    assert_eq!(origin(&caller), [json!({ "sessionID": caller })]);
    // 2.7.0 (#77044): prompting a session is asked, for that session.
    assert_eq!(host.take(), [ask("opencode_session_prompt", &caller, json!({ "sessionID": caller, "text": "hi" }))]);
    *host.denied.lock().unwrap() = vec!["opencode_session_prompt"];
    assert_eq!(run(&prompt, &caller, to(&subagent), None).await, Err("The user declined this tool call".to_string()));
    assert!(oc_core::inbox::list(&app.bus, &subagent).unwrap().is_empty());
    host.denied.lock().unwrap().clear();
    host.take();
    assert_eq!(run(&prompt, &caller, to(&subagent), None).await, Ok(json!({ "delivered": true })));
    // `queue` waits for the session's current work.
    run(&prompt, &caller, json!({ "sessionID": subagent, "text": "later", "queue": true }), None).await.unwrap();
    let deliveries: Vec<_> = oc_core::inbox::list(&app.bus, &subagent).unwrap().into_iter().map(|row| row.delivery).collect();
    assert_eq!(deliveries, [oc_schema::event::Delivery::Steer, oc_schema::event::Delivery::Queue]);
    host.take();
    let unknown = run(&prompt, &caller, to("ses_missing"), None).await.unwrap_err();
    assert_eq!(unknown, "Unable to prompt session ses_missing");
    // A session that isn't there fails before anything is asked.
    assert!(host.take().is_empty());

    // "prompt from a subagent reaches its parent and another top-level session"
    let parent = session(None).await;
    let other = session(None).await;
    let subagent = session(Some(&parent)).await;
    assert_eq!(run(&prompt, &subagent, to(&parent), None).await, Ok(json!({ "delivered": true })));
    assert_eq!(run(&prompt, &subagent, to(&other), None).await, Ok(json!({ "delivered": true })));

    // "refuses a subagent caller at the subagent depth limit"
    let subagent = session(Some(&session(None).await)).await;
    let nested = session(Some(&subagent)).await;
    assert_eq!(run(&create, &subagent, json!({}), Some(2)).await.unwrap()["directory"], json!(dir.display().to_string()));
    let limit = |n: u64| format!("Subagent depth limit reached ({n}), so this session can't reach other sessions. Put the result in your final response instead.");
    assert_eq!(run(&create, &nested, json!({}), Some(2)).await, Err(limit(2)));
    assert_eq!(run(&create, &nested, json!({}), None).await, Err(limit(2)));
    assert_eq!(run(&create, &subagent, json!({}), Some(1)).await, Err(limit(1)));
    assert_eq!(run(&prompt, &subagent, to(&caller), Some(1)).await, Err(limit(1)));

    // session-create.test.ts "inherits location from an existing parent, and refuses once its folder is gone"
    let gone = root.path().join("worktree");
    std::fs::create_dir_all(&gone).unwrap();
    let gone = gone.canonicalize().unwrap();
    let parent = app
        .sessions
        .create(CreateInput { location: Some(LocationRef { directory: gone.display().to_string(), workspace_id: None }), ..Default::default() })
        .await
        .unwrap();
    let child = session(Some(&parent.id)).await;
    assert_eq!(app.sessions.get(&child).unwrap().location, parent.location);
    std::fs::remove_dir_all(&gone).unwrap();
    let error = app.sessions.create(CreateInput { parent_id: Some(parent.id.clone()), ..Default::default() }).await.unwrap_err();
    assert!(matches!(&error, SessionError::FolderNotFound(d) if *d == parent.location.directory), "{error:?}");
    assert_eq!(
        error.to_string(),
        format!(
            "Session folder {} no longer exists. Move this session to an existing folder with session.move or recreate it, then retry.",
            parent.location.directory
        )
    );
}
