//! `fetch(url, { signal })` (opencode 2.7.0, core `codemode/fetch.ts`): the "fetch signal" tests of upstream's
//! `core/test/codemode/fetch.test.ts`, over a mock HTTP client that holds the requests it is told to.
//!
//! Its `opencode://` test is in `opencode_api.rs`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use futures::StreamExt;
use oc_codemode::codemode::{CodeMode, ExecutionLimits};
use oc_codemode::host::{
    Host, HostCall, HostFunction, HostValue, HttpClient, HttpRequest, HttpResponse, HttpStreamingResponse, Json,
    SimpleExtension, ToolCallError,
};
use serde_json::json;

struct NoTools;

impl Host for NoTools {
    fn call(&self, _path: &str, _input: Option<Json>) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
        Box::pin(async { Ok(None) })
    }
}

/// Answers `ok`, except: a URL with `hold` never answers, one with `start` redirects to `/hold`, and one with `body`
/// answers with a head and one chunk, and then nothing more. Every request is kept, and counted as it arrives; a
/// request that is given up is counted too.
struct Server {
    seen: Mutex<Vec<HttpRequest>>,
    /// One permit for each request that arrived.
    arrived: tokio::sync::Semaphore,
    hits: AtomicUsize,
    given_up: Arc<AtomicUsize>,
}

impl Default for Server {
    fn default() -> Server {
        Server {
            seen: Mutex::default(),
            arrived: tokio::sync::Semaphore::new(0),
            hits: AtomicUsize::new(0),
            given_up: Arc::default(),
        }
    }
}

struct GivenUp(Arc<AtomicUsize>);

impl Drop for GivenUp {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl Server {
    fn arrive(&self, request: &HttpRequest) {
        self.seen.lock().unwrap().push(request.clone());
        self.hits.fetch_add(1, Ordering::SeqCst);
        self.arrived.add_permits(1);
    }

    fn head(url: &str, status: u16, headers: Vec<(String, String)>) -> HttpStreamingResponse {
        HttpStreamingResponse {
            url: url.to_string(),
            status,
            status_text: String::new(),
            redirected: false,
            headers,
            body: futures::stream::iter(vec![Ok(b"ok".to_vec())]).boxed(),
        }
    }
}

impl HttpClient for Server {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpResponse, String>> {
        let sent = self.send_streaming(request);
        Box::pin(async move {
            let mut response = sent.await?;
            let mut body = Vec::new();
            while let Some(chunk) = response.body.next().await {
                body.extend(chunk?);
            }
            Ok(HttpResponse {
                url: response.url,
                status: response.status,
                status_text: response.status_text,
                redirected: response.redirected,
                headers: response.headers,
                body,
            })
        })
    }

