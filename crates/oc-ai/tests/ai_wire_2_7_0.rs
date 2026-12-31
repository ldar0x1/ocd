//! opencode 2.7.0 (packages/ai) on the wire, first part: tool calls are finalised and sent only when the response
//! finishes with `stop` or `tool-calls` (#75446), Anthropic Messages and Bedrock Converse hold a completed call until
//! the next block or a stop reason that confirms it (#75447), OpenAI Chat closes its text before the tool calls and
//! reads string and message-less stream errors (#74440), two more context-overflow texts and Bedrock Responses'
//! `Input is too long.` (#75907, #71775), Groq's `reasoning_format` (#76511), and `tool-input-delta` without a parsed
//! `input`. Every stream is decoded from bytes; nothing is sent.

mod common;

use oc_ai::error::{classify_provider_failure, is_context_overflow, ProviderFailure};
use oc_ai::protocols::{bedrock_converse as bc, cohere_chat as cc, google_interactions as gi, mistral_chat as mc, openai_responses as oai};
use oc_ai::route::auth;
use oc_ai::route::framing::encode_aws_message;
use oc_ai::testing::{compile_body, decode, decode_ok};
use oc_ai::*;
use serde_json::{json, Value};

fn package(name: &str, id: &str, settings: Value) -> LanguageModel {
    oc_ai::providers::language_model(&format!("@opencode/ai/providers/{name}"), id, settings.as_object().unwrap()).unwrap()
}

/// What upstream's `response.events` holds (no step boundaries), as `type:id` or the bare type.
fn wire(events: &[LLMEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|e| !matches!(e, LLMEvent::StepStart { .. } | LLMEvent::StepFinish { .. }))
        .map(|e| match serde_json::to_value(e).unwrap().get("id").and_then(Value::as_str) {
            Some(id) => format!("{}:{id}", e.type_name()),
            None => e.type_name().to_string(),
        })
        .collect()
}

/// The events of a stream that ends early: everything before the error its missing end raises.
fn before_the_end(request: &LLMRequest, body: &[u8]) -> Vec<LLMEvent> {
    let out = decode(request, body);
    assert!(out.last().is_some_and(Result::is_err), "the stream ends unfinished");
    out.into_iter().filter_map(Result::ok).collect()
}

fn kinds(events: &[LLMEvent]) -> Vec<&'static str> {
    events.iter().filter(|e| !matches!(e, LLMEvent::StepStart { .. } | LLMEvent::StepFinish { .. })).map(LLMEvent::type_name).collect()
}

fn has(events: &[LLMEvent], kind: &str) -> bool {
    events.iter().any(|e| e.type_name() == kind)
}

/// No tool input was closed, called or reported malformed.
fn assert_no_tool_settlement(events: &[LLMEvent]) {
    for kind in ["tool-input-end", "tool-call", "tool-input-error"] {
        assert!(!has(events, kind), "{kind} in {:?}", kinds(events));
    }
}

fn calls(events: &[LLMEvent]) -> Vec<(String, String, Value)> {
    events
        .iter()
        .filter_map(|e| match e {
            LLMEvent::ToolCall { id, name, input, .. } => Some((id.clone(), name.clone(), input.clone())),
            _ => None,
        })
        .collect()
}

fn finish(events: &[LLMEvent]) -> (FinishReason, Option<String>) {
    match events.last() {
        Some(LLMEvent::Finish { reason, .. }) => (reason.normalized, reason.raw.clone()),
        other => panic!("no finish: {other:?}"),
    }
}

fn text(events: &[LLMEvent]) -> String {
    events.iter().filter_map(|e| if let LLMEvent::TextDelta { text, .. } = e { Some(text.as_str()) } else { None }).collect()
}

fn sse(frames: &[Value]) -> Vec<u8> {
    frames.iter().map(|f| format!("data: {f}\n\n")).collect::<String>().into_bytes()
}

// ---------------------------------------------------------------------------------------------
// tool-input-delta carries only the text
// ---------------------------------------------------------------------------------------------

// tool-stream.test.ts, openai-chat.test.ts, anthropic-messages.test.ts, bedrock-converse.test.ts, mistral-chat.test.ts:
// the delta events lost their `input`.
#[test]
fn tool_input_deltas_have_no_parsed_input() {
    let req = LLMRequest::new(chat());
    let events = decode_ok(
        &req,
        &sse(&[
            chunk(json!({"tool_calls": [{"index": 0, "id": "call_1", "function": {"name": "lookup", "arguments": "{\"query\""}}]}), None),
            chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": ":\"weather\"}"}}]}), None),
            chunk(json!({}), Some("tool_calls")),
        ]),
    );
    let deltas: Vec<Value> = events.iter().filter(|e| e.type_name() == "tool-input-delta").map(|e| serde_json::to_value(e).unwrap()).collect();
    assert_eq!(
        deltas,
        vec![
            json!({"type": "tool-input-delta", "id": "call_1", "name": "lookup", "text": "{\"query\""}),
            json!({"type": "tool-input-delta", "id": "call_1", "name": "lookup", "text": ":\"weather\"}"}),
        ]
    );
    assert_eq!(calls(&events), vec![("call_1".into(), "lookup".into(), json!({"query": "weather"}))]);
}

// ---------------------------------------------------------------------------------------------
// Anthropic Messages (#75446, #75447)
// ---------------------------------------------------------------------------------------------

fn anthropic() -> LLMRequest {
    LLMRequest::new(package("anthropic", "claude-sonnet-4-5", json!({"apiKey": "test", "baseURL": "https://api.anthropic.test/v1"}))).prompt("Hello")
}

