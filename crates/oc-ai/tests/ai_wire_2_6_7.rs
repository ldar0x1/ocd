//! opencode 2.6.7 (packages/ai) on the wire: Claude's `thinking.display` titles beta on Anthropic Messages and Bedrock
//! Converse (#74847), Anthropic's `schema_enforcement_failed` stop (#74842), OpenAI Chat's strict templates and a
//! parallel call's reused `index` (#74387), Azure OpenAI and Google Vertex decisions (#74378) and Bedrock's
//! `apiKey: false` (#70736). Every host is a URL assertion or a loopback server.

mod common;

use oc_ai::decision::{self, DecisionPart, DecisionRequest};
use oc_ai::route::media::MediaBody;
use oc_ai::testing::{compile_body, decode};
use oc_ai::*;
use serde_json::{json, Value};

fn package(name: &str, id: &str, settings: Value) -> LanguageModel {
    oc_ai::providers::language_model(&format!("@opencode/ai/providers/{name}"), id, settings.as_object().unwrap()).unwrap()
}

fn message(value: Value) -> Message {
    serde_json::from_value(value).unwrap()
}

// ---------------------------------------------------------------------------------------------
// thinking.display titles (#74847)
// ---------------------------------------------------------------------------------------------

fn anthropic(id: &str) -> LanguageModel {
    package("anthropic", id, json!({"apiKey": "test", "baseURL": "https://api.anthropic.test/v1"}))
}

async fn beta_header(req: &LLMRequest) -> String {
    let compiled = Client::new().compile(req).await.unwrap();
    compiled.prepared.headers.get("anthropic-beta").cloned().unwrap_or_default()
}

// anthropic-thinking-binding.test.ts: the 5.6 models get the binding default.
#[tokio::test]
async fn claude_5_6_models_get_the_block_binding_default() {
    for id in ["claude-opus-5-6", "claude-sonnet-5-6", "claude-opus-5-6@default", "anthropic/claude-opus-5.6"] {
        let body = compile_body(&LLMRequest::new(anthropic(id)).prompt("Hello")).await.unwrap();
        assert_eq!(body["thinking"]["block_binding"], json!({"prefix_mismatch_behavior": "drop_block"}), "{id}");
    }
}

// anthropic-thinking-binding.test.ts: "adds the thinking-titles beta header only when display is titles"
#[tokio::test]
async fn anthropic_adds_the_titles_beta_only_for_titles() {
    for (id, display, expected) in [
        ("claude-opus-5-6", "titles", "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01,thinking-display-titles-2026-12-01"),
        ("claude-opus-5-6", "summarized", "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01"),
        ("claude-opus-5-6", "omitted", "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01"),
        ("claude-opus-4-8", "titles", "interleaved-thinking-2025-05-14,thinking-display-titles-2026-12-01"),
        ("claude-opus-4-8", "summarized", "interleaved-thinking-2025-05-14"),
    ] {
        let req = LLMRequest::new(anthropic(id)).prompt("Hello").provider_option("thinking", json!({"type": "adaptive", "display": display}));
        assert_eq!(beta_header(&req).await, expected, "{id} {display}");
    }
    // `updates` is a known display too, with a beta of its own since 2.7.0 (#76515); thinking turned off sends neither.
    let req = LLMRequest::new(anthropic("claude-opus-4-8")).prompt("Hello").provider_option("thinking", json!({"type": "adaptive", "display": "updates"}));
    assert_eq!(beta_header(&req).await, "interleaved-thinking-2025-05-14,thinking-display-updates-2026-08-18");
    let body = compile_body(&req).await.unwrap();
    assert_eq!(body["thinking"], json!({"type": "adaptive", "display": "updates"}));
    let req = LLMRequest::new(anthropic("claude-opus-4-8")).prompt("Hello").provider_option("thinking", json!({"type": "disabled", "display": "titles"}));
    assert!(!beta_header(&req).await.contains("thinking-display-titles"));
}

fn bedrock(id: &str, thinking: Value) -> LLMRequest {
    let mut req = LLMRequest::new(package("amazon-bedrock", id, json!({"apiKey": "test", "region": "us-east-1"})))
        .prompt("hi")
        .provider_option("thinking", thinking);
    req.cache = Some(CachePolicy::none());
    req
}

async fn converse_fields(req: &LLMRequest) -> Value {
    let body = compile_body(req).await.unwrap();
    let fields = &body["additionalModelRequestFields"];
    json!({"thinking": fields["thinking"], "anthropic_beta": fields.get("anthropic_beta").cloned().unwrap_or(Value::Null)})
}

