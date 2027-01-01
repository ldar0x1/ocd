//! opencode 2.7.0 (packages/ai) on the wire, second part: the Messages protocol's effort reset, updates beta,
//! top-level `cache_control`, missing tool input and thinking-token fallback (#76515, #71662), Bedrock Converse's
//! updates beta, missing tool input and cache capability (#76513), caller headers over auth and `content-type`
//! (#76675), SSE events up to 64 MiB with lossy UTF-8 (#76687) and Google's `RetryInfo` on per-minute quota 429s
//! (#76761). Every host is a URL assertion or a loopback server.

#[path = "common/http_mock.rs"]
mod http_mock;

use http_mock::{mock, Resp};
use indexmap::IndexMap;
use oc_ai::error::{classify_provider_failure, ProviderFailure};
use oc_ai::protocols::bedrock_converse as bc;
use oc_ai::route::auth::{self, AuthInput, Credential};
use oc_ai::route::framing::{Frame, Framer, SseParser, MAX_SSE_EVENT_SIZE};
use oc_ai::testing::{compile_body, decode_ok};
use oc_ai::types::HttpOptions;
use oc_ai::*;
use serde_json::{json, Value};

fn package(name: &str, id: &str, settings: Value) -> LanguageModel {
    oc_ai::providers::language_model(&format!("@opencode/ai/providers/{name}"), id, settings.as_object().unwrap()).unwrap()
}

fn message(value: Value) -> Message {
    serde_json::from_value(value).unwrap()
}

fn user(text: &str) -> Message {
    message(json!({"role": "user", "content": [{"type": "text", "text": text}]}))
}

fn anthropic(id: &str) -> LanguageModel {
    package("anthropic", id, json!({"apiKey": "test", "baseURL": "https://api.anthropic.test/v1"}))
}

fn converse(id: &str) -> LanguageModel {
    package("amazon-bedrock", id, json!({"apiKey": "test", "region": "us-east-1"}))
}

fn uncached(mut req: LLMRequest) -> LLMRequest {
    req.cache = Some(CachePolicy::none());
    req
}

// ---------------------------------------------------------------------------------------------
// Messages protocol requests and usage (#76515, #71662)
// ---------------------------------------------------------------------------------------------

