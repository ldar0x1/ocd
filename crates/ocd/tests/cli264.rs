//! The 2.6.4 CLI changes against a fake API server on loopback: `auth logout` waits for the global config location's
//! plugins before removing the credential (#70935), and `auth login` prints a sign-in's `notice` (#69536).

mod common;

use std::sync::{Arc, Mutex};

use common::api::{located, start};
use serde_json::json;

/// `auth.test.ts` "removes a selected stored credential once the global config Location's plugins are loaded".
#[test]
fn logout_waits_for_the_global_locations_plugins() {
    let env = common::Env::new();
    let config = env.path("config").join("opencode").display().to_string();
    let steps = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = steps.clone();
    let global = config.clone();
    let (port, _) = start(Arc::new(move |method, path, query| {
        if path == "/api/plugin" && query.contains(&format!("location[directory]={global}")) {
            // A cold location lists no plugins until its first activation.
            let mut steps = seen.lock().unwrap();
            let loaded = steps.iter().any(|s| s == "plugins: none");
            steps.push(if loaded { "plugins: loaded" } else { "plugins: none" }.into());
            let plugin = json!({"id": "opencode.models.dev", "source": {"type": "builtin"}, "features": {}, "state": {"status": "active"}});
            return Some(located(if loaded { json!([plugin]) } else { json!([]) }));
        }
        if path == "/api/plugin" {
            return Some(located(json!([])));
        }
        if path == "/api/integration" {
            return Some(located(json!([{
                "id": "anthropic",
                "name": "Anthropic",
                "methods": [{"type": "key", "label": "API key"}],
                "connections": [{"type": "credential", "id": "cred_test", "label": "Work", "method": "key"}]
            }])));
        }
        if path == "/api/credential/cred_test" && method == "DELETE" {
            seen.lock().unwrap().push("remove".into());
            return None;
        }
        Some(json!({"data": []}))
    }));
    let url = format!("http://127.0.0.1:{port}");
    let out = env.run(&["auth", "logout", "anthropic", "cred_test", "--server", &url]);
    let (stdout, stderr) = (common::text(&out.stdout), common::text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(stdout.contains("Removed account from Anthropic"), "{stdout}");
    assert_eq!(*steps.lock().unwrap(), ["plugins: none", "plugins: loaded", "remove"]);
}

/// `auth login` prints the attempt's `notice` between its instructions and its URL (2.6.4, #69536).
#[test]
fn login_prints_the_sign_in_notice() {
    let env = common::Env::new();
    let (port, requests) = start(Arc::new(|method, path, _| {
        if path == "/api/integration" {
            return Some(located(json!([{
                "id": "google-ai-plan",
                "name": "Google AI Ultra plan",
                "methods": [{"type": "oauth", "id": "google", "label": "Sign in with Google"}],
                "connections": []
            }])));
        }
        if path.ends_with("/connect/oauth") && method == "POST" {
            return Some(json!({"data": {
                "attemptID": "att_1",
                "url": "https://accounts.example/authorize",
                "instructions": "Complete Google sign-in in your browser.",
                "notice": "Requests on your plan follow the Unpaid Services Terms.",
                "mode": "auto",
                "time": {"created": 0, "expires": 4_102_444_800_000u64}
            }}));
        }
        if path.contains("/oauth/") && method == "GET" {
            return Some(json!({"data": {"status": "complete"}}));
        }
        Some(json!({"data": []}))
    }));
    let url = format!("http://127.0.0.1:{port}");
    let out = env.run(&["auth", "login", "google-ai-plan", "--method", "google", "--server", &url]);
    let (stdout, stderr) = (common::text(&out.stdout), common::text(&out.stderr));
    let all = format!("{stdout}{stderr}");
    let instructions = all.find("Complete Google sign-in in your browser.").unwrap_or_else(|| panic!("{all}\n{:?}", requests.lock().unwrap()));
    let notice = all.find("Requests on your plan follow the Unpaid Services Terms.").expect(&all);
    let link = all.find("https://accounts.example/authorize").expect(&all);
    assert!(instructions < notice && notice < link, "{all}");
}
