//! Tool changes partway through a conversation (opencode 2.7.0): `tool-updates.test.ts` and the tool update cases of
//! `google-interactions.test.ts`. `ai.loop` and the compaction endpoint cases have no counterpart.

use oc_ai::protocols::{anthropic_messages, google_interactions, openai_responses};
use oc_ai::route::auth;
use oc_ai::testing::compile_body;
use oc_ai::tool_updates::{plan_tool_updates, ALL};
use oc_ai::types::{CacheMessages, CachePolicyObject, FreeformFormat};
use oc_ai::*;
use serde_json::{json, Value};

fn model(route: route::Route, id: &str, compatibility: Value) -> LanguageModel {
    route.auth(auth::none()).model(id).unwrap().with_compatibility(serde_json::from_value(compatibility).unwrap())
}

fn updates(list: Option<&[&str]>) -> Value {
    list.map_or(json!({}), |list| json!({ "supportsToolUpdates": list }))
}

fn anthropic(id: &str, list: Option<&[&str]>) -> LanguageModel {
    model(anthropic_messages::route(), id, updates(list))
}

fn openai(list: Option<&[&str]>) -> LanguageModel {
    model(openai_responses::route(), "gpt-6-astra", updates(list))
}

fn opus5() -> LanguageModel {
    anthropic("claude-opus-5", Some(ALL))
}

fn astra() -> LanguageModel {
    openai(Some(ALL))
}

fn package(name: &str, id: &str) -> LanguageModel {
    let settings = json!({"apiKey": "test", "baseURL": "https://api.test/v1"});
    oc_ai::providers::language_model(&format!("@opencode/ai/providers/{name}"), id, settings.as_object().unwrap())
        .unwrap()
        .with_compatibility(serde_json::from_value(updates(Some(ALL))).unwrap())
}

fn chat() -> LanguageModel {
    package("openai/chat", "gpt-4.1-mini")
}

fn gemini() -> LanguageModel {
    package("google", "gemini-3.5-flash")
}

fn interactions(compatibility: Value) -> LanguageModel {
    model(google_interactions::route(), "gemini-4-neon", compatibility)
}

fn updating() -> LanguageModel {
    interactions(json!({"supportsSystemUpdates": true, "supportsToolUpdates": ALL}))
}

fn described(name: &str, description: &str) -> ToolEntry {
    ToolEntry::Tool(ToolDefinition::new(name, description, json!({"type": "object"})))
}

fn tool(name: &str) -> ToolEntry {
    described(name, &format!("{name} tool"))
}

fn namespace(name: &str, tools: &[&str]) -> ToolEntry {
    serde_json::from_value(json!({"type": "namespace", "name": name, "tools": tools.iter().map(|name| tool(name)).collect::<Vec<_>>()})).unwrap()
}

fn user(text: &str) -> Message {
    Message::user_text(text)
}

fn assistant(text: &str) -> Message {
    Message::assistant(vec![ContentPart::text(text)])
}

fn add(tools: &[ToolEntry]) -> Message {
    Message::tools(tools.to_vec(), vec![])
}

fn remove(names: &[&str]) -> Message {
    change(&[], names)
}

fn change(tools: &[ToolEntry], names: &[&str]) -> Message {
    Message::tools(tools.to_vec(), names.iter().map(|name| name.to_string()).collect())
}

fn call(name: &str) -> Message {
    serde_json::from_value(json!({"role": "assistant", "content": [{"type": "tool-call", "id": "call_1", "name": name, "input": {"path": "a.txt"}}]})).unwrap()
}

fn result(name: &str) -> Message {
    serde_json::from_value(json!({"role": "tool", "content": [{"type": "tool-result", "id": "call_1", "name": name, "result": {"type": "json", "value": {"ok": true}}}]}))
        .unwrap()
}

fn request(model: LanguageModel, tools: &[ToolEntry], messages: Vec<Message>) -> LLMRequest {
    let mut request = LLMRequest::new(model);
    request.tools = tools.to_vec();
    request.messages = messages;
    request.cache = Some(CachePolicy::none());
    request
}

async fn compile(model: LanguageModel, tools: &[ToolEntry], messages: Vec<Message>) -> Value {
    compile_body(&request(model, tools, messages)).await.unwrap()
}

