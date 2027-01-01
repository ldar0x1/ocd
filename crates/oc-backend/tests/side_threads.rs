//! opencode 2.7.0's `/btw` side threads over the API (#69799): `experimental.session.side.create`, `.list` and
//! `.metadata`, served whatever `side_threads` says; a thread out of the session list, deleted and moved with its
//! session; and session-runner.test.ts "a side thread copies the history from the latest summary on and is listed
//! only with its session" as the routes show it.

mod common;

use common::*;
use serde_json::{json, Value};

const MISSING: &str = "ses_000000000000aaaaaaaaaaaaaa";
const SIDE_KEY: &str = "$opencode_experimental_side";

/// A message the session has read (admitted without a turn, then delivered).
async fn say(h: &Harness, session: &str, text: &str) {
    let r = h.post(&format!("/api/session/{session}/prompt"), json!({ "text": text, "resume": false })).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    h.promote(session).await;
}

async fn side(h: &Harness, session: &str, question: &str) -> Value {
    let r = h.post(&format!("/api/experimental/session/{session}/side"), json!({ "question": question })).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    r.json()["data"].clone()
}

async fn listed(h: &Harness, query: &str) -> Vec<String> {
    let r = h.get(&format!("/api/session{query}")).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    let body = r.json();
    let items = body["data"].as_array().or_else(|| body["data"]["items"].as_array()).cloned().unwrap_or_default();
    items.iter().map(|s| s["id"].as_str().unwrap().to_string()).collect()
}

async fn sides(h: &Harness, session: &str) -> Vec<String> {
    let r = h.get(&format!("/api/experimental/session/{session}/side")).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    r.json()["data"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap().to_string()).collect()
}

async fn side_metadata(h: &Harness, session: &str) -> Value {
    let r = h.get(&format!("/api/experimental/session/{session}/side/metadata")).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    r.json()
}

