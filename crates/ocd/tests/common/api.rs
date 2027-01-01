//! A fake API server on loopback for the commands that take `--server`.

use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use axum::{Router, body::Body, response::Response};
use serde_json::{Value, json};

/// A request as the fake API saw it, its query decoded.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    /// `null` without a JSON body.
    pub body: Value,
}

pub type Reply = Arc<dyn Fn(&str, &str, &str) -> Option<Value> + Send + Sync>;

/// A fake API: `/api/info` answers, `reply(method, path, query)` decides the rest (`None` is a 204), and every
/// request is logged.
pub fn start(reply: Reply) -> (u16, Arc<Mutex<Vec<Request>>>) {
    start_with(Arc::new(move |r| match reply(&r.method, &r.path, &r.query) {
        Some(v) => (200, v),
        None => (204, Value::Null),
    }))
}

/// [`start`] with the whole request given and a status with the answer (a `null` body is an empty one).
pub fn start_with(reply: Arc<dyn Fn(&Request) -> (u16, Value) + Send + Sync>) -> (u16, Arc<Mutex<Vec<Request>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    let app = Router::new().fallback(move |request: axum::extract::Request| {
        let reply = reply.clone();
        let log = log.clone();
        async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap_or_default();
            let request = Request {
                method: parts.method.to_string(),
                path: parts.uri.path().to_string(),
                query: parts.uri.query().map(urlencoding_decode).unwrap_or_default(),
                body: serde_json::from_slice(&body).unwrap_or(Value::Null),
            };
            log.lock().unwrap().push(request.clone());
            let (status, body) = if request.path == "/api/info" {
                (200, json!({"version": "test", "pid": 0, "urls": [], "paths": {"tmp": "/tmp"}}))
            } else {
                reply(&request)
            };
            let response = Response::builder().status(status);
            if body.is_null() {
                return response.body(Body::empty()).unwrap();
            }
            response.header("content-type", "application/json").body(Body::from(body.to_string())).unwrap()
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let l = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(l, app).await.unwrap();
        });
    });
    (port, requests)
}

fn urlencoding_decode(q: &str) -> String {
    url::form_urlencoded::parse(q.as_bytes()).map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
}

pub fn located(data: Value) -> Value {
    json!({"location": {"directory": "/workspace", "project": {"id": "proj_test", "directory": "/workspace"}}, "data": data})
}
