//! The session's tool baseline and change log (`core/session/tool-state.ts`, opencode 2.7.0): what each step sends,
//! what is stored, and how a retry, another model, a fork, a revert and a compaction change it.

use oc_ai::types::{ContentPart, Message, Role, ToolDefinition, ToolEntry};
use oc_core::tool_state::{apply, Input};
use oc_storage::tool_state::{self as stored, State};
use oc_storage::Database;
use serde_json::{json, Value};
use std::collections::HashMap;

const SESSION: &str = "ses_x";

fn database() -> Database {
    let db = Database::memory().unwrap();
    db.with(|c| {
        c.execute_batch(
            "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
             INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES
               ('ses_x', 'global', 's', '/repo', 'v', 1, 1), ('ses_fork', 'global', 'f', '/repo', 'v', 1, 1);",
        )
    })
    .unwrap();
    db
}

fn described(name: &str, description: &str) -> ToolEntry {
    ToolEntry::Tool(ToolDefinition::new(name, description, json!({"type": "object", "properties": {"b": {"type": "string"}, "a": {"type": "string"}}})))
}

fn tool(name: &str) -> ToolEntry {
    described(name, &format!("{name} tool"))
}

fn tools(names: &[&str]) -> Vec<ToolEntry> {
    names.iter().map(|name| tool(name)).collect()
}

/// A conversation of stored messages `m1`, `m2`, …, each with its number as sequence number.
fn messages(count: usize) -> Vec<Message> {
    (1..=count)
        .map(|n| {
            let role = if n % 2 == 1 { Role::User } else { Role::Assistant };
            Message { id: Some(format!("m{n}")), ..Message::new(role, vec![ContentPart::text(format!("text {n}"))]) }
        })
        .collect()
}

struct Sent {
    replayed: bool,
    tools: Vec<String>,
    /// Each message as its ID, or a marker as what it adds and removes.
    messages: Vec<String>,
}

fn step_as(db: &Database, session: &str, model: &str, offered: Vec<ToolEntry>, mut messages: Vec<Message>) -> Sent {
    let seqs: HashMap<String, i64> = (1..50).map(|n| (format!("m{n}"), n)).collect();
    let mut tools = offered;
    let replayed = apply(Input { db, session, model, seqs: &seqs }, &mut tools, &mut messages).unwrap();
    let label = |tool: &ToolEntry| match tool {
        ToolEntry::Tool(definition) if definition.description.ends_with("v2") => definition.description.clone(),
        other => other.name().to_string(),
    };
    let line = |message: &Message| match &message.tools {
        Some(changes) => format!("+{} -{}", changes.add.iter().map(label).collect::<Vec<_>>().join(","), changes.remove.join(",")),
        None => message.id.clone().unwrap_or_else(|| message.role.as_str().to_string()),
    };
    Sent { replayed, tools: tools.iter().map(label).collect(), messages: messages.iter().map(line).collect() }
}

fn step(db: &Database, offered: Vec<ToolEntry>, count: usize) -> Sent {
    step_as(db, SESSION, "p/m", offered, messages(count))
}

fn state(db: &Database, session: &str) -> Option<State> {
    db.transaction(|c| stored::find(c, session)).unwrap()
}

/// The stored changes as `after: +added -removed`.
fn changes(db: &Database, session: &str) -> Vec<String> {
    let names = |change: &stored::Change| change.add.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>().join(",");
    state(db, session).unwrap().changes.iter().map(|change| format!("{}: +{} -{}", change.after, names(change), change.remove.join(","))).collect()
}

#[test]
fn the_first_step_stores_a_baseline_in_canonical_form() {
    let db = database();
    let sent = step(&db, tools(&["read", "edit"]), 1);
    assert!(!sent.replayed);
    assert_eq!((sent.tools, sent.messages), (vec!["read".into(), "edit".into()], vec!["m1".to_string()]));
    let row = state(&db, SESSION).unwrap();
    assert_eq!((row.model.as_str(), row.epoch_start, row.changes.len()), ("p/m", 1, 0));
    assert_eq!(row.baseline.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["read", "edit"]);
    let (hash, value): (String, String) = db
        .with(|c| c.query_row("SELECT hash, value FROM tool_blob WHERE hash = ?", [&row.baseline[0].1], |r| Ok((r.get(0)?, r.get(1)?))))
        .unwrap();
    // Keys sorted, whatever order the definition had them in, and the hash is the text's.
    assert_eq!(
        value,
        r#"{"description":"read tool","inputSchema":{"properties":{"a":{"type":"string"},"b":{"type":"string"}},"type":"object"},"name":"read","type":"tool"}"#
    );
    assert_eq!(hash, oc_util::hash::sha256(&value));
}