    fn send_streaming(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpStreamingResponse, String>> {
        self.arrive(&request);
        let url = request.url.clone();
        if url.contains("hold") {
            let guard = GivenUp(self.given_up.clone());
            return Box::pin(async move {
                let _guard = guard;
                std::future::pending().await
            });
        }
        if url.contains("start") {
            let next = url.replace("start", "hold");
            return Box::pin(async move { Ok(Server::head(&url, 302, vec![("location".into(), next)])) });
        }
        if url.contains("body") {
            let guard = GivenUp(self.given_up.clone());
            let chunks = futures::stream::iter(vec![Ok(b"first".to_vec())]).chain(futures::stream::pending()).map(move |chunk| {
                let _held = &guard;
                chunk
            });
            return Box::pin(async move { Ok(HttpStreamingResponse { body: chunks.boxed(), ..Server::head(&url, 200, Vec::new()) }) });
        }
        Box::pin(async move { Ok(Server::head(&url, 200, Vec::new())) })
    }
}

/// `arrived()`: resolves once the server got a request no earlier `arrived()` answered for.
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

fn runtime(server: &Arc<Server>) -> (CodeMode, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let authorize: oc_codemode::web::Authorize = Arc::new(move |_url, _args| {
        count.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    });
    let api = {
        let count = asked.clone();
        oc_codemode::opencode_api::Api {
            client: server.clone(),
            authorize: Arc::new(move |_call| {
                count.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            }),
            directory: None,
        }
    };
    let arrived: Arc<dyn HostFunction> = Arc::new(Arrived(server.clone()));
    let runtime = CodeMode::new(
        Vec::new(),
        Arc::new(NoTools),
        vec![
            oc_codemode::web::extension_api(server.clone(), Some(authorize), None, Some(api)),
            Arc::new(SimpleExtension { name: "test".into(), globals: vec![("arrived".into(), arrived)] }),
        ],
        // Far longer than anything here takes: a run that hangs fails instead of waiting for ever.
        ExecutionLimits { timeout_ms: Some(60_000.0), ..Default::default() },
    )
    .unwrap();
    (runtime, asked)
}

/// Upstream's `caught`: what the program caught, as the tests look at it.
fn caught(code: &str) -> String {
    format!(
        "try {{ {code}; return {{ ok: true }} }} catch (e) {{ return {{ ok: false, isDom: e instanceof DOMException, \
         isTypeError: e instanceof TypeError, name: e?.name, message: e?.message, code: e?.code }} }}"
    )
}

async fn value(runtime: &CodeMode, code: &str) -> Json {
    let result = runtime.execute(code).await.to_json();
    assert_eq!(result["ok"], json!(true), "{code}\n{result}");
    result["value"].clone()
}

const TIMED_OUT: &str = "The operation timed out.";
const ABORTED: &str = "The operation was aborted.";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aborts_a_slow_request_with_a_timeout_signal_as_a_timeout_error() {
    let server = Arc::new(Server::default());
    let (runtime, _) = runtime(&server);
    let outcome = value(&runtime, &caught(r#"await fetch("https://x.test/hold", { signal: AbortSignal.timeout(50) })"#)).await;
    assert_eq!(
        outcome,
        json!({ "ok": false, "isDom": true, "isTypeError": false, "name": "TimeoutError", "message": TIMED_OUT, "code": 23 })
    );
    // The request was sent once, without the 30 s limit, and given up when the signal fired.
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    assert_eq!(server.seen.lock().unwrap()[0].timeout, None);
    assert_eq!(server.given_up.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancels_a_request_in_flight_and_rejects_a_signal_that_already_aborted() {
    let server = Arc::new(Server::default());
    let (runtime, asked) = runtime(&server);
    let code = format!(
        r#"const c = new AbortController(); const p = fetch("https://x.test/hold", {{ signal: c.signal }}); await arrived(); c.abort(); {}"#,
        caught("await p")
    );
    let aborted = value(&runtime, &code).await;
    assert_eq!(
        aborted,
        json!({ "ok": false, "isDom": true, "isTypeError": false, "name": "AbortError", "message": ABORTED, "code": 20 })
    );
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    assert_eq!(server.given_up.load(Ordering::SeqCst), 1);
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    // Nothing is sent for a signal that aborted before the call; the permission is still asked first.
    let immediate = value(&runtime, &caught(r#"await fetch("https://x.test/hold", { signal: AbortSignal.abort() })"#)).await;
    assert_eq!(immediate["name"], json!("AbortError"));
    assert_eq!(immediate["isDom"], json!(true));
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_with_the_reason_the_program_gave() {
    let server = Arc::new(Server::default());
    let (runtime, _) = runtime(&server);
    let code = r#"
        const out = []
        for (const reason of ['why', 7, null, new RangeError('mine'), new DOMException('gone', 'NetworkError'), { a: 1 }]) {
            const c = new AbortController()
            const p = fetch("https://x.test/hold", { signal: c.signal })
            await arrived()
            c.abort(reason)
            try { await p; out.push('resolved') } catch (e) {
                out.push(e instanceof Error ? [e.constructor.name, e.name, e.message, e === reason] : e)
            }
        }
        // A signal that aborted before the call rejects it the same way.
        try { await fetch("https://x.test/hold", { signal: AbortSignal.abort('early') }) } catch (e) { out.push(e) }
        return out
    "#;
    assert_eq!(
        value(&runtime, code).await,
        json!(["why", 7, null, ["RangeError", "RangeError", "mine", false], ["DOMException", "NetworkError", "gone", false], { "a": 1 }, "early"])
    );
    assert_eq!(server.hits.load(Ordering::SeqCst), 6);
    assert_eq!(server.given_up.load(Ordering::SeqCst), 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skips_the_default_timeout_when_a_signal_is_given() {
    let server = Arc::new(Server::default());
    let (runtime, _) = runtime(&server);
    for (init, default) in [
        ("", true),
        (", { signal: null }", true),
        (", { signal: undefined }", true),
        (", { signal: new AbortController().signal }", false),
        (", { signal: AbortSignal.timeout(60_000) }", false),
    ] {
        server.seen.lock().unwrap().clear();
        let text = value(&runtime, &format!(r#"return await (await fetch("https://x.test/plain"{init})).text()"#)).await;
        assert_eq!(text, json!("ok"), "{init}");
        let timeout = server.seen.lock().unwrap()[0].timeout;
        assert_eq!(timeout.is_some(), default, "{init}");
        if let Some(timeout) = timeout {
            assert!(timeout <= std::time::Duration::from_millis(oc_codemode::web::TIMEOUT_MS));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keeps_the_signal_across_redirects() {
    let server = Arc::new(Server::default());
    let (runtime, _) = runtime(&server);
    // The first hop answers with a redirect at once; the wait is for the second, which is held.
    let code = format!(
        r#"const c = new AbortController(); const p = fetch("https://x.test/start", {{ signal: c.signal }}); await arrived(); await arrived(); c.abort(); {}"#,
        caught("await p")
    );
    let outcome = value(&runtime, &code).await;
    assert_eq!(outcome["name"], json!("AbortError"));
    assert_eq!(outcome["isDom"], json!(true));
    let seen: Vec<String> = server.seen.lock().unwrap().iter().map(|r| r.url.clone()).collect();
    assert_eq!(seen, ["https://x.test/start", "https://x.test/hold"]);
    assert!(server.seen.lock().unwrap().iter().all(|r| r.timeout.is_none()));
    assert_eq!(server.given_up.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_what_is_no_signal_before_anything_else() {
    let server = Arc::new(Server::default());
    let (runtime, asked) = runtime(&server);
    for url in ["https://example.com/", "opencode:///api/info", "file:///etc/hosts", "https://user:pw@example.com/"] {
        for signal in ["123", "{}", "\"abort\"", "true", "[]", "0", "''", "false", "new Date(0)", "new Map()"] {
            // The body would be refused too: the signal is looked at first.
            let outcome = value(&runtime, &caught(&format!(r#"await fetch("{url}", {{ signal: {signal}, body: {{}} }})"#))).await;
            assert_eq!(outcome["isTypeError"], json!(true), "{url} {signal}");
            assert_eq!(outcome["message"], json!("fetch signal must be an AbortSignal."), "{url} {signal}");
        }
    }
    // A controller is no signal either, and can't be handed to the host at all.
    let outcome = value(&runtime, &caught(r#"await fetch("https://example.com/", { signal: new AbortController() })"#)).await;
    assert_eq!(outcome["isTypeError"], json!(true));
    assert_eq!(outcome["message"], json!("Argument 2 to fetch contains an AbortController, which cannot be passed to the host."));
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert_eq!(server.hits.load(Ordering::SeqCst), 0);

    // With a signal that is one, the checks follow in 2.7.0's order: a `file:` URL, credentials, then the body.
    let messages = value(
        &runtime,
        r#"
        const signal = new AbortController().signal, out = []
        for (const url of ["file:///etc/hosts", "https://user:pw@example.com/", "https://example.com/"]) {
            try { await fetch(url, { signal, body: {} }) } catch (e) { out.push(e.message) }
        }
        return out
        "#,
    )
    .await;
    assert_eq!(
        messages,
        json!([
            "fetch cannot be used for filesystem access.",
            "fetch cannot be used with credentials in the URL.",
            oc_codemode::web::BODY_REFUSED,
        ])
    );
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signal_ends_a_body_that_is_still_arriving() {
    let server = Arc::new(Server::default());
    let (runtime, _) = runtime(&server);
    let code = r#"
        const c = new AbortController()
        const r = await fetch("https://x.test/body", { signal: c.signal })
        const reader = r.body.getReader()
        const first = new TextDecoder().decode((await reader.read()).value)
        const next = reader.read()
        c.abort()
        const out = [r.status, first]
        try { await next; out.push('read') } catch (e) { out.push([e instanceof DOMException, e.name]) }
        // The body stays failed.
        try { await reader.read(); out.push('read') } catch (e) { out.push(e.name) }
        return out
    "#;
    assert_eq!(value(&runtime, code).await, json!([200, "first", [true, "AbortError"], "AbortError"]));
    assert_eq!(server.given_up.load(Ordering::SeqCst), 1);

    // A whole-body read fails the same way, with a timeout signal's reason.
    let code = r#"
        const r = await fetch("https://x.test/body", { signal: AbortSignal.timeout(50) })
        try { return await r.text() } catch (e) { return [e instanceof DOMException, e.name, e.message] }
    "#;
    assert_eq!(value(&runtime, code).await, json!([true, "TimeoutError", TIMED_OUT]));

    // A body that arrived whole is read as ever after its signal aborted.
    let code = r#"
        const c = new AbortController()
        const r = await fetch("https://x.test/plain", { signal: c.signal })
        const text = await r.text()
        c.abort()
        return [text, c.signal.aborted]
    "#;
    assert_eq!(value(&runtime, code).await, json!(["ok", true]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_run_gives_up_a_request_made_with_a_signal() {
    let server = Arc::new(Server::default());
    let (runtime, _) = runtime(&server);
    let run = {
        let runtime = runtime.clone();
        tokio::spawn(async move { runtime.execute(r#"await fetch("https://x.test/hold", { signal: new AbortController().signal })"#).await })
    };
    server.arrived.acquire().await.unwrap().forget();
    run.abort();
    let _ = run.await;
    // The run's thread gives the request up once it sees the cancellation.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while server.given_up.load(Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < deadline, "the request was never given up");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}