// bedrock-converse-thinking-binding.test.ts: "adds the thinking-titles beta only when display is titles", plus the
// 5.6 models' binding default.
#[tokio::test]
async fn bedrock_adds_the_titles_beta_only_for_titles() {
    let binding = json!({"prefix_mismatch_behavior": "drop_block"});
    for id in ["global.anthropic.claude-opus-5-6", "global.anthropic.claude-sonnet-5-6"] {
        let fields = converse_fields(&bedrock(id, json!({"type": "adaptive"}))).await;
        assert_eq!(fields, json!({"thinking": {"type": "adaptive", "block_binding": binding}, "anthropic_beta": ["thinking-binding-controls-2026-08-01"]}), "{id}");
    }
    assert_eq!(
        converse_fields(&bedrock("global.anthropic.claude-opus-5-6", json!({"type": "adaptive", "display": "titles"}))).await,
        json!({
            "thinking": {"type": "adaptive", "display": "titles", "block_binding": binding},
            "anthropic_beta": ["thinking-binding-controls-2026-08-01", "thinking-display-titles-2026-12-01"],
        })
    );
    assert_eq!(
        converse_fields(&bedrock("global.anthropic.claude-opus-4-8", json!({"type": "adaptive", "display": "titles"}))).await,
        json!({"thinking": {"type": "adaptive", "display": "titles"}, "anthropic_beta": ["thinking-display-titles-2026-12-01"]})
    );
    assert_eq!(
        converse_fields(&bedrock("global.anthropic.claude-opus-5-6", json!({"type": "adaptive", "display": "summarized"}))).await,
        json!({"thinking": {"type": "adaptive", "display": "summarized", "block_binding": binding}, "anthropic_beta": ["thinking-binding-controls-2026-08-01"]})
    );
}

// ---------------------------------------------------------------------------------------------
// schema_enforcement_failed (#74842)
// ---------------------------------------------------------------------------------------------

fn anthropic_sse(frames: &[Value]) -> Vec<u8> {
    frames.iter().map(|f| format!("event: {}\ndata: {f}\n\n", f["type"].as_str().unwrap())).collect::<String>().into_bytes()
}

// anthropic-messages.test.ts: "fails with a retryable provider error on schema_enforcement_failed without finalizing
// open tool calls"
#[test]
fn anthropic_fails_retryably_on_schema_enforcement_failed() {
    let req = LLMRequest::new(anthropic("claude-sonnet-4-5")).prompt("Hello");
    let frames = [
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 5}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "call_open", "name": "lookup", "input": {}}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "schema_enforcement_failed"}, "usage": {"output_tokens": 2}}),
        json!({"type": "message_stop"}),
    ];
    let events = decode(&req, &anthropic_sse(&frames));
    let mut seen = vec![];
    let mut failure = None;
    for event in events {
        match event {
            Ok(e) => seen.push(e.type_name()),
            Err(e) => {
                failure = Some(e);
                break;
            }
        }
    }
    let failure = failure.expect("the stream fails");
    assert!(failure.is_retryable(), "{failure:?}");
    assert!(failure.is_interrupted_stream(), "{failure:?}");
    assert_eq!(failure.message, "Anthropic Messages stopped with schema_enforcement_failed");
    assert!(failure.body.as_deref().unwrap_or_default().contains("schema_enforcement_failed"));
    assert!(!seen.contains(&"tool-call"), "{seen:?}");
    assert!(!seen.contains(&"tool-input-error"), "{seen:?}");
    assert!(!seen.contains(&"finish"), "{seen:?}");
}

// ---------------------------------------------------------------------------------------------
// OpenAI Chat strict templates and reused indexes (#74387)
// ---------------------------------------------------------------------------------------------

fn strict() -> LanguageModel {
    package("openai-compatible", "fixture-model", json!({"apiKey": "test", "baseURL": "https://chat.test/v1"}))
        .with_compatibility(Compatibility { require_assistant_after_tool: Some(true), ..Default::default() })
}