// effort-updates.test.ts: "resets effort to the model default, preferring capabilities.reasoning.default". The
// `capabilities.reasoning.default` half has no counterpart: nothing but the library's own catalog sets it.
#[tokio::test]
async fn messages_reset_effort_to_the_model_default() {
    for (id, expected) in [
        ("claude-opus-5", "high"),
        ("claude-opus-5-5", "medium"),
        ("claude-opus-5-6", "medium"),
        ("claude-sonnet-5-5", "high"),
        ("claude-sonnet-5-6", "medium"),
        ("claude-haiku-5-5", "medium"),
        ("claude-fable-5-2", "high"),
    ] {
        let mut req = uncached(LLMRequest::new(anthropic(id)));
        req.messages = vec![
            user("One."),
            Message::effort(Some("low".into()), None),
            user("Two."),
            Message::effort(None, Some("low".into())),
            user("Three."),
        ];
        let body = compile_body(&req).await.unwrap();
        let system: Vec<&Value> = body["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "system").collect();
        assert_eq!(
            system,
            [
                &json!({"role": "system", "content": [], "output_config": {"effort": "low"}}),
                &json!({"role": "system", "content": [], "output_config": {"effort": expected}}),
            ],
            "{id}"
        );
    }
}

async fn beta_header(req: &LLMRequest) -> String {
    let compiled = Client::new().compile(req).await.unwrap();
    compiled.prepared.headers.get("anthropic-beta").cloned().unwrap_or_default()
}

// anthropic-thinking-binding.test.ts: the `updates` rows of "adds the thinking display beta header for titles and
// updates".
#[tokio::test]
async fn messages_add_the_updates_beta_for_an_updates_display() {
    for (id, expected) in [
        ("claude-opus-5-6", "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01,thinking-display-updates-2026-08-18"),
        ("claude-opus-4-8", "interleaved-thinking-2025-05-14,thinking-display-updates-2026-08-18"),
    ] {
        let req = LLMRequest::new(anthropic(id)).prompt("Hello").provider_option("thinking", json!({"type": "adaptive", "display": "updates"}));
        assert_eq!(beta_header(&req).await, expected, "{id}");
        assert_eq!(compile_body(&req).await.unwrap()["thinking"]["display"], "updates");
    }
    let off = LLMRequest::new(anthropic("claude-opus-4-8")).prompt("Hello").provider_option("thinking", json!({"type": "disabled", "display": "updates"}));
    assert!(!beta_header(&off).await.contains("thinking-display-updates"));
}

// anthropic-messages.test.ts: "counts top-level cache_control against the 4-per-request breakpoint cap"
#[tokio::test]
async fn messages_count_a_top_level_cache_control_against_the_breakpoint_cap() {
    for key in ["cache_control", "cacheControl"] {
        let mut req = uncached(LLMRequest::new(anthropic("claude-sonnet-4-5")).prompt("hi")).provider_option(key, json!({"type": "ephemeral"}));
        req.system = ["a", "b", "c", "d"]
            .into_iter()
            .map(|text| serde_json::from_value(json!({"type": "text", "text": text, "cache": {"type": "ephemeral"}})).unwrap())
            .collect();
        let body = compile_body(&req).await.unwrap();
        assert_eq!(body["cache_control"], json!({"type": "ephemeral"}), "{key}");
        let system = body["system"].as_array().unwrap();
        assert_eq!(system.iter().filter(|part| part.get("cache_control").is_some()).count(), 3, "{key}: {body}");
        assert!(system[3].get("cache_control").is_none(), "{key}");
    }
    // Without it all four markers go out.
    let mut req = uncached(LLMRequest::new(anthropic("claude-sonnet-4-5")).prompt("hi"));
    req.system = ["a", "b", "c", "d"]
        .into_iter()
        .map(|text| serde_json::from_value(json!({"type": "text", "text": text, "cache": {"type": "ephemeral"}})).unwrap())
        .collect();
    let body = compile_body(&req).await.unwrap();
    assert_eq!(body["system"].as_array().unwrap().iter().filter(|part| part.get("cache_control").is_some()).count(), 4);
}

/// The first block of the assistant turn, out of its `toolUse` wrapper on Converse.
fn tool_use(body: &Value) -> Value {
    let turn = body["messages"].as_array().unwrap().iter().find(|m| m["role"] == "assistant").unwrap();
    let block = &turn["content"][0];
    block.get("toolUse").unwrap_or(block).clone()
}

fn history(model: LanguageModel, call: Value) -> LLMRequest {
    let mut req = uncached(LLMRequest::new(model));
    req.messages = vec![
        user("Look up the value."),
        message(json!({"role": "assistant", "content": [call]})),
        message(json!({"role": "tool", "content": [{"type": "tool-result", "id": "call12345", "name": "lookup", "result": {"type": "error", "value": "Missing input"}}]})),
    ];
    req
}

// missing-tool-input.test.ts: "serializes schema-valid undefined historical tool input as an empty object" and
// "preserves defined historical tool inputs", for anthropic-messages and bedrock-converse. A stored `null` input reads
// like a missing one here (as on the Chat, Mistral and Cohere routes) and goes out as `{}`.
#[tokio::test]
async fn messages_and_converse_send_a_missing_tool_input_as_an_empty_object() {
    for (name, model) in [("anthropic-messages", anthropic("claude-sonnet-4-5")), ("bedrock-converse", converse("anthropic.claude-sonnet-4-5"))] {
        let body = compile_body(&history(model.clone(), json!({"type": "tool-call", "id": "call12345", "name": "lookup"}))).await.unwrap();
        assert_eq!(tool_use(&body)["input"], json!({}), "{name}: {body}");
        for input in [json!([]), json!(42), json!("invalid"), json!({"value": "original"})] {
            let body = compile_body(&history(model.clone(), json!({"type": "tool-call", "id": "call12345", "name": "lookup", "input": input}))).await.unwrap();
            assert_eq!(tool_use(&body)["input"], input, "{name}");
        }
    }
}

// missing-tool-input.test.ts: "anthropic-messages serializes undefined server_tool_use input as an empty object"
#[tokio::test]
async fn messages_send_a_missing_server_tool_input_as_an_empty_object() {
    let mut req = uncached(LLMRequest::new(anthropic("claude-sonnet-4-5")));
    req.messages = vec![
        user("Search for it."),
        message(json!({"role": "assistant", "content": [{"type": "tool-call", "id": "srvtoolu_1", "name": "web_search", "providerExecuted": true}]})),
        user("Thanks."),
    ];
    let body = compile_body(&req).await.unwrap();
    let turn = body["messages"].as_array().unwrap().iter().find(|m| m["role"] == "assistant").unwrap();
    assert_eq!(turn["content"][0], json!({"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search", "input": {}}));
}

fn anthropic_sse(frames: &[Value]) -> Vec<u8> {
    frames.iter().map(|f| format!("event: {}\ndata: {f}\n\n", f["type"].as_str().unwrap())).collect::<String>().into_bytes()
}

fn finished_usage(events: &[LLMEvent]) -> Usage {
    match events.last() {
        Some(LLMEvent::Finish { usage: Some(usage), .. }) => usage.clone(),
        other => panic!("no usage: {other:?}"),
    }
}

// `mapUsage`: `reasoningTokens` is the iterations' thinking tokens, or the top-level count when no iteration
// reports any; `iterations: null` reads like none.
#[test]
fn messages_fall_back_to_the_top_level_thinking_tokens() {
    let req = LLMRequest::new(anthropic("claude-sonnet-4-5")).prompt("Hello");
    let stream = |usage: Value| {
        anthropic_sse(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 5}}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": usage}),
            json!({"type": "message_stop"}),
        ])
    };
    let iteration = json!({"type": "message", "input_tokens": 5, "output_tokens": 8});
    let usage = finished_usage(&decode_ok(&req, &stream(json!({"output_tokens": 8, "iterations": [iteration], "output_tokens_details": {"thinking_tokens": 4}}))));
    assert_eq!(usage.reasoning_tokens, Some(4));
    // An iteration's own count wins.
    let counted = json!({"type": "message", "input_tokens": 5, "output_tokens": 8, "output_tokens_details": {"thinking_tokens": 2}});
    let usage = finished_usage(&decode_ok(&req, &stream(json!({"output_tokens": 8, "iterations": [counted], "output_tokens_details": {"thinking_tokens": 4}}))));
    assert_eq!(usage.reasoning_tokens, Some(2));
    let usage = finished_usage(&decode_ok(&req, &stream(json!({"output_tokens": 8, "iterations": null, "output_tokens_details": {"thinking_tokens": 3}}))));
    assert_eq!((usage.reasoning_tokens, usage.output_tokens), (Some(3), Some(8)));
}