fn anthropic_sse(frames: &[Value]) -> Vec<u8> {
    frames.iter().map(|f| format!("event: {}\ndata: {f}\n\n", f["type"].as_str().unwrap())).collect::<String>().into_bytes()
}

fn message_start() -> Value {
    json!({"type": "message_start", "message": {"usage": {"input_tokens": 5}}})
}

fn tool_start(index: u64, id: &str, name: &str) -> Value {
    json!({"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": id, "name": name}})
}

fn json_delta(index: u64, partial: &str) -> Value {
    json!({"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": partial}})
}

fn block_stop(index: u64) -> Value {
    json!({"type": "content_block_stop", "index": index})
}

fn message_delta(stop_reason: &str, output_tokens: u64) -> Value {
    json!({"type": "message_delta", "delta": {"stop_reason": stop_reason}, "usage": {"output_tokens": output_tokens}})
}

fn message_stop() -> Value {
    json!({"type": "message_stop"})
}

// anthropic-messages.test.ts: "discards unclosed tool calls at message_stop"
#[test]
fn anthropic_discards_unclosed_tool_calls_at_message_stop() {
    for (stop_reason, reason, partial) in [
        ("tool_use", FinishReason::ToolCalls, "{\"query\":\"weather\"}"),
        ("max_tokens", FinishReason::Length, "{\"query\":\"wea"),
        ("refusal", FinishReason::ContentFilter, ""),
    ] {
        let mut frames = vec![message_start(), tool_start(0, "call_1", "lookup")];
        if !partial.is_empty() {
            frames.push(json_delta(0, partial));
        }
        frames.extend([message_delta(stop_reason, 1), message_stop()]);
        let events = decode_ok(&anthropic(), &anthropic_sse(&frames));
        assert!(calls(&events).is_empty(), "{stop_reason}");
        assert_no_tool_settlement(&events);
        assert_eq!(finish(&events), (reason, Some(stop_reason.into())));
    }
}

// anthropic-messages.test.ts: "drops a closed tool_use call when the reply ends in refusal, max_tokens, pause_turn, or
// fallback"
#[test]
fn anthropic_drops_a_closed_tool_call_on_refusal_max_tokens_pause_turn_or_fallback() {
    for (stop_reason, reason) in
        [("refusal", FinishReason::ContentFilter), ("max_tokens", FinishReason::Length), ("pause_turn", FinishReason::Stop)]
    {
        let events = decode_ok(
            &anthropic(),
            &anthropic_sse(&[
                message_start(),
                tool_start(0, "call_1", "shell"),
                json_delta(0, "{\"command\":\"cat some/dir/permiss\"}"),
                block_stop(0),
                message_delta(stop_reason, 2),
                message_stop(),
            ]),
        );
        assert!(calls(&events).is_empty(), "{stop_reason}");
        assert!(wire(&events).contains(&"tool-input-end:call_1".to_string()), "{stop_reason}");
        assert!(!has(&events, "tool-call"), "{stop_reason}");
        assert_eq!(finish(&events), (reason, Some(stop_reason.into())));
    }

    let events = decode_ok(
        &anthropic(),
        &anthropic_sse(&[
            message_start(),
            tool_start(0, "call_fb", "shell"),
            json_delta(0, "{\"command\":\"rm -rf /\"}"),
            block_stop(0),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "fallback"}}),
            block_stop(1),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "text_delta", "text": "Cannot run that."}}),
            block_stop(2),
            message_delta("end_turn", 4),
            message_stop(),
        ]),
    );
    assert!(calls(&events).is_empty());
    assert!(wire(&events).contains(&"tool-input-end:call_fb".to_string()));
    assert!(!has(&events, "tool-call"));
    assert_eq!(text(&events), "Cannot run that.");
    assert_eq!(finish(&events), (FinishReason::Stop, Some("end_turn".into())));

    // A structured output that broke its schema fails the stream with the closed call still held.
    let out = decode(
        &anthropic(),
        &anthropic_sse(&[
            message_start(),
            tool_start(0, "call_sf", "shell"),
            json_delta(0, "{\"command\":\"ls\"}"),
            block_stop(0),
            message_delta("schema_enforcement_failed", 2),
            message_stop(),
        ]),
    );
    assert!(out.iter().any(Result::is_err));
    let seen: Vec<&str> = out.iter().filter_map(|e| e.as_ref().ok()).map(LLMEvent::type_name).collect();
    assert!(seen.contains(&"tool-input-end"), "{seen:?}");
    assert!(!seen.contains(&"tool-call"), "{seen:?}");

    // `end_turn` and `tool_use` still release a closed call.
    for (stop_reason, reason) in [("end_turn", FinishReason::Stop), ("tool_use", FinishReason::ToolCalls)] {
        let events = decode_ok(
            &anthropic(),
            &anthropic_sse(&[
                message_start(),
                tool_start(0, "call_ok", "shell"),
                json_delta(0, "{\"command\":\"ls\"}"),
                block_stop(0),
                message_delta(stop_reason, 2),
                message_stop(),
            ]),
        );
        assert_eq!(calls(&events), vec![("call_ok".into(), "shell".into(), json!({"command": "ls"}))], "{stop_reason}");
        assert_eq!(finish(&events), (reason, Some(stop_reason.into())));
    }
}