fn roles(body: &Value) -> Vec<&str> {
    body["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect()
}

// openai-chat.test.ts: "bridges a system update sent as a user message after a tool result when required (#64820)"
#[tokio::test]
async fn openai_chat_bridges_a_system_update_after_a_tool_result() {
    let body = compile_body(
        &LLMRequest::new(strict())
            .message(Message::user_text("Edit AGENTS.md."))
            .message(message(json!({"role": "assistant", "content": [{"type": "tool-call", "id": "call_edit", "name": "edit", "input": {}}]})))
            .message(message(json!({"role": "tool", "content": [{"type": "tool-result", "id": "call_edit", "name": "edit", "result": {"type": "text", "value": "ok"}}]})))
            .message(Message::system("Instructions updated.")),
    )
    .await
    .unwrap();
    assert_eq!(roles(&body), ["user", "assistant", "tool", "assistant", "user"]);
    assert_eq!(body["messages"][3], json!({"role": "assistant", "content": "Done."}));
}

// openai-chat.test.ts: "merges consecutive user messages when the template needs alternating roles (#73194)"
#[tokio::test]
async fn openai_chat_merges_consecutive_user_messages_for_strict_templates() {
    let req = |model: LanguageModel| {
        LLMRequest::new(model)
            .message(Message::user_text("Before."))
            .message(message(json!({"role": "assistant", "content": [{"type": "reasoning", "text": "hidden"}]})))
            .message(Message::user_text("Retry."))
            .message(Message::assistant(vec![ContentPart::text("Done.")]))
            .message(Message::system("Instructions updated."))
            .message(message(json!({"role": "user", "content": [
                {"type": "text", "text": "Look:"},
                {"type": "media", "media": {"source": {"type": "base64", "data": "AAEC", "mediaType": "image/png"}}},
            ]})))
    };
    let body = compile_body(&req(strict())).await.unwrap();
    assert_eq!(roles(&body), ["user", "assistant", "user"]);
    assert_eq!(body["messages"][0], json!({"role": "user", "content": "Before.\nRetry."}));
    let content = body["messages"][2]["content"].as_array().unwrap();
    assert_eq!(content.len(), 3, "{body}");
    assert_eq!(content[0]["type"], "text");
    assert!(content[0]["text"].as_str().unwrap().contains("Instructions updated."), "{body}");
    assert_eq!(content[1], json!({"type": "text", "text": "Look:"}));
    assert_eq!(content[2]["type"], "image_url");
    // Other templates keep the user messages apart.
    let loose = package("openai-compatible", "fixture-model", json!({"apiKey": "test", "baseURL": "https://chat.test/v1"}));
    let body = compile_body(&req(loose)).await.unwrap();
    assert_eq!(roles(&body), ["user", "user", "assistant", "user", "user"]);
}

fn chat_sse(values: &[Value]) -> Vec<u8> {
    values.iter().map(|v| format!("data: {v}\n\n")).chain(std::iter::once("data: [DONE]\n\n".to_string())).collect::<String>().into_bytes()
}

fn delta_chunk(delta: Value, finish: Option<&str>) -> Value {
    json!({"id": "chatcmpl_fixture", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
}

// openai-chat.test.ts: "keeps parallel calls apart when each new id reuses index 0 (#71658)"
#[test]
fn openai_chat_keeps_parallel_calls_apart_when_a_new_id_reuses_an_index() {
    let req = LLMRequest::new(package("openai-compatible", "fixture-model", json!({"apiKey": "test", "baseURL": "https://chat.test/v1"})))
        .prompt("Weather?")
        .tool(ToolDefinition::new("lookup", "Lookup data", json!({"type": "object"})));
    let body = chat_sse(&[
        delta_chunk(json!({"tool_calls": [{"index": 0, "id": "call_paris", "function": {"name": "lookup", "arguments": "{\"city\":\"Paris\"}"}}]}), None),
        delta_chunk(json!({"tool_calls": [{"index": 0, "id": "call_london", "function": {"name": "lookup", "arguments": "{\"city\":\""}}]}), None),
        delta_chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "London\"}"}}]}), None),
        delta_chunk(json!({}), Some("tool_calls")),
    ]);
    let events: Vec<LLMEvent> = decode(&req, &body).into_iter().map(|e| e.unwrap()).collect();
    let calls: Vec<(String, Value)> = events
        .iter()
        .filter_map(|e| match e {
            LLMEvent::ToolCall { id, input, .. } => Some((id.clone(), input.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(calls, [("call_paris".to_string(), json!({"city": "Paris"})), ("call_london".to_string(), json!({"city": "London"}))]);
}

// ---------------------------------------------------------------------------------------------
// Azure OpenAI and Google Vertex decisions (#74378)
// ---------------------------------------------------------------------------------------------

fn decision_model(package: &str, id: &str, settings: Value) -> decision::DecisionModel {
    oc_ai::providers::media::decision_model(&format!("@opencode/ai/providers/{package}"), id, settings.as_object().unwrap()).unwrap().unwrap()
}

/// The URL and headers a decision request would go out with (no I/O).
async fn prepared(model: decision::DecisionModel) -> (String, indexmap::IndexMap<String, String>) {
    let question = json!({"name": "intent", "type": "choice", "instructions": "Pick one.", "choices": [{"value": "refund"}, {"value": "other"}]});
    let request = DecisionRequest {
        model,
        input: vec![DecisionPart::Text("Please refund.".into())],
        questions: vec![question.as_object().unwrap().clone()],
        provider_options: None,
        http: None,
    };
    let body = MediaBody::json(decision::body(&request).unwrap());
    let resolved = decision::resolve(&request);
    let route = &request.model.route;
    let call = oc_ai::route::media::prepare(&route.endpoint, route.auth.as_ref(), resolved.http.as_ref(), &resolved, &body).await.unwrap();
    (call.url, call.headers)
}

// media-entrypoints.test.ts: the azure and google-vertex decision cases.
#[tokio::test]
async fn azure_and_vertex_decision_entrypoints() {
    let azure = decision_model("azure/decisions", "gpt-6-luna", json!({"resourceName": "fixture", "apiKey": "azure-key"}));
    assert_eq!((azure.provider.as_str(), azure.route.metadata_key.as_str()), ("azure", "azure"));
    let (url, headers) = prepared(azure).await;
    assert_eq!(url, "https://fixture.openai.azure.com/openai/v1/decisions?api-version=v1");
    assert_eq!(headers.get("api-key").map(String::as_str), Some("azure-key"));
    assert_eq!(headers.get("authorization"), None);

    let vertex = decision_model("google-vertex/decisions", "gemini-decision-2", json!({"project": "fixture", "location": "global", "accessToken": "token"}));
    assert_eq!((vertex.provider.as_str(), vertex.route.metadata_key.as_str()), ("google-vertex", "vertex"));
    let (url, headers) = prepared(vertex).await;
    assert_eq!(url, "https://aiplatform.googleapis.com/v1beta1/projects/fixture/locations/global/decisions");
    assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer token"));
}

// keyless-auth.test.ts style: Azure's deployment URLs and `apiKey: false`, Vertex's Express Mode key and `apiKey: false`.
#[tokio::test]
async fn azure_and_vertex_decisions_take_their_other_settings() {
    let deployment = decision_model(
        "azure/decisions",
        "gpt-6-luna",
        json!({"resourceName": "fixture", "apiKey": "azure-key", "useDeploymentBasedUrls": true, "apiVersion": "2025-04-01-preview"}),
    );
    let (url, _) = prepared(deployment).await;
    assert_eq!(url, "https://fixture.openai.azure.com/openai/deployments/gpt-6-luna/decisions?api-version=2025-04-01-preview");
    let keyless = decision_model(
        "azure/decisions",
        "gpt-6-luna",
        json!({"baseURL": "https://proxy.test/openai", "apiKey": false, "headers": {"authorization": "Bearer entra"}}),
    );
    let (url, headers) = prepared(keyless).await;
    assert_eq!(url, "https://proxy.test/openai/decisions");
    assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer entra"));
    assert_eq!(headers.get("api-key"), None);
    assert!(oc_ai::providers::media::decision_model("@opencode/ai/providers/azure/decisions", "m", &serde_json::Map::new()).unwrap().is_err());

    let express = decision_model("google-vertex/decisions", "gemini-decision-2", json!({"apiKey": "express"}));
    let (url, headers) = prepared(express).await;
    assert_eq!(url, "https://aiplatform.googleapis.com/v1beta1/locations/global/decisions");
    assert_eq!(headers.get("x-goog-api-key").map(String::as_str), Some("express"));
    let keyless = decision_model(
        "google-vertex/decisions",
        "gemini-decision-2",
        json!({"project": "fixture", "location": "us-central1", "apiKey": false, "headers": {"authorization": "Bearer corp"}}),
    );
    let (url, headers) = prepared(keyless).await;
    assert_eq!(url, "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/fixture/locations/us-central1/decisions");
    assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer corp"));
    assert_eq!(headers.get("x-goog-api-key"), None);
}

// ---------------------------------------------------------------------------------------------
// Bedrock apiKey: false (#70736)
// ---------------------------------------------------------------------------------------------

// keyless-auth.test.ts: "Amazon Bedrock rejects apiKey: false with auth: <mode>", on Converse and Mantle.
#[test]
fn bedrock_rejects_api_key_false_with_an_auth_mode() {
    for mode in ["sigv4", "bearer"] {
        let settings = json!({"apiKey": false, "auth": mode, "region": "us-west-2"});
        let error = oc_ai::providers::language_model("@opencode/ai/providers/amazon-bedrock", "anthropic.claude-local", settings.as_object().unwrap())
            .err()
            .unwrap();
        assert_eq!(error.message, "Amazon Bedrock auth cannot be combined with apiKey: false", "{mode}");
        let error = oc_ai::providers::language_model("@opencode/ai/providers/amazon-bedrock/mantle/chat", "openai.gpt-oss-120b", settings.as_object().unwrap())
            .err()
            .unwrap();
        assert_eq!(error.message, "Amazon Bedrock Mantle auth cannot be combined with apiKey: false", "{mode}");
    }
}
