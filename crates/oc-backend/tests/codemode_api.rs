//! Code Mode's `opencode:///api/...` requests against a server's own router (2.7.0 #76688): upstream's
//! `server/test/codemode-api.test.ts`.

mod common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::Request;
use base64::Engine as _;
use common::*;
use oc_backend::opencode_api::{ALLOWLIST, install};
use oc_codemode::host::{HttpClient, HttpRequest};
use oc_tools::host::{PermissionError, PermissionRequest, ToolHost};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Allows everything, and hands a script this app's API.
struct Host {
    app: Arc<oc_core::app::App>,
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl ToolHost for Host {
    async fn ask_permission(&self, request: PermissionRequest) -> Result<(), PermissionError> {
        self.asked.lock().unwrap().extend(request.resources.iter().map(|resource| format!("{} {resource}", request.action)));
        Ok(())
    }
    fn opencode_api(&self) -> Option<Arc<dyn HttpClient>> {
        Some(self.app.opencode_api())
    }
}

/// Runs a script in session `id` at the harness's directory: its value, and what was asked.
async fn run(h: &Harness, id: &str, code: &str) -> (Value, Vec<String>) {
    let host = Arc::new(Host { app: h.app.clone(), asked: Mutex::default() });
    let ctx = oc_tools::ToolContext {
        codemode: false,
        parent_call_id: None,
        calls: None,
        session_id: id.into(),
        message_id: "msg_test".into(),
        call_id: "call_opencode_api".into(),
        agent: "build".into(),
        directory: h.cwd.clone(),
        worktree: h.cwd.clone(),
        project_id: "prj".into(),
        workspace_id: None,
        global: h.app.global.clone(),
        cancel: Default::default(),
        stop: Default::default(),
        progress: Arc::new(|_| {}),
        config: Default::default(),
        host: host.clone(),
    };
    let snapshot = oc_tools::Registry::new().snapshot(&[]);
    let result = oc_core::codemode::execute(&snapshot, json!({ "code": code }), ctx).await.unwrap();
    let output = result.output.unwrap()["output"].as_str().unwrap().to_string();
    let asked = std::mem::take(&mut *host.asked.lock().unwrap());
    (serde_json::from_str(&output).unwrap_or(Value::String(output)), asked)
}

fn basic(password: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}"))
}

async fn outside(router: &axum::Router, target: &str, credential: Option<&str>) -> u16 {
    let mut request = Request::builder().uri(target);
    if let Some(credential) = credential {
        request = request.header("authorization", format!("Basic {credential}"));
    }
    router.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap().status().as_u16()
}

