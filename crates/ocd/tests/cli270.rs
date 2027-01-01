//! The 2.7.0 CLI changes against a fake API server on loopback: `models` and `debug agents` fail when no plugin
//! became active (#67954), `run --fork --title` names the fork (#76368), `api` writes a body byte for byte and keeps a
//! bad header out of its error (#75796, #72487), secret values stay out of the log (#72487) and a terminal plugin
//! without an install directory counts as outdated (#69760).

mod common;

use std::sync::Arc;

use common::api::{located, start, start_with};
use serde_json::{Value, json};

fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// `models` and `debug agents` print nothing but the reason when the location lists no plugin for 5 seconds.
#[test]
fn models_and_debug_agents_fail_when_no_plugin_became_active() {
    let env = common::Env::new();
    let (port, requests) = start(Arc::new(|_, _, _| Some(located(json!([])))));
    let directory = env.path("work").display().to_string();
    for args in [&["models"][..], &["debug", "agents"]] {
        let out = env.run(&[&["--server", &url(port)], args].concat());
        let (stdout, stderr) = (common::text(&out.stdout), common::text(&out.stderr));
        assert_eq!(out.status.code(), Some(1), "{stdout}\n{stderr}");
        assert_eq!(stdout, "");
        let reason = format!("No plugins were active in {directory} after 5s, so the result would be incomplete\n");
        // After the warning about the server's version.
        assert_eq!(stderr.lines().count(), 2, "{stderr}");
        assert!(stderr.ends_with(&reason), "{stderr}");
    }
    let requests = requests.lock().unwrap();
    assert!(!requests.iter().any(|r| r.path == "/api/model" || r.path == "/api/agent"), "the catalog was read");
}

/// archived.test.ts: "run --fork --title titles the fork, not its parent"; a plain resume keeps its own title.
#[test]
fn run_fork_title_titles_the_fork_not_its_parent() {
    let env = common::Env::new();
    let directory = env.path("work").display().to_string();
    let location = json!({"directory": directory, "project": {"id": "project", "directory": directory, "canonical": directory}});
    let session = {
        let directory = directory.clone();
        move |id: &str| {
            json!({"data": {
                "id": id, "projectID": "project", "location": {"directory": directory}, "cost": 0,
                "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
                "time": {"created": 1, "updated": 1}
            }})
        }
    };
    let (port, requests) = start_with(Arc::new(move |r| match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/api/location") => (200, location.clone()),
        ("GET", "/api/session/ses_old") => (200, session("ses_old")),
        ("POST", "/api/session/ses_old/fork") => (200, session("ses_fork")),
        ("PATCH", _) => (204, Value::Null),
        // Fail the event stream so the run stops before admitting its prompt.
        _ => (503, Value::Null),
    }));
    let run = |extra: &[&str]| {
        requests.lock().unwrap().clear();
        let url = url(port);
        let out = env.run(&[&["run", "--server", &url, "--session", "ses_old", "--format", "json"], extra, &["review this diff"]].concat());
        let seen = requests.lock().unwrap().clone();
        let updates: Vec<(String, Value)> = seen.iter().filter(|r| r.method == "PATCH").map(|r| (r.path.clone(), r.body.clone())).collect();
        let at = |f: &dyn Fn(&common::api::Request) -> bool| seen.iter().position(f);
        let (update, event) = (at(&|r| r.method == "PATCH"), at(&|r| r.path == "/api/event"));
        assert!(event.is_some(), "{}\n{seen:?}", common::text(&out.stderr));
        assert!(update.is_none() || update < event, "{seen:?}");
        updates
    };
    let fork = |body: Value| vec![("/api/session/ses_fork".to_string(), body)];
    assert_eq!(run(&["--fork", "--title", "Review"]), fork(json!({"title": "Review"})));
    assert_eq!(run(&["--fork", "--title", ""]), fork(json!({"title": "review this diff"})));
    assert_eq!(run(&["--fork", "--title", "Review", "--archived"]), fork(json!({"title": "Review", "archived": true})));
    assert_eq!(run(&["--fork"]), []);
    assert_eq!(run(&["--title", "Review", "--archived"]), []);
}

/// Off a terminal `api` adds no newline; its header error doesn't repeat the header, here or in the log.
#[test]
fn api_writes_bodies_unchanged_and_keeps_secrets_out() {
    let env = common::Env::new();
    let (port, _) = start(Arc::new(|_, _, _| Some(json!({"ok": true}))));
    let server = url(port);
    let out = env.run(&["api", "GET", "/api/thing", "--server", &server]);
    assert_eq!((out.status.code(), out.stdout.as_slice()), (Some(0), &b"{\"ok\":true}"[..]), "{}", common::text(&out.stderr));

    let with_user = server.replace("http://", "http://someone:sesame@");
    let out = env.run(&["api", "GET", "/api/thing", "--server", &with_user, "-H", "sesame", "--data=sesame"]);
    let stderr = common::text(&out.stderr);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("Invalid header, expected name:value") && !stderr.contains("value:"), "{stderr}");

    let mut log = String::new();
    for entry in walk(&env.path("data")).into_iter().chain(walk(&env.path("state"))) {
        if entry.extension().is_some_and(|e| e == "log") {
            log.push_str(&std::fs::read_to_string(entry).unwrap());
        }
    }
    assert!(log.contains("cli process failed") && log.contains("<redacted>"), "{log}");
    assert!(!log.contains("sesame"), "{log}");
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    entries.flatten().flat_map(|e| if e.path().is_dir() { walk(&e.path()) } else { vec![e.path()] }).collect()
}

/// plugin-inventory.test.ts: "reports a TUI plugin without an install directory as outdated without checking it"
/// (pinned or not).
#[test]
fn a_terminal_plugin_without_an_install_directory_is_outdated() {
    let env = common::Env::new();
    let config = env.path("config").join("opencode");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("cli.json"), json!({"plugins": ["@fixture/missing", "@fixture/pinned@1.0.0"]}).to_string()).unwrap();
    let (port, _) = start(Arc::new(|_, _, _| Some(located(json!([])))));
    let mut command = env.command(&["--server", &url(port), "plugin", "check"]);
    // Neither npm nor a bun is asked.
    let out = command.env("npm_config_registry", "http://127.0.0.1:9").env_remove("OCD_BUN_PATH").output().unwrap();
    let (stdout, stderr) = (common::text(&out.stdout), common::text(&out.stderr));
    assert_eq!(stdout, "TUI\n  @fixture/missing (update available)\n  @fixture/pinned@1.0.0 (update available)\n", "{stderr}");
    assert_eq!(out.status.code(), Some(0), "{stderr}");
}
