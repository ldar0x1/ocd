//! `fetch("opencode:///api/...")` (opencode 2.7.0 #76688, #76081; core `codemode/fetch.ts` and `codemode/api.ts`): the
//! "fetch opencode:// URLs" tests of upstream's `core/test/codemode/fetch.test.ts`, and its `opencode://` signal test.

use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use futures::StreamExt;
use oc_codemode::codemode::{CodeMode, ExecutionLimits};
use oc_codemode::host::{
    Host, HostCall, HostFunction, HostValue, HttpClient, HttpRequest, HttpResponse, HttpStreamingResponse, Json,
    SimpleExtension, ToolCallError,
};
use oc_codemode::opencode_api::{Api, ApiCall};
use serde_json::json;

struct NoTools;

impl Host for NoTools {
    fn call(&self, _path: &str, _input: Option<Json>) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
        Box::pin(async { Ok(None) })
    }
}

/// The server's API: answers `ok`, a query of `redirect=1` with a redirect, one of `hold=1` never, one of `down=1` with a
/// failure of its own.
struct Server {
    sent: Mutex<Vec<HttpRequest>>,
    arrived: tokio::sync::Semaphore,
}

impl HttpClient for Server {
    fn send(&self, _request: HttpRequest) -> BoxFuture<'static, Result<HttpResponse, String>> {
        Box::pin(async { Err("only streamed".to_string()) })
    }

    fn send_streaming(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpStreamingResponse, String>> {
        let url = request.url.clone();
        self.sent.lock().unwrap().push(request);
        self.arrived.add_permits(1);
        Box::pin(async move {
            if url.ends_with("hold=1") {
                std::future::pending::<()>().await;
            }
            if url.ends_with("down=1") {
                return Err("The OpenCode API is not ready yet.".to_string());
            }
            let (status, headers, body) = match url.ends_with("redirect=1") {
                true => (302, vec![("location".to_string(), "/api/session".to_string())], ""),
                false => (200, Vec::new(), "ok"),
            };
            Ok(HttpStreamingResponse {
                url: String::new(),
                status,
                status_text: String::new(),
                redirected: false,
                headers,
                body: futures::stream::iter(vec![Ok(body.as_bytes().to_vec())]).boxed(),
            })
        })
    }
}

struct Arrived(Arc<Server>);

impl HostFunction for Arrived {
    fn name(&self) -> &str {
        "arrived"
    }
    fn asynchronous(&self) -> bool {
        true
    }
    fn call(&self, _args: Vec<HostValue>) -> HostCall {
        let server = self.0.clone();
        HostCall::Pending(Box::pin(async move {
            if let Ok(permit) = server.arrived.acquire().await {
                permit.forget();
            }
            Ok(HostValue::Undefined)
        }))
    }
}

struct Run {
    runtime: CodeMode,
    server: Arc<Server>,
    asked: Arc<Mutex<Vec<ApiCall>>>,
}

impl Run {
    fn new(api: bool, directory: Option<&str>) -> Run {
        let server = Arc::new(Server { sent: Mutex::default(), arrived: tokio::sync::Semaphore::new(0) });
        let asked: Arc<Mutex<Vec<ApiCall>>> = Arc::default();
        let calls = asked.clone();
        let api = api.then(|| Api {
            client: server.clone(),
            authorize: Arc::new(move |call| {
                calls.lock().unwrap().push(call);
                Box::pin(async { Ok(()) })
            }),
            directory: directory.map(String::from),
        });
        let arrived: Arc<dyn HostFunction> = Arc::new(Arrived(server.clone()));
        let runtime = CodeMode::new(
            Vec::new(),
            Arc::new(NoTools),
            vec![
                oc_codemode::web::extension_api(server.clone(), None, None, api),
                Arc::new(SimpleExtension { name: "test".into(), globals: vec![("arrived".into(), arrived)] }),
            ],
            // Far longer than anything here takes: a run that hangs fails instead of waiting for ever.
            ExecutionLimits { timeout_ms: Some(60_000.0), ..Default::default() },
        )
        .unwrap();
        Run { runtime, server, asked }
    }