// anthropic-messages.test.ts: "defaults omitted server tool result content to null for replay"
#[tokio::test]
async fn messages_default_an_omitted_server_tool_result_to_null() {
    let req = LLMRequest::new(anthropic("claude-sonnet-4-5")).prompt("Search.");
    let events = decode_ok(
        &req,
        &anthropic_sse(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 5}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "web_search_tool_result", "tool_use_id": "srvtoolu_empty"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
            json!({"type": "message_stop"}),
        ]),
    );
    let mut state = ResponseState::new();
    for event in &events {
        state.reduce(event.clone());
    }
    let part = serde_json::to_value(&state.message.content[0]).unwrap();
    assert_eq!(part["type"], "tool-result");
    assert_eq!((part["id"].clone(), part["name"].clone()), (json!("srvtoolu_empty"), json!("web_search")));
    assert_eq!(part["result"], json!({"type": "json", "value": null}));
    assert_eq!(part["providerExecuted"], true);

    let mut replay = uncached(LLMRequest::new(anthropic("claude-sonnet-4-5")));
    replay.messages = vec![Message::assistant(state.message.content.clone())];
    let body = compile_body(&replay).await.unwrap();
    assert_eq!(
        body["messages"],
        json!([{"role": "assistant", "content": [{"type": "web_search_tool_result", "tool_use_id": "srvtoolu_empty", "content": null}]}])
    );
}

// ---------------------------------------------------------------------------------------------
// Bedrock Converse (#76513, #71662)
// ---------------------------------------------------------------------------------------------

// bedrock-converse-thinking-binding.test.ts: the `updates` cases of "adds the thinking display beta for titles and
// updates".
#[tokio::test]
async fn converse_adds_the_updates_beta_for_an_updates_display() {
    let fields = |id: &'static str| async move {
        let req = uncached(LLMRequest::new(converse(id)).prompt("hi")).provider_option("thinking", json!({"type": "adaptive", "display": "updates"}));
        compile_body(&req).await.unwrap()["additionalModelRequestFields"].clone()
    };
    assert_eq!(
        fields("global.anthropic.claude-opus-5-6").await,
        json!({
            "thinking": {"type": "adaptive", "display": "updates", "block_binding": {"prefix_mismatch_behavior": "drop_block"}},
            "anthropic_beta": ["thinking-binding-controls-2026-08-01", "thinking-display-updates-2026-08-18"],
        })
    );
    assert_eq!(
        fields("global.anthropic.claude-opus-4-8").await,
        json!({"thinking": {"type": "adaptive", "display": "updates"}, "anthropic_beta": ["thinking-display-updates-2026-08-18"]})
    );
}

