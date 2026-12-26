//! opencode 2.6.7 server fixes: listing a session's pending permissions doesn't boot a location that isn't live
//! (#72908), and a prompt that races a session delete fails with `Session.NotFoundError` (404) instead of a
//! foreign-key defect (#73163).

mod common;

use common::*;
use serde_json::{Value, json};

/// `server/test/session-permission-list.test.ts` (2.6.7): "lists no pending permissions for a Session whose Location
/// is not live, and does not boot it". A subagent whose worktree was deleted must not boot or 404.
#[tokio::test]
async fn the_permission_list_of_a_session_whose_location_is_not_live_is_empty() {
    let h = harness();
    let deleted = h.root.path().join("deleted");
    std::fs::create_dir_all(&deleted).unwrap();
    let directory = deleted.display().to_string();
    let created = h.post("/api/session", json!({ "location": { "directory": directory } })).await;
    assert_eq!(created.status, 200, "{:?}", String::from_utf8_lossy(&created.body));
    let orphan = created.json()["data"]["id"].as_str().unwrap().to_string();
    std::fs::remove_dir_all(&deleted).unwrap();
    if h.engine.locations.is_live(&directory) {
        h.engine.locations.evict(&directory).await;
    }
    let r = h.get(&format!("/api/session/{orphan}/permission")).await;
    assert_eq!((r.status.as_u16(), r.json()), (200, json!({ "data": [] })));
    assert!(!h.engine.locations.is_live(&directory), "listing booted the location");

    // An unknown session is still a 404.
    let r = h.get("/api/session/ses_000000000000aaaaaaaaaaaaaa/permission").await;
    assert_eq!(r.status.as_u16(), 404);
}

/// `session-remove.test.ts` (2.6.7): "returns NotFoundError instead of a foreign-key defect when prompt races remove".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_racing_a_delete_is_a_404() {
    let h = harness();
    for i in 0..10 {
        let id = h.session().await;
        let prompt = format!("/api/session/{id}/prompt");
        let remove = format!("/api/session/{id}");
        let (removed, prompted) = tokio::join!(
            h.req("DELETE", &remove, None),
            h.post(&prompt, json!({ "text": format!("race-{i}"), "resume": false })),
        );
        assert_eq!(removed.status.as_u16(), 204, "{:?}", String::from_utf8_lossy(&removed.body));
        if prompted.status.as_u16() != 200 {
            let body: Value = prompted.json();
            assert_eq!((prompted.status.as_u16(), body["_tag"].clone()), (404, json!("SessionNotFoundError")), "{body}");
        }
    }
}