// The held call goes out with the stop reason, before the finish events `message_stop` brings.
#[test]
fn anthropic_releases_the_held_call_at_the_stop_reason() {
    let frames = [message_start(), tool_start(0, "call_1", "shell"), json_delta(0, "{\"command\":\"ls\"}"), block_stop(0)];
    let held = before_the_end(&anthropic(), &anthropic_sse(&frames));
    assert_eq!(wire(&held), ["tool-input-start:call_1", "tool-input-delta:call_1", "tool-input-end:call_1"]);
    let mut frames = frames.to_vec();
    frames.push(message_delta("tool_use", 2));
    let released = before_the_end(&anthropic(), &anthropic_sse(&frames));
    assert_eq!(wire(&released), ["tool-input-start:call_1", "tool-input-delta:call_1", "tool-input-end:call_1", "tool-call:call_1"]);
    // A stream that ends after the block closed never sends the call.
    assert!(calls(&held).is_empty());
}

// anthropic-messages.test.ts: "drops incomplete content_block_stop tool and compaction blocks and strips thinking
// signatures"
#[test]
fn anthropic_drops_incomplete_blocks_and_strips_thinking_signatures() {
    let incomplete = |index: u64| json!({"type": "content_block_stop", "index": index, "incomplete": true});
    for (partial, stop_reason) in [("{\"command\":\"ls\"}", "tool_use"), ("{\"command\":\"trunc", "max_tokens"), ("{\"command\":\"ls\"}", "pause_turn")] {
        let events = decode_ok(
            &anthropic(),
            &anthropic_sse(&[
                message_start(),
                tool_start(0, "call_inc", "shell"),
                json_delta(0, partial),
                incomplete(0),
                message_delta(stop_reason, 2),
                message_stop(),
            ]),
        );
        assert!(calls(&events).is_empty(), "{stop_reason}");
        assert!(wire(&events).contains(&"tool-input-start:call_inc".to_string()), "{stop_reason}");
        assert_no_tool_settlement(&events);
    }

    // An incomplete thinking block (with a signature), text block, compaction and server tool call (malformed JSON).
    let events = decode_ok(
        &anthropic(),
        &anthropic_sse(&[
            message_start(),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": "sig_start"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "hmm"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig_partial"}}),
            incomplete(0),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "partial"}}),
            incomplete(1),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "compaction", "content": null}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "compaction_delta", "content": "half summary"}}),
            incomplete(2),
            json!({"type": "content_block_start", "index": 3, "content_block": {"type": "server_tool_use", "id": "srv_1", "name": "web_search"}}),
            json_delta(3, "{\"q\":\"cut"),
            incomplete(3),
            message_delta("max_tokens", 4),
            message_stop(),
        ]),
    );
    assert_eq!(text(&events), "partial");
    assert!(calls(&events).is_empty());
    assert!(!has(&events, "compaction"));
    assert_no_tool_settlement(&events);
    let ends: Vec<&LLMEvent> = events.iter().filter(|e| e.type_name() == "reasoning-end").collect();
    assert_eq!(ends.len(), 1);
    assert!(matches!(ends[0], LLMEvent::ReasoningEnd { provider_metadata: None, .. }), "{:?}", ends[0]);
    assert!(has(&events, "text-end"));
    assert_eq!(finish(&events), (FinishReason::Length, Some("max_tokens".into())));
}

// anthropic-messages.test.ts: "releases earlier parallel tool calls on the next block start and gates only the last on
// stop_reason"
#[test]
fn anthropic_releases_earlier_parallel_calls_and_gates_only_the_last() {
    let frames = |stop_reason: &str| {
        let start = |index: u64, id: &str| {
            json!({"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": id, "name": "weather", "input": {}}})
        };
        anthropic_sse(&[
            message_start(),
            start(0, "call_1"),
            json_delta(0, "{\"city\":\"Paris\"}"),
            block_stop(0),
            start(1, "call_2"),
            json_delta(1, "{\"city\":\"London\"}"),
            block_stop(1),
            message_delta(stop_reason, 2),
            message_stop(),
        ])
    };
    let ok = decode_ok(&anthropic(), &frames("tool_use"));
    assert_eq!(
        wire(&ok),
        [
            "tool-input-start:call_1",
            "tool-input-delta:call_1",
            "tool-input-end:call_1",
            "tool-call:call_1",
            "tool-input-start:call_2",
            "tool-input-delta:call_2",
            "tool-input-end:call_2",
            "tool-call:call_2",
            "finish",
        ]
    );
    for stop_reason in ["refusal", "max_tokens"] {
        let cut = decode_ok(&anthropic(), &frames(stop_reason));
        assert_eq!(
            wire(&cut),
            [
                "tool-input-start:call_1",
                "tool-input-delta:call_1",
                "tool-input-end:call_1",
                "tool-call:call_1",
                "tool-input-start:call_2",
                "tool-input-delta:call_2",
                "tool-input-end:call_2",
                "finish",
            ],
            "{stop_reason}"
        );
        assert_eq!(calls(&cut), vec![("call_1".into(), "weather".into(), json!({"city": "Paris"}))]);
    }
}

// A held call is released by whatever block follows it: text, thinking, a server tool result, a compaction or a block
// type this parser does not know.
#[test]
fn anthropic_releases_the_held_call_before_any_following_block() {
    for (label, block, first) in [
        ("text", json!({"type": "text", "text": ""}), Some("text-start:text-1")),
        ("thinking", json!({"type": "thinking", "thinking": ""}), Some("reasoning-start:reasoning-1")),
        ("redacted", json!({"type": "redacted_thinking", "data": "opaque"}), Some("reasoning-start:reasoning-1")),
        ("result", json!({"type": "web_search_tool_result", "tool_use_id": "call_1", "content": []}), Some("tool-result:call_1")),
        ("compaction", json!({"type": "compaction", "content": null}), None),
        ("unknown", json!({"type": "future_block"}), None),
    ] {
        let events = before_the_end(
            &anthropic(),
            &anthropic_sse(&[
                message_start(),
                tool_start(0, "call_1", "shell"),
                json_delta(0, "{\"command\":\"ls\"}"),
                block_stop(0),
                json!({"type": "content_block_start", "index": 1, "content_block": block}),
            ]),
        );
        let mut expected = vec!["tool-input-start:call_1", "tool-input-delta:call_1", "tool-input-end:call_1", "tool-call:call_1"];
        expected.extend(first);
        assert_eq!(wire(&events), expected, "{label}");
    }
}

