//! Tool changes partway through a conversation (`ai/src/tool-updates.ts`, 2.7.0).
//!
//! A request's top-level `tools` is shorthand for a leading `Message::tools` marker: tool state is one ordered list of
//! declarations, that leading one and then each marker in message order. Folding the whole list gives the tools a
//! route without in-place changes sends. A protocol that can send some changes in place keeps them where they are, so
//! the leading declaration, and the prompt cache behind it, stays fixed.

use crate::protocols::shared::flatten_tools;
use crate::types::*;
use indexmap::IndexMap;
use std::collections::HashSet;

/// The values of `capabilities.tools.updates` (compatibility `supportsToolUpdates`).
pub const ADD: &str = "add";
pub const REMOVE: &str = "remove";
pub const REPLACE: &str = "replace";
pub const ALL: &[&str] = &[ADD, REMOVE, REPLACE];

/// What a protocol can send in place of a `Message::tools` marker; the model's `supportsToolUpdates` narrows it.
pub struct ToolUpdateEncoding {
    pub kinds: &'static [&'static str],
    /// Whether the marker at this message index can be sent where it is.
    pub placeable: fn(&LLMRequest, usize) -> bool,
    /// Whether a tool can be added or removed in place.
    pub declarable: fn(&ToolEntry) -> bool,
}

/// `toolsUpdate(message)`.
pub fn tools_update(message: &Message) -> Option<&ToolChanges> {
    message.tools.as_ref().filter(|_| message.role == Role::System)
}

/// `addsTools`: whether any marker adds a tool, so a request without top-level tools still declares some.
pub fn adds_tools(request: &LLMRequest) -> bool {
    request.messages.iter().any(|message| tools_update(message).is_some_and(|tools| !tools.add.is_empty()))
}

/// The top-level tools and every tool a marker adds (`[...request.tools, ...markers.add]`).
pub fn declared_tools(request: &LLMRequest) -> Vec<ToolEntry> {
    let mut all = request.tools.clone();
    all.extend(request.messages.iter().filter_map(tools_update).flat_map(|tools| tools.add.iter().cloned()));
    all
}

/// `toolUpdateKinds`: the changes this route sends in place, the model's list that the protocol's encoding covers.
pub fn tool_update_kinds(request: &LLMRequest) -> Vec<&str> {
    let Some(encoding) = request.model.route.protocol.tool_updates() else { return vec![] };
    request
        .model
        .compatibility
        .iter()
        .flat_map(|c| c.supports_tool_updates.iter().flatten())
        .map(String::as_str)
        .filter(|kind| encoding.kinds.contains(kind))
        .collect()
}

/// `foldTools`: apply one change, removals first, then additions replace a same-named tool in place or append.
pub fn fold_tools(tools: &[ToolEntry], add: &[ToolEntry], remove: &[String]) -> Vec<ToolEntry> {
    let added: IndexMap<&str, &ToolEntry> = add.iter().map(|tool| (tool.name(), tool)).collect();
    let mut kept: Vec<ToolEntry> = tools
        .iter()
        .filter(|tool| !remove.iter().any(|name| name == tool.name()))
        .map(|tool| (*added.get(tool.name()).unwrap_or(&tool)).clone())
        .collect();
    let names: HashSet<String> = kept.iter().map(|tool| tool.name().to_string()).collect();
    kept.extend(added.values().filter(|tool| !names.contains(tool.name())).map(|tool| (*tool).clone()));
    kept
}

/// `withdrawnTools`: flattened names of the tools in `before` that `after` no longer has, including tools a redefined
/// namespace drops.
pub fn withdrawn_tools(before: &[ToolEntry], after: &[ToolEntry]) -> Vec<String> {
    let kept: HashSet<String> = flatten_tools(after).into_iter().map(|tool| tool.name).collect();
    flatten_tools(before).into_iter().map(|tool| tool.name).filter(|name| !kept.contains(name)).collect()
}

/// `mapToolUpdates`: rewrite the tools each marker adds.
pub fn map_tool_updates(messages: &mut [Message], f: impl Fn(&[ToolEntry]) -> Vec<ToolEntry>) {
    for message in messages.iter_mut().filter(|message| message.role == Role::System) {
        if let Some(tools) = message.tools.as_mut() {
            tools.add = f(&tools.add);
        }
    }
}

struct PlanStep {
    index: usize,
    native: bool,
    tools: Vec<ToolEntry>,
    changes: ToolChanges,
}

/// `planToolUpdates`: fold the declarations up to the last one this route can't send in place into the leading one
/// (the request's `tools`), and keep later markers in place, trimmed to their effective changes. A marker is sent in
/// place only after the conversation starts, when the model's `supportsToolUpdates` and the protocol's encoding both
/// cover what it does: `add` a new name, `replace` a name declared before (even if removed since), `remove` a current
/// tool. Removing a name that matches no current tool does nothing.
pub fn plan_tool_updates(request: &mut LLMRequest) {
    if !request.messages.iter().any(|message| tools_update(message).is_some()) {
        return;
    }
    let supported: Vec<String> = tool_update_kinds(request).into_iter().map(String::from).collect();
    let encoding = request.model.route.protocol.tool_updates();
    let first_turn = request.messages.iter().position(|message| message.role != Role::System);
    let mut tools = request.tools.clone();
    let mut declared: HashSet<String> = tools.iter().map(|tool| tool.name().to_string()).collect();
    let mut steps: Vec<PlanStep> = vec![];
    for (index, change) in request.messages.iter().enumerate().filter_map(|(index, message)| Some((index, tools_update(message)?))) {
        let removed: Vec<ToolEntry> = tools
            .iter()
            .filter(|tool| change.remove.iter().any(|name| name == tool.name()) && !change.add.iter().any(|added| added.name() == tool.name()))
            .cloned()
            .collect();
        let next = fold_tools(&tools, &change.add, &change.remove);
        let mut kinds: Vec<&str> = vec![];
        if !removed.is_empty() || !withdrawn_tools(&tools, &next).is_empty() {
            kinds.push(REMOVE);
        }
        kinds.extend(change.add.iter().map(|tool| if declared.contains(tool.name()) { REPLACE } else { ADD }));
        let native = first_turn.is_some_and(|first| index > first)
            && kinds.iter().all(|kind| supported.iter().any(|s| s == kind))
            && encoding.is_none_or(|e| change.add.iter().chain(&removed).all(e.declarable) && (e.placeable)(request, index));
        declared.extend(change.add.iter().map(|tool| tool.name().to_string()));
        tools = next;
        let changes = ToolChanges { add: change.add.clone(), remove: removed.iter().map(|tool| tool.name().to_string()).collect() };
        steps.push(PlanStep { index, native, tools: tools.clone(), changes });
    }
    let cut = steps.iter().rposition(|step| !step.native);
    if let Some(cut) = cut {
        request.tools = steps[cut].tools.clone();
    }
    let mut kept: IndexMap<usize, ToolChanges> =
        steps.into_iter().skip(cut.map_or(0, |cut| cut + 1)).map(|step| (step.index, step.changes)).collect();
    let messages = std::mem::take(&mut request.messages);
    request.messages = messages
        .into_iter()
        .enumerate()
        .filter_map(|(index, mut message)| {
            if tools_update(&message).is_none() {
                return Some(message);
            }
            if let Some(changes) = kept.swap_remove(&index).filter(|changes| !changes.add.is_empty() || !changes.remove.is_empty()) {
                message.tools = Some(changes);
                return Some(message);
            }
            if message.content.is_empty() {
                return None;
            }
            Some(Message { id: message.id, ..Message::new(Role::System, message.content) })
        })
        .collect();
}