fn swap() -> Message {
    change(&[tool("write")], &["edit"])
}

fn conversation() -> Vec<Message> {
    vec![user("Fix it."), assistant("Done."), swap(), user("Next.")]
}

fn folded() -> Vec<Message> {
    vec![user("Fix it."), assistant("Done."), user("Next.")]
}

fn names(tools: &[ToolEntry]) -> Vec<String> {
    tools.iter().map(|tool| tool.name().to_string()).collect()
}

/// The names a compiled body declares at the top level (a hosted tool by its type).
fn top(body: &Value) -> Vec<&str> {
    body["tools"].as_array().into_iter().flatten().map(|tool| tool.get("name").unwrap_or(&tool["type"]).as_str().unwrap()).collect()
}

fn system(body: &Value) -> Vec<&Value> {
    body["messages"].as_array().unwrap().iter().filter(|message| message["role"] == "system").collect()
}

fn last(body: &Value) -> &Value {
    body["messages"].as_array().unwrap().last().unwrap()
}

// ---------------------------------------------------------------------------------------------
// planToolUpdates
// ---------------------------------------------------------------------------------------------

#[test]
fn a_marker_is_an_empty_system_message_that_round_trips() {
    let message = change(&[tool("write")], &["edit"]);
    assert_eq!((message.role, message.content.len()), (Role::System, 0));
    let value = serde_json::to_value(&message).unwrap();
    assert_eq!(value["tools"], json!({"add": [{"type": "tool", "name": "write", "description": "write tool", "inputSchema": {"type": "object"}}], "remove": ["edit"]}));
    assert_eq!(serde_json::from_value::<Message>(value).unwrap(), message);
    assert!(serde_json::to_value(Message::system("Note.")).unwrap().get("tools").is_none());
}

fn plan(mut request: LLMRequest) -> LLMRequest {
    plan_tool_updates(&mut request);
    request
}

/// The markers left in place, as the names (with the description of a redefinition) they add and remove.
fn markers(request: &LLMRequest) -> Vec<(Vec<String>, Vec<String>)> {
    let label = |tool: &ToolEntry| match tool {
        ToolEntry::Tool(definition) if definition.description.ends_with("v2") => definition.description.clone(),
        other => other.name().to_string(),
    };
    let tools = request.messages.iter().filter_map(|message| message.tools.as_ref());
    tools.map(|tools| (tools.add.iter().map(label).collect(), tools.remove.clone())).collect()
}

fn kept(list: &[(&[&str], &[&str])]) -> Vec<(Vec<String>, Vec<String>)> {
    let own = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
    list.iter().map(|(add, remove)| (own(add), own(remove))).collect()
}

#[test]
fn folds_every_marker_in_history_order_on_a_route_without_in_place_changes() {
    let mut noted = Message::system("Tools changed.");
    noted.tools = Some(ToolChanges { add: vec![described("read", "read v2")], remove: vec![] });
    let result = plan(request(
        chat(),
        &[tool("read"), tool("edit"), tool("lookup")],
        vec![user("One."), add(&[tool("write"), described("edit", "edit v2")]), user("Two."), remove(&["lookup", "read"]), noted],
    ));
    assert_eq!(result.tools, [described("edit", "edit v2"), tool("write"), described("read", "read v2")]);
    assert_eq!(result.messages, [user("One."), user("Two."), Message::system("Tools changed.")]);
}

#[test]
fn keeps_a_request_without_markers() {
    let plain = request(opus5(), &[tool("read")], vec![user("hi")]);
    let planned = plan(plain.clone());
    assert_eq!((planned.tools, planned.messages), (plain.tools, plain.messages));
}

fn history() -> Vec<Message> {
    vec![
        user("One."),
        add(&[tool("jira")]),
        user("Two."),
        remove(&["edit"]),
        user("Three."),
        add(&[tool("write")]),
        user("Four."),
        add(&[described("read", "read v2")]),
    ]
}

fn planned(list: Option<&[&str]>, messages: Vec<Message>) -> LLMRequest {
    plan(request(anthropic("claude-opus-5", list), &[tool("read"), tool("edit")], messages))
}