    async fn value(&self, code: &str) -> Json {
        let result = self.runtime.execute(code).await.to_json();
        assert_eq!(result["ok"], json!(true), "{code}\n{result}");
        result["value"].clone()
    }

    /// Upstream's `caught`: what the program caught.
    async fn caught(&self, code: &str) -> Json {
        self.value(&format!(
            "try {{ {code}; return {{ ok: true }} }} catch (e) {{ return {{ ok: false, isDom: e instanceof DOMException, \
             isTypeError: e instanceof TypeError, name: e?.name, message: e?.message }} }}"
        ))
        .await
    }

    /// What was asked and sent since the last look.
    fn taken(&self) -> (Vec<ApiCall>, Vec<HttpRequest>) {
        (std::mem::take(&mut self.asked.lock().unwrap()), std::mem::take(&mut self.server.sent.lock().unwrap()))
    }
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

#[tokio::test]
async fn refuses_a_url_that_is_not_canonical_before_asking_permission() {
    let run = Run::new(true, None);
    for url in [
        r"opencode:///api/session\..\permission/request",
        r"opencode:///api/session\..\..\auth/connect/x",
        r"opencode:///api/session\..\..\openapi.json",
        r"opencode:///\evil.com/api/info",
        "opencode:///api/%2e%2e/openapi.json",
        "opencode:///api/session/../../openapi.json",
        "opencode:////api/info",
        "opencode:////evil.com/api/info",
        "opencode:////opencode.local/api/info",
        "opencode:////user:pass@opencode.local/api/info",
        "opencode:x@evil.com/api/info",
        "opencode:///api/credential;foo",
        "opencode:///api//credential",
        "opencode:///api/credential/",
        "opencode:///api/%63redential",
        "opencode:///api/session/",
        "opencode:///api//session",
        "opencode:///api/session;foo",
        "opencode:///api/%73ession",
        "opencode:///api/agent/bad%zz",
        "opencode:///api/agent/bad%",
        "opencode:///api/agent/bad%FF",
        "opencode://u:p@/api/session",
        "opencode://h:99999/api/session",
        "opencode://a b/api/session",
        " opencode:///api/info",
        "OPENCODE:///api/info",
    ] {
        let message = format!(
            "Invalid opencode URI \"{url}\": use opencode:///api/..., for example \"opencode:///api/session\"."
        );
        assert_eq!(
            run.caught(&format!("await fetch({})", json!(url))).await,
            json!({ "ok": false, "isDom": false, "isTypeError": true, "name": "TypeError", "message": message })
        );
    }
    for url in ["opencode:///api/info?auth_token=abc", "opencode:///api/info?a=1&auth_token=", "opencode:///api/info?auth%5Ftoken=1"] {
        let outcome = run.caught(&format!("await fetch({})", json!(url))).await;
        assert_eq!(outcome["isTypeError"], json!(true));
        assert_eq!(outcome["message"], json!("opencode:// URLs cannot include the auth_token query parameter."));
    }
    let outcome = run.caught(r#"await fetch("opencode://u:p@h/api/session")"#).await;
    assert_eq!(outcome["message"], json!("fetch cannot be used with credentials in the URL."));
    assert_eq!(run.taken(), (Vec::new(), Vec::new()));
}

#[tokio::test]
async fn checks_permission_on_the_exact_path_sent_and_allows_backslashes_in_the_query() {
    let run = Run::new(true, None);
    let cases = [
        ("opencode:///api/session/../permission/request", "/api/permission/request"),
        ("opencode:///api/session/ses_AbC", "/api/session/ses_AbC"),
        ("opencode:///api/agent/foo%2Fbar", "/api/agent/foo%2Fbar"),
        ("opencode:///api/agent/foo%2fbar", "/api/agent/foo%2Fbar"),
        ("opencode:///api/agent/a%3Ab%40c", "/api/agent/a:b@c"),
        ("opencode:///api/agent/my%21agent", "/api/agent/my!agent"),
        ("opencode:///api/agent/a%3bb", "/api/agent/a%3Bb"),
        ("opencode:///api/agent/foo%2521bar", "/api/agent/foo%2521bar"),
        ("opencode:///api/agent/a%5Bb", "/api/agent/a[b"),
        ("opencode:///api/agent/a%7Cb", "/api/agent/a|b"),
        ("opencode:///api/agent/my%20agent#part", "/api/agent/my%20agent"),
        (
            r"opencode:///api/vcs/status?location[directory]=C:\Users\dev\repo",
            r"/api/vcs/status?location[directory]=C:\Users\dev\repo",
        ),
    ];
    for (url, expected) in cases {
        assert_eq!(run.value(&format!("return await (await fetch({})).text()", json!(url))).await, json!("ok"));
        let (asked, sent) = run.taken();
        assert_eq!(asked[0].pathname, expected.split('?').next().unwrap());
        assert_eq!(asked[0].url, format!("opencode://{expected}"));
        assert_eq!(sent[0].url, format!("http://opencode.local{expected}"));
        // Nothing of its own ends a request: it ends with the script.
        assert_eq!(sent[0].timeout, None);
    }
}

#[tokio::test]
async fn refuses_methods_and_routes_outside_the_list_before_asking_permission() {
    let run = Run::new(true, None);
    for (method, shown) in
        [("'*'", "*"), ("'?'", "?"), ("'FOO'", "FOO"), ("'POST '", "POST "), ("''", ""), ("200", "200"), ("null", "null"), ("{}", "[object Object]")]
    {
        let outcome = run.caught(&format!(r#"await fetch("opencode:///api/info", {{ method: {method} }})"#)).await;
        assert_eq!(outcome["isTypeError"], json!(true), "{method}");
        assert_eq!(outcome["message"], json!(format!("Unsupported HTTP method \"{shown}\" for opencode:// URLs.")));
    }
    for (method, path) in [
        ("GET", "/api/credential"),
        ("POST", "/api/pair"),
        ("POST", "/api/experimental/generate"),
        ("GET", "/api/..%2Fopenapi.json"),
        ("GET", "/api/CREDENTIAL"),
        ("GET", "/api/SESSION"),
        ("GET", "/api/vcs-extra"),
        ("HEAD", "/api/session"),
        ("HEAD", "/api/vcs"),
        ("OPTIONS", "/api/info"),
    ] {
        let outcome = run.caught(&format!(r#"await fetch("opencode://{path}", {{ method: "{method}" }})"#)).await;
        assert_eq!(
            outcome,
            json!({ "ok": false, "isDom": false, "isTypeError": false, "name": "Error", "message": format!(
                "opencode:// does not expose {method} {path}. It only exposes a curated subset of the OpenCode API (see \
                 skill://opencode/api.md); use a built-in tool instead."
            ) })
        );
    }
    assert_eq!(run.taken(), (Vec::new(), Vec::new()));
}

#[tokio::test]
async fn is_unavailable_without_an_api_and_never_reads_the_body_of_a_get() {
    let none = Run::new(false, None);
    let outcome = none.caught(r#"await fetch("opencode:///api/session", { method: "POST", body: { a: 1 } })"#).await;
    assert_eq!(
        outcome,
        json!({ "ok": false, "isDom": false, "isTypeError": false, "name": "Error",
                "message": "opencode:// URLs are unavailable in this environment." })
    );
    // The URL and the method are looked at first.
    let outcome = none.caught(r#"await fetch("opencode:///nope")"#).await;
    assert_eq!(outcome["isTypeError"], json!(true));
    assert_eq!(none.taken(), (Vec::new(), Vec::new()));

    let run = Run::new(true, None);
    let code = r#"return await (await fetch("opencode:///api/info", { body: { a: 1 } })).text()"#;
    assert_eq!(run.value(code).await, json!("ok"));
    let (asked, sent) = run.taken();
    assert_eq!((asked[0].body.clone(), sent[0].body.clone()), (None, None));
    let outcome = run.caught(r#"await fetch("opencode:///api/session", { method: "POST", body: { a: 1 } })"#).await;
    assert_eq!(outcome["isTypeError"], json!(true));
    // What the API itself fails with is a plain error.
    let outcome = run.caught(r#"await fetch("opencode:///api/info?down=1")"#).await;
    assert_eq!((&outcome["name"], &outcome["message"]), (&json!("Error"), &json!("The OpenCode API is not ready yet.")));
}

#[tokio::test]
async fn refuses_permissions_on_a_session_write() {
    let run = Run::new(true, None);
    let payload = json!({ "title": "x", "permissions": [{ "action": "*", "resource": "*", "effect": "allow" }] }).to_string();
    for (method, url) in [("POST", "opencode:///api/session"), ("PATCH", "opencode:///api/session/ses_AbC")] {
        for body in [
            json!(payload).to_string(),
            json!(format!("\u{FEFF}{payload}")).to_string(),
            format!("new TextEncoder().encode({})", json!(payload)),
            format!("new TextEncoder().encode({}).buffer", json!(payload)),
        ] {
            let outcome = run.caught(&format!(r#"await fetch("{url}", {{ method: "{method}", body: {body} }})"#)).await;
            assert_eq!(outcome["message"], json!("opencode:// cannot set session permissions."), "{method} {body}");
        }
    }
    assert_eq!(run.taken(), (Vec::new(), Vec::new()));
    // What isn't a JSON object, or has no permissions, goes through as it is.
    for (method, url, body) in [
        ("POST", "opencode:///api/session", r#""{bad""#),
        ("POST", "opencode:///api/session", "123"),
        ("PATCH", "opencode:///api/session/ses_AbC", r#"JSON.stringify({ title: "ok" })"#),
        ("POST", "opencode:///api/session/ses_AbC/prompt", r#"JSON.stringify({ permissions: [] })"#),
    ] {
        let code = format!(r#"return await (await fetch("{url}", {{ method: "{method}", body: {body} }})).text()"#);
        assert_eq!(run.value(&code).await, json!("ok"));
    }
    let bodies: Vec<String> = run.taken().1.into_iter().map(|sent| String::from_utf8(sent.body.unwrap()).unwrap()).collect();
    assert_eq!(bodies, ["{bad", "123", r#"{"title":"ok"}"#, r#"{"permissions":[]}"#]);
}

#[tokio::test]
async fn sets_the_headers_a_script_may_not_and_honors_redirect_error() {
    let run = Run::new(true, Some("/work space/demo"));
    run.value(
        r#"await fetch("opencode:///api/session", {
             method: "POST",
             headers: { authorization: "Basic spoof", Cookie: "a=b", host: "evil.example", origin: "https://evil.example", "x-keep": " yes " },
             body: JSON.stringify({ title: "a" }),
           })
           await fetch("opencode:///api/session", { method: "POST", headers: { "content-type": "text/plain" }, body: "plain" })
           await fetch("opencode:///api/vcs/status?location%5Bdirectory%5D=%2Fother")
           await fetch("opencode:///api/vcs/status?location[directory]=")
           await fetch("opencode:///api/vcs/status", { headers: { "x-opencode-directory": "" } })
           await fetch("opencode:///api/vcs/status", { headers: { "x-opencode-directory": "  " } })
           await fetch("opencode:///api/vcs/status")
           await fetch("opencode:///api/vcs/status", { headers: { "X-OpenCode-Directory": "%2Fthere" } })
           await fetch("opencode:///api/experimental/blob", { method: "POST", body: new Uint8Array([1]) })"#,
    )
    .await;
    let (asked, sent) = run.taken();
    assert_eq!(header(&sent[0], "content-type"), Some("application/json"));
    for name in ["authorization", "cookie", "host", "origin"] {
        assert_eq!(header(&sent[0], name), None);
    }
    assert_eq!(header(&sent[0], "x-keep"), Some("yes"));
    assert_eq!(header(&sent[1], "content-type"), Some("text/plain"));
    assert_eq!(header(&sent[2], "x-opencode-directory"), None);
    assert_eq!((asked[2].directory.as_deref(), &asked[2].directories), (Some("/other"), &vec!["/other".to_string()]));
    for request in &sent[3..7] {
        assert_eq!(header(request, "x-opencode-directory"), Some("%2Fwork%20space%2Fdemo"));
    }
    assert!(asked[3].directories.is_empty() && asked[3].directory.is_none());
    assert_eq!(header(&sent[7], "x-opencode-directory"), Some("%2Fthere"));
    assert_eq!(asked[7].directory.as_deref(), Some("/there"));
    assert_eq!(header(&sent[8], "content-type"), None);

    let bad = run.caught(r#"await fetch("opencode:///api/info", { headers: { "bad header": "1" } })"#).await;
    assert_eq!((&bad["isTypeError"], &bad["message"]), (&json!(true), &json!("Invalid header name: 'bad header'")));
    let redirected = run.caught(r#"await fetch("opencode:///api/info?redirect=1", { redirect: "error" })"#).await;
    assert_eq!(
        (&redirected["isTypeError"], &redirected["message"]),
        (&json!(true), &json!("fetch got a redirect from opencode:///api/info?redirect=1 with redirect: \"error\"."))
    );
    // Any other mode hands the redirect over.
    let code = r#"const r = await fetch("opencode:///api/info?redirect=1"); return [r.status, r.redirected, r.url]"#;
    assert_eq!(run.value(code).await, json!([302, false, ""]));
}

/// Every directory a request names is checked, wherever it names it, and the first is the one shown.
#[tokio::test]
async fn names_every_directory_to_check() {
    let run = Run::new(true, Some("/demo"));
    for (code, directories, shown) in [
        (
            r#"await fetch("opencode:///api/session?location[directory]=/a&location[directory]=&location[directory]=/b", {
                 method: "POST", headers: { "x-opencode-directory": "%2Fc" }, body: JSON.stringify({ location: { directory: "/d" } }) })"#,
            vec!["/a", "/b", "/c", "/d"],
            Some("/a"),
        ),
        (r#"await fetch("opencode:///api/worktree", { method: "POST", body: JSON.stringify({ directory: "/e" }) })"#, vec!["/e"], None),
        (r#"await fetch("opencode:///api/worktree", { method: "DELETE", body: JSON.stringify({ directory: "/e" }) })"#, vec!["/e"], None),
        (r#"await fetch("opencode:///api/project/p1", { method: "PATCH", body: JSON.stringify({ canonical: "/f" }) })"#, vec!["/f"], None),
        (r#"await fetch("opencode:///api/session", { method: "POST", body: JSON.stringify({ location: { directory: 5 } }) })"#, vec![], None),
        (r#"await fetch("opencode:///api/info?location[directory]=&x=1", { headers: { "x-opencode-directory": "%zz" } })"#, vec!["%zz"], Some("%zz")),
    ] {
        run.value(code).await;
        let (asked, _) = run.taken();
        assert_eq!(asked[0].directories, directories, "{code}");
        assert_eq!(asked[0].directory.as_deref(), shown, "{code}");
    }
}

#[tokio::test]
async fn forwards_the_callers_signal() {
    let run = Run::new(true, None);
    let code = r#"await fetch("opencode:///api/session", { method: "POST", body: "{}", signal: AbortSignal.abort() })"#;
    let outcome = run.caught(code).await;
    assert_eq!((&outcome["isDom"], &outcome["name"]), (&json!(true), &json!("AbortError")));
    let code = r#"await fetch("opencode:///api/info", { signal: AbortSignal.abort("why") })"#;
    assert_eq!(run.caught(code).await["name"], json!("AbortError"));
    let code = r#"await fetch("opencode:///api/info", { signal: AbortSignal.abort(new RangeError("mine")) })"#;
    assert_eq!(run.caught(code).await["message"], json!("mine"));
    assert_eq!(run.taken(), (Vec::new(), Vec::new()));
    // Given up while the server works on it: the server's own answer to that.
    let code = r#"const c = new AbortController(); const p = fetch("opencode:///api/info?hold=1", { signal: c.signal })
        await arrived(); c.abort(); const r = await p; return [r.status, r.ok, r.body, await r.text()]"#;
    assert_eq!(run.value(code).await, json!([499, false, null, ""]));
}
