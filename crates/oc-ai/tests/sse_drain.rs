//! Draining a response body after its terminal frame (opencode 2.7.0, #76914; upstream `test/sse-drain.test.ts`).
//! A provider that sends `[DONE]` and only later the chunked terminator `0\r\n\r\n` used to cost a new connection
//! per request: the body was dropped unfinished. It is now read on in the background, for up to a second and
//! 64 KiB, so the connection goes back to the pool.
//!
//! The tests share the process-wide count of drains in flight, so they run one at a time.

#[path = "common/http_mock.rs"]
mod http_mock;

use futures::StreamExt;
use oc_ai::protocols::google_interactions as gi;
use oc_ai::route::auth;
use oc_ai::route::transport::{drainable, drains_in_flight, DRAIN_MAX_BYTES, DRAIN_TIMEOUT};
use oc_ai::*;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;

/// Long enough for a loaded machine; nothing here waits this long unless it is broken.
const PATIENCE: Duration = Duration::from_secs(60);

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn chunk(data: &str) -> String {
    format!("{:x}\r\n{data}\r\n", data.len())
}

fn chat_payload() -> String {
    let delta = json!({"id": "chatcmpl-1", "choices": [{"index": 0, "delta": {"role": "assistant", "content": "hi"}, "finish_reason": null}]});
    let finish = json!({"id": "chatcmpl-1", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
    format!("data: {delta}\n\ndata: {finish}\n\ndata: [DONE]\n\n")
}

fn interactions_payload() -> String {
    [
        json!({"event_type": "interaction.created", "interaction": {"object": "interaction", "model": "gemini-3.8-flash"}}),
        json!({"event_type": "step.start", "index": 0, "step": {"type": "model_output"}}),
        json!({"event_type": "step.delta", "index": 0, "delta": {"type": "text", "text": "hi"}}),
        json!({"event_type": "step.stop", "index": 0}),
        json!({"event_type": "interaction.completed", "interaction": {"object": "interaction", "status": "completed", "model": "gemini-3.8-flash"}}),
    ]
    .iter()
    .map(|event: &Value| format!("event: {}\ndata: {event}\n\n", event["event_type"].as_str().unwrap()))
    .collect()
}

struct Server {
    url: String,
    connections: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
    first_closed: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Answers every request on a connection with `payload` as one chunk of a chunked body, then writes `trailer`
/// (when there is one) a moment later. The body is never finished otherwise.
async fn start(payload: String, trailer: Option<String>) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let connections = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(AtomicUsize::new(0));
    let first_closed = Arc::new(Notify::new());
    let (opened, ended, signal) = (connections.clone(), closed.clone(), first_closed.clone());
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            opened.fetch_add(1, Ordering::SeqCst);
            let (payload, trailer, ended, signal) = (payload.clone(), trailer.clone(), ended.clone(), signal.clone());
            tokio::spawn(async move {
                while http_mock::read_request(&mut socket).await.is_some() {
                    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: keep-alive\r\n\r\n";
                    if socket.write_all(format!("{head}{}", chunk(&payload)).as_bytes()).await.is_err() || socket.flush().await.is_err() {
                        break;
                    }
                    if let Some(trailer) = &trailer {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        if socket.write_all(trailer.as_bytes()).await.is_err() || socket.flush().await.is_err() {
                            break;
                        }
                    }
                }
                ended.fetch_add(1, Ordering::SeqCst);
                signal.notify_one();
            });
        }
    });
    Server { url, connections, closed, first_closed, task }
}

fn chat(base: &str) -> LLMRequest {
    let settings = json!({"apiKey": "test", "baseURL": format!("{base}/v1")});
    let model = oc_ai::providers::language_model("@opencode/ai/providers/openai-compatible", "fixture-model", settings.as_object().unwrap()).unwrap();
    LLMRequest::new(model).prompt("hi")
}