#[test]
fn folds_up_to_the_last_marker_the_model_cannot_take_in_place() {
    type Kept<'a> = &'a [(&'a [&'a str], &'a [&'a str])];
    let cases: &[(Option<&[&str]>, &[&str], Kept)] = &[
        (None, &["read", "jira", "write"], &[]),
        (Some(&[]), &["read", "jira", "write"], &[]),
        (Some(&["add"]), &["read", "jira", "write"], &[]),
        (Some(&["add", "remove"]), &["read", "jira", "write"], &[]),
        (Some(&["add", "replace"]), &["read", "jira"], &[(&["write"], &[]), (&["read v2"], &[])]),
        (Some(&["remove", "replace"]), &["read", "jira", "write"], &[(&["read v2"], &[])]),
        (Some(ALL), &["read", "edit"], &[(&["jira"], &[]), (&[], &["edit"]), (&["write"], &[]), (&["read v2"], &[])]),
    ];
    for (list, tools, expected) in cases {
        let result = planned(*list, history());
        assert_eq!(names(&result.tools), *tools, "{list:?}");
        assert_eq!(markers(&result), kept(expected), "{list:?}");
    }
}

#[test]
fn keeps_additions_after_the_last_removal_when_only_additions_are_supported() {
    let result = planned(Some(&["add"]), history()[..6].to_vec());
    assert_eq!(names(&result.tools), ["read", "jira"]);
    assert_eq!(markers(&result), kept(&[(&["write"], &[])]));
}

#[test]
fn counts_adding_a_tool_removed_earlier_as_a_replacement() {
    let result = planned(Some(&["add", "remove"]), vec![user("One."), remove(&["edit"]), user("Two."), add(&[tool("edit")])]);
    assert_eq!(names(&result.tools), ["read", "edit"]);
    assert!(markers(&result).is_empty());
}

#[test]
fn treats_removing_and_adding_a_name_in_one_marker_as_a_replacement() {
    let messages = || vec![user("One."), change(&[described("edit", "edit v2")], &["edit"])];
    assert_eq!(markers(&planned(Some(&["replace"]), messages())), kept(&[(&["edit v2"], &[])]));
    assert!(markers(&planned(Some(&["remove"]), messages())).is_empty());
}

#[test]
fn drops_removals_of_unknown_names_and_markers_that_change_nothing() {
    let result = planned(Some(ALL), vec![user("One."), remove(&["ghost", "edit"]), remove(&["ghost"]), remove(&[])]);
    assert_eq!(names(&result.tools), ["read", "edit"]);
    assert_eq!(result.messages.len(), 2);
    assert_eq!(markers(&result), kept(&[(&[], &["edit"])]));
}

#[test]
fn folds_markers_before_the_conversation_starts() {
    let result = planned(Some(ALL), vec![change(&[tool("jira")], &["read"]), user("One.")]);
    assert_eq!(names(&result.tools), ["edit", "jira"]);
    assert_eq!(result.messages, [user("One.")]);
}

#[test]
fn counts_a_namespace_redefined_without_some_tools_as_a_removal() {
    let planned = |list: &[&str]| {
        plan(request(
            anthropic("claude-opus-5", Some(list)),
            &[namespace("jira", &["read", "edit"])],
            vec![user("One."), add(&[namespace("jira", &["read"])])],
        ))
    };
    assert!(markers(&planned(&["add", "replace"])).is_empty());
    assert_eq!(markers(&planned(ALL)).len(), 1);
}

// ---------------------------------------------------------------------------------------------
// Leading declaration, wrappers, cache policy
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn top_level_tools_compile_as_a_marker_that_leads_the_history() {
    let tools = [tool("read"), tool("edit")];
    for model in [chat(), gemini(), anthropic("claude-opus-5", None), opus5(), openai(None), astra(), updating()] {
        let direct = compile(model.clone(), &tools, conversation()).await;
        let leading = std::iter::once(add(&tools)).chain(conversation()).collect();
        assert_eq!(compile(model, &[], leading).await, direct);
    }
}

