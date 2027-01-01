//! Tool lists updated in place (`core/session/tool-state.ts`, 2.7.0, opt-in `tool_updates`): the rows of `tool_state`,
//! a session's leading tool list and the changes recorded after it, and `tool_blob`, the definitions they name by hash.
//! The event projector's hooks keep a session's row in step with its history whatever the flag says; without rows they
//! do nothing.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// `ToolStateEntry`: a tool's name and the hash of its definition.
pub type Entry = (String, String);

/// `ToolStateChange`: what changed after the message with sequence number `after`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub after: i64,
    pub add: Vec<Entry>,
    pub remove: Vec<String>,
}

/// A `tool_state` row.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    /// `<provider>/<model>`: variants share a baseline, another model starts fresh.
    pub model: String,
    pub epoch_start: i64,
    pub baseline: Vec<Entry>,
    pub changes: Vec<Change>,
}

pub fn find(c: &Connection, session: &str) -> anyhow::Result<Option<State>> {
    let row: Option<(String, i64, String, String)> = c
        .query_row("SELECT model, epoch_start, baseline, changes FROM tool_state WHERE session_id = ?", [session], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((model, epoch_start, baseline, changes)) = row else { return Ok(None) };
    Ok(Some(State { model, epoch_start, baseline: serde_json::from_str(&baseline)?, changes: serde_json::from_str(&changes)? }))
}

/// `loadBlobs`: the stored definitions (JSON text) of `hashes`, those that exist.
pub fn blobs<'a>(c: &Connection, hashes: impl IntoIterator<Item = &'a str>) -> rusqlite::Result<HashMap<String, String>> {
    let mut found = HashMap::new();
    let mut statement = c.prepare("SELECT value FROM tool_blob WHERE hash = ?")?;
    for hash in hashes {
        if let Some(value) = statement.query_row([hash], |r| r.get(0)).optional()? {
            found.insert(hash.to_string(), value);
        }
    }
    Ok(found)
}

/// `save`: new definitions, then the session's row. Run it in one immediate transaction.
pub fn save<'a>(c: &Connection, session: &str, state: &State, blobs: impl IntoIterator<Item = (&'a str, &'a str)>) -> anyhow::Result<()> {
    for (hash, value) in blobs {
        c.execute("INSERT INTO tool_blob (hash, value) VALUES (?, ?) ON CONFLICT DO NOTHING", params![hash, value])?;
    }
    c.execute(
        "INSERT INTO tool_state (session_id, model, epoch_start, baseline, changes) VALUES (?, ?, ?, ?, ?)
         ON CONFLICT (session_id) DO UPDATE SET model = excluded.model, epoch_start = excluded.epoch_start, baseline = excluded.baseline, changes = excluded.changes",
        params![session, state.model, state.epoch_start, serde_json::to_string(&state.baseline)?, serde_json::to_string(&state.changes)?],
    )?;
    Ok(())
}

/// `clear`: a compaction replaced the history, so the next step starts a fresh baseline.
pub fn clear(c: &Connection, session: &str) -> rusqlite::Result<()> {
    c.execute("DELETE FROM tool_state WHERE session_id = ?", [session])?;
    Ok(())
}

/// `clearIfModelChanged`: another provider or model starts fresh; a variant change keeps the baseline.
pub fn clear_if_model_changed(c: &Connection, session: &str, model: &str) -> rusqlite::Result<()> {
    c.execute("DELETE FROM tool_state WHERE session_id = ? AND model != ?", [session, model])?;
    Ok(())
}

/// `rewind`: after a committed revert removed the messages from `boundary` on, drops the changes recorded there, or the
/// whole state when the revert removed the epoch start.
pub fn rewind(c: &Connection, session: &str, boundary: i64) -> anyhow::Result<()> {
    let Some(mut state) = find(c, session)? else { return Ok(()) };
    if boundary <= state.epoch_start {
        return Ok(clear(c, session)?);
    }
    let recorded = state.changes.len();
    state.changes.retain(|change| change.after < boundary);
    if state.changes.len() != recorded {
        c.execute("UPDATE tool_state SET changes = ? WHERE session_id = ?", params![serde_json::to_string(&state.changes)?, session])?;
    }
    Ok(())
}

/// `fork`: the parent's state through the copied history, when the fork still includes the epoch start.
pub fn fork(c: &Connection, parent: &str, session: &str, copied: i64) -> anyhow::Result<()> {
    let Some(mut state) = find(c, parent)? else { return Ok(()) };
    if copied < state.epoch_start {
        return Ok(());
    }
    state.changes.retain(|change| change.after <= copied);
    c.execute(
        "INSERT INTO tool_state (session_id, model, epoch_start, baseline, changes) VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
        params![session, state.model, state.epoch_start, serde_json::to_string(&state.baseline)?, serde_json::to_string(&state.changes)?],
    )?;
    Ok(())
}
