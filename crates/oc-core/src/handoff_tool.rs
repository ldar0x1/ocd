//! `opencode.tool.handoff` (`tool/plugin/handoff.ts`, 2.7.0 #69799): a `/btw` side thread passes a message to the
//! main session. Registered in every build (after `opencode.tool.question`) and hidden from the model outside a
//! side thread by the model policy; `handoff` is an explicit action, so a blanket allow still asks the user.
//!
//! The message is queued on the main session as a synthetic message beside the thread's own questions, which stay
//! the authority (see [`crate::side::handoff_text`]).

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use serde_json::{json, Value};

use oc_schema::event::Delivery;
use oc_schema::Message;
use oc_tools::tool::{DefinitionContext, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions, ToolResult};

use crate::app::App;

pub const PLUGIN_ID: &str = "opencode.tool.handoff";
pub const NAME: &str = "handoff";

pub const DESCRIPTION: &str = "Pass a message from this /btw side thread to the main agent, which keeps working in the main session.\nUse it when the user wants the main agent to do something, such as changing files, or to know something, such as a decision.\nWrite a short, self-contained message: the main agent hasn't seen this side thread. The user approves it before it is sent, and the main agent reads it once it finishes its current work.";

/// What the tool answers outside a side thread, without asking anyone.
pub const OUTSIDE: &str = "handoff only works in a /btw side thread";

/// The model-facing result of a message that was sent.
pub const SENT: &str = "Sent to the main agent. It reads the message once it finishes its current work.";

const LEAF: &str = "Could not hand off";

pub struct HandoffTool {
    app: Weak<App>,
}

impl HandoffTool {
    pub fn new(app: &Arc<App>) -> Arc<dyn Tool> {
        Arc::new(HandoffTool { app: Arc::downgrade(app) })
    }
}

/// The thread's own questions, not the ones it copied from the main session: its user messages created since the
/// thread was (a copy keeps the time its original was created).
pub fn own_questions(messages: &[Message], started: u64) -> Vec<String> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::User { text, time, .. } if time.created >= started => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[async_trait]
impl Tool for HandoffTool {
    fn name(&self) -> &str {
        NAME
    }

    fn options(&self) -> ToolOptions {
        ToolOptions::direct()
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        let mut definition = ToolDefinition::new(
            NAME,
            DESCRIPTION,
            json!({
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "What the main agent should do or know" },
                },
                "required": ["message"],
                "additionalProperties": false,
            }),
        );
        definition.output_schema = Some(json!({
            "type": "object",
            "properties": { "sent": { "type": "boolean" } },
            "required": ["sent"],
            "additionalProperties": false,
        }));
        definition
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let Some(app) = self.app.upgrade() else { return Err(ToolError::new(LEAF)) };
        let message = input["message"].as_str().unwrap_or_default().to_string();
        // `Session.NotFoundError` carries no message, so the failure reads as the leaf's.
        let failed = |e: crate::session::SessionError| {
            let cause = if matches!(e, crate::session::SessionError::NotFound(_)) { String::new() } else { e.to_string() };
            ToolError::caused_by(LEAF, cause)
        };
        let thread = app.sessions.get(&ctx.session_id).map_err(failed)?;
        let Some(main) = app.sessions.side_parent(&ctx.session_id) else { return Err(ToolError::new(OUTSIDE)) };
        let mut metadata = oc_schema::Metadata::new();
        metadata.insert("message".into(), json!(message));
        metadata.insert("required".into(), json!(true));
        ctx.host
            .ask_permission(ctx.permission(NAME, vec!["*".into()], None, Some(metadata)))
            .await
            .map_err(|error| error.into_tool_error(LEAF))?;
        let stored = app.bus.db().session_messages(&thread.id).map_err(|e| ToolError::caused_by(LEAF, e.to_string()))?;
        let messages: Vec<Message> = stored.into_iter().map(|(_, message)| message).collect();
        let questions = own_questions(&messages, thread.time.created);
        let mut source = oc_schema::Metadata::new();
        source.insert("source".into(), json!("btw"));
        source.insert("sideID".into(), json!(thread.id));
        app.sessions
            .synthetic(
                &main,
                None,
                crate::side::handoff_text(&message, &questions),
                Some(crate::side::handoff_description(&message)),
                Some(source),
                Some(Delivery::Queue),
                true,
            )
            .await
            .map_err(failed)?;
        // The admission rang the main session's doorbell; an idle one starts on the message now.
        if app.sessions.pokeable(&main)
            && let Some(coordinator) = app.coordinator.get()
        {
            coordinator.poke(&main);
        }
        Ok(ToolResult::text(SENT).with_output(json!({ "sent": true })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: &str, text: &str, created: u64) -> Message {
        Message::from_row(id, "user", &json!({ "text": text, "time": { "created": created } }).to_string()).unwrap()
    }

    // tool-handoff.test.ts: the questions are the thread's own, by the time the thread was created.
    #[test]
    fn only_the_threads_own_questions_count() {
        let messages = vec![user("msg_copied_question", "Copied from the main session", 1_500), user("msg_side", "Rename it to render", 2_500)];
        assert_eq!(own_questions(&messages, 2_000), vec!["Rename it to render".to_string()]);
        let text = crate::side::handoff_text("Rename foo to render", &own_questions(&messages, 2_000));
        assert!(text.contains("<user-messages>\nRename it to render\n</user-messages>"), "{text}");
        assert!(text.contains("<handoff>\nRename foo to render\n</handoff>"), "{text}");
        assert!(!text.contains("Copied from the main session"), "{text}");
    }

    #[test]
    fn the_description_and_input_are_2_7_0s() {
        assert!(DESCRIPTION.starts_with("Pass a message from this /btw side thread to the main agent, which keeps working in the main session."));
        assert_eq!(DESCRIPTION.lines().count(), 3);
    }
}
