//! pi in RPC mode as one [`AgentBackend`].
//!
//! pi's wire format is not ACP: records are typed JSON objects, answers carry
//! the command's `id`. This module turns those records into [`AgentEvent`]s on
//! the reader thread, so the rest of the app never matches on pi's type
//! strings.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{AgentBackend, AgentCapabilities, AgentEvent, Spawned};
use crate::jsonl::{JsonlMessage, JsonlProcess};
use crate::pi::Installation;

pub struct PiBackend {
    process: JsonlProcess,
}

impl AgentBackend for PiBackend {
    fn send(&self, command: Value) -> Result<(), String> {
        self.process.send(command)
    }

    fn forwards_records(&self) -> bool {
        true
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities::PI
    }
}

/// Starts `pi --mode rpc` in `workspace`: a new session, or `session` resumed.
pub fn spawn(
    installation: &Installation,
    workspace: &Path,
    session: Option<&Path>,
    extensions: &[PathBuf],
    permission_mode: &str,
    permission_file: Option<&Path>,
) -> std::io::Result<Spawned> {
    let mut command = crate::pi::chat_command(
        installation,
        workspace,
        session,
        extensions,
        permission_mode,
        permission_file,
    );
    let (process, events) = JsonlProcess::spawn_mapped(&mut command, event_from_message)?;
    Ok((Box::new(PiBackend { process }), events))
}

fn event_from_message(message: JsonlMessage) -> AgentEvent {
    match message {
        JsonlMessage::Record(record) => event_from_record(record),
        JsonlMessage::Malformed(line) => AgentEvent::Malformed(line),
        JsonlMessage::Exited {
            status,
            stderr_tail,
        } => AgentEvent::Exited {
            status,
            stderr_tail,
        },
    }
}

/// Which transcript event a pi record is. Anything the app does not show still
/// travels as [`AgentEvent::Other`], because plugins follow the raw stream.
pub(crate) fn event_from_record(record: Value) -> AgentEvent {
    match record["type"].as_str().unwrap_or_default() {
        "agent_start" => AgentEvent::TurnStarted(record),
        "agent_settled" => AgentEvent::TurnEnded(record),
        "message_start" if record["message"]["role"] == "assistant" => {
            AgentEvent::AssistantStarted(record)
        }
        "message_update" => AgentEvent::AssistantUpdate(record),
        "message_end" if record["message"]["role"] == "assistant" => {
            AgentEvent::AssistantEnded(record)
        }
        "tool_execution_start" => AgentEvent::ToolStarted(record),
        "tool_execution_update" => AgentEvent::ToolUpdated(record),
        "tool_execution_end" => AgentEvent::ToolEnded(record),
        "auto_retry_start" => AgentEvent::RetryStarted(record),
        "auto_retry_end" => AgentEvent::RetryEnded(record),
        "compaction_start" => AgentEvent::CompactionStarted(record),
        "compaction_end" => AgentEvent::CompactionEnded(record),
        "extension_error" => AgentEvent::ExtensionError(record),
        "response" => AgentEvent::Response(record),
        "extension_ui_request" => AgentEvent::UiRequest(record),
        _ => AgentEvent::Other(record),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn records_become_the_events_the_chat_understands() {
        assert!(matches!(
            event_from_record(json!({ "type": "agent_start" })),
            AgentEvent::TurnStarted(_)
        ));
        assert!(matches!(
            event_from_record(json!({ "type": "agent_settled", "aborted": true })),
            AgentEvent::TurnEnded(_)
        ));
        assert!(matches!(
            event_from_record(
                json!({ "type": "message_start", "message": { "role": "assistant" } })
            ),
            AgentEvent::AssistantStarted(_)
        ));
        assert!(matches!(
            event_from_record(json!({ "type": "message_update" })),
            AgentEvent::AssistantUpdate(_)
        ));
        assert!(matches!(
            event_from_record(json!({ "type": "tool_execution_end", "toolCallId": "c1" })),
            AgentEvent::ToolEnded(_)
        ));
        assert!(matches!(
            event_from_record(json!({ "type": "response", "id": "ui-1", "success": true })),
            AgentEvent::Response(_)
        ));
    }

    #[test]
    fn records_the_transcript_does_not_show_still_reach_the_plugin_bridge() {
        // A user message is history, and unknown records are another pi
        // extension's business; plugins follow the raw stream either way.
        for record in [
            json!({ "type": "message_start", "message": { "role": "user" } }),
            json!({ "type": "queue_update", "queued": 2 }),
        ] {
            let event = event_from_record(record.clone());
            assert!(matches!(event, AgentEvent::Other(_)));
            assert_eq!(event.record(), Some(&record));
        }
        // Answers go to whoever sent the command, not to plugins.
        let response = event_from_record(json!({ "type": "response", "id": "ui-1" }));
        assert!(response.record().is_none());
    }
}