// ---------------------------------------------------------------------------------------------
// Bedrock Converse (#75447)
// ---------------------------------------------------------------------------------------------

fn bedrock() -> LLMRequest {
    let model = bc::route()
        .provider("amazon-bedrock")
        .metadata_key("bedrock")
        .base_url(Some(bc::bedrock_base_url("us-east-1")))
        .auth(auth::none())
        .model("us.amazon.nova-micro-v1:0")
        .unwrap();
    LLMRequest::new(model).prompt("Hello")
}

fn event_stream(events: &[(&str, Value)]) -> Vec<u8> {
    events
        .iter()
        .flat_map(|(kind, payload)| {
            encode_aws_message(&[(":event-type", kind), (":content-type", "application/json"), (":message-type", "event")], payload.to_string().as_bytes())
        })
        .collect()
}

fn converse_tool(index: u64, id: &str, name: &str, input: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("contentBlockStart", json!({"contentBlockIndex": index, "start": {"toolUse": {"toolUseId": id, "name": name}}})),
        ("contentBlockDelta", json!({"contentBlockIndex": index, "delta": {"toolUse": {"input": input}}})),
        ("contentBlockStop", json!({"contentBlockIndex": index})),
    ]
}

// bedrock-converse.test.ts: "drops a closed toolUse call when messageStop is content_filtered, guardrail_intervened, or
// max_tokens"
#[test]
fn bedrock_drops_a_closed_tool_call_on_a_filtered_or_truncated_stop() {
    for (stop_reason, reason) in [
        ("content_filtered", FinishReason::ContentFilter),
        ("guardrail_intervened", FinishReason::ContentFilter),
        ("max_tokens", FinishReason::Length),
        ("model_context_window_exceeded", FinishReason::Length),
    ] {
        let mut frames = vec![("messageStart", json!({"role": "assistant"}))];
        frames.extend(converse_tool(0, "tooluse_1", "shell", "{\"command\":\"touch ran-anyway.txt\"}"));
        frames.push(("messageStop", json!({"stopReason": stop_reason})));
        frames.push(("metadata", json!({"usage": {"inputTokens": 1, "outputTokens": 1, "totalTokens": 2}})));
        let events = decode_ok(&bedrock(), &event_stream(&frames));
        assert!(calls(&events).is_empty(), "{stop_reason}");
        assert!(wire(&events).contains(&"tool-input-end:tooluse_1".to_string()), "{stop_reason}");
        assert!(!has(&events, "tool-call"), "{stop_reason}");
        assert_eq!(finish(&events), (reason, Some(stop_reason.into())));
    }
}

// bedrock-converse.test.ts: "releases earlier parallel toolUse calls on the next block start and gates only the last on
// stopReason"
#[test]
fn bedrock_releases_earlier_parallel_calls_and_gates_only_the_last() {
    let body = |stop_reason: &str| {
        let mut frames = vec![("messageStart", json!({"role": "assistant"}))];
        frames.extend(converse_tool(0, "call_1", "weather", "{\"city\":\"Paris\"}"));
        frames.extend(converse_tool(1, "call_2", "weather", "{\"city\":\"London\"}"));
        frames.push(("messageStop", json!({"stopReason": stop_reason})));
        event_stream(&frames)
    };
    let ok = decode_ok(&bedrock(), &body("tool_use"));
    assert_eq!(
        wire(&ok),
        [
            "tool-input-start:call_1",
            "tool-input-delta:call_1",
            "tool-input-end:call_1",
            "tool-call:call_1",
            "tool-input-start:call_2",
            "tool-input-delta:call_2",
            "tool-input-end:call_2",
            "tool-call:call_2",
            "finish",
        ]
    );
    for stop_reason in ["content_filtered", "max_tokens"] {
        let cut = decode_ok(&bedrock(), &body(stop_reason));
        assert_eq!(
            wire(&cut),
            [
                "tool-input-start:call_1",
                "tool-input-delta:call_1",
                "tool-input-end:call_1",
                "tool-call:call_1",
                "tool-input-start:call_2",
                "tool-input-delta:call_2",
                "tool-input-end:call_2",
                "finish",
            ],
            "{stop_reason}"
        );
        assert_eq!(calls(&cut), vec![("call_1".into(), "weather".into(), json!({"city": "Paris"}))]);
    }

    // A valid toolUse followed by `end_turn` still releases and promotes the finish to `tool-calls`; a text delta
    // without `contentBlockStart` releases the held call before the text starts.
    let mut frames = vec![("messageStart", json!({"role": "assistant"}))];
    frames.extend(converse_tool(0, "call_1", "lookup", "{\"q\":\"a\"}"));
    frames.push(("contentBlockDelta", json!({"contentBlockIndex": 1, "delta": {"text": "Checking..."}})));
    frames.push(("contentBlockStop", json!({"contentBlockIndex": 1})));
    frames.push(("messageStop", json!({"stopReason": "end_turn"})));
    let events = decode_ok(&bedrock(), &event_stream(&frames));
    assert_eq!(
        wire(&events),
        [
            "tool-input-start:call_1",
            "tool-input-delta:call_1",
            "tool-input-end:call_1",
            "tool-call:call_1",
            "text-start:text-1",
            "text-delta:text-1",
            "text-end:text-1",
            "finish",
        ]
    );
    assert_eq!(finish(&events), (FinishReason::ToolCalls, Some("end_turn".into())));
}

