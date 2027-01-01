//! The stream publisher against provider data it must tolerate or reject (2.4.5, #68075), and the live text it keeps
//! for message reads mid-stream (#68097).

use std::sync::Arc;

use oc_ai::LLMEvent;
use oc_core::publisher::{Input, Publisher};
use oc_core::{bus::Bus, session::{CreateInput, Sessions}};
use oc_schema::message::AssistantContent;
use oc_schema::types::{LocationRef, ModelRef};
use oc_schema::Message;

async fn setup() -> (Bus, String, Arc<Publisher>, tempfile::TempDir) {
    let db = oc_storage::Database::memory().unwrap();
    let bus = Bus::new(db);
    let dir = tempfile::tempdir().unwrap();
    let session = Sessions::new(bus.clone(), "test")
        .create(CreateInput {
            location: Some(LocationRef { directory: dir.path().display().to_string(), workspace_id: None }),
            ..Default::default()
        })
        .await
        .unwrap()
        .id;
    let publisher = Publisher::new(
        bus.clone(),
        Input {
            session_id: session.clone(),
            agent: "build".into(),
            model: ModelRef { id: "m".into(), provider_id: "p".into(), variant: None },
            credential_id: None,
            provider_metadata_key: "p".into(),
            started: 1,
            assistant_message_id: oc_schema::id::message(),
            pending_snapshot: None,
        },
    );
    (bus, session, publisher, dir)
}

fn start(id: &str, name: &str) -> LLMEvent {
    LLMEvent::ToolInputStart { id: id.into(), name: name.into(), namespace: None, provider_executed: None, provider_metadata: None }
}

fn delta(id: &str, name: &str, text: &str) -> LLMEvent {
    LLMEvent::ToolInputDelta { id: id.into(), name: name.into(), namespace: None, text: text.into() }
}

/// "ignores a repeated tool input start before input arrives": a relay may repeat a block start; the deltas that
/// follow continue the open call.
#[tokio::test]
async fn a_repeated_tool_input_start_before_input_is_ignored() {
    let (bus, session, publisher, _dir) = setup().await;
    publisher.publish(&start("call_1", "read")).await.unwrap();
    publisher.publish(&start("call_1", "read")).await.unwrap();
    publisher.publish(&delta("call_1", "read", "{\"path\":\"a\"}")).await.unwrap();
    let tools = bus
        .db()
        .session_messages(&session)
        .unwrap()
        .into_iter()
        .filter_map(|(_, m)| match m {
            Message::Assistant(a) => Some(a.content.iter().filter(|c| matches!(c, AssistantContent::Tool { .. })).count()),
            _ => None,
        })
        .sum::<usize>();
    assert_eq!(tools, 1);
}

/// A start once input began, or one that renames the open call, is an invariant violation (a defect).
#[tokio::test]
async fn a_tool_input_start_after_input_or_with_another_name_is_rejected() {
    let (_bus, _session, publisher, _dir) = setup().await;
    publisher.publish(&start("call_1", "read")).await.unwrap();
    publisher.publish(&delta("call_1", "read", "{")).await.unwrap();
    let error = publisher.publish(&start("call_1", "read")).await.unwrap_err();
    assert_eq!(error.to_string(), "Duplicate tool input start: call_1");

    let (_bus, _session, publisher, _dir) = setup().await;
    publisher.publish(&start("call_2", "read")).await.unwrap();
    let error = publisher.publish(&start("call_2", "write")).await.unwrap_err();
    assert_eq!(error.to_string(), "Tool input name changed for call_2: read -> write");
}

/// `LiveText`: the open text part's streamed text is readable until the part ends.
#[tokio::test]
async fn published_text_is_live_until_its_part_ends() {
    let (_bus, _session, publisher, _dir) = setup().await;
    let id = publisher.assistant_message_id.clone();
    let read = || {
        let mut message = serde_json::json!({"id": id, "type": "assistant", "content": [{"type": "text", "text": ""}]});
        oc_core::live_text::overlay(&mut message);
        message["content"][0]["text"].as_str().unwrap().to_string()
    };
    publisher.publish(&LLMEvent::TextStart { id: "t".into(), provider_metadata: None }).await.unwrap();
    publisher.publish(&LLMEvent::TextDelta { id: "t".into(), text: "Hel".into(), provider_metadata: None }).await.unwrap();
    publisher.publish(&LLMEvent::TextDelta { id: "t".into(), text: "lo".into(), provider_metadata: None }).await.unwrap();
    // The leading delta is published at once and later ones in batches; what clients were sent so far is what reads
    // see.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while read() != "Hello" {
        assert!(std::time::Instant::now() < deadline, "the deltas were not published: {:?}", read());
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    publisher.publish(&LLMEvent::TextEnd { id: "t".into(), text: None, provider_metadata: None }).await.unwrap();
    assert_eq!(read(), "");
}