#[test]
fn later_changes_are_markers_after_the_message_they_followed() {
    let db = database();
    step(&db, tools(&["read", "edit"]), 1);
    // The same tools write nothing and send nothing new.
    let same = step(&db, tools(&["read", "edit"]), 3);
    assert_eq!((same.replayed, same.messages.join(" ")), (true, "m1 m2 m3".into()));
    assert!(changes(&db, SESSION).is_empty());

    let added = step(&db, tools(&["read", "edit", "write"]), 3);
    assert_eq!((added.tools.join(" "), added.messages.join(" ")), ("read edit".into(), "m1 m2 m3 +write -".into()));
    let redefined = step(&db, vec![described("read", "read v2"), tool("write")], 5);
    assert_eq!(redefined.messages.join(" | "), "m1 | m2 | m3 | +write - | m4 | m5 | +read v2 -edit");
    assert_eq!(changes(&db, SESSION), ["3: +write -", "5: +read -edit"]);
    // Reordering the tools is no change.
    assert_eq!(step(&db, vec![tool("write"), described("read", "read v2")], 5).messages.len(), 7);
    assert_eq!(changes(&db, SESSION).len(), 2);
}

#[test]
fn a_marker_follows_the_tool_results_of_the_step_it_is_anchored_to() {
    let db = database();
    step(&db, tools(&["read"]), 1);
    let mut history = messages(2);
    history.push(serde_json::from_value(json!({"role": "tool", "content": [{"type": "tool-result", "id": "call_1", "name": "read", "result": {"type": "text", "value": "ok"}}]})).unwrap());
    history.push(Message::assistant(vec![ContentPart::text("This is your last step.")]));
    let sent = step_as(&db, SESSION, "p/m", tools(&["read", "write"]), history);
    assert_eq!(sent.messages.join(" | "), "m1 | m2 | tool | +write - | assistant");
}

#[test]
fn a_retry_at_the_same_message_merges_into_its_change() {
    let db = database();
    step(&db, tools(&["read"]), 1);
    step(&db, tools(&["read", "write"]), 3);
    assert_eq!(step(&db, tools(&["read", "jira"]), 3).messages.join(" "), "m1 m2 m3 +jira -");
    assert_eq!(changes(&db, SESSION), ["3: +jira -"]);
    // Back to the baseline: the change is gone rather than undone by another.
    assert_eq!(step(&db, tools(&["read"]), 3).messages.join(" "), "m1 m2 m3");
    assert!(changes(&db, SESSION).is_empty());
}

#[test]
fn another_model_or_epoch_or_a_missing_anchor_starts_fresh() {
    let db = database();
    step(&db, tools(&["read"]), 1);
    step(&db, tools(&["read", "write"]), 3);
    let other = step_as(&db, SESSION, "p/other", tools(&["read", "write"]), messages(3));
    assert_eq!((other.replayed, other.tools.join(" "), other.messages.join(" ")), (false, "read write".into(), "m1 m2 m3".into()));
    assert_eq!(state(&db, SESSION).unwrap().model, "p/other");

    // The history now starts later (a compaction): the old epoch's baseline no longer leads it.
    step_as(&db, SESSION, "p/other", tools(&["read"]), messages(5));
    let later = step_as(&db, SESSION, "p/other", tools(&["read"]), messages(5)[2..].to_vec());
    assert!(!later.replayed);
    assert_eq!((state(&db, SESSION).unwrap().epoch_start, changes(&db, SESSION).len()), (3, 0));

    // A change whose message left the history can't be placed.
    step_as(&db, SESSION, "p/other", tools(&["read", "jira"]), messages(6)[2..].to_vec());
    assert_eq!(changes(&db, SESSION), ["6: +jira -"]);
    let mut gone = messages(7)[2..].to_vec();
    gone.remove(3);
    let fresh = step_as(&db, SESSION, "p/other", tools(&["read", "jira"]), gone);
    assert_eq!((fresh.replayed, fresh.tools.join(" ")), (false, "read jira".into()));
}