#[tokio::test]
async fn folding_every_marker_matches_the_final_tools_listed_up_front() {
    for model in [chat(), gemini(), anthropic("claude-opus-5", None), openai(None)] {
        let with = compile(model.clone(), &[tool("read"), tool("edit")], conversation()).await;
        assert_eq!(with, compile(model, &[tool("read"), tool("write")], folded()).await);
    }
}

#[test]
fn protocol_wrappers_forward_the_encoding() {
    let native = |model: LanguageModel| {
        let result = plan(request(model, &[tool("read"), tool("edit")], conversation()));
        markers(&result).len()
    };
    let wrapped = |name: &str, settings: Value| {
        oc_ai::providers::language_model(&format!("@opencode/ai/providers/{name}"), "claude-opus-5", settings.as_object().unwrap())
            .unwrap()
            .with_compatibility(serde_json::from_value(updates(Some(ALL))).unwrap())
    };
    assert_eq!(native(wrapped("google-vertex/messages", json!({"accessToken": "test", "location": "global", "project": "test"}))), 1);
    assert_eq!(native(wrapped("amazon-bedrock/mantle/messages", json!({"apiKey": "test", "region": "us-east-1"}))), 1);
    assert_eq!(native(opus5()), 1);
    assert_eq!(native(chat()), 0);
}

#[tokio::test]
async fn walks_the_tail_breakpoint_back_past_a_trailing_marker() {
    let mut req = request(opus5(), &[tool("read"), tool("edit")], vec![user("first"), assistant("reply"), user("latest"), swap()]);
    req.cache = Some(CachePolicy::Object(CachePolicyObject { messages: Some(CacheMessages::Tail { tail: 1 }), ..Default::default() }));
    let body = compile_body(&req).await.unwrap();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages[messages.len() - 2], json!({"role": "user", "content": [{"type": "text", "text": "latest", "cache_control": {"type": "ephemeral"}}]}));
    assert_eq!(last(&body)["role"], "system");
}

// ---------------------------------------------------------------------------------------------
// Anthropic Messages
// ---------------------------------------------------------------------------------------------

fn addition(name: &str, description: &str) -> Value {
    json!({
        "type": "tool_addition",
        "tool": {"type": "tool_definition", "definition": {"name": name, "description": description, "input_schema": {"type": "object"}}},
    })
}

fn added(name: &str) -> Value {
    addition(name, &format!("{name} tool"))
}

fn removal(name: &str) -> Value {
    json!({"type": "tool_removal", "tool": {"type": "tool_reference", "name": name}})
}

#[tokio::test]
async fn anthropic_lowers_markers_to_native_system_messages() {
    let body = compile(opus5(), &[tool("read"), tool("edit")], conversation()).await;
    assert_eq!(top(&body), ["read", "edit"]);
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": "Fix it."}]},
            {"role": "assistant", "content": [{"type": "text", "text": "Done."}]},
            {"role": "user", "content": [{"type": "text", "text": "Next."}]},
            {"role": "system", "content": [added("write"), removal("edit")]},
        ])
    );
    let plain = compile(opus5(), &[tool("read"), tool("write")], vec![user("x")]).await;
    assert_eq!(body["messages"][3]["content"][0]["tool"]["definition"], plain["tools"][1]);
}

#[tokio::test]
async fn anthropic_redefines_and_readds_tools() {
    let messages = vec![
        user("One."),
        add(&[described("edit", "edit v2")]),
        user("Two."),
        remove(&["read"]),
        user("Three."),
        add(&[tool("read")]),
    ];
    let body = compile(opus5(), &[tool("read"), tool("edit")], messages).await;
    assert_eq!(top(&body), ["read", "edit"]);
    let content: Vec<&Value> = system(&body).into_iter().map(|message| &message["content"]).collect();
    assert_eq!(content, [&json!([addition("edit", "edit v2")]), &json!([removal("read")]), &json!([added("read")])]);
}

#[tokio::test]
async fn anthropic_removes_the_tools_a_redefined_namespace_leaves_out() {
    let messages = vec![user("One."), add(&[namespace("jira", &["read"])])];
    let body = compile(opus5(), &[namespace("jira", &["read", "edit"])], messages).await;
    assert_eq!(last(&body), &json!({"role": "system", "content": [addition("jira_read", "read tool"), removal("jira_edit")]}));
}

