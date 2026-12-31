//! opencode 2.7.0 API behaviour in a release build that the foundation batch brings: the flag route reports
//! `side_threads` in place of `no_project` and reads each flag from the highest-priority config document that sets
//! that key (#75956); `experimental.location.scratch` is gone while the scratch folders it made keep resolving
//! (#75716); and a timestamp outside the date range fails decoding (#75521). Bodies were checked against the 2.7.0
//! binary (the `foundation270` side-by-side group).

mod common;

use common::*;
use serde_json::{Value, json};

fn res(r: &Res) -> (u16, Value) {
    (r.status.as_u16(), r.json())
}

fn sub(h: &Harness, name: &str, experimental: Value) -> String {
    let dir = h.cwd.parent().unwrap().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("opencode.json"), json!({ "experimental": experimental }).to_string()).unwrap();
    dir.display().to_string()
}

fn global_config(h: &Harness, experimental: Value) {
    let path = h.cwd.parent().unwrap().join("config").join("opencode.jsonc");
    std::fs::write(path, json!({ "experimental": experimental }).to_string()).unwrap();
}

async fn flags(h: &Harness, directory: &str) -> Value {
    let r = h.req_in(Some(directory), "GET", "/api/experimental/flag", None).await;
    assert_eq!(r.status.as_u16(), 200, "{:?}", String::from_utf8_lossy(&r.body));
    r.json()["data"].clone()
}

/// A scratch folder as the removed `no_project` experiment left it: `<data>/scratch/<uuid v4>`.
fn scratch_folder(h: &Harness) -> std::path::PathBuf {
    let directory = h.cwd.parent().unwrap().join("data").join("scratch").join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

/// `server/test/flag.test.ts` (2.7.0): the route reports `full_codemode`, `mcp_apps`, `sidebar_multi_select` and
/// `side_threads` ("only reports allowlisted flags"), following the location's config; `tool_updates` is a flag the
/// route doesn't report, and `no_project` is no flag any more.
#[tokio::test]
async fn the_flag_route_reports_side_threads() {
    let h = harness();
    let off = json!({ "full_codemode": false, "mcp_apps": false, "sidebar_multi_select": false, "side_threads": false });
    assert_eq!(flags(&h, &h.dir()).await, off);
    let on = sub(&h, "on", json!({ "side_threads": true, "tool_updates": true, "no_project": true }));
    let data = flags(&h, &on).await;
    assert_eq!(data, json!({ "full_codemode": false, "mcp_apps": false, "sidebar_multi_select": false, "side_threads": true }));
    assert_eq!(
        data.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["full_codemode", "mcp_apps", "sidebar_multi_select", "side_threads"]
    );
    let only = sub(&h, "only", json!({ "no_project": true, "tool_updates": true }));
    assert_eq!(flags(&h, &only).await, off);
}

/// #75956: each flag comes from the highest-priority document that sets that key. A project's own `experimental`
/// block hides only the flags it names, so the global file's flags survive a project that sets `subagent_depth`
/// (2.6.7 read every flag from the project's block and reported them off), and the project's own `false` still wins.
#[tokio::test]
async fn a_project_experimental_block_hides_only_the_flags_it_sets() {
    let h = harness();
    global_config(&h, json!({ "mcp_apps": true, "side_threads": true, "sidebar_multi_select": false }));
    let depth = sub(&h, "depth", json!({ "subagent_depth": 2 }));
    let off = sub(&h, "off", json!({ "mcp_apps": false, "full_codemode": true }));
    let empty = sub(&h, "empty", json!({}));
    let global = json!({ "full_codemode": false, "mcp_apps": true, "sidebar_multi_select": false, "side_threads": true });
    assert_eq!(flags(&h, &h.dir()).await, global);
    assert_eq!(flags(&h, &depth).await, global);
    assert_eq!(flags(&h, &empty).await, global);
    assert_eq!(
        flags(&h, &off).await,
        json!({ "full_codemode": true, "mcp_apps": false, "sidebar_multi_select": false, "side_threads": true })
    );
    // Both documents are still listed with the block each wrote.
    let config = h.req_in(Some(&depth), "GET", "/api/config", None).await.json();
    let blocks: Vec<&Value> = config
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["type"] == json!("document"))
        .map(|entry| &entry["info"]["experimental"])
        .collect();
    assert_eq!(
        blocks,
        [&json!({ "mcp_apps": true, "sidebar_multi_select": false, "side_threads": true }), &json!({ "subagent_depth": 2 })],
        "{config}"
    );
}

