//! Session history (`core/session/history.ts`), ported from `session-compaction.test.ts` and
//! `session-native.test.ts`: a summary's kept text is rebuilt from `metadata.keepID` (or read from what a
//! pre-v2.1 row stored), and a native window only replays on the model that made it.

use oc_ai::types::{ContentPart, Role};
use oc_core::history::{self, Boundary};
use oc_core::lower::to_llm_messages;
use oc_core::recent_text::kept;
use oc_schema::event::SessionEvent;
use oc_schema::message::CompactionReason;
use oc_schema::types::*;
use oc_schema::{id, Message};
use oc_storage::projector::Committing;
use oc_storage::Database;
use serde_json::{json, Value};

fn commit(db: &Database, e: SessionEvent) -> String {
    let eid = id::event();
    db.commit_session_event(Committing { id: &eid, created: 1, metadata: None, event: &e, media: false, part_rows: false }).unwrap();
    eid
}

fn model() -> ModelRef {
    ModelRef { id: "gpt".into(), provider_id: "openai".into(), variant: None }
}

fn setup() -> (Database, String) {
    let db = Database::memory().unwrap();
    db.with(|c| {
        c.execute(
            "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]')",
            [],
        )
    })
    .unwrap();
    let sid = id::session();
    commit(
        &db,
        SessionEvent::Created {
            session_id: sid.clone(),
            project_id: "global".into(),
            location: LocationRef { directory: "/project".into(), workspace_id: None },
            subpath: None,
            parent_id: None,
            slug: "native".into(),
            title: None,
            agent: None,
            model: None,
            metadata: None,
            permissions: None,
            version: "test".into(),
        },
    );
    (db, sid)
}

/// Appends a row at the next sequence, as projection would.
fn store(db: &Database, session: &str, kind: &str, data: Value) -> String {
    let seq = db.session_seq(session).unwrap() + 1;
    let mid = id::message();
    db.with(|c| {
        c.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, ?, ?, ?, 0, 0, ?)",
            rusqlite::params![mid, session, kind, seq, data.to_string()],
        )?;
        oc_storage::projector::reserve_seq(c, session, seq)
    })
    .unwrap();
    mid
}

fn user(db: &Database, session: &str, text: &str) -> String {
    store(db, session, "user", json!({ "time": { "created": 0 }, "text": text }))
}

fn compact(db: &Database, session: &str, native: Option<Value>, by: ModelRef, keep: Option<&str>) {
    compact_with(db, session, native, by, keep, None)
}

fn compact_with(db: &Database, session: &str, native: Option<Value>, by: ModelRef, keep: Option<&str>, credential: Option<&str>) {
    let metadata = keep.map(|k| json!({ "keepID": k }).as_object().unwrap().clone());
    let eid = id::event();
    let event = SessionEvent::CompactionEnded {
        session_id: session.into(),
        reason: CompactionReason::Manual,
        model: Some(by),
        credential_id: credential.map(String::from),
        text: if native.is_some() { String::new() } else { "local summary".into() },
        native: native.map(|n| n.as_object().unwrap().clone()),
        cost: None,
        tokens: None,
    };
    db.commit_session_event(Committing { id: &eid, created: 1, metadata: metadata.as_ref(), event: &event, media: false, part_rows: false }).unwrap();
}

fn window() -> Value {
    json!({ "messages": [{ "role": "assistant", "content": [{ "type": "compaction", "provider": "openai", "encrypted": "opaque" }] }] })
}