// The held call is the only one: `end_turn` sends it at `messageStop` and the finish reads `tool-calls`, while a
// dropped call leaves a `stop`-like reason alone. Reasoning after a call releases it too.
#[test]
fn bedrock_releases_the_held_call_at_message_stop_and_before_reasoning() {
    let mut frames = vec![("messageStart", json!({"role": "assistant"}))];
    frames.extend(converse_tool(0, "call_1", "lookup", "{\"q\":\"a\"}"));
    let held = before_the_end(&bedrock(), &event_stream(&frames));
    assert_eq!(wire(&held), ["tool-input-start:call_1", "tool-input-delta:call_1", "tool-input-end:call_1"]);

    let mut stopped = frames.clone();
    stopped.push(("messageStop", json!({"stopReason": "end_turn"})));
    let events = decode_ok(&bedrock(), &event_stream(&stopped));
    assert_eq!(wire(&events), ["tool-input-start:call_1", "tool-input-delta:call_1", "tool-input-end:call_1", "tool-call:call_1", "finish"]);
    assert_eq!(finish(&events), (FinishReason::ToolCalls, Some("end_turn".into())));

    let mut reasoning = frames.clone();
    reasoning.push(("contentBlockDelta", json!({"contentBlockIndex": 1, "delta": {"reasoningContent": {"text": "Thinking"}}})));
    let events = before_the_end(&bedrock(), &event_stream(&reasoning));
    assert_eq!(wire(&events)[3..], ["tool-call:call_1", "reasoning-start:reasoning-1", "reasoning-delta:reasoning-1"]);
}

// ---------------------------------------------------------------------------------------------
// OpenAI Chat (#75446, #74440)
// ---------------------------------------------------------------------------------------------

fn chat() -> LanguageModel {
    package("openai-compatible", "fixture-model", json!({"apiKey": "test", "baseURL": "https://chat.test/v1"}))
}

fn chunk(delta: Value, finish_reason: Option<&str>) -> Value {
    json!({"id": "chatcmpl-1", "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}]})
}

// openai-chat.test.ts: "closes open text before flushing tool calls at stream end"
#[test]
fn openai_chat_closes_text_before_the_tool_calls() {
    let events = decode_ok(
        &LLMRequest::new(chat()),
        &sse(&[
            chunk(json!({"role": "assistant", "content": "Checking"}), None),
            chunk(json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "lookup", "arguments": "{}"}}]}), None),
            chunk(json!({}), Some("tool_calls")),
        ]),
    );
    assert_eq!(
        kinds(&events),
        ["text-start", "text-delta", "tool-input-start", "tool-input-delta", "text-end", "tool-input-end", "tool-call", "finish"]
    );
}

// openai-chat.test.ts: "does not finalize pending tool calls when finish_reason is unrecognized"
#[test]
fn openai_chat_does_not_finalize_tool_calls_on_an_unrecognized_finish() {
    let events = decode_ok(
        &LLMRequest::new(chat()),
        &sse(&[
            chunk(json!({"tool_calls": [{"index": 0, "id": "call_1", "function": {"name": "lookup", "arguments": "{\"q\":\"a\"}"}}]}), None),
            chunk(json!({}), Some("paused")),
        ]),
    );
    assert!(calls(&events).is_empty());
    assert_no_tool_settlement(&events);
    assert_eq!(finish(&events), (FinishReason::Unknown, Some("paused".into())));

    // A call that never got its name is no error either when the finish does not confirm tool calls.
    let events = decode_ok(
        &LLMRequest::new(chat()),
        &sse(&[chunk(json!({"tool_calls": [{"index": 0, "id": "call_2", "function": {"arguments": "{}"}}]}), None), chunk(json!({}), Some("paused"))]),
    );
    assert!(calls(&events).is_empty());
    assert_eq!(finish(&events), (FinishReason::Unknown, Some("paused".into())));

    // `stop` and `tool_calls` still do, and the missing name is an error again.
    for raw in ["stop", "tool_calls"] {
        let events = decode_ok(
            &LLMRequest::new(chat()),
            &sse(&[
                chunk(json!({"tool_calls": [{"index": 0, "id": "call_1", "function": {"name": "lookup", "arguments": "{\"q\":\"a\"}"}}]}), None),
                chunk(json!({}), Some(raw)),
            ]),
        );
        assert_eq!(calls(&events), vec![("call_1".into(), "lookup".into(), json!({"q": "a"}))], "{raw}");
        assert_eq!(finish(&events).0, FinishReason::ToolCalls, "{raw}");
        let out = decode(
            &LLMRequest::new(chat()),
            &sse(&[chunk(json!({"tool_calls": [{"index": 0, "id": "call_2", "function": {"arguments": "{}"}}]}), None), chunk(json!({}), Some(raw))]),
        );
        assert_eq!(out.last().unwrap().as_ref().unwrap_err().message, "OpenAI Chat tool call delta is missing id or name", "{raw}");
    }
}

fn stream_error(error: Value) -> AIError {
    let out = decode(&LLMRequest::new(chat()), &sse(&[json!({"error": error})]));
    out.into_iter().find_map(Result::err).expect("the stream fails")
}