fn deltas(rx: &mut tokio::sync::broadcast::Receiver<oc_core::bus::Event>) -> Vec<String> {
    let mut out = vec![];
    while let Ok(event) = rx.try_recv() {
        if event.kind == "session.text.delta" {
            out.push(event.data["delta"].as_str().unwrap().to_string());
        } else if event.kind.starts_with("session.text.ended") {
            out.push("<ended>".into());
        }
    }
    out
}

async fn settle() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

/// session-runner-tool-events.test.ts "batches text deltas and flushes pending text before the terminal event"
/// (2.6.7, #72486): the leading chunk publishes without waiting for the interval; the rest batch behind it.
#[tokio::test(start_paused = true)]
async fn the_leading_delta_publishes_at_once_and_the_rest_batch() {
    let (bus, _session, publisher, _dir) = setup().await;
    let mut rx = bus.subscribe();
    let delta = |text: &str| LLMEvent::TextDelta { id: "text".into(), text: text.into(), provider_metadata: None };
    publisher.publish(&LLMEvent::TextStart { id: "text".into(), provider_metadata: None }).await.unwrap();
    for text in ["one", " two", " three"] {
        publisher.publish(&delta(text)).await.unwrap();
    }
    assert_eq!(deltas(&mut rx), ["one"]);
    // The batch timer starts its interval once it runs.
    settle().await;
    tokio::time::advance(std::time::Duration::from_millis(99)).await;
    settle().await;
    assert!(deltas(&mut rx).is_empty());
    tokio::time::advance(std::time::Duration::from_millis(1)).await;
    settle().await;
    assert_eq!(deltas(&mut rx), [" two three"]);

    publisher.publish(&delta(" four")).await.unwrap();
    publisher.publish(&delta(" five")).await.unwrap();
    publisher.publish(&LLMEvent::TextEnd { id: "text".into(), text: None, provider_metadata: None }).await.unwrap();
    assert_eq!(deltas(&mut rx), [" four five", "<ended>"]);
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    settle().await;
    assert!(deltas(&mut rx).is_empty());
}

/// After a quiet interval the batch timer ends, so the next chunk is a leading chunk again.
#[tokio::test(start_paused = true)]
async fn a_delta_after_a_quiet_interval_publishes_at_once() {
    let (bus, _session, publisher, _dir) = setup().await;
    let mut rx = bus.subscribe();
    let delta = |text: &str| LLMEvent::TextDelta { id: "text".into(), text: text.into(), provider_metadata: None };
    publisher.publish(&LLMEvent::TextStart { id: "text".into(), provider_metadata: None }).await.unwrap();
    publisher.publish(&delta("Hel")).await.unwrap();
    assert_eq!(deltas(&mut rx), ["Hel"]);
    settle().await;
    tokio::time::advance(std::time::Duration::from_millis(250)).await;
    settle().await;
    publisher.publish(&delta("lo")).await.unwrap();
    assert_eq!(deltas(&mut rx), ["lo"]);
}

