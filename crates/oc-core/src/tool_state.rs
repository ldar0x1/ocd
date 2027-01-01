//! The session side of tool lists updated in place (`core/session/tool-state.ts`, 2.7.0, opt-in `tool_updates`): a
//! session's leading tool list stays as its first step sent it, and each later change goes out as a `Message::tools`
//! marker after the message it followed, so the provider's prompt cache holds. [`apply`] runs on a primary request,
//! for a model whose API takes such changes. The rows and the projector's hooks that keep them in step with the
//! history are in [`oc_storage::tool_state`].

use std::collections::{HashMap, HashSet};

use oc_ai::types::{Message, Role, ToolEntry};
use oc_storage::tool_state::{self as stored, Change, Entry, State};
use oc_storage::Database;
use serde_json::Value;

pub const FLAG: &str = "tool_updates";

/// What a request is tracked by (`ToolState.Input`).
#[derive(Clone, Copy)]
pub struct Input<'a> {
    pub db: &'a Database,
    pub session: &'a str,
    /// `<provider>/<model>`, so variants share a baseline while another model starts fresh.
    pub model: &'a str,
    /// Stored sequence numbers by message ID.
    pub seqs: &'a HashMap<String, i64>,
}

/// `ToolState.apply`: replaces `tools` with the session's recorded leading list and appends a marker for each later
/// addition, removal and replacement. Writes only when it starts a baseline or records a change. Returns whether
/// `tools` is a recorded baseline rather than a fresh snapshot.
pub fn apply(input: Input, tools: &mut Vec<ToolEntry>, messages: &mut Vec<Message>) -> anyhow::Result<bool> {
    let Some(anchors) = find_anchors(messages, input.seqs) else { return Ok(false) };
    // Stored in canonical key order, so the wire JSON never shifts across steps or sessions.
    let mut blobs: HashMap<String, String> = HashMap::new();
    let mut current: Vec<Entry> = vec![];
    for tool in tools.iter() {
        let encoded = crate::claude_agent::js::canonical(&serde_json::to_value(tool)?);
        let hash = oc_util::hash::sha256(&encoded);
        current.push((tool.name().to_string(), hash.clone()));
        blobs.insert(hash, encoded);
    }
    let fresh = |blobs: &HashMap<String, String>, tools: &mut Vec<ToolEntry>| -> anyhow::Result<bool> {
        let state = State { model: input.model.into(), epoch_start: anchors.first, baseline: current.clone(), changes: vec![] };
        save(&input, &state, blobs.iter())?;
        *tools = decode_all(&current, blobs)?;
        Ok(false)
    };

    let Some(state) = input.db.transaction(|c| stored::find(c, input.session))? else { return fresh(&blobs, tools) };
    // Changes past the active window (a truncated or staged view) are ignored without overwriting the stored tail.
    let active: Vec<Change> = state.changes.iter().filter(|change| change.after <= anchors.last).cloned().collect();
    let has_tail = active.len() < state.changes.len();
    if state.model != input.model || state.epoch_start != anchors.first {
        if has_tail && anchors.first >= state.epoch_start {
            return Ok(false);
        }
        return fresh(&blobs, tools);
    }
    if active.iter().any(|change| !anchors.positions.contains_key(&change.after)) {
        return if has_tail { Ok(false) } else { fresh(&blobs, tools) };
    }

    let delta = diff(&fold(&state.baseline, &active), &current);
    let changed = !delta.0.is_empty() || !delta.1.is_empty();
    let changes = if changed { append_change(&state.baseline, active, anchors.last, &current, delta) } else { active };

    let needed = state.baseline.iter().chain(changes.iter().flat_map(|change| &change.add)).map(|(_, hash)| hash.as_str());
    let missing: HashSet<&str> = needed.filter(|hash| !blobs.contains_key(*hash)).collect();
    let mut known = blobs.clone();
    if !missing.is_empty() {
        known.extend(input.db.with(|c| stored::blobs(c, missing.iter().copied()))?);
        if !missing.iter().all(|hash| known.contains_key(*hash)) {
            return if has_tail { Ok(false) } else { fresh(&blobs, tools) };
        }
    }

    if changed && !has_tail {
        let tail = changes.last().filter(|change| change.after == anchors.last);
        let added = tail.iter().flat_map(|change| &change.add).filter_map(|(_, hash)| blobs.get_key_value(hash));
        let state = State { changes: changes.clone(), ..state.clone() };
        save(&input, &state, added)?;
    }

    *tools = decode_all(&state.baseline, &known)?;
    let mut markers: HashMap<usize, Vec<Message>> = HashMap::new();
    for change in &changes {
        let marker = Message::tools(decode_all(&change.add, &known)?, change.remove.clone());
        markers.entry(anchors.positions[&change.after]).or_default().push(marker);
    }
    if !markers.is_empty() {
        *messages = std::mem::take(messages)
            .into_iter()
            .enumerate()
            .flat_map(|(index, message)| std::iter::once(message).chain(markers.remove(&index).unwrap_or_default()))
            .collect();
    }
    Ok(true)
}