#[tokio::test]
async fn anthropic_adds_tools_without_top_level_ones_and_keeps_tool_choice() {
    let mut req = request(opus5(), &[], vec![user("Go."), add(&[tool("jira")])]);
    req.tool_choice = Some(serde_json::from_value(json!({"type": "tool", "name": "jira"})).unwrap());
    let body = compile_body(&req).await.unwrap();
    assert!(body.get("tools").is_none());
    assert_eq!(body["tool_choice"], json!({"type": "tool", "name": "jira"}));
    assert_eq!(last(&body), &json!({"role": "system", "content": [added("jira")]}));
}

#[tokio::test]
async fn anthropic_folds_markers_no_user_message_or_tool_result_would_precede() {
    let messages = vec![user("Fix it."), assistant("Done."), swap(), assistant("More."), user("Next."), add(&[tool("jira")])];
    let body = compile(opus5(), &[tool("read"), tool("edit")], messages).await;
    assert_eq!(top(&body), ["read", "write"]);
    assert_eq!(last(&body), &json!({"role": "system", "content": [added("jira")]}));
    assert_eq!(system(&body).len(), 1);

    let blank = vec![user("hi"), assistant("hello"), user("   "), add(&[tool("write")])];
    let body = compile(opus5(), &[tool("read")], blank).await;
    assert_eq!(top(&body), ["read", "write"]);
    assert!(system(&body).is_empty());
}

#[tokio::test]
async fn anthropic_sends_removals_as_blocks_of_one_message_and_nothing_for_unknown_names() {
    let tools = [tool("read"), tool("edit"), tool("write")];
    let body = compile(opus5(), &tools, vec![user("Go."), remove(&["read", "ghost", "write"])]).await;
    assert_eq!(last(&body), &json!({"role": "system", "content": [removal("read"), removal("write")]}));
    let body = compile(opus5(), &tools[..1], vec![user("Go."), remove(&["ghost"])]).await;
    assert_eq!(body["messages"], json!([{"role": "user", "content": [{"type": "text", "text": "Go."}]}]));
}

#[tokio::test]
async fn anthropic_moves_a_marker_between_a_call_and_its_result_after_the_result() {
    let messages = vec![user("Read it."), call("read"), add(&[tool("write")]), result("read")];
    let body = compile(opus5(), &[tool("read"), tool("edit")], messages).await;
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": "Read it."}]},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "call_1", "name": "read", "input": {"path": "a.txt"}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_1", "content": "{\"ok\":true}"}]},
            {"role": "system", "content": [added("write")]},
        ])
    );
}

#[tokio::test]
async fn anthropic_asks_for_the_inline_tools_beta_only_when_markers_are_sent() {
    for (messages, expected) in [(conversation(), true), (folded(), false)] {
        let req = request(opus5(), &[tool("read"), tool("edit")], messages);
        let compiled = Client::new().compile(&req).await.unwrap();
        let betas = compiled.prepared.headers.get("anthropic-beta").cloned().unwrap_or_default();
        assert_eq!(betas.split(',').any(|beta| beta == "inline-tools-2026-09-15"), expected, "{betas}");
    }
}

#[tokio::test]
async fn anthropic_folds_markers_when_the_model_lacks_updates_or_system_updates() {
    for model in [anthropic("claude-opus-5", None), anthropic("claude-opus-4-5", Some(ALL))] {
        let body = compile(model, &[tool("read"), tool("edit")], conversation()).await;
        assert!(system(&body).is_empty());
        assert_eq!(top(&body), ["read", "write"]);
    }
}

// ---------------------------------------------------------------------------------------------
// OpenAI Responses
// ---------------------------------------------------------------------------------------------

/// The `additional_tools` items' tools by description.
fn additional(body: &Value) -> Vec<Vec<&str>> {
    let items = body["input"].as_array().unwrap().iter().filter(|item| item["type"] == "additional_tools");
    items.map(|item| item["tools"].as_array().unwrap().iter().map(|tool| tool["description"].as_str().unwrap()).collect()).collect()
}