/// `StepRecord.hasVisibleOutput` (2.6.7, #73539): non-whitespace text or any tool call.
#[tokio::test]
async fn visible_output_is_non_whitespace_text_or_a_tool() {
    let (_bus, _session, publisher, _dir) = setup().await;
    assert!(!publisher.record().has_visible_output);
    publisher.publish(&LLMEvent::ReasoningStart { id: "r".into(), provider_metadata: None }).await.unwrap();
    publisher
        .publish(&LLMEvent::ReasoningDelta { id: "r".into(), text: "thinking".into(), provider_metadata: None })
        .await
        .unwrap();
    publisher.publish(&LLMEvent::ReasoningEnd { id: "r".into(), text: None, provider_metadata: None }).await.unwrap();
    publisher.publish(&LLMEvent::TextStart { id: "t".into(), provider_metadata: None }).await.unwrap();
    publisher
        .publish(&LLMEvent::TextDelta { id: "t".into(), text: "  \n\t \u{feff}".into(), provider_metadata: None })
        .await
        .unwrap();
    publisher.publish(&LLMEvent::TextEnd { id: "t".into(), text: None, provider_metadata: None }).await.unwrap();
    assert!(!publisher.record().has_visible_output);
    publisher.publish(&LLMEvent::TextStart { id: "u".into(), provider_metadata: None }).await.unwrap();
    publisher.publish(&LLMEvent::TextEnd { id: "u".into(), text: Some("Done".into()), provider_metadata: None }).await.unwrap();
    assert!(publisher.record().has_visible_output);

    let (_bus, _session, publisher, _dir) = setup().await;
    publisher.publish(&start("call_1", "read")).await.unwrap();
    assert!(publisher.record().has_visible_output);
}

/// A failed subagent call names its child, when the user stopped it and when a reload did (2.7.0, #76358).
#[tokio::test]
async fn a_failed_subagent_call_names_its_child() {
    for (kind, suffixed) in [("aborted", true), ("tool.interrupted", true), ("tool.execution", false)] {
        let (bus, session, publisher, _dir) = setup().await;
        publisher
            .publish(&LLMEvent::ToolCall {
                id: "call".into(),
                name: "subagent".into(),
                input: serde_json::json!({}),
                namespace: None,
                provider_executed: None,
                provider_metadata: None,
            })
            .await
            .unwrap();
        publisher.progress("call", serde_json::json!({ "sessionID": "ses_child" }).as_object().cloned().unwrap()).unwrap();
        let mut events = bus.subscribe();
        assert!(publisher.fail_tool("call", oc_schema::types::SessionError::new(kind, "Stopped"), None).unwrap());
        let failed = std::iter::from_fn(|| events.try_recv().ok()).find(|e| e.kind.starts_with("session.tool.failed")).unwrap();
        assert_eq!(failed.data["sessionID"], session.as_str());
        let expected = if suffixed { "Stopped (sessionID: ses_child)" } else { "Stopped" };
        assert_eq!(failed.data["error"], serde_json::json!({ "type": kind, "message": expected }));
    }
}

/// session-runner-tool-events.test.ts "provider-executed JSON success encodes canonical JSON once and marks native for
/// replay": the stored text is JSON, a string in quotes, and a text result carries no mark (2.7.0's AI SDK strings).
#[tokio::test]
async fn a_hosted_json_result_is_marked_for_replay() {
    use oc_ai::types::ToolResultValue;
    use serde_json::json;
    let (bus, session, publisher, _dir) = setup().await;
    let native = json!({"p": {"itemId": "ws_1"}}).as_object().cloned();
    for (id, result, native) in [
        ("ws_1", ToolResultValue::Json(json!({"type": "web_search_call", "id": "ws_1"})), native),
        ("str_1", ToolResultValue::Json(json!("2026-12-12T00:00:00Z")), None),
        ("text_1", ToolResultValue::text("plain"), None),
    ] {
        let call = json!({"type": "tool-call", "id": id, "name": "web_search", "input": {}, "providerExecuted": true});
        publisher.publish(&serde_json::from_value(call).unwrap()).await.unwrap();
        let mut event = json!({"type": "tool-result", "id": id, "name": "web_search", "result": result, "providerExecuted": true});
        if let Some(native) = native {
            event["providerMetadata"] = json!(native);
        }
        publisher.publish(&serde_json::from_value(event).unwrap()).await.unwrap();
    }
    let tools: Vec<_> = bus
        .db()
        .session_messages(&session)
        .unwrap()
        .into_iter()
        .filter_map(|(_, m)| if let Message::Assistant(a) = m { Some(a.content) } else { None })
        .flatten()
        .map(|part| {
            let part = serde_json::to_value(part).unwrap();
            (part["state"]["content"][0]["text"].clone(), part.get("native").cloned())
        })
        .collect();
    assert_eq!(
        tools,
        [
            (json!("{\"type\":\"web_search_call\",\"id\":\"ws_1\"}"), Some(json!({"itemId": "ws_1", "$opencodeJsonResult": true}))),
            (json!("\"2026-12-12T00:00:00Z\""), Some(json!({"$opencodeJsonResult": true}))),
            (json!("plain"), None),
        ]
    );
}