/// Everything the thread was given to read, delivered or still waiting: (type, text, metadata).
async fn given(h: &Harness, session: &str) -> Vec<(String, String, Value)> {
    let mut out = Vec::new();
    for (_, message) in h.app.db.session_messages(session).unwrap() {
        let message = serde_json::to_value(&message).unwrap();
        out.push((message["type"].as_str().unwrap().to_string(), message["text"].as_str().unwrap_or_default().to_string(), message["metadata"].clone()));
    }
    for item in oc_core::inbox::list(&h.app.bus, session).unwrap() {
        out.push((item.kind.clone(), item.payload["text"].as_str().unwrap_or_default().to_string(), item.payload["metadata"].clone()));
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_side_routes() {
    let h = harness();
    let main = h.session().await;

    // Nothing to copy, nothing to ask, nobody to ask.
    let r = h.post(&format!("/api/experimental/session/{main}/side"), json!({ "question": "Anything?" })).await;
    assert_eq!(
        (r.status.as_u16(), r.json()),
        (400, json!({ "_tag": "InvalidRequestError", "message": format!("Cannot fork empty session: {main}"), "kind": "empty_session" }))
    );
    let r = h.post(&format!("/api/experimental/session/{MISSING}/side"), json!({ "question": "Anything?" })).await;
    assert_eq!((r.status.as_u16(), r.json()["_tag"].clone()), (404, json!("SessionNotFoundError")));
    for body in [json!({ "question": "" }), json!({}), json!({ "question": 5 })] {
        let r = h.post(&format!("/api/experimental/session/{main}/side"), body.clone()).await;
        assert_eq!((r.status.as_u16(), r.json()["_tag"].clone()), (400, json!("InvalidRequestError")), "{body}");
    }
    for path in ["side", "side/metadata"] {
        let r = h.get(&format!("/api/experimental/session/{MISSING}/{path}")).await;
        assert_eq!((r.status.as_u16(), r.json()["_tag"].clone()), (404, json!("SessionNotFoundError")), "{path}");
    }
    assert!(sides(&h, &main).await.is_empty());
    assert_eq!(side_metadata(&h, &main).await, json!({ "data": null }));

    say(&h, &main, "First question").await;
    let mut events = h.app.bus.subscribe();
    let thread = side(&h, &main, "Why that\n  approach?").await;
    let id = thread["id"].as_str().unwrap().to_string();
    assert_eq!(thread["title"], json!("Why that approach?"));
    assert_eq!(thread["fork"]["sessionID"], json!(main));
    assert_eq!(thread["fork"].as_object().unwrap().keys().collect::<Vec<_>>(), ["sessionID", "boundary"]);
    assert!(thread.get("metadata").is_none() && thread.get("parentID").is_none(), "{thread}");

    // `session.forked` says it is a side fork in its publish metadata, from the session's location.
    let forked = loop {
        let event = events.try_recv().expect("session.forked was published");
        if event.kind == "session.forked" {
            break event;
        }
    };
    assert_eq!(serde_json::to_value(&forked.metadata).unwrap(), json!({ "sideThread": true }));
    assert_eq!(forked.location.as_ref().map(|l| l.directory.clone()), Some(h.dir()));
    assert_eq!(forked.data["parentID"], json!(main));

    // The thread reads the copied history, the side-thread notice, then the question: no fork notice.
    let read = given(&h, &id).await;
    let texts: Vec<(&str, &str)> = read.iter().map(|(kind, text, _)| (kind.as_str(), text.as_str())).filter(|(kind, _)| *kind == "user" || *kind == "synthetic").collect();
    assert_eq!(texts, [("user", "First question"), ("synthetic", oc_core::side::NOTICE), ("user", "Why that\n  approach?")], "{read:#?}");
    assert_eq!(read.iter().find(|(kind, ..)| kind == "synthetic").unwrap().2, json!({ "notice": "side-thread" }));
    assert!(!read.iter().any(|(_, text, _)| text.contains("<fork-notice>")));

    // Listed with its session only.
    assert_eq!(sides(&h, &main).await, [id.clone()]);
    assert!(sides(&h, &id).await.is_empty());
    for query in ["", "?parentID=null", &format!("?directory={}", enc(&h.dir()))] {
        let ids = listed(&h, query).await;
        assert!(ids.contains(&main) && !ids.contains(&id), "{query}: {ids:?}");
    }
    // A thread that has selected no agent or model says so with nulls, as 2.7.0's encoder does.
    assert_eq!(side_metadata(&h, &id).await, json!({ "data": { "mainSessionID": main, "agent": null, "model": null } }));
    assert_eq!(side_metadata(&h, &main).await, json!({ "data": null }));

    // The thread's own selection is what the route reports, not the main session's.
    let r = h.post(&format!("/api/session/{id}/agent"), json!({ "agent": "plan" })).await;
    assert_eq!(r.status, 204, "{:?}", String::from_utf8_lossy(&r.body));
    assert_eq!(side_metadata(&h, &id).await, json!({ "data": { "mainSessionID": main, "agent": "plan", "model": null } }));
    assert_ne!(h.get(&format!("/api/session/{main}")).await.json()["data"]["agent"], json!("plan"));

    // Metadata never shows the mark and can't clear it.
    let r = h.req("PATCH", &format!("/api/session/{id}"), Some(json!({ "metadata": { "note": "keep", SIDE_KEY: false } }))).await;
    assert!(r.status.is_success(), "{:?}", String::from_utf8_lossy(&r.body));
    assert_eq!(h.get(&format!("/api/session/{id}")).await.json()["data"]["metadata"], json!({ "note": "keep" }));
    assert_eq!(side_metadata(&h, &id).await["data"]["mainSessionID"], json!(main));

    // A fork of a thread is an ordinary session: listed, and no metadata makes it a thread. An ordinary fork of the
    // main session and a subagent are none either.
    let r = h.post(&format!("/api/session/{id}/fork"), json!({})).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    let promoted = r.json()["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(r.json()["data"]["metadata"], json!({ "note": "keep" }));
    assert_eq!(side_metadata(&h, &promoted).await, json!({ "data": null }));
    let r = h.req("PATCH", &format!("/api/session/{promoted}"), Some(json!({ "metadata": { "note": "keep", SIDE_KEY: true } }))).await;
    assert!(r.status.is_success());
    assert_eq!(h.get(&format!("/api/session/{promoted}")).await.json()["data"]["metadata"], json!({ "note": "keep" }));
    assert_eq!(side_metadata(&h, &promoted).await, json!({ "data": null }));
    assert!(listed(&h, "").await.contains(&promoted));
    let r = h.post(&format!("/api/session/{main}/fork"), json!({})).await;
    let plain = r.json()["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(side_metadata(&h, &plain).await, json!({ "data": null }));
    assert!(given(&h, &plain).await.iter().any(|(_, text, _)| text.contains("<fork-notice>")), "an ordinary fork keeps its notice");
    let r = h.post("/api/session", json!({ "parentID": main })).await;
    let child = r.json()["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(side_metadata(&h, &child).await, json!({ "data": null }));
    let r = h.post("/api/session", json!({ "metadata": { SIDE_KEY: true, "b": 2 } })).await;
    assert_eq!(r.json()["data"]["metadata"], json!({ "b": 2 }));
    assert_eq!(sides(&h, &main).await, [id.clone()]);

    // The mark as it is stored. A thread another binary made on the same database carries the same one, and is no
    // ordinary session here either; a session that is no fork is listed whatever its stored metadata says.
    let stored: String =
        h.app.db.with(|c| c.query_row("SELECT metadata FROM session_v2 WHERE id = ?", [&id], |r| r.get::<_, String>(0))).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&stored).unwrap(), json!({ "note": "keep", SIDE_KEY: true }));
    let mark = |session: &str| {
        h.app.db.with(|c| c.execute("UPDATE session_v2 SET metadata = ? WHERE id = ?", [json!({ SIDE_KEY: true }).to_string(), session.to_string()])).unwrap();
    };
    let r = h.post(&format!("/api/session/{main}/fork"), json!({})).await;
    let foreign = r.json()["data"]["id"].as_str().unwrap().to_string();
    assert!(listed(&h, "").await.contains(&foreign));
    mark(&foreign);
    assert!(!listed(&h, "").await.contains(&foreign));
    assert_eq!(side_metadata(&h, &foreign).await["data"]["mainSessionID"], json!(main));
    assert!(h.get(&format!("/api/session/{foreign}")).await.json()["data"].get("metadata").is_none());
    let lone = h.session().await;
    mark(&lone);
    assert!(listed(&h, "").await.contains(&lone));
    assert_eq!(side_metadata(&h, &lone).await, json!({ "data": null }));
    assert_eq!(sides(&h, &main).await.len(), 2);

    // Threads of a thread list under it, newest first.
    let second = side(&h, &main, &format!("And then? {}", "x".repeat(90))).await;
    let second_id = second["id"].as_str().unwrap().to_string();
    assert_eq!(second["title"].as_str().unwrap().encode_utf16().count(), 80);
    assert!(second["title"].as_str().unwrap().ends_with('…'));
    let nested = side(&h, &id, "Deeper?").await["id"].as_str().unwrap().to_string();
    let all = sides(&h, &main).await;
    assert_eq!(all.len(), 3);
    assert!(all.contains(&id) && all.contains(&second_id) && all.contains(&foreign));
    assert_eq!(sides(&h, &id).await, [nested.clone()]);
    assert_eq!(side_metadata(&h, &nested).await["data"]["mainSessionID"], json!(id));

    // Deleting a session deletes its threads, and theirs; the ordinary forks stay.
    let r = h.req("DELETE", &format!("/api/session/{main}"), None).await;
    assert_eq!(r.status, 204, "{:?}", String::from_utf8_lossy(&r.body));
    for gone in [&main, &id, &second_id, &nested, &child, &foreign] {
        assert_eq!(h.get(&format!("/api/session/{gone}")).await.status, 404, "{gone}");
    }
    for kept in [&promoted, &plain, &lone] {
        assert_eq!(h.get(&format!("/api/session/{kept}")).await.status, 200, "{kept}");
    }
}

/// `Session.move` (2.7.0): a session's threads in its directory move with it; one that has moved elsewhere stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn threads_move_with_their_session() {
    let h = harness();
    let root = h.cwd.parent().unwrap().to_path_buf();
    let (source, other, destination) = (root.join("source"), root.join("other"), root.join("destination"));
    for dir in [&source, &other, &destination] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let r = h.post("/api/session", json!({ "location": { "directory": source.display().to_string() } })).await;
    let main = r.json()["data"]["id"].as_str().unwrap().to_string();
    say(&h, &main, "First question").await;
    let here = side(&h, &main, "Here?").await["id"].as_str().unwrap().to_string();
    let away = side(&h, &main, "Away?").await["id"].as_str().unwrap().to_string();
    let r = h.post(&format!("/api/session/{away}/move"), json!({ "directory": other.display().to_string() })).await;
    assert_eq!(r.status, 204, "{:?}", String::from_utf8_lossy(&r.body));

    let r = h.post(&format!("/api/session/{main}/move"), json!({ "directory": destination.display().to_string() })).await;
    assert_eq!(r.status, 204, "{:?}", String::from_utf8_lossy(&r.body));
    let directory = |id: String| {
        let h = &h;
        async move { h.get(&format!("/api/session/{id}")).await.json()["data"]["location"]["directory"].clone() }
    };
    assert_eq!(directory(main.clone()).await, json!(destination.display().to_string()));
    assert_eq!(directory(here.clone()).await, json!(destination.display().to_string()));
    assert_eq!(directory(away.clone()).await, json!(other.display().to_string()));
    // Still its threads, wherever they are.
    let both = sides(&h, &main).await;
    assert!(both.contains(&here) && both.contains(&away), "{both:?}");
}