// bedrock-converse-cache.test.ts: "advertises explicit caching only for supported Claude models"
#[tokio::test]
async fn converse_takes_cache_points_only_for_supported_claude_models() {
    assert!(bc::cache_supported("us.anthropic.claude-sonnet-4-5-20250929-v1:0"));
    assert!(bc::cache_supported("arn:aws:bedrock:us-east-1:1:inference-profile/us.anthropic.claude-3-7-sonnet-20250219-v1:0"));
    for id in ["meta.llama3-3-70b-instruct-v1:0", "amazon.nova-lite-v1:0", "anthropic.claude-3-haiku-20240307-v1:0"] {
        assert!(!bc::cache_supported(id), "{id}");
        // Neither the automatic policy nor one the request spells out marks anything.
        for cache in [None, Some(json!({"system": true, "tools": true, "messages": "latest-user-message"}))] {
            let mut req = LLMRequest::new(converse(id)).system("You are concise.").prompt("hi");
            req.cache = cache.map(|c| serde_json::from_value(c).unwrap());
            let body = compile_body(&req).await.unwrap();
            assert!(!body.to_string().contains("cachePoint"), "{id}: {body}");
        }
    }
    let body = compile_body(&LLMRequest::new(converse("us.anthropic.claude-sonnet-4-5-20250929-v1:0")).system("You are concise.").prompt("hi")).await.unwrap();
    assert!(body["system"].to_string().contains("cachePoint"), "{body}");
}

// ---------------------------------------------------------------------------------------------
// Caller headers over auth and content-type (#76675)
// ---------------------------------------------------------------------------------------------

fn headers(pairs: &[(&str, &str)]) -> HttpOptions {
    HttpOptions { headers: Some(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()), ..Default::default() }
}

async fn sent(model: LanguageModel, caller: &[(&str, &str)]) -> IndexMap<String, String> {
    let mut req = LLMRequest::new(model).prompt("hi");
    req.http = Some(headers(caller));
    Client::new().compile(&req).await.unwrap().prepared.headers
}

fn header<'a>(sent: &'a IndexMap<String, String>, name: &str) -> Option<&'a str> {
    sent.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

// auth.test.ts: "lets caller Authorization and Content-Type win over bearer auth and JSON default"
#[tokio::test]
async fn caller_authorization_and_content_type_win_over_bearer_auth_and_the_json_default() {
    let model = package("openai", "gpt-5", json!({"apiKey": "sk-provider", "baseURL": "https://api.openai.test/v1"}));
    let out = sent(model.clone(), &[("Authorization", "Bearer caller-token"), ("Content-Type", "application/json; charset=utf-8")]).await;
    assert_eq!(header(&out, "authorization"), Some("Bearer caller-token"));
    assert_eq!(header(&out, "content-type"), Some("application/json; charset=utf-8"));
    assert_eq!(out.keys().filter(|k| k.eq_ignore_ascii_case("authorization") || k.eq_ignore_ascii_case("content-type")).count(), 2, "{out:?}");
    // Without them the provider's key and the JSON default go out.
    let out = sent(model, &[("X-Other", "1")]).await;
    assert_eq!(header(&out, "authorization"), Some("Bearer sk-provider"));
    assert_eq!(header(&out, "content-type"), Some("application/json"));
}

// auth.test.ts: "still fails with Authentication when no credential is set and apiKey is not false"
#[tokio::test]
async fn a_missing_credential_still_fails_under_a_caller_authorization() {
    let caller: IndexMap<String, String> = [("authorization".to_string(), "Bearer caller-token".to_string())].into_iter().collect();
    let bearer = auth::bearer(Credential::env("OC_AI_TEST_UNSET_OPENAI_API_KEY"));
    let error = auth::apply(bearer.as_ref(), AuthInput::new("POST", "https://api.openai.test/v1/responses", "{}", caller.clone()).with_caller(&caller)).await.unwrap_err();
    assert_eq!(error.tag(), "Authentication");
}

// auth.test.ts: "lets caller X-Api-Key win on Anthropic while still merging anthropic-beta"
#[tokio::test]
async fn caller_x_api_key_wins_on_messages_and_the_betas_still_merge() {
    let model = package("anthropic", "claude-sonnet-4-6", json!({"apiKey": "sk-ant-provider", "baseURL": "https://api.anthropic.test/v1"}));
    let out = sent(model, &[("X-Api-Key", "sk-ant-caller"), ("Anthropic-Beta", "custom-beta-1")]).await;
    assert_eq!(header(&out, "x-api-key"), Some("sk-ant-caller"));
    let betas: Vec<&str> = header(&out, "anthropic-beta").unwrap_or_default().split(',').collect();
    assert!(betas.contains(&"custom-beta-1") && betas.contains(&"interleaved-thinking-2025-05-14"), "{betas:?}");
}

