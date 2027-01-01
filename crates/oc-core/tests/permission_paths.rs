//! 2.7.0 (#75588), end to end: rules and managed policy statements in a project's config that name absolute paths
//! decide requests for the relative resources the file tools ask with, resolved against the session's location (or
//! the directory a request carries).

use oc_core::app::App;
use oc_core::permission::{AssertInput, AssertOptions, Reply};
use oc_core::runner::Engine;
use oc_core::session::CreateInput;
use oc_schema::types::{Effect, LocationRef};
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absolute_rules_and_policies_decide_relative_file_resources() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(project.join("sub")).unwrap();
    // The folder as the session will name it (a temporary folder is often behind a link).
    #[cfg(unix)]
    let project = project.canonicalize().unwrap();
    for (k, v) in [("XDG_DATA_HOME", "data"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache")] {
        // SAFETY: the only test in this binary.
        unsafe { std::env::set_var(k, root.path().join(v)) };
    }
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", root.path().join("home"));
    }
    let global = oc_util::Global::acquire().unwrap();
    let db = oc_storage::Database::open(&global.database("latest"), &global.data).unwrap();
    let app = App::new(global, db, "2.7.0");
    let engine = Engine::new(app.clone(), &oc_core::services::default_services(&app));
    let session = app
        .sessions
        .create(CreateInput { location: Some(LocationRef { directory: project.display().to_string(), workspace_id: None }), ..Default::default() })
        .await
        .unwrap();
    // The rules name the folder as the session does, written with `/` whatever the platform, as file resources are.
    let directory = session.location.directory.clone();
    let base = directory.replace('\\', "/");
    let config = json!({
        "permission": {
            "*": "allow",
            "read": { "*": "allow", format!("{base}/secret.txt"): "deny", format!("{base}/private/*"): "deny" },
            "edit": { "*": "allow", format!("{base}/ask.txt"): "ask" },
        },
        "policies": [
            { "action": "tool.use", "resource": format!("edit:{base}/locked/*"), "effect": "deny" },
            { "action": "experimental.tool.auto", "resource": format!("edit:{base}/auto.txt"), "effect": "deny" },
        ],
    });
    std::fs::write(project.join("opencode.json"), serde_json::to_string_pretty(&config).unwrap()).unwrap();
    // The location's agents carry its config's permission rules.
    engine.use_location_agents(&directory).await.unwrap();

    let input = |action: &str, resource: &str, options: AssertOptions| AssertInput {
        id: None,
        session_id: session.id.clone(),
        action: action.into(),
        resources: vec![resource.into()],
        save: Some(vec!["*".into()]),
        metadata: None,
        source: None,
        agent: Some("build".into()),
        options,
    };
    let ask = |action: &'static str, resource: &'static str| {
        let (permissions, input) = (app.permissions.clone(), input(action, resource, AssertOptions::default()));
        async move { permissions.ask(input).await.unwrap() }
    };
    for (action, resource, expected) in [
        ("read", "secret.txt", Effect::Deny),
        ("read", "sub/../secret.txt", Effect::Deny),
        ("read", "private/key.pem", Effect::Deny),
        ("read", "sub/secret.txt", Effect::Allow),
        ("read", "plain.txt", Effect::Allow),
        ("edit", "locked/a.txt", Effect::Deny),
        ("edit", "plain.txt", Effect::Allow),
        // Only file resources are paths: a shell command of the same text is not.
        ("shell", "secret.txt", Effect::Allow),
    ] {
        assert_eq!(ask(action, resource).await.1, expected, "{action} {resource}");
    }

    // What asks is asked for by the resource the tool gave.
    let (id, effect) = ask("edit", "ask.txt").await;
    assert_eq!(effect, Effect::Ask);
    let pending = app.permissions.get(&id).unwrap();
    assert_eq!((pending.resources.clone(), pending.save.clone()), (vec!["ask.txt".to_string()], Some(vec!["*".to_string()])));
    app.permissions.reply(&id, Reply::Once, None).await.unwrap();
    let (id, effect) = ask("edit", "auto.txt").await;
    assert_eq!(effect, Effect::Ask);
    let pending = app.permissions.get(&id).unwrap();
    assert_eq!((pending.resources.clone(), pending.save.clone()), (vec!["auto.txt".to_string()], None));
    assert_eq!(pending.metadata.as_ref().and_then(|m| m.get("required")), Some(&json!(true)));
    app.permissions.reply(&id, Reply::Once, None).await.unwrap();

    // A request's own directory (a session's working directory, a plugin's location) is what its resources are
    // relative to.
    let sub = AssertOptions { aliases: None, directory: Some(std::path::Path::new(&directory).join("sub").display().to_string()) };
    assert_eq!(app.permissions.ask(input("read", "../secret.txt", sub.clone())).await.unwrap().1, Effect::Deny);
    assert_eq!(app.permissions.ask(input("read", "secret.txt", sub)).await.unwrap().1, Effect::Allow);
    // Exact aliases from a tool that resolved its target replace the resolution; none means "as written".
    assert_eq!(app.permissions.ask(input("read", "secret.txt", AssertOptions::verbatim())).await.unwrap().1, Effect::Allow);
    let exact = AssertOptions { aliases: Some([("notes.txt".to_string(), vec![format!("{base}/secret.txt")])].into()), directory: None };
    assert_eq!(app.permissions.ask(input("read", "notes.txt", exact)).await.unwrap().1, Effect::Deny);

    // A session is asked for by the config of its own project, whatever other project was worked in last.
    let other = root.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    #[cfg(unix)]
    let other = other.canonicalize().unwrap();
    std::fs::write(other.join("opencode.json"), json!({ "permission": { "*": "allow", "deploy": "deny" } }).to_string()).unwrap();
    let second = app
        .sessions
        .create(CreateInput { location: Some(LocationRef { directory: other.display().to_string(), workspace_id: None }), ..Default::default() })
        .await
        .unwrap();
    engine.use_location_agents(&second.location.directory).await.unwrap();
    let of = |session_id: &str, action: &str| AssertInput { session_id: session_id.into(), ..input(action, "secret.txt", AssertOptions::default()) };
    for (session_id, action, expected) in [
        (&session.id, "read", Effect::Deny),
        (&session.id, "deploy", Effect::Allow),
        (&second.id, "read", Effect::Allow),
        (&second.id, "deploy", Effect::Deny),
    ] {
        assert_eq!(app.permissions.ask(of(session_id, action)).await.unwrap().1, expected, "{session_id} {action}");
    }
}