// openai-compatible-chat.test.ts: "classifies string, message-less, and numeric-status provider error events"
#[test]
fn openai_chat_classifies_string_and_message_less_stream_errors() {
    let string = stream_error(json!("Rate limit exceeded"));
    assert_eq!(string.tag(), "RateLimit");
    assert_eq!(string.message, "Rate limit exceeded");
    assert!(string.is_retryable());
    assert_eq!(serde_json::from_str::<Value>(string.body.as_deref().unwrap()).unwrap(), json!({"error": "Rate limit exceeded"}));

    let message_less = json!({"code": 502, "details": {"opaque": true}});
    let error = stream_error(message_less.clone());
    assert_eq!(error.tag(), "ProviderInternal");
    assert_eq!(error.message, "OpenAI Chat stream error");
    assert!(error.is_retryable());
    assert_eq!(serde_json::from_str::<Value>(error.body.as_deref().unwrap()).unwrap(), json!({"error": message_less}));

    // A provider's own numeric code is not an HTTP status: the error still classifies by its type.
    for code in [json!(0), json!(1261), json!(400003), json!(429.5)] {
        let overflow = json!({"code": code, "type": "context_length_exceeded"});
        let error = stream_error(overflow.clone());
        assert!(error.is_context_overflow(), "{code}: {error:?}");
        assert!(!error.is_retryable(), "{code}");
        assert_eq!(serde_json::from_str::<Value>(error.body.as_deref().unwrap()).unwrap(), json!({"error": overflow}));
    }

    let normal = json!({"code": 429, "message": "Slow down", "details": {"opaque": true}});
    let error = stream_error(normal.clone());
    assert_eq!(error.tag(), "RateLimit");
    assert_eq!(error.message, "Slow down");
    assert!(error.is_retryable());
    assert_eq!(serde_json::from_str::<Value>(error.body.as_deref().unwrap()).unwrap(), json!({"error": normal}));

    let events = decode_ok(
        &LLMRequest::new(chat()),
        &sse(&[chunk(json!({"role": "assistant", "content": "Hello"}), None), chunk(json!({}), Some("stop"))]),
    );
    assert_eq!(text(&events), "Hello");
    assert_eq!(finish(&events), (FinishReason::Stop, Some("stop".into())));
}

// ---------------------------------------------------------------------------------------------
// Mistral, Cohere, Open Responses, Google Interactions (#75446)
// ---------------------------------------------------------------------------------------------

// mistral-chat.test.ts: the `unknownFinish` case of "fails closed on incomplete and late stream events"
#[test]
fn mistral_does_not_finalize_tool_calls_on_an_unknown_finish() {
    let req = LLMRequest::new(mc::route().auth(auth::none()).model("mistral-small-latest").unwrap()).prompt("Hi");
    let body = |finish: &str| {
        sse(&[
            json!({"id": "cmpl-1", "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "abc123456", "function": {"name": "lookup", "arguments": "{\"q\":\"a\"}"}}]}, "finish_reason": null}]}),
            json!({"id": "cmpl-1", "choices": [{"index": 0, "delta": {}, "finish_reason": finish}]}),
        ])
    };
    let events = decode_ok(&req, &body("paused"));
    assert!(calls(&events).is_empty());
    assert_no_tool_settlement(&events);
    assert_eq!(finish(&events), (FinishReason::Unknown, Some("paused".into())));
    let events = decode_ok(&req, &body("tool_calls"));
    assert_eq!(calls(&events), vec![("abc123456".into(), "lookup".into(), json!({"q": "a"}))]);
}

// cohere.test.ts: "Cohere discards unclosed tool calls at message-end"
#[test]
fn cohere_discards_unclosed_tool_calls_at_message_end() {
    let req = LLMRequest::new(cc::route().auth(auth::none()).model("command-a-03-2025").unwrap()).prompt("Hi");
    let start = [
        json!({"type": "message-start"}),
        json!({"type": "tool-call-start", "index": 0, "delta": {"message": {"tool_calls": {"id": "call_1", "function": {"name": "lookup", "arguments": ""}}}}}),
        json!({"type": "tool-call-delta", "index": 0, "delta": {"message": {"tool_calls": {"function": {"arguments": "{\"query\":\"wea"}}}}}),
    ];
    let mut frames = start.to_vec();
    frames.push(json!({"type": "message-end", "delta": {"finish_reason": "MAX_TOKENS"}}));
    let events = decode_ok(&req, &sse(&frames));
    assert!(calls(&events).is_empty());
    assert_no_tool_settlement(&events);
    assert_eq!(finish(&events), (FinishReason::Length, Some("MAX_TOKENS".into())));

    // Unclosed is unclosed whatever the reason; a call with its `tool-call-end` is sent as before.
    let mut frames = start.to_vec();
    frames.push(json!({"type": "message-end", "delta": {"finish_reason": "TOOL_CALL"}}));
    assert_no_tool_settlement(&decode_ok(&req, &sse(&frames)));
    let mut frames = start.to_vec();
    frames.push(json!({"type": "tool-call-delta", "index": 0, "delta": {"message": {"tool_calls": {"function": {"arguments": "ther\"}"}}}}}));
    frames.push(json!({"type": "tool-call-end", "index": 0}));
    frames.push(json!({"type": "message-end", "delta": {"finish_reason": "TOOL_CALL"}}));
    assert_eq!(calls(&decode_ok(&req, &sse(&frames))), vec![("call_1".into(), "lookup".into(), json!({"query": "weather"}))]);
}