/// One line per input item: declared tools, developer text, or the role or type.
fn trace(body: &Value) -> Vec<String> {
    let line = |item: &Value| {
        if item["type"] == "additional_tools" {
            let names: Vec<&str> = item["tools"].as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
            return format!("tools: {}", names.join(", "));
        }
        let text = item["content"].as_str().filter(|_| item["role"] == "developer");
        text.or(item["role"].as_str()).or(item["type"].as_str()).unwrap().to_string()
    };
    body["input"].as_array().unwrap().iter().map(line).collect()
}

fn hint(unavailable: &[&str]) -> String {
    let notice = "Tool update: the tools below are added to the ones you already have. Earlier tools stay available unless marked unavailable, and a tool declared again replaces its earlier definition.";
    if unavailable.is_empty() { notice.into() } else { format!("{notice}\nStill unavailable: {}.", unavailable.join(", ")) }
}

#[tokio::test]
async fn responses_declare_every_tool_in_a_leading_item() {
    let tools = [tool("read"), tool("edit")];
    let body = compile(astra(), &tools, vec![user("Go.")]).await;
    let plain = compile(openai(None), &tools, vec![user("Go.")]).await;
    assert!(body.get("tools").is_none());
    assert_eq!(
        body["input"],
        json!([
            {"type": "additional_tools", "role": "developer", "tools": plain["tools"]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Go."}]},
        ])
    );
    assert!(additional(&plain).is_empty());
}

#[tokio::test]
async fn responses_add_and_redefine_tools_with_later_items_after_a_hint() {
    let messages = vec![user("Fix it."), add(&[tool("write")]), user("Next."), add(&[described("edit", "edit v2")])];
    let body = compile(astra(), &[tool("read"), tool("edit")], messages).await;
    assert!(body.get("tools").is_none());
    assert_eq!(additional(&body), [vec!["read tool", "edit tool"], vec!["write tool"], vec!["edit v2"]]);
    assert_eq!(trace(&body), ["tools: read, edit", "user", &hint(&[]), "tools: write", "user", &hint(&[]), "tools: edit"]);
}

#[tokio::test]
async fn responses_send_the_first_item_without_a_hint_when_no_tools_lead() {
    let messages = vec![user("Go."), add(&[tool("jira")]), user("More."), add(&[tool("write")])];
    let body = compile(astra(), &[], messages).await;
    assert_eq!(trace(&body), ["user", "tools: jira", "user", &hint(&[]), "tools: write"]);
}

#[tokio::test]
async fn responses_announce_removals_and_list_them_in_later_hints_until_readded() {
    let messages =
        vec![user("One."), remove(&["edit", "write"]), user("Two."), add(&[tool("jira")]), user("Three."), add(&[tool("edit")])];
    let body = compile(astra(), &[tool("read"), tool("edit"), tool("write")], messages).await;
    assert_eq!(
        trace(&body),
        [
            "tools: read, edit, write",
            "user",
            "These tools are no longer available. Do not call them: edit, write.",
            "user",
            &hint(&["edit", "write"]),
            "tools: jira",
            "user",
            &hint(&["write"]),
            "tools: edit",
        ]
    );
}

#[tokio::test]
async fn responses_send_a_redefinition_and_a_removal_of_one_marker_in_order() {
    let messages = vec![user("One."), change(&[described("read", "read v2")], &["edit"])];
    let body = compile(astra(), &[tool("read"), tool("edit")], messages).await;
    assert_eq!(
        trace(&body),
        ["tools: read, edit", "user", &hint(&[]), "tools: read", "These tools are no longer available. Do not call them: edit."]
    );
}

#[tokio::test]
async fn responses_fold_what_the_model_does_not_list() {
    let mut messages = conversation();
    messages.push(add(&[tool("jira")]));
    let body = compile(openai(Some(&["add", "replace"])), &[tool("read"), tool("edit")], messages).await;
    assert_eq!(trace(&body), ["tools: read, write", "user", "assistant", "user", &hint(&[]), "tools: jira"]);

    // `replace` without `add` declares nothing in place.
    let redefined = vec![user("Go."), add(&[described("edit", "edit v2")])];
    let body = compile(openai(Some(&["replace"])), &[tool("read"), tool("edit")], redefined).await;
    assert!(additional(&body).is_empty());
    assert_eq!((&body["tools"][0]["description"], &body["tools"][1]["description"]), (&json!("read tool"), &json!("edit v2")));

    let both = vec![user("Go."), add(&[described("edit", "edit v2"), tool("jira")])];
    let body = compile(openai(Some(&["add"])), &[tool("read"), tool("edit")], both).await;
    assert_eq!(additional(&body), [vec!["read tool", "edit v2", "jira tool"]]);
}

#[tokio::test]
async fn responses_keep_hosted_tools_top_level_and_fold_changes_to_them() {
    let image: ToolEntry = serde_json::from_value(json!({
        "type": "tool", "name": "image_generation", "description": "Generate an image.", "inputSchema": {"type": "object"},
        "native": {"openai": {"type": "image_generation"}},
    }))
    .unwrap();
    for (tools, messages) in
        [(vec![tool("read"), image.clone()], vec![user("Go.")]), (vec![tool("read")], vec![user("Go."), add(&[image.clone()])])]
    {
        let body = compile(astra(), &tools, messages).await;
        assert_eq!(top(&body), ["image_generation"]);
        assert_eq!(additional(&body), [vec!["read tool"]]);
    }
}

#[tokio::test]
async fn responses_keep_tool_choice_for_tools_declared_only_in_place() {
    let mut req = request(astra(), &[tool("read")], vec![user("Go.")]);
    req.tool_choice = Some(serde_json::from_value(json!({"type": "tool", "name": "read"})).unwrap());
    assert_eq!(compile_body(&req).await.unwrap()["tool_choice"], json!({"type": "function", "name": "read"}));

    let mut req = request(astra(), &[], vec![user("Go."), add(&[tool("jira")])]);
    req.tool_choice = Some(serde_json::from_value(json!({"type": "required"})).unwrap());
    let body = compile_body(&req).await.unwrap();
    assert_eq!(body["tool_choice"], "required");
    assert_eq!(additional(&body), [vec!["jira tool"]]);
}

#[tokio::test]
async fn responses_send_a_markers_own_text_after_its_changes() {
    let mut noted = Message::system("Use jira now.");
    noted.tools = Some(ToolChanges { add: vec![tool("jira")], remove: vec![] });
    let body = compile(astra(), &[tool("read")], vec![user("Go."), noted]).await;
    assert_eq!(trace(&body), ["tools: read", "user", &hint(&[]), "tools: jira", "Use jira now."]);
}

#[tokio::test]
async fn responses_add_freeform_tools_as_custom_tools_and_replay_their_calls() {
    let run = ToolEntry::Tool(
        ToolDefinition::new("run", "Run code", json!({"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"]}))
            .with_freeform(Some(serde_json::from_value(json!({"type": "text"})).unwrap())),
    );
    let formats: Vec<FreeformFormat> = serde_json::from_value(json!(["text"])).unwrap();
    let ran: Message =
        serde_json::from_value(json!({"role": "assistant", "content": [{"type": "tool-call", "id": "call_1", "name": "run", "input": {"code": "ls"}}]})).unwrap();
    let messages = vec![user("Run it."), add(&[run.clone()]), ran, result("run")];
    let body = compile(astra().with_freeform(formats.clone()), &[tool("read")], messages).await;
    let plain = compile(openai(None).with_freeform(formats), &[tool("read"), run], vec![user("x")]).await;
    assert_eq!(plain["tools"][1]["type"], "custom");
    assert_eq!(body["input"][3], json!({"type": "additional_tools", "role": "developer", "tools": [plain["tools"][1]]}));
    assert_eq!((&body["input"][4]["type"], &body["input"][4]["input"]), (&json!("custom_tool_call"), &json!("ls")));
}