// auth.test.ts: "lets caller headers win on media JSON requests and keeps multipart boundary". The JSON request here
// is an image generation (there is no embedding entry point).
#[tokio::test]
async fn caller_headers_win_on_media_json_requests_and_multipart_keeps_its_boundary() {
    let server = mock(|req, _| match req.path.as_str() {
        "/v1/audio/transcriptions" => Resp::json(200, json!({"text": "hello"})),
        _ => Resp::json(200, json!({"data": [{"b64_json": "AQID"}]})),
    })
    .await;
    let settings = json!({"apiKey": "sk-provider", "baseURL": format!("{}/v1", server.base)});
    let images = oc_ai::providers::media::image_model("@opencode/ai/providers/openai/images", "gpt-image-1.5", settings.as_object().unwrap()).unwrap().unwrap();
    let mut request = oc_ai::image::ImageRequest::new(images, "A lighthouse");
    request.http = Some(headers(&[("Authorization", "Bearer image-caller"), ("Content-Type", "application/vnd.test+json")]));
    oc_ai::image::generate(&reqwest::Client::new(), request).await.unwrap();
    let seen = server.requests_to("/v1/images/generations").pop().expect("the image request");
    assert_eq!(seen.header("authorization"), Some("Bearer image-caller"));
    assert_eq!(seen.header("content-type"), Some("application/vnd.test+json"));

    let whisper = oc_ai::providers::media::transcription_model("@opencode/ai/providers/openai/transcriptions", "whisper-1", settings.as_object().unwrap()).unwrap().unwrap();
    let mut request = oc_ai::transcription::TranscriptionRequest::new(whisper, MediaAsset::bytes(vec![1, 2, 3], Some("audio/wav")));
    request.http = Some(headers(&[("Authorization", "Bearer audio-caller"), ("Content-Type", "application/json")]));
    oc_ai::transcription::generate(&reqwest::Client::new(), request).await.unwrap();
    let seen = server.requests_to("/v1/audio/transcriptions").pop().expect("the transcription request");
    assert_eq!(seen.header("authorization"), Some("Bearer audio-caller"));
    assert!(seen.header("content-type").is_some_and(|value| value.starts_with("multipart/form-data; boundary=")), "{:?}", seen.header("content-type"));
}

// auth.test.ts: "keeps Bedrock SigV4 signing headers intact while letting caller override Bedrock bearer"
#[tokio::test]
async fn sigv4_keeps_its_signing_headers_and_a_caller_overrides_the_bedrock_bearer() {
    let sigv4 = package(
        "amazon-bedrock",
        "anthropic.claude-sonnet-4-6",
        json!({
            "region": "us-east-1",
            "auth": "sigv4",
            "credentials": {
                "region": "us-east-1",
                "accessKeyId": "AKIAIOSFODNN7EXAMPLE",
                "secretAccessKey": "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                "sessionToken": "real-session-token",
            },
        }),
    );
    let out = sent(
        sigv4,
        &[
            ("Authorization", "Bearer stale"),
            ("X-Amz-Date", "20200101T000000Z"),
            ("X-Amz-Security-Token", "stale-token"),
            ("Content-Type", "application/json; charset=utf-8"),
            ("X-Custom", "signed-value"),
        ],
    )
    .await;
    let authorization = header(&out, "authorization").unwrap_or_default();
    assert!(authorization.starts_with("AWS4-HMAC-SHA256 "), "{authorization}");
    assert!(authorization.contains("x-custom"), "{authorization}");
    assert_ne!(header(&out, "x-amz-date"), Some("20200101T000000Z"));
    assert_eq!(header(&out, "x-amz-security-token"), Some("real-session-token"));
    assert_eq!(header(&out, "content-type"), Some("application/json; charset=utf-8"));
    for name in ["authorization", "x-amz-date", "x-amz-security-token", "content-type"] {
        assert_eq!(out.keys().filter(|k| k.eq_ignore_ascii_case(name)).count(), 1, "{name}: {out:?}");
    }

    let bearer = package("amazon-bedrock", "anthropic.claude-sonnet-4-6", json!({"region": "us-east-1", "apiKey": "bedrock-token"}));
    let out = sent(bearer, &[("Authorization", "Bearer caller-bedrock")]).await;
    assert_eq!(header(&out, "authorization"), Some("Bearer caller-bedrock"));
}