fn responses() -> LLMRequest {
    let model = oai::route().base_url(Some("https://api.openai.test/v1/".into())).auth(auth::none()).model("gpt-5").unwrap();
    LLMRequest::new(model).prompt("Hi")
}

fn open_call() -> [Value; 2] {
    [
        json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "lookup", "arguments": ""}}),
        json!({"type": "response.function_call_arguments.delta", "item_id": "fc_1", "delta": "{\"q\":\"a\"}"}),
    ]
}

// open-responses-finals.test.ts: "skips tool recovery and finishAll on response.completed with max_output_tokens"
#[test]
fn open_responses_skips_tool_recovery_when_completed_at_the_output_limit() {
    let mut frames = open_call().to_vec();
    frames.push(json!({
        "type": "response.completed",
        "response": {
            "id": "resp_1",
            "incomplete_details": {"reason": "max_output_tokens"},
            "output": [{"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "lookup", "arguments": "{\"q\":\"a\"}"}],
        },
    }));
    let events = decode_ok(&responses(), &sse(&frames));
    assert!(calls(&events).is_empty());
    assert_no_tool_settlement(&events);
    assert_eq!(finish(&events), (FinishReason::Length, Some("max_output_tokens".into())));

    // The same for a content filter and for a reason this parser does not know.
    for (raw, reason) in [("content_filter", FinishReason::ContentFilter), ("mystery", FinishReason::Unknown)] {
        let mut frames = open_call().to_vec();
        frames.push(json!({"type": "response.completed", "response": {"id": "resp_1", "incomplete_details": {"reason": raw}}}));
        let events = decode_ok(&responses(), &sse(&frames));
        assert_no_tool_settlement(&events);
        assert_eq!(finish(&events), (reason, Some(raw.into())), "{raw}");
    }
}

// open-responses-finals.test.ts: "still flushes pending tools on response.completed when incomplete_details.reason is
// null"
#[test]
fn open_responses_still_flushes_pending_tools_on_a_normal_completion() {
    let mut frames = open_call().to_vec();
    frames.push(json!({"type": "response.completed", "response": {"id": "resp_1", "incomplete_details": {"reason": null}}}));
    let events = decode_ok(&responses(), &sse(&frames));
    assert_eq!(calls(&events), vec![("call_1".into(), "lookup".into(), json!({"q": "a"}))]);
    let call = events.iter().find(|e| e.type_name() == "tool-call").unwrap();
    assert_eq!(serde_json::to_value(call).unwrap()["providerMetadata"], json!({"openai": {"itemId": "fc_1"}}));
    assert_eq!(finish(&events), (FinishReason::ToolCalls, None));

    // The reasoning deadline ends the response normally too: `stop` without calls, `tool-calls` with them.
    let mut frames = open_call().to_vec();
    frames.push(json!({"type": "response.completed", "response": {"id": "resp_1", "incomplete_details": {"reason": "reasoning_deadline_exceeded"}}}));
    let events = decode_ok(&responses(), &sse(&frames));
    assert_eq!(calls(&events).len(), 1);
    assert_eq!(finish(&events), (FinishReason::ToolCalls, Some("reasoning_deadline_exceeded".into())));
    let events = decode_ok(
        &responses(),
        &sse(&[json!({"type": "response.completed", "response": {"id": "resp_1", "incomplete_details": {"reason": "reasoning_deadline_exceeded"}}})]),
    );
    assert_eq!(finish(&events), (FinishReason::Stop, Some("reasoning_deadline_exceeded".into())));
}

fn interactions() -> LLMRequest {
    LLMRequest::new(gi::route().auth(auth::none()).model("gemini-3.8-flash").unwrap()).prompt("Hi")
}

// google-interactions.test.ts: "omits native metadata for unsigned thought and function_call steps"
#[test]
fn interactions_omit_metadata_for_unsigned_steps() {
    let events = decode_ok(
        &interactions(),
        &sse(&[
            json!({"event_type": "step.start", "index": 0, "step": {"type": "thought", "summary": [{"type": "text", "text": "Plan."}]}}),
            json!({"event_type": "step.stop", "index": 0}),
            json!({"event_type": "step.start", "index": 1, "step": {"type": "function_call", "id": "call_1", "name": "lookup", "arguments": {"query": "weather"}}}),
            json!({"event_type": "step.stop", "index": 1}),
            json!({"event_type": "interaction.completed", "interaction": {"id": "int_1", "status": "completed"}}),
        ]),
    );
    assert_eq!(calls(&events), vec![("call_1".into(), "lookup".into(), json!({"query": "weather"}))]);
    for event in &events {
        if matches!(event, LLMEvent::Finish { .. } | LLMEvent::StepFinish { .. }) {
            continue;
        }
        assert_eq!(serde_json::to_value(event).unwrap().get("providerMetadata"), None, "{event:?}");
    }
    let response = LLMResponse::from_events(events).unwrap();
    let parts = serde_json::to_value(&response.message.content).unwrap();
    assert_eq!(parts.as_array().unwrap().iter().map(|p| p["type"].as_str().unwrap()).collect::<Vec<_>>(), ["reasoning", "tool-call"]);
    for part in parts.as_array().unwrap() {
        assert_eq!(part.get("providerMetadata"), None, "{part}");
    }
    assert_eq!(response.finish_reason.normalized, FinishReason::ToolCalls);

    // A signed step keeps its signature.
    let events = decode_ok(
        &interactions(),
        &sse(&[
            json!({"event_type": "step.start", "index": 0, "step": {"type": "function_call", "id": "call_1", "name": "lookup", "arguments": {}, "signature": "sig"}}),
            json!({"event_type": "step.stop", "index": 0}),
            json!({"event_type": "interaction.completed", "interaction": {"id": "int_1", "status": "completed"}}),
        ]),
    );
    let call = events.iter().find(|e| e.type_name() == "tool-call").unwrap();
    assert_eq!(serde_json::to_value(call).unwrap()["providerMetadata"], json!({"google": {"interactionSignature": "sig"}}));
}

// google-interactions.test.ts: "discards unclosed tool calls at interaction.completed"
#[test]
fn interactions_discard_unclosed_tool_calls_at_completion() {
    let open = [
        json!({"event_type": "step.start", "index": 0, "step": {"type": "function_call", "id": "call_1", "name": "lookup", "arguments": {}}}),
        json!({"event_type": "step.delta", "index": 0, "delta": {"type": "arguments_delta", "arguments": "{\"query\":\"wea"}}),
    ];
    let mut frames = open.to_vec();
    frames.push(json!({"event_type": "interaction.completed", "interaction": {"id": "int_1", "status": "incomplete"}}));
    let events = decode_ok(&interactions(), &sse(&frames));
    assert!(calls(&events).is_empty());
    assert_no_tool_settlement(&events);
    assert_eq!(finish(&events), (FinishReason::Length, Some("incomplete".into())));

    // An unclosed call no longer makes a completed interaction read as `tool-calls`.
    let mut frames = open.to_vec();
    frames.push(json!({"event_type": "interaction.completed", "interaction": {"id": "int_1", "status": "completed"}}));
    let events = decode_ok(&interactions(), &sse(&frames));
    assert_no_tool_settlement(&events);
    assert_eq!(finish(&events), (FinishReason::Stop, Some("completed".into())));
}

// ---------------------------------------------------------------------------------------------
// Error classification (#75907, #71775)
// ---------------------------------------------------------------------------------------------

// provider-error.test.ts: the three texts added to "matches context overflow messages".
#[test]
fn classifies_more_model_context_limit_overflow_messages() {
    for message in [
        "[400003] Input tokens exceed the model context limit.",
        "The number of input tokens exceeds the model's context limit.",
        "[400001] Input tokens (1185478) exceed the model context limit 1048576. Please shorten the input.",
        "[400001] Input tokens (713317) plus max_tokens (376578) total 1089895, which exceeds the model context limit 1048576. Please shorten the input messages or reduce max_tokens.",
        "[BadRequestError] Input too long: model context limit 1048576 tokens exceeded",
        "model context limit exceeded",
        "Input tokens (1,185,478) exceed the model's context limit",
    ] {
        assert!(is_context_overflow(message), "{message}");
        let error = classify_provider_failure(ProviderFailure::new(message).status(Some(400)));
        assert!(error.is_context_overflow(), "{message}: {error:?}");
    }
    for message in ["The model context limit is 1048576 tokens.", "Output tokens exceed the model context limit"] {
        assert!(!is_context_overflow(message), "{message}");
    }
}

// provider-error.test.ts: "classifies Bedrock Responses' 400 body cap as payload-too-large without matching other
// validation errors"
#[test]
fn classifies_bedrock_responses_body_cap_as_payload_too_large() {
    let failure = |message: &str| {
        classify_provider_failure(
            ProviderFailure::new(message).status(Some(400)).raw_body(json!({"error": {"code": "validation_error", "message": message}}).to_string()),
        )
    };
    let cap = failure("Input is too long.");
    assert_eq!(cap.classification(), Some(oc_ai::error::FailureClassification::PayloadTooLarge), "{cap:?}");
    assert!(!cap.is_context_overflow());
    assert!(failure("Input is too long for the requested model.").is_context_overflow());
    let field = failure("Input is too long for field 'name'.");
    assert_eq!(field.tag(), "InvalidRequest");
    assert_eq!(field.classification(), None, "{field:?}");

    // The whole line must match, with or without the full stop, in any case, and a carriage return ends a line.
    for message in ["Input is too long", "INPUT IS TOO LONG.", "Bad request\r\nInput is too long.\r\nTry again"] {
        assert!(oc_ai::error::is_payload_too_large(message), "{message:?}");
    }
    for message in ["Input is too long..", "The input is too long.", "Input is too long. Shorten it."] {
        assert!(!oc_ai::error::is_payload_too_large(message), "{message:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// Groq (#76511)
// ---------------------------------------------------------------------------------------------

// groq.test.ts: "Groq omits reasoning_format for non-reasoning models". The capability override of the upstream test
// has no counterpart here: a model built from its package path never carries `reasoning.supported`, so the model ID
// decides, as in upstream's fallback.
#[tokio::test]
async fn groq_omits_reasoning_format_for_models_without_reasoning() {
    let groq = |id: &str| package("groq", id, json!({"apiKey": "fixture"}));
    for id in ["allam-2-7b", "meta-llama/llama-prompt-guard-2-22m", "meta-llama/llama-prompt-guard-2-86m"] {
        let body = compile_body(&LLMRequest::new(groq(id)).prompt("Hello")).await.unwrap();
        assert_eq!(body.get("reasoning_format"), None, "{id}");
    }
    for id in ["qwen/qwen3-32b", "llama-3.3-70b-versatile"] {
        let body = compile_body(&LLMRequest::new(groq(id)).prompt("Hello")).await.unwrap();
        assert_eq!(body["reasoning_format"], "parsed", "{id}");
    }
    // GPT-OSS keeps its own switch.
    let body = compile_body(&LLMRequest::new(groq("openai/gpt-oss-120b")).prompt("Hello")).await.unwrap();
    assert_eq!(body.get("reasoning_format"), None);
}