#[tokio::test]
async fn responses_fold_changes_beside_automatic_compaction() {
    let mut req = request(astra(), &[tool("read"), tool("edit")], conversation());
    let options = json!({"contextManagement": [{"type": "compaction", "compactThreshold": 9000}]});
    req.provider_options = Some(options.as_object().unwrap().clone());
    let body = compile_body(&req).await.unwrap();
    assert!(additional(&body).is_empty());
    assert_eq!(top(&body), ["read", "write"]);
}

// ---------------------------------------------------------------------------------------------
// Google Interactions
// ---------------------------------------------------------------------------------------------

fn function(name: &str) -> Value {
    json!({"type": "function", "name": name, "description": format!("{name} tool"), "parameters": {"type": "object"}})
}

/// The `system_input` steps of a body.
fn steps(body: &Value) -> Vec<&Value> {
    body["input"].as_array().unwrap().iter().filter(|step| step["type"] == "system_input").collect()
}

#[tokio::test]
async fn interactions_merge_the_text_and_tool_updates_of_one_boundary() {
    let messages = vec![user("One."), call("read"), result("read"), Message::system("Reply in French."), swap(), Message::system("Be brief.")];
    let body = compile(updating(), &[tool("read"), tool("edit")], messages).await;
    assert_eq!(body["tools"], json!([function("read"), function("edit")]));
    let input = body["input"].as_array().unwrap();
    assert_eq!(
        input[input.len() - 3..],
        [
            json!({"type": "model_output", "content": [{"type": "text", "text": "…"}]}),
            json!({
                "type": "system_input",
                "content": [{"type": "text", "text": "Reply in French."}, {"type": "text", "text": "Be brief."}],
                "removed_tools": [{"type": "function", "name": "edit"}],
                "added_tools": [function("write")],
            }),
            json!({"type": "user_input", "content": [{"type": "text", "text": "Continue."}]}),
        ]
    );
    // The key order Google's examples use is the one sent.
    assert_eq!(steps(&body)[0].as_object().unwrap().keys().collect::<Vec<_>>(), ["type", "content", "removed_tools", "added_tools"]);
}