// auth.test.ts: "preserves Azure authorization removal while letting caller Api-Key override api-key"
#[tokio::test]
async fn azure_still_removes_authorization_and_a_caller_api_key_wins() {
    let model = package("azure", "gpt-5", json!({"resourceName": "fixture", "apiKey": "k1"}));
    let out = sent(model, &[("Authorization", "Bearer stale"), ("Api-Key", "k-caller")]).await;
    assert_eq!(header(&out, "authorization"), None);
    assert_eq!(header(&out, "api-key"), Some("k-caller"));
}

// ---------------------------------------------------------------------------------------------
// SSE framing (#76687)
// ---------------------------------------------------------------------------------------------

fn texts(frames: Vec<Frame>) -> Vec<String> {
    frames.into_iter().map(|frame| frame.raw()).collect()
}

// schema.test.ts: "sseFraming maps decoder failures to AI errors"
#[test]
fn sse_framing_fails_an_event_over_the_limit_as_invalid_output() {
    assert_eq!(MAX_SSE_EVENT_SIZE, 64 * 1024 * 1024);
    let mut parser = SseParser::with_max_event_size(None, false, 16);
    let chunk = format!("data: {}", "x".repeat(16));
    let error = parser.push(chunk.as_bytes()).unwrap_err();
    assert_eq!(error.tag(), "InvalidProviderOutput");
    assert_eq!(error.message, "Pending SSE event exceeded the maximum size of 16");
    assert_eq!(error.body.as_deref(), Some(chunk.as_str()));
    assert!(matches!(&error.kind, ErrorKind::InvalidProviderOutput { route: Some(route), classification: None } if route == "sse"), "{:?}", error.kind);
}

// The limit counts what is pending when a chunk ends: the unterminated line plus the data lines read so far (one
// more for each line's line feed), in UTF-16 units. An event that starts and ends inside one chunk is never counted.
#[test]
fn sse_framing_counts_the_pending_event_at_the_end_of_each_chunk() {
    let big = "x".repeat(64);
    let mut parser = SseParser::with_max_event_size(None, false, 16);
    assert_eq!(parser.push(format!("data: {big}\n\ndata: ok\n\n").as_bytes()).unwrap(), [big.clone(), "ok".to_string()]);

    // Sixteen pending units pass, seventeen do not.
    let mut parser = SseParser::with_max_event_size(None, false, 16);
    assert!(parser.push(b"data: 0123456789").unwrap().is_empty());
    assert!(parser.push(b"A").is_err());

    // Completed data lines count with their line feed: 5 + 1, then 8 + 1, then two pending units.
    let mut parser = SseParser::with_max_event_size(None, false, 16);
    assert!(parser.push(b"data: 01234\n").unwrap().is_empty());
    assert!(parser.push(b"data: 01234567\n").unwrap().is_empty());
    assert!(parser.push(b"d").unwrap().is_empty());
    assert!(parser.push(b"a").is_err());

    // Two UTF-16 units for a character outside the basic plane.
    let mut parser = SseParser::with_max_event_size(None, false, 16);
    assert!(parser.push("data: \u{1f30d}\u{1f30d}\u{1f30d}\u{1f30d}\u{1f30d}".as_bytes()).unwrap().is_empty());
    assert!(parser.push("\u{1f30d}".as_bytes()).is_err());

    // The events a failing chunk completed are lost with it.
    let mut parser = SseParser::with_max_event_size(None, false, 16);
    let error = parser.push(format!("data: first\n\ndata: {big}").as_bytes()).unwrap_err();
    assert_eq!(error.body.as_deref(), Some(format!("data: first\n\ndata: {big}").as_str()));
}

// schema.test.ts: "sseFraming accepts events larger than 10 MiB"
#[test]
fn sse_framing_accepts_events_larger_than_10_mib() {
    let payload = "x".repeat(10 * 1024 * 1024 + 1);
    let mut framer = Framer::new(&oc_ai::route::framing::Framing::Sse);
    let mut frames = framer.push(format!("data: {payload}").as_bytes()).unwrap();
    frames.extend(framer.push(b"\n\n").unwrap());
    frames.extend(framer.finish().unwrap());
    let frames = texts(frames);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].len(), payload.len());
}