#[tokio::test]
async fn sends_opencode_requests_to_the_servers_own_router_with_its_credential() {
    let h = harness();
    let parent = h.session().await;
    // Until the server serves, a script's request fails with why.
    let code = r#"try { await fetch("opencode:///api/info") } catch (e) { return [e.name, e.message] }"#;
    assert_eq!(run(&h, &parent, code).await.0, json!(["Error", "The OpenCode API is not ready yet."]));

    let opts = oc_server::ServerOptions {
        password: Some("secret".into()),
        cwd: Some(h.dir()),
        version: "test-version".into(),
        ready: true,
        ..Default::default()
    };
    let (router, handle) = oc_server::router(h.engine.clone() as Arc<dyn oc_server::Backend>, &opts).unwrap();
    install(&h.app, handle.internal_api(ALLOWLIST));
    assert_eq!(outside(&router, "/api/info", None).await, 401);

    let code = r#"const info = await (await fetch("opencode:///api/info", { headers: { authorization: "Basic spoof" } })).json()
        const location = await (await fetch("opencode:///api/location")).json()
        const child = await (await fetch("opencode:///api/session", {
          method: "POST",
          body: JSON.stringify({ title: "child", parentID: sessionID }),
        })).json()
        const gone = await fetch("opencode:///api/session/ses_missing")
        return [info.version, location.directory, child.data.title, child.data.parentID, gone.status, (await gone.json())._tag]"#;
    let (value, asked) = run(&h, &parent, code).await;
    assert_eq!(value, json!(["test-version", h.dir(), "child", parent, 404, "SessionNotFoundError"]));
    assert_eq!(
        asked,
        ["GET /api/info", "GET /api/location", "POST /api/session", "GET /api/session/ses_missing"].map(|route| format!("opencode_api {route}"))
    );

    // The router's gate refuses a route outside the list to a script alone. What Effect's router folds into such a
    // route (a slash, a letter's case) is no route of this one.
    let api = h.app.opencode_api();
    let send = |method: &str, target: &str| {
        let url = format!("http://opencode.local{target}");
        api.send(HttpRequest { method: method.into(), url, headers: Vec::new(), body: None, timeout: None })
    };
    for (method, target, route) in [
        ("GET", "/api/credential", "/api/credential"),
        ("POST", "/api/pair", "/api/pair"),
        ("POST", "/api/experimental/generate", "/api/experimental/generate"),
        ("GET", "/openapi.json", "/openapi.json"),
        ("HEAD", "/api/credential", "/api/credential"),
        ("HEAD", "/api/info", "/api/info"),
        ("GET", "/api/pty/pty_1", "/api/pty/:ptyID"),
        ("GET", "/api/%63redential", "/api/credential"),
        ("GET", "/api/%73ession", "/api/session"),
    ] {
        let response = send(method, target).await.unwrap();
        // axum's router reads a path as it is written, so an escaped static segment reaches no route.
        if response.status == 404 && target.contains('%') {
            continue;
        }
        assert_eq!(response.status, 403, "{method} {target}");
        if method != "HEAD" {
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["_tag"], "ForbiddenError");
            let message = body["message"].as_str().unwrap();
            assert!(message.starts_with(&format!("opencode:// does not expose {method} {route}. ")), "{message}");
        }
    }
    for target in ["/api/credential;foo", "/api//credential", "/api/credential/", "/api/CREDENTIAL", "/api/SESSION", "/api/vcs/STATUS"] {
        assert!(matches!(send("GET", target).await.unwrap().status, 403 | 404), "{target}");
    }
    assert_eq!(send("OPTIONS", "/api/info").await.unwrap().status, 404);
    // An answer without a body names no length.
    let (empty, _) = run(
        &h,
        &parent,
        r#"const r = await fetch(`opencode:///api/session/${sessionID}/agent`, { method: "POST", body: JSON.stringify({ agent: "build" }) })
        return [r.status, [...r.headers], r.body, r.url, r.statusText]"#,
    )
    .await;
    assert_eq!(empty, json!([204, [], null, "", ""]));
    assert_eq!(send("GET", &format!("/api/session/{parent}")).await.unwrap().status, 200);

    // `??auth_token=` is a key `?auth_token`, so it overrides no credential and is none.
    assert_eq!(send("GET", "/api/info??auth_token=bad").await.unwrap().status, 200);
    assert_eq!(outside(&router, &format!("/api/info??auth_token={}", basic("secret")), None).await, 401);
    assert_eq!(outside(&router, &format!("/api/info?auth_token={}", basic("secret")), None).await, 200);

    // Everyone else's requests are as they were.
    assert_eq!(outside(&router, "/api/credential", Some(&basic("secret"))).await, 200);
    assert_eq!(outside(&router, "/openapi.json", Some(&basic("secret"))).await, 200);
}

/// Every entry of the curated list names at least one route of this server, and the gate lets that route through.
#[test]
fn every_entry_of_the_list_is_a_route() {
    for entry in oc_codemode::opencode_api::ALLOWED {
        let (method, path) = entry.split_once(' ').unwrap();
        let base = path.trim_end_matches('*').trim_end_matches('/');
        let found = oc_server::OPS.iter().any(|op| {
            (method == "*" || op.method == method)
                && (op.route == base || (path.ends_with('*') && op.route.starts_with(&format!("{base}/"))))
                && (ALLOWLIST.allows)(op.method, op.route)
        });
        assert!(found, "{entry}");
    }
}