/// A staged or truncated view ends before changes already stored: they don't apply to it, and it doesn't overwrite them.
#[test]
fn a_shorter_view_leaves_the_stored_tail() {
    let db = database();
    step(&db, tools(&["read"]), 1);
    step(&db, tools(&["read", "write"]), 5);
    let view = step(&db, tools(&["read", "jira"]), 3);
    assert_eq!((view.replayed, view.messages.join(" ")), (true, "m1 m2 m3 +jira -".into()));
    assert_eq!(changes(&db, SESSION), ["5: +write -"]);
    // Nothing of it can be placed under another model: the tools go out as offered.
    let other = step_as(&db, SESSION, "p/other", tools(&["read", "jira"]), messages(3));
    assert_eq!((other.replayed, other.tools.join(" "), changes(&db, SESSION).len()), (false, "read jira".into(), 1));
}

#[test]
fn a_missing_definition_starts_fresh_and_no_stored_message_tracks_nothing() {
    let db = database();
    step(&db, tools(&["read", "edit"]), 1);
    db.with(|c| c.execute("DELETE FROM tool_blob", [])).unwrap();
    let sent = step(&db, tools(&["read"]), 3);
    assert_eq!((sent.replayed, sent.tools.join(" ")), (false, "read".into()));
    assert!(changes(&db, SESSION).is_empty());

    let db = database();
    let sent = step_as(&db, SESSION, "p/m", tools(&["read"]), vec![Message::user_text("hi")]);
    assert!(!sent.replayed);
    assert!(state(&db, SESSION).is_none());
}

/// The projector's hooks: `clearIfModelChanged`, `clear`, `rewind` and `fork`.
#[test]
fn the_rows_follow_model_switches_reverts_and_forks() {
    let db = database();
    let run = |f: &dyn Fn(&rusqlite::Connection) -> anyhow::Result<()>| db.transaction(|c| f(c)).unwrap();
    step(&db, tools(&["read"]), 1);
    step(&db, tools(&["read", "write"]), 3);
    step(&db, tools(&["read", "write", "jira"]), 5);

    run(&|c| Ok(stored::clear_if_model_changed(c, SESSION, "p/m")?));
    assert_eq!(changes(&db, SESSION).len(), 2);

    // A fork takes the changes its copied history holds, and none of a history that ends before the epoch.
    run(&|c| stored::fork(c, SESSION, "ses_fork", 0));
    assert!(state(&db, "ses_fork").is_none());
    run(&|c| stored::fork(c, SESSION, "ses_fork", 4));
    assert_eq!(changes(&db, "ses_fork"), ["3: +write -"]);
    assert_eq!(state(&db, "ses_fork").unwrap().baseline, state(&db, SESSION).unwrap().baseline);

    run(&|c| stored::rewind(c, SESSION, 6));
    assert_eq!(changes(&db, SESSION).len(), 2);
    run(&|c| stored::rewind(c, SESSION, 5));
    assert_eq!(changes(&db, SESSION), ["3: +write -"]);
    run(&|c| stored::rewind(c, SESSION, 1));
    assert!(state(&db, SESSION).is_none());

    run(&|c| Ok(stored::clear_if_model_changed(c, "ses_fork", "p/other")?));
    assert!(state(&db, "ses_fork").is_none());
}

/// Stored as 2.7.0 stores it: `[name, hash]` pairs and `{ after, add, remove }`.
#[test]
fn rows_have_the_stored_shape_of_2_7_0() {
    let db = database();
    step(&db, tools(&["read"]), 1);
    step(&db, tools(&["write"]), 3);
    let (baseline, changes): (String, String) =
        db.with(|c| c.query_row("SELECT baseline, changes FROM tool_state", [], |r| Ok((r.get(0)?, r.get(1)?)))).unwrap();
    let hash = |list: &Value| list[0][1].as_str().unwrap().to_string();
    let baseline_value: Value = serde_json::from_str(&baseline).unwrap();
    assert_eq!(baseline, format!(r#"[["read","{}"]]"#, hash(&baseline_value)));
    let changes_value: Value = serde_json::from_str(&changes).unwrap();
    assert_eq!(changes, format!(r#"[{{"after":3,"add":[["write","{}"]],"remove":["read"]}}]"#, hash(&changes_value[0]["add"])));
}