// schema.test.ts: "sseFraming decodes split multi-byte UTF-8 and replaces invalid bytes"
#[test]
fn sse_framing_decodes_split_utf8_and_replaces_invalid_bytes() {
    let chunks: [&[u8]; 2] = [&[0x64, 0x61, 0x74, 0x61, 0x3a, 0x20, 0xf0, 0x9f], &[0x8c, 0x8d, 0xff, 0x0a, 0x0a]];
    // As sent, and one byte at a time.
    let mut parser = SseParser::new(None, false);
    let mut out = vec![];
    for chunk in chunks {
        out.extend(parser.push(chunk).unwrap());
    }
    assert_eq!(out, ["\u{1f30d}\u{fffd}"]);
    let mut parser = SseParser::new(None, false);
    let mut out = vec![];
    for byte in chunks.concat() {
        out.extend(parser.push(&[byte]).unwrap());
    }
    assert_eq!(out, ["\u{1f30d}\u{fffd}"]);

    // An invalid byte and a sequence split at the end of the same chunk: the sequence still completes.
    let mut parser = SseParser::new(None, false);
    let mut out = parser.push(b"data: \xff\xf0\x9f").unwrap();
    out.extend(parser.push(b"\x8c\x8d\n\n").unwrap());
    assert_eq!(out, ["\u{fffd}\u{1f30d}"]);

    // A truncated sequence is one replacement character, and so is each stray continuation byte.
    let mut parser = SseParser::new(None, false);
    assert_eq!(parser.push(b"data: a\xf0\x9f\x8cb\x80\x80c\n\n").unwrap(), ["a\u{fffd}b\u{fffd}\u{fffd}c"]);

    // A byte order mark opens the stream unseen, whole or split.
    let mut parser = SseParser::new(None, false);
    let mut out = parser.push(b"\xef\xbb").unwrap();
    out.extend(parser.push(b"\xbfdata: ok\n\n").unwrap());
    assert_eq!(out, ["ok"]);
}

// A sequence the body ends inside is decoded at the end; the parser has no flush, so an event without its blank
// line is dropped either way.
#[test]
fn sse_framing_drops_an_event_the_body_never_terminated() {
    let mut parser = SseParser::new(None, false);
    assert_eq!(parser.push(b"data: one\n\ndata: two\n").unwrap(), ["one"]);
    assert!(parser.finish().unwrap().is_empty());
}

// ---------------------------------------------------------------------------------------------
// Google RetryInfo (#76761)
// ---------------------------------------------------------------------------------------------

struct Classified {
    reason: &'static str,
    retryable: bool,
    retry_after_ms: Option<f64>,
}

fn classify(status: u16, body: &str, retry_after_ms: Option<f64>) -> Classified {
    let error = classify_provider_failure(ProviderFailure {
        message: oc_ai::error::provider_error_message(body).unwrap_or_else(|| format!("HTTP {status}")),
        status: Some(status),
        raw_body: Some(body.to_string()),
        retry_after_ms,
        ..Default::default()
    });
    let retry_after_ms = match &error.kind {
        ErrorKind::RateLimit { retry_after_ms, .. } | ErrorKind::QuotaExceeded { retry_after_ms } | ErrorKind::ProviderInternal { retry_after_ms } => *retry_after_ms,
        _ => None,
    };
    Classified { reason: error.tag(), retryable: error.is_retryable(), retry_after_ms }
}

fn google(message: &str, details: Value) -> String {
    json!({"error": {"code": 429, "message": message, "status": "RESOURCE_EXHAUSTED", "details": details}}).to_string()
}

fn quota_failure(violations: Value) -> Value {
    json!({"@type": "type.googleapis.com/google.rpc.QuotaFailure", "violations": violations})
}

fn retry_info(delay: &str) -> Value {
    json!({"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": delay})
}