/// Every drain has ended, and the tasks its last read woke have run: the client hands a connection back to its pool
/// from a task of its own once the body is read to the end.
async fn drained() {
    tokio::time::timeout(PATIENCE, async {
        while drains_in_flight() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the drains end");
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

// "reuses one HTTP/1.1 connection when 0\r\n\r\n arrives after [DONE]"
#[tokio::test]
async fn reuses_one_connection_when_the_terminator_arrives_after_done() {
    let _serial = SERIAL.lock().await;
    let server = start(chat_payload(), Some("0\r\n\r\n".into())).await;
    let client = Client::new();
    for _ in 0..5 {
        let response = client.generate(chat(&server.url), Default::default()).await.unwrap();
        assert_eq!(response.finish_reason.normalized, FinishReason::Stop);
        assert_eq!(response.text(), "hi");
        drained().await;
    }
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

// "reuses one HTTP/1.1 connection for Google Interactions when 0\r\n\r\n arrives after interaction.completed"
#[tokio::test]
async fn reuses_one_connection_for_interactions_when_the_terminator_arrives_after_the_completion() {
    let _serial = SERIAL.lock().await;
    let trailer = format!("{}0\r\n\r\n", chunk("event: done\ndata: [DONE]\n\n"));
    let server = start(interactions_payload(), Some(trailer)).await;
    let client = Client::new();
    for _ in 0..5 {
        let model = gi::route().base_url(Some(format!("{}/v1beta", server.url))).auth(auth::none()).model("gemini-3.8-flash").unwrap();
        let response = client.generate(LLMRequest::new(model).prompt("hi"), Default::default()).await.unwrap();
        assert_eq!(response.finish_reason.normalized, FinishReason::Stop);
        drained().await;
    }
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

// "returns immediately when 0\r\n\r\n never arrives and closes after the drain timeout"
#[tokio::test]
async fn returns_at_once_when_the_terminator_never_arrives_and_closes_after_the_drain_timeout() {
    let _serial = SERIAL.lock().await;
    let server = start(chat_payload(), None).await;
    let closed = server.first_closed.clone();
    let response = Client::new().generate(chat(&server.url), Default::default()).await.unwrap();
    let returned = tokio::time::Instant::now();
    assert_eq!(response.finish_reason.normalized, FinishReason::Stop);
    // The response is back while the body is still being read.
    assert_eq!(drains_in_flight(), 1);
    assert_eq!(server.closed.load(Ordering::SeqCst), 0);
    tokio::time::timeout(PATIENCE, closed.notified()).await.expect("the connection closes");
    assert_eq!(server.closed.load(Ordering::SeqCst), 1);
    // Not before the drain gave up (the clock started a little before `returned`).
    assert!(returned.elapsed() >= DRAIN_TIMEOUT - Duration::from_millis(100), "{:?}", returned.elapsed());
    drained().await;
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

// "aborts immediately when cancelled before the terminal event"
#[tokio::test]
async fn closes_at_once_when_cancelled_before_the_terminal_frame() {
    let _serial = SERIAL.lock().await;
    let delta = json!({"id": "chatcmpl-1", "choices": [{"index": 0, "delta": {"role": "assistant", "content": "hi"}, "finish_reason": null}]});
    let server = start(format!("data: {delta}\n\n"), None).await;
    let closed = server.first_closed.clone();
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut stream = Client::new().stream(chat(&server.url), cancel.clone()).await.unwrap();
    let mut saw_delta = false;
    while let Some(event) = stream.next().await {
        match event {
            Ok(LLMEvent::TextDelta { .. }) => {
                saw_delta = true;
                cancel.cancel();
            }
            Ok(_) => {}
            // The abort.
            Err(_) => break,
        }
    }
    drop(stream);
    assert!(saw_delta);
    // Nothing is drained: the body never reached a terminal frame.
    assert_eq!(drains_in_flight(), 0);
    tokio::time::timeout(PATIENCE, closed.notified()).await.expect("the connection closes");
    assert_eq!(server.closed.load(Ordering::SeqCst), 1);
}

/// A body of `first`, then 16 KiB chunks for ever. Counts the reads after the first and says when it is dropped.
fn endless(first: &'static [u8], pulls: Arc<AtomicUsize>, dropped: Arc<Notify>) -> futures::stream::BoxStream<'static, Result<bytes::Bytes, AIError>> {
    struct OnDrop(Arc<Notify>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }
    let guard = OnDrop(dropped);
    futures::stream::once(async move { Ok(bytes::Bytes::from_static(first)) })
        .chain(futures::stream::unfold((pulls, guard), |(pulls, guard)| async move {
            pulls.fetch_add(1, Ordering::SeqCst);
            Some((Ok(bytes::Bytes::from(vec![0x78u8; 16 * 1024])), (pulls, guard)))
        }))
        .boxed()
}

// "stops draining and cancels the body once trailing bytes reach the 64 KiB cap"
#[tokio::test]
async fn stops_draining_once_the_trailing_bytes_reach_the_cap() {
    let _serial = SERIAL.lock().await;
    assert_eq!((DRAIN_MAX_BYTES, DRAIN_TIMEOUT), (64 * 1024, Duration::from_secs(1)));
    let (pulls, dropped) = (Arc::new(AtomicUsize::new(0)), Arc::new(Notify::new()));
    let (mut body, terminal) = drainable(endless(b"data: [DONE]\n\n", pulls.clone(), dropped.clone()));
    assert!(body.next().await.unwrap().is_ok());
    terminal.mark();
    drop(body);
    assert_eq!(drains_in_flight(), 1);
    tokio::time::timeout(PATIENCE, dropped.notified()).await.expect("the body is dropped");
    assert_eq!(pulls.load(Ordering::SeqCst), 4);
    drained().await;
}

// A body dropped before its terminal frame, or one already read to its end, is not read on.
#[tokio::test]
async fn drains_only_an_unfinished_body_past_its_terminal_frame() {
    let _serial = SERIAL.lock().await;
    let (pulls, dropped) = (Arc::new(AtomicUsize::new(0)), Arc::new(Notify::new()));
    let (mut body, _terminal) = drainable(endless(b"data: {}\n\n", pulls.clone(), dropped.clone()));
    assert!(body.next().await.unwrap().is_ok());
    drop(body);
    assert_eq!(drains_in_flight(), 0);
    tokio::time::timeout(PATIENCE, dropped.notified()).await.expect("the body is dropped");
    assert_eq!(pulls.load(Ordering::SeqCst), 0);

    let whole = futures::stream::iter([Ok(bytes::Bytes::from_static(b"data: [DONE]\n\n"))]).boxed();
    let (mut body, terminal) = drainable(whole);
    assert!(body.next().await.unwrap().is_ok());
    assert!(body.next().await.is_none());
    terminal.mark();
    drop(body);
    assert_eq!(drains_in_flight(), 0);

    // A read failure ends the body too.
    let failing = futures::stream::iter([Ok(bytes::Bytes::from_static(b"data: [DONE]\n\n")), Err(AIError::invalid_output("test", "broken"))]).boxed();
    let (mut body, terminal) = drainable(failing);
    assert!(body.next().await.unwrap().is_ok());
    assert!(body.next().await.unwrap().is_err());
    terminal.mark();
    drop(body);
    assert_eq!(drains_in_flight(), 0);
}