fn texts(messages: &[Message]) -> Vec<String> {
    to_llm_messages(messages, &model(), None)
        .into_iter()
        .map(|m| {
            m.content
                .iter()
                .map(|p| match p {
                    ContentPart::Text(t) => t.text.clone(),
                    ContentPart::Compaction(c) => format!("<{}>", c.encrypted.clone().unwrap_or_default()),
                    _ => String::new(),
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .collect()
}

#[test]
fn summaries_written_before_kept_message_references_keep_their_stored_recent_text() {
    let (db, sid) = setup();
    user(&db, &sid, "Kept question");
    store(
        &db,
        &sid,
        "compaction",
        json!({
            "status": "completed",
            "reason": "auto",
            "summary": "## Objective\n- legacy",
            "recent": "[User]: Kept question as flattened then",
            "time": { "created": 0 },
        }),
    );
    let context = history::load(&db, &sid, Boundary::Latest).unwrap();
    assert_eq!(context.len(), 1);
    assert_eq!(kept(&context[0]), "[User]: Kept question as flattened then");
    let encoded = serde_json::to_value(&context[0]).unwrap();
    assert!(encoded.get("recent").is_none());
    assert_eq!(encoded["metadata"], json!({ "recent": "[User]: Kept question as flattened then" }));
}

#[test]
fn rebuilds_kept_text_from_keep_id_and_forks_rebuild_it_too() {
    let (db, sid) = setup();
    user(&db, &sid, "Earlier question");
    let keep = user(&db, &sid, "Kept question");
    compact(&db, &sid, None, model(), Some(&keep));
    let parent = history::load(&db, &sid, Boundary::Latest).unwrap();
    assert_eq!(parent.len(), 1);
    assert_eq!(kept(&parent[0]), "[User]: Kept question");
    // Only in memory: the stored row keeps the reference.
    let stored: String = db
        .with(|c| c.query_row("SELECT data FROM session_message WHERE type = 'compaction'", [], |r| r.get(0)))
        .unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(stored["metadata"], json!({ "keepID": keep }));
    assert!(texts(&parent)[0].contains("<recent-context>\n[User]: Kept question\n</recent-context>"));

    let child = id::session();
    commit(
        &db,
        SessionEvent::Forked {
            session_id: child.clone(),
            parent_id: sid.clone(),
            boundary: ForkBoundary { kind: ForkBoundaryType::Through, message_id: parent[0].id().into() },
            instructions: None,
            instruction_entries: None,
        },
    );
    let forked = history::load(&db, &child, Boundary::Latest).unwrap();
    assert_eq!(kept(&forked[0]), "[User]: Kept question");
    let keep_of = |m: &Message| match m {
        Message::Compaction(c) => c.metadata.as_ref().and_then(|m| m.get("keepID")).cloned(),
        _ => None,
    };
    assert_ne!(keep_of(&forked[0]), keep_of(&parent[0]));
}

#[test]
fn ignores_non_message_keep_id_strings_when_loading_history() {
    let (db, sid) = setup();
    user(&db, &sid, "Earlier question");
    store(
        &db,
        &sid,
        "compaction",
        json!({ "metadata": { "keepID": "not-a-msg-id" }, "status": "completed", "reason": "manual", "summary": "## Objective\n- plugin summary", "time": { "created": 0 } }),
    );
    let context = history::load(&db, &sid, Boundary::Latest).unwrap();
    assert_eq!(kept(&context[0]), "");
    let Message::Compaction(c) = &context[0] else { panic!("compaction") };
    assert_eq!(c.metadata.as_ref().unwrap().get("keepID"), Some(&json!("not-a-msg-id")));
}

#[test]
fn a_native_window_replays_only_on_the_model_that_made_it() {
    let (db, sid) = setup();
    user(&db, &sid, "original request");
    compact(&db, &sid, Some(window()), model(), None);
    user(&db, &sid, "continue");

    let replayed = history::load(&db, &sid, Boundary::Model(&model(), None)).unwrap();
    assert!(history::is_native_compaction(&replayed[0]));
    assert_eq!(texts(&replayed), vec!["<opaque>", "continue"]);
    let other = ModelRef { id: "other".into(), ..model() };
    let other_provider = ModelRef { provider_id: "other".into(), ..model() };
    for boundary in [Boundary::Local, Boundary::Model(&other, None), Boundary::Model(&other_provider, None)] {
        let expanded = history::load(&db, &sid, boundary).unwrap();
        assert!(!expanded.iter().any(history::is_native_compaction));
        assert_eq!(texts(&expanded), vec!["original request", "continue"]);
    }
    // Model-neutral readers start at any compaction.
    let latest = history::load(&db, &sid, Boundary::Latest).unwrap();
    assert_eq!(latest.len(), 2);
}

// session-native.test.ts: "replays a native window only to the credential that recorded it" (2.6.4, #69851)
#[test]
fn a_native_window_replays_only_to_the_credential_that_recorded_it() {
    let (db, sid) = setup();
    let replays = |credential: Option<&str>| {
        let model = model();
        history::load(&db, &sid, Boundary::Model(&model, credential)).unwrap().iter().any(history::is_native_compaction)
    };
    user(&db, &sid, "before");
    compact_with(&db, &sid, Some(window()), model(), None, Some("cred_recorded"));
    user(&db, &sid, "after");
    assert!(replays(Some("cred_recorded")));
    // A request served by an environment key.
    assert!(replays(None));
    assert!(!replays(Some("cred_other")));
    // A window recorded before credentials were.
    compact(&db, &sid, Some(window()), model(), None);
    assert!(replays(Some("cred_other")));
    // The window keeps the credential that served it.
    let latest = history::load(&db, &sid, Boundary::Latest).unwrap();
    assert!(latest.iter().all(|m| !matches!(m, Message::Compaction(c) if matches!(&c.status, oc_schema::message::CompactionStatus::Completed { credential_id: Some(_), .. }))));
}

#[test]
fn falls_back_to_an_earlier_compatible_native_or_local_checkpoint() {
    let (db, sid) = setup();
    user(&db, &sid, "before local");
    compact(&db, &sid, None, model(), None);
    user(&db, &sid, "after local");
    compact(&db, &sid, Some(window()), model(), None);
    user(&db, &sid, "after native");
    compact(&db, &sid, Some(window()), ModelRef { id: "other".into(), ..model() }, None);

    let replayed = history::load(&db, &sid, Boundary::Model(&model(), None)).unwrap();
    assert_eq!(replayed.iter().map(Message::kind).collect::<Vec<_>>(), vec!["compaction", "user"]);
    assert!(history::is_native_compaction(&replayed[0]));
    let local = history::load(&db, &sid, Boundary::Local).unwrap();
    assert_eq!(local.iter().map(Message::kind).collect::<Vec<_>>(), vec!["compaction", "user", "user"]);
    assert!(!history::is_native_compaction(&local[0]));
}

#[test]
fn skips_a_malformed_native_window_and_replays_the_history_before_it() {
    let (db, sid) = setup();
    user(&db, &sid, "before");
    compact(&db, &sid, Some(json!({ "messages": [{ "role": "invalid", "content": [] }] })), model(), None);
    user(&db, &sid, "after");
    let history = history::load(&db, &sid, Boundary::Model(&model(), None)).unwrap();
    assert_eq!(texts(&history), vec!["before", "after"]);
    let context = history::load(&db, &sid, Boundary::Latest).unwrap();
    assert_eq!(context.iter().map(Message::kind).collect::<Vec<_>>(), vec!["compaction", "user"]);
}

#[test]
fn loads_and_replays_a_pre_v2_1_provider_context_checkpoint_with_pre_2_0_15_media() {
    let (db, sid) = setup();
    user(&db, &sid, "original request");
    store(
        &db,
        &sid,
        "compaction",
        json!({
            "status": "completed",
            "reason": "manual",
            "model": { "providerID": "openai", "id": "gpt" },
            "summary": "",
            "recent": "",
            "providerContext": {
                "version": 1,
                "provenance": { "providerID": "openai" },
                "messages": [{ "role": "user", "content": [{ "type": "media", "mediaType": "image/png", "data": "AAAA" }] }],
            },
            "time": { "created": 0 },
        }),
    );
    user(&db, &sid, "continue");
    let history = history::load(&db, &sid, Boundary::Model(&model(), None)).unwrap();
    assert!(history.iter().any(history::is_native_compaction));
    let lowered = to_llm_messages(&history, &model(), None);
    assert_eq!(lowered[0].role, Role::User);
    assert!(matches!(&lowered[0].content[0], ContentPart::Media(_)));
    let local = history::load(&db, &sid, Boundary::Local).unwrap();
    assert!(!local.iter().any(history::is_native_compaction));
    assert_eq!(texts(&local), vec!["original request", "continue"]);
}

#[test]
fn system_messages_before_a_native_checkpoint_are_superseded() {
    let (db, sid) = setup();
    user(&db, &sid, "original request");
    store(&db, &sid, "system", json!({ "time": { "created": 0 }, "text": "changed instructions" }));
    compact(&db, &sid, Some(window()), model(), None);
    store(&db, &sid, "system", json!({ "time": { "created": 0 }, "text": "newest instructions" }));
    user(&db, &sid, "continue");
    let replayed = history::load(&db, &sid, Boundary::Model(&model(), None)).unwrap();
    assert_eq!(replayed.iter().map(Message::kind).collect::<Vec<_>>(), vec!["compaction", "system", "user"]);
    let expanded = history::load(&db, &sid, Boundary::Local).unwrap();
    assert_eq!(expanded.iter().map(Message::kind).collect::<Vec<_>>(), vec!["user", "system", "user"]);
}

fn summary(db: &Database, session: &str, text: &str, keep: Option<&str>) -> String {
    let mut data = json!({ "status": "completed", "reason": "auto", "summary": text, "time": { "created": 0 } });
    if let Some(k) = keep {
        data["metadata"] = json!({ "keepID": k });
    }
    store(db, session, "compaction", data)
}

/// Every message of the session, in order (`store.messages({order: "asc"})`).
fn all(db: &Database, session: &str) -> Vec<Message> {
    db.session_messages(session).unwrap().into_iter().map(|(_, m)| m).collect()
}

#[test]
fn history_from_the_latest_completed_compaction_matches_the_full_transcript_cut_there() {
    type Build = fn(&Database, &str);
    let scenarios: [(&str, Build); 4] = [
        ("none", |db, s| {
            user(db, s, "a");
            user(db, s, "b");
        }),
        ("one", |db, s| {
            user(db, s, "a");
            summary(db, s, "one", None);
            user(db, s, "b");
        }),
        ("several", |db, s| {
            user(db, s, "a");
            summary(db, s, "one", None);
            user(db, s, "b");
            summary(db, s, "two", None);
            user(db, s, "c");
        }),
        ("failed", |db, s| {
            user(db, s, "a");
            summary(db, s, "one", None);
            user(db, s, "b");
            store(
                db,
                s,
                "compaction",
                json!({ "status": "failed", "reason": "auto", "error": { "type": "unknown", "message": "failed" }, "time": { "created": 0 } }),
            );
            user(db, s, "c");
        }),
    ];
    for (name, build) in scenarios {
        let (db, sid) = setup();
        build(&db, &sid);
        let all = all(&db, &sid);
        let start = all
            .iter()
            .rposition(|m| matches!(m, Message::Compaction(c) if matches!(c.status, oc_schema::message::CompactionStatus::Completed { .. })))
            .unwrap_or(0);
        let history = history::load(&db, &sid, Boundary::Model(&model(), None)).unwrap();
        assert_eq!(texts(&history), texts(&all[start..]), "{name}");
    }
}

#[test]
fn history_never_decodes_rows_before_the_latest_compaction_or_its_kept_tail() {
    let (db, sid) = setup();
    let earlier = [user(&db, &sid, "old 1"), summary(&db, &sid, "one", None), user(&db, &sid, "old 2")];
    let kept_id = user(&db, &sid, "Kept question");
    summary(&db, &sid, "two", Some(&kept_id));
    user(&db, &sid, "After");
    // Rows the model no longer sees, made undecodable: reading any of them would fail the load.
    for id in &earlier {
        db.with(|c| c.execute("UPDATE session_message SET data = json('{}') WHERE id = ?", [id])).unwrap();
    }
    let history = history::load(&db, &sid, Boundary::Model(&model(), None)).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(kept(&history[0]), "[User]: Kept question");
    assert!(matches!(&history[1], Message::User { text, .. } if text == "After"));
}

/// session-runner.test.ts (2.3.0, #63667) "hides an update a revert left behind once the source is removed": an
/// instruction update before the current baseline's epoch is already covered by it, so the model context hides it.
/// Clients still see every message.
#[test]
fn hides_instruction_updates_before_the_baseline_epoch() {
    let (db, sid) = setup();
    user(&db, &sid, "First");
    let update = store(&db, &sid, "system", json!({ "time": { "created": 0 }, "text": "Entered mode", "metadata": { "notice": "instructions" } }));
    store(&db, &sid, "system", json!({ "time": { "created": 0 }, "text": "Other notice", "metadata": { "notice": "other" } }));
    let second = user(&db, &sid, "Second");
    let seq_of = |id: &str| -> i64 {
        db.with(|c| c.query_row("SELECT seq FROM session_message WHERE id = ?", [id], |r| r.get(0))).unwrap()
    };
    let context = |db: &Database| -> Vec<String> { texts(&history::entries(db, &sid, Boundary::Latest).unwrap().into_iter().map(|(_, m)| m).collect::<Vec<_>>()) };
    let baseline = |epoch: i64| {
        db.with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO instruction_state (session_id, epoch_start, through_seq, initial_values, current_values) VALUES (?, ?, ?, '{}', '{}')",
                rusqlite::params![sid, epoch, epoch],
            )
        })
        .unwrap();
    };
    // A baseline that started at the update keeps it.
    baseline(seq_of(&update));
    assert_eq!(context(&db), ["First", "Entered mode", "Other notice", "Second"]);
    // A fresh baseline rendered at "Second" covers the update before it; other system notices stay.
    baseline(seq_of(&second));
    assert_eq!(context(&db), ["First", "Other notice", "Second"]);
    // Like upstream (`epochStart ?? Infinity`), no instruction state at all hides every instruction update.
    db.with(|c| c.execute("DELETE FROM instruction_state WHERE session_id = ?", [&sid])).unwrap();
    assert_eq!(context(&db), ["First", "Other notice", "Second"]);
    // Clients still see every message.
    assert_eq!(db.session_messages(&sid).unwrap().iter().filter(|(_, m)| matches!(m, Message::System { .. })).count(), 2);
}

// ------------------------------------------------------------------------------------------
// Paged task inputs (2.7.0): `session-native-compaction.test.ts`
// ------------------------------------------------------------------------------------------

/// Inserts a row at `seq` with `data` exactly as given (a row that must not be read holds `{}`).
fn insert_at(db: &Database, session: &str, kind: &str, seq: i64, data: &str) {
    db.with(|c| {
        c.execute(
            "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, ?, ?, ?, 0, 0, ?)",
            rusqlite::params![id::message(), session, kind, seq, data],
        )
    })
    .unwrap();
}

fn synthetic(db: &Database, session: &str, seq: i64, text: &str, source: &str) {
    insert_at(db, session, "synthetic", seq, &json!({ "text": text, "metadata": { "source": source }, "time": { "created": 0 } }).to_string());
}

fn user_at(db: &Database, session: &str, seq: i64, text: &str) {
    insert_at(db, session, "user", seq, &json!({ "text": text, "time": { "created": 0 } }).to_string());
}

/// Every page of `task_inputs` at `limit`, oldest first.
fn drain_task_inputs(db: &Database, session: &str, limit: usize) -> Vec<String> {
    let mut all: Vec<Message> = Vec::new();
    let mut cursor = None;
    loop {
        let page = history::task_inputs(db, session, limit, cursor).unwrap();
        assert!(page.messages.len() < 2 * limit, "a page holds at most 2 * limit - 1 rows");
        let mut next = page.messages;
        next.append(&mut all);
        all = next;
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    all.iter()
        .map(|m| match m {
            Message::User { text, .. } | Message::Synthetic { text, .. } => text.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

// "taskInputs pages users and automation in order and stops at a local summary"
#[test]
fn task_inputs_pages_users_and_automation_in_order_and_stops_at_a_local_summary() {
    let (db, sid) = setup();
    let native = |seq: i64| {
        let data = json!({ "status": "completed", "reason": "auto", "summary": "", "native": { "messages": [] }, "time": { "created": 0 } });
        insert_at(&db, &sid, "compaction", seq, &data.to_string());
    };
    // With limit 2 these rows hit every mix of full and partial user and automation pages.
    user_at(&db, &sid, 0, "u0");
    synthetic(&db, &sid, 1, "a1", "automation");
    synthetic(&db, &sid, 2, "a2", "automation");
    synthetic(&db, &sid, 3, "a3", "automation");
    insert_at(&db, &sid, "assistant", 4, "{}");
    native(5);
    synthetic(&db, &sid, 7, "skip-shell", "shell");
    synthetic(&db, &sid, 8, "a8", "automation");
    user_at(&db, &sid, 9, "u9");
    synthetic(&db, &sid, 10, "a10", "automation");
    user_at(&db, &sid, 11, "u11");
    user_at(&db, &sid, 12, "u12");
    synthetic(&db, &sid, 13, "skip-subagent", "subagent");
    native(14);
    let expected = ["u0", "a1", "a2", "a3", "a8", "u9", "a10", "u11", "u12"];
    assert_eq!(drain_task_inputs(&db, &sid, 2), expected);
    // Any page size gives the same rows, and they are the task inputs of the local history.
    for limit in [1, 3, 8, 128] {
        assert_eq!(drain_task_inputs(&db, &sid, limit), expected, "limit {limit}");
    }

    // A local summary compaction bounds the read, unlike native compactions.
    let summary = json!({ "status": "completed", "reason": "manual", "summary": "sum", "time": { "created": 0 } });
    insert_at(&db, &sid, "compaction", 15, &summary.to_string());
    user_at(&db, &sid, 16, "u16");
    synthetic(&db, &sid, 17, "a17", "automation");
    user_at(&db, &sid, 18, "u18");
    user_at(&db, &sid, 19, "u19");
    for limit in [1, 2, 8] {
        assert_eq!(drain_task_inputs(&db, &sid, limit), ["u16", "a17", "u18", "u19"], "limit {limit}");
    }
}

fn retained(db: &Database, session: &str, keep: u64) -> Vec<String> {
    oc_core::compaction::retained_user_messages(db, session, &model(), &[], "openai", None, keep)
        .unwrap()
        .into_iter()
        .map(|m| {
            assert_eq!(m.role, Role::User);
            m.content.iter().map(|p| match p { ContentPart::Text(t) => t.text.clone(), _ => String::new() }).collect()
        })
        .collect()
}

// "trigger compaction retains earlier users across pages of history in order": what the native trigger mechanism
// reads (ocd has no native compaction request, so the read is tested on its own).
#[test]
fn retained_user_messages_cross_pages_of_history_in_order() {
    let (db, sid) = setup();
    let texts: Vec<String> = (0..120).map(|i| format!("Request {i}")).collect();
    let mut seq = 0;
    for (index, text) in texts.iter().enumerate() {
        if index == 60 {
            synthetic(&db, &sid, seq, "Synthetic context", "shell");
            seq += 1;
        }
        user_at(&db, &sid, seq, text);
        insert_at(&db, &sid, "assistant", seq + 1, &json!({
            "agent": "build", "model": { "id": "gpt", "providerID": "openai" }, "content": [{ "type": "text", "text": "ok" }],
            "time": { "created": 0 },
        }).to_string());
        seq += 2;
    }
    assert_eq!(retained(&db, &sid, 15_000), texts);
    // The paged read and the whole-history read agree at every `keep`.
    let all = history::load(&db, &sid, Boundary::Local).unwrap();
    for keep in [0, 1, 3, 30, 100, 299, 300, 15_000] {
        let whole: Vec<String> = oc_core::compaction::recent_user_messages(&all, &model(), &[], "openai", None, keep)
            .into_iter()
            .map(|m| m.content.iter().map(|p| match p { ContentPart::Text(t) => t.text.clone(), _ => String::new() }).collect())
            .collect();
        assert_eq!(retained(&db, &sid, keep), whole, "keep {keep}");
    }
}

// "trigger compaction stops paging at keep without decoding older, assistant, or non-automation rows"
#[test]
fn retained_user_messages_stop_paging_at_keep_without_decoding_other_rows() {
    let (db, sid) = setup();
    // 26 prompts of 40 characters (10 tokens each): page 1 (8 = 80) fits `keep: 100`, page 2 (16, total 24 = 240) stops.
    let texts: Vec<String> = (0..26).map(|i| format!("{:x<40}", format!("req-{i:02}-"))).collect();
    assert!(texts.iter().all(|t| t.len() == 40));
    // Rows a whole read of the "local" history would have to decode: each fails to.
    insert_at(&db, &sid, "user", -3, "{}");
    insert_at(&db, &sid, "assistant", -2, "{}");
    insert_at(&db, &sid, "synthetic", -1, r#"{"metadata":{"source":"shell"}}"#);
    assert!(history::task_inputs(&db, &sid, 128, None).is_err(), "the corrupt user row fails to decode when it is read");
    let mut seq = 0;
    for text in &texts[..20] {
        user_at(&db, &sid, seq, text);
        seq += 1;
    }
    // A non-automation synthetic inside the scanned range (between the 20th and 21st prompts) that does not decode.
    insert_at(&db, &sid, "synthetic", seq, r#"{"metadata":{"source":"subagent"}}"#);
    insert_at(&db, &sid, "assistant", seq + 1, "{}");
    seq += 2;
    for text in &texts[20..] {
        user_at(&db, &sid, seq, text);
        seq += 1;
    }
    assert_eq!(retained(&db, &sid, 100), texts[16..].to_vec());

    // `keep: 0` retains nothing, even when a 1-character prompt estimates to 0 tokens.
    user_at(&db, &sid, seq, "a");
    assert_eq!(retained(&db, &sid, 1), ["a"]);
    assert!(retained(&db, &sid, 0).is_empty());
}