fn save<'a>(input: &Input, state: &State, blobs: impl Iterator<Item = (&'a String, &'a String)>) -> anyhow::Result<()> {
    input.db.immediate(|c| stored::save(c, input.session, state, blobs.map(|(hash, value)| (hash.as_str(), value.as_str()))))
}

fn decode_all(entries: &[Entry], blobs: &HashMap<String, String>) -> anyhow::Result<Vec<ToolEntry>> {
    entries
        .iter()
        .map(|(name, hash)| {
            let text = blobs.get(hash).ok_or_else(|| anyhow::anyhow!("Missing stored definition of tool {name}"))?;
            let mut value: Value = serde_json::from_str(text)?;
            // A stored definition may leave the type out (`ToolDefinitionInput`).
            if let Some(definition) = value.as_object_mut() {
                definition.entry("type").or_insert_with(|| Value::String("tool".into()));
            }
            Ok(serde_json::from_value(value)?)
        })
        .collect()
}

struct Anchors {
    first: i64,
    last: i64,
    /// Where a marker for a change after each stored message goes: after the message at this index.
    positions: HashMap<i64, usize>,
}

fn find_anchors(messages: &[Message], seqs: &HashMap<String, i64>) -> Option<Anchors> {
    let mut positions = HashMap::new();
    let mut first = None;
    let mut last = None;
    for (index, message) in messages.iter().enumerate() {
        let Some(seq) = message.id.as_ref().and_then(|id| seqs.get(id)).copied() else { continue };
        // Markers go after an assistant message's tool results, never between a call and its result.
        let mut end = index;
        while messages.get(end + 1).is_some_and(|next| next.role == Role::Tool) {
            end += 1;
        }
        positions.insert(seq, end);
        first.get_or_insert(seq);
        last = Some(seq);
    }
    Some(Anchors { first: first?, last: last?, positions })
}

/// The tools after `changes`, in the order they were declared.
fn fold(baseline: &[Entry], changes: &[Change]) -> indexmap::IndexMap<String, String> {
    let mut state: indexmap::IndexMap<String, String> = baseline.iter().cloned().collect();
    for change in changes {
        for name in &change.remove {
            state.shift_remove(name);
        }
        state.extend(change.add.iter().cloned());
    }
    state
}

fn diff(previous: &indexmap::IndexMap<String, String>, current: &[Entry]) -> (Vec<Entry>, Vec<String>) {
    let names: HashSet<&str> = current.iter().map(|(name, _)| name.as_str()).collect();
    (
        current.iter().filter(|(name, hash)| previous.get(name) != Some(hash)).cloned().collect(),
        previous.keys().filter(|name| !names.contains(name.as_str())).cloned().collect(),
    )
}

fn append_change(baseline: &[Entry], mut active: Vec<Change>, anchor: i64, current: &[Entry], delta: (Vec<Entry>, Vec<String>)) -> Vec<Change> {
    let (add, remove) = if active.last().is_some_and(|change| change.after == anchor) {
        // Diff again against the state before this anchor, so retries merge cleanly and drop entries that undo it.
        active.pop();
        diff(&fold(baseline, &active), current)
    } else {
        delta
    };
    if !add.is_empty() || !remove.is_empty() {
        active.push(Change { after: anchor, add, remove });
    }
    active
}