/// #75716: `experimental.location.scratch` went with `no_project`, so it answers the empty 404 of an unknown route,
/// whether or not a config still names the flag, and makes no folder.
#[tokio::test]
async fn the_scratch_route_is_gone() {
    let h = harness();
    let on = sub(&h, "on", json!({ "no_project": true }));
    for dir in [h.dir(), on] {
        for (method, body) in [("POST", None), ("POST", Some(json!({ "x": 1 }))), ("GET", None)] {
            let r = h.req_in(Some(&dir), method, "/api/experimental/location/scratch", body).await;
            assert_eq!(r.status.as_u16(), 404, "{method} in {dir}");
            assert!(r.body.is_empty(), "{method} in {dir}: {:?}", String::from_utf8_lossy(&r.body));
        }
    }
    assert!(!h.cwd.parent().unwrap().join("data").join("scratch").exists());
    assert!(!oc_server::OPS.iter().any(|op| op.id == "experimental.location.scratch"));
}

/// 2.7.0 `server/test/scratch.test.ts` "sessions in scratch folders keep independent roots and can move to a listed
/// project": the removed `no_project` experiment started sessions in `<data>/scratch/<uuid>` folders, and they must
/// keep opening. Each folder is its own hidden `scratch-<uuid>` project; a session there can move to a real folder,
/// whose project is listed.
#[tokio::test]
async fn sessions_in_scratch_folders_keep_independent_roots_and_can_move_to_a_listed_project() {
    let h = harness();
    let target = h.cwd.parent().unwrap().join("target");
    std::fs::create_dir_all(&target).unwrap();
    let create = || async {
        let directory = scratch_folder(&h);
        let location = json!({ "directory": directory.display().to_string() });
        let session = h.post("/api/session", json!({ "location": location })).await.json()["data"].clone();
        assert_eq!(session["location"], location);
        assert_eq!(
            session["projectID"],
            json!(format!("scratch-{}", directory.file_name().unwrap().to_str().unwrap())),
            "{session}"
        );
        session
    };
    let first = create().await;
    let second = create().await;
    assert_ne!(first["location"]["directory"], second["location"]["directory"]);
    assert_ne!(first["projectID"], second["projectID"]);
    let ids = |r: Res| r.json().as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let listed = ids(h.get("/api/project?archived=true").await);
    assert!(!listed.iter().any(|id| id.starts_with("scratch-")), "{listed:?}");
    // Not a user-managed project: updating one is not found, as an unknown project is.
    let pid = first["projectID"].as_str().unwrap();
    let r = h.req("PATCH", &format!("/api/project/{pid}"), Some(json!({ "name": "x" }))).await;
    assert_eq!(r.status.as_u16(), 404);

    let id = first["id"].as_str().unwrap();
    let r = h.post(&format!("/api/session/{id}/move"), json!({ "directory": target.display().to_string() })).await;
    assert_eq!(r.status.as_u16(), 204, "{:?}", String::from_utf8_lossy(&r.body));
    let mut moved = Value::Null;
    for _ in 0..250 {
        moved = h.get(&format!("/api/session/{id}")).await.json()["data"].clone();
        if moved["location"]["directory"] == json!(target.display().to_string()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(moved["location"]["directory"], json!(target.display().to_string()));
    assert!(!moved["projectID"].as_str().unwrap().starts_with("scratch-"), "{moved}");
    let sid = second["id"].as_str().unwrap();
    assert_eq!(h.get(&format!("/api/session/{sid}")).await.json()["data"]["location"], second["location"]);
    let projects = h.get("/api/project").await.json();
    assert!(projects.as_array().unwrap().iter().any(|p| p["canonical"] == json!(target.display().to_string())), "{projects}");
}

/// A scratch folder resolves to its own project (2.7.0 `Project.resolve`: "Sessions started with the removed
/// no_project experiment each keep their own scratch folder and project"); one that isn't a UUID v4 folder right
/// under `<data>/scratch` is an ordinary folder.
#[tokio::test]
async fn scratch_folders_resolve_to_their_own_project() {
    let h = harness();
    let data = h.cwd.parent().unwrap().join("data");
    let directory = scratch_folder(&h);
    let name = directory.file_name().unwrap().to_str().unwrap().to_string();
    let resolved = oc_core::project::resolve(&directory).await;
    assert_eq!(resolved.id, format!("scratch-{name}"));
    let session = h.post("/api/session", json!({ "location": { "directory": directory.display().to_string() } })).await.json();
    assert_eq!(session["data"]["projectID"], json!(format!("scratch-{name}")));
    let row: (String, Option<String>) = h
        .app
        .db
        .with(|c| c.query_row("SELECT worktree, vcs FROM project WHERE id = ?", [format!("scratch-{name}")], |r| Ok((r.get(0)?, r.get(1)?))))
        .unwrap();
    assert_eq!(row, (directory.display().to_string(), None));
    for other in [data.join("scratch").join("not-a-uuid"), data.join("scratch").join("1b4e28ba-2fa1-11d2-883f-0016d3cca427")] {
        std::fs::create_dir_all(&other).unwrap();
        assert!(!oc_core::project::resolve(&other).await.id.starts_with("scratch-"));
    }
    let nested = directory.join("inner");
    std::fs::create_dir_all(&nested).unwrap();
    assert!(!oc_core::project::resolve(&nested).await.id.starts_with("scratch-"));
}

const MAX_DATE_MS: i64 = 8_640_000_000_000_000;

fn invalid_date(path: &str) -> (u16, Value) {
    (400, json!({ "_tag": "InvalidRequestError", "kind": "Payload", "message": format!("Invalid DateTime input\n  at {path}") }))
}

/// #75521 (`schema/test/schema.test.ts` "DateTimeUtcFromMillis rejects timestamps outside the DateTime range"),
/// through `session.view`: `idle` is accepted up to JavaScript's date limits and fails decoding past them, before the
/// session is looked up. 2.6.7 took any number.
#[tokio::test]
async fn a_view_time_outside_the_date_range_fails_decoding() {
    let h = harness();
    let sid = h.session().await;
    let view = format!("/api/session/{sid}/view");
    for idle in [json!(0), json!(1767139200000_i64), json!(MAX_DATE_MS), json!(-MAX_DATE_MS), json!(1767139200000.5)] {
        let r = h.post(&view, json!({ "idle": idle })).await;
        assert_eq!(r.status.as_u16(), 204, "{idle}: {:?}", String::from_utf8_lossy(&r.body));
    }
    for idle in [json!(MAX_DATE_MS + 1), json!(-MAX_DATE_MS - 1), json!(1e16), json!(-1e16)] {
        assert_eq!(res(&h.post(&view, json!({ "idle": idle })).await), invalid_date("[\"idle\"]"), "{idle}");
    }
    let missing = "/api/session/ses_000000000000aaaaaaaaaaaaaa/view";
    assert_eq!(res(&h.post(missing, json!({ "idle": 1e16 })).await), invalid_date("[\"idle\"]"));
    assert_eq!(h.post(missing, json!({ "idle": 0 })).await.status.as_u16(), 404);
}

/// #75521 through a session import: the session's and its messages' times decode the same way, so one past the date
/// limits is a 400 naming its path and nothing is imported, where 2.6.7 stored it.
#[tokio::test]
async fn an_import_with_a_time_outside_the_date_range_fails_decoding() {
    let h = harness();
    let sid = h.session().await;
    let exported = h.get(&format!("/api/experimental/session/{sid}/export")).await.json()["data"].clone();
    assert!(exported["info"]["time"]["created"].is_number(), "{exported}");
    let r = h.req("DELETE", &format!("/api/session/{sid}"), None).await;
    assert_eq!(r.status.as_u16(), 204);
    let import = |data: Value| async { h.post("/api/experimental/session/import", data).await };

    let mut data = exported.clone();
    data["info"]["time"]["created"] = json!(MAX_DATE_MS + 1);
    assert_eq!(res(&import(data).await), invalid_date("[\"info\"][\"time\"][\"created\"]"));
    let mut data = exported.clone();
    data["info"]["time"]["updated"] = json!(1e16);
    assert_eq!(res(&import(data).await), invalid_date("[\"info\"][\"time\"][\"updated\"]"));
    let mut data = exported.clone();
    data["info"]["time"]["archived"] = json!(-1e16);
    assert_eq!(res(&import(data).await), invalid_date("[\"info\"][\"time\"][\"archived\"]"));

    let user = |id: &str, created: Value| json!({ "type": "user", "id": id, "text": "hi", "time": { "created": created } });
    let mut data = exported.clone();
    data["messages"] = json!([user("msg_000000000001aaaaaaaaaaaaaa", json!(1)), user("msg_000000000002aaaaaaaaaaaaaa", json!(-MAX_DATE_MS - 1))]);
    assert_eq!(res(&import(data).await), invalid_date("[\"messages\"][1][\"time\"][\"created\"]"));
    assert_eq!(h.get(&format!("/api/session/{sid}")).await.status.as_u16(), 404);

    // At the limits it still imports.
    let mut data = exported.clone();
    data["info"]["time"]["created"] = json!(MAX_DATE_MS);
    data["messages"] = json!([user("msg_000000000001aaaaaaaaaaaaaa", json!(-MAX_DATE_MS))]);
    let r = import(data).await;
    assert_eq!(r.status.as_u16(), 200, "{:?}", String::from_utf8_lossy(&r.body));
    assert_eq!(h.get(&format!("/api/session/{sid}")).await.status.as_u16(), 200);
}

/// The statistics route answers its range as dates, so one past the date limits is 2.7.0's defect (a 500 with a
/// reference, as in 2.6.7) once the range itself is accepted; a range that ends before it starts is still the 400.
#[tokio::test]
async fn a_statistics_range_outside_the_date_range_is_a_defect() {
    let h = harness();
    let h = &h;
    let stats = |query: String| async move { h.get(&format!("/api/experimental/session/stats?{query}")).await };
    let r = stats(format!("from={}&to={MAX_DATE_MS}", MAX_DATE_MS - 1)).await;
    assert_eq!(r.status.as_u16(), 200, "{:?}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.json()["data"]["range"], json!({ "from": MAX_DATE_MS - 1, "to": MAX_DATE_MS }));
    let r = stats(format!("from={}&to={}", -MAX_DATE_MS, -MAX_DATE_MS + 1)).await;
    assert_eq!(r.json()["data"]["range"], json!({ "from": -MAX_DATE_MS, "to": -MAX_DATE_MS + 1 }));
    for query in [
        format!("from={}&to={}", MAX_DATE_MS - 1, MAX_DATE_MS + 1),
        format!("from={}&to={}", -MAX_DATE_MS - 1, -MAX_DATE_MS),
        format!("from={}&to={}", MAX_DATE_MS + 1, MAX_DATE_MS + 2),
        "from=9999999999999998&to=1e16".to_string(),
        "from=-1e16&to=-9999999999999998".to_string(),
    ] {
        let r = stats(query.clone()).await;
        assert_eq!(r.status.as_u16(), 500, "{query}: {:?}", String::from_utf8_lossy(&r.body));
        let body = r.json();
        assert_eq!(body["_tag"], json!("UnknownError"), "{query}");
        assert_eq!(body["message"], json!("Server failed to handle the request. Check server logs for details."), "{query}");
        assert!(body["ref"].is_string(), "{query}");
    }
    let r = stats(format!("from={}&to={}", MAX_DATE_MS + 2, MAX_DATE_MS + 1)).await;
    assert_eq!(res(&r), (400, json!({ "_tag": "InvalidRequestError", "message": "Stats range must end after it starts" })));
}