// fixtures/conformance/error-classification.json: the eight "429 gemini" vectors.
#[test]
fn google_per_minute_quota_429s_are_rate_limits_that_wait_for_retry_info() {
    let paid = "You exceeded your current quota, please check your plan and billing details.\n* Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_paid_tier_input_token_count, limit: 2000000, model: gemini-3.8-flash\nPlease retry in 23.4s.";
    let body = google(
        paid,
        json!([
            quota_failure(json!([{"quotaMetric": "generativelanguage.googleapis.com/generate_content_paid_tier_input_token_count", "quotaId": "GenerateContentPaidTierInputTokensPerModelPerMinute", "quotaValue": "2000000"}])),
            retry_info("23s"),
        ]),
    );
    let out = classify(429, &body, None);
    assert_eq!((out.reason, out.retryable, out.retry_after_ms), ("RateLimit", true, Some(23000.0)));

    // Wrapped in a one-element array, with a fractional delay.
    let body = format!(
        "[{}]",
        google(
            "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_requests, limit: 15",
            json!([quota_failure(json!([{"quotaId": "GenerateRequestsPerMinutePerProjectPerModel-FreeTier"}])), retry_info("12.345s")]),
        )
    );
    let out = classify(429, &body, None);
    assert_eq!((out.reason, out.retryable, out.retry_after_ms), ("RateLimit", true, Some(12345.0)));

    // A per-second quota, the delay in milliseconds.
    let body = google(
        "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_requests, limit: 10",
        json!([quota_failure(json!([{"quotaId": "GenerateRequestsPerSecondPerProjectPerModel"}])), retry_info("500ms")]),
    );
    let out = classify(429, &body, None);
    assert_eq!((out.reason, out.retryable, out.retry_after_ms), ("RateLimit", true, Some(500.0)));

    // A `Retry-After` header comes first.
    let body = google(
        "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_paid_tier_input_token_count, limit: 2000000",
        json!([quota_failure(json!([{"quotaId": "GenerateContentPaidTierInputTokensPerModelPerMinute"}])), retry_info("23s")]),
    );
    let out = classify(429, &body, Some(5000.0));
    assert_eq!((out.reason, out.retryable, out.retry_after_ms), ("RateLimit", true, Some(5000.0)));
}

#[test]
fn google_daily_and_exhausted_quotas_stay_quota_exceeded() {
    // Per day.
    let body = google(
        "You exceeded your current quota, please check your plan and billing details.\n* Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_requests, limit: 100",
        json!([quota_failure(json!([{"quotaId": "GenerateRequestsPerDayPerProjectPerModel-FreeTier", "quotaValue": "100"}])), retry_info("38s")]),
    );
    let out = classify(429, &body, None);
    assert_eq!((out.reason, out.retryable, out.retry_after_ms), ("QuotaExceeded", false, Some(38000.0)));

    // `limit: 0` in the text.
    let body = google(
        "You exceeded your current quota, please check your plan and billing details.\n* Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_requests, limit: 0, model: gemini-2.5-pro",
        json!([quota_failure(json!([{"quotaId": "GenerateRequestsPerMinutePerProjectPerModel-FreeTier"}])), retry_info("42s")]),
    );
    let out = classify(429, &body, None);
    assert_eq!((out.reason, out.retryable, out.retry_after_ms), ("QuotaExceeded", false, Some(42000.0)));

    // A zero `quotaValue`, as text or as a number.
    for zero in [json!("0"), json!(0)] {
        let body = google(
            "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_requests",
            json!([quota_failure(json!([{"quotaId": "GenerateRequestsPerMinutePerProjectPerModel-FreeTier", "quotaValue": zero}]))]),
        );
        let out = classify(429, &body, None);
        assert_eq!((out.reason, out.retryable, out.retry_after_ms), ("QuotaExceeded", false, None), "{zero}");
    }

    // `RetryInfo` without a `QuotaFailure`.
    let body = google("Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_requests", json!([retry_info("38s")]));
    let out = classify(429, &body, None);
    assert_eq!((out.reason, out.retryable, out.retry_after_ms), ("QuotaExceeded", false, Some(38000.0)));

    // A limit that only starts with a zero is not `limit: 0`; one violation that is not per-minute keeps the quota.
    let body = google(
        "Quota exceeded for metric: m, limit: 0.5",
        json!([quota_failure(json!([{"quotaId": "GenerateRequestsPerMinutePerProjectPerModel"}])), retry_info(" 2s ")]),
    );
    let out = classify(429, &body, None);
    assert_eq!((out.reason, out.retry_after_ms), ("RateLimit", Some(2000.0)));
    let body = google(
        "Quota exceeded for metric: m, limit: 15",
        json!([quota_failure(json!([{"quotaId": "GenerateRequestsPerMinutePerProjectPerModel"}, {"quotaId": "GenerateRequestsPerDayPerProjectPerModel"}]))]),
    );
    assert_eq!(classify(429, &body, None).reason, "QuotaExceeded");
    // A detail outside the documented shape leaves the body unread, and a delay in another unit is no delay.
    let body = google("Quota exceeded for metric: m, limit: 15", json!([quota_failure(json!([{"quotaId": 7}])), retry_info("2s")]));
    let out = classify(429, &body, None);
    assert_eq!((out.reason, out.retry_after_ms), ("QuotaExceeded", None));
    let body = google("Quota exceeded for metric: m, limit: 15", json!([quota_failure(json!([{"quotaId": "RequestsPerMinute"}])), retry_info("2m")]));
    let out = classify(429, &body, None);
    assert_eq!((out.reason, out.retry_after_ms), ("RateLimit", None));
}