#[tokio::test]
async fn interactions_add_remove_and_redefine_while_top_level_tools_stay() {
    let messages = vec![
        user("One."),
        assistant("A."),
        add(&[tool("write")]),
        user("Two."),
        assistant("B."),
        add(&[described("edit", "edit v2")]),
        remove(&["write"]),
        user("Three."),
        assistant("C."),
        change(&[tool("read")], &["read"]),
        remove(&["read"]),
        user("Four."),
    ];
    let body = compile(updating(), &[tool("read"), tool("edit")], messages).await;
    assert_eq!(body["tools"], json!([function("read"), function("edit")]));
    let v2 = json!({"type": "function", "name": "edit", "description": "edit v2", "parameters": {"type": "object"}});
    assert_eq!(
        steps(&body),
        [
            &json!({"type": "system_input", "added_tools": [function("write")]}),
            &json!({"type": "system_input", "removed_tools": [{"type": "function", "name": "edit"}, {"type": "function", "name": "write"}], "added_tools": [v2]}),
            &json!({"type": "system_input", "removed_tools": [{"type": "function", "name": "read"}]}),
        ]
    );
}

#[tokio::test]
async fn interactions_readd_a_removed_tool_without_removing_it_again() {
    let messages =
        vec![user("One."), assistant("A."), remove(&["edit"]), user("Two."), assistant("B."), add(&[tool("edit")]), user("Three.")];
    let body = compile(updating(), &[tool("read"), tool("edit")], messages).await;
    assert_eq!(
        steps(&body),
        [
            &json!({"type": "system_input", "removed_tools": [{"type": "function", "name": "edit"}]}),
            &json!({"type": "system_input", "added_tools": [function("edit")]}),
        ]
    );
}

#[tokio::test]
async fn interactions_fold_without_system_updates_and_reject_hosted_tools() {
    let messages = vec![user("One."), assistant("A."), add(&[tool("write")]), user("Two.")];
    let body = compile(interactions(updates(Some(ALL))), &[tool("read")], messages).await;
    assert_eq!(body["tools"], json!([function("read"), function("write")]));
    assert!(steps(&body).is_empty());

    let search: ToolEntry = serde_json::from_value(json!({
        "type": "tool", "name": "google_search", "description": "Search.", "inputSchema": {"type": "object"},
        "native": {"google": {"type": "google_search"}},
    }))
    .unwrap();
    let messages = vec![user("One."), assistant("A."), add(&[search]), user("Two.")];
    let error = compile_body(&request(updating(), &[tool("read")], messages)).await.unwrap_err();
    assert_eq!(error.to_string(), "Google Interactions hosted tools are not supported");
}
