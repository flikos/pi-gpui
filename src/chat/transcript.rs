//! The transcript reducer: pi's records → rows, without a window.
//!
//! `Transcript` owns everything the live transcript derives from pi's RPC
//! stream: the rows, the streaming assistant, tool call ids, and the run
//! state the UI reads. It never touches `gpui` or the plugin registry; the
//! few things that need them come back as `Effect`s for `ChatView`.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;

use super::{
    Row, SummaryKind, SummaryState, Tone, ToolLog, ToolStatus, assistant_blocks, content_text,
    is_shell, now_ms, preview_lines, stop_error, tail_lines, tool_detail,
};
use crate::agent::AgentEvent;
use crate::attachments::Picture;
use crate::session_links::{self, LinkSpec, SessionLinkRule};

/// What the transcript needs from the window after a record was applied.
pub(super) enum Effect {
    RequestStats,
    OpenPluginView {
        tool: String,
        args: Value,
        call_id: String,
    },
    PluginToolStarted {
        tool: String,
        call_id: String,
        args: Value,
    },
    CloseCallPrompts(String),
    LogFinished(usize),
    DialogClosed,
    Notice(Tone, String),
}

/// What `apply_tool_result` learned beyond the row mutation.
pub(super) struct ToolResultOutcome {
    /// The call the open log viewer shows just ended.
    pub log_finished: bool,
}

#[derive(Default)]
pub(super) struct Transcript {
    pub(super) rows: Vec<Row>,
    pub(super) active_assistant: Option<usize>,
    pub(super) tool_rows: HashMap<String, usize>,
    pub(super) running: bool,
    pub(super) pending_prompt: bool,
    pub(super) compacting: bool,
    /// Runs started so far; the hub announces each finished one once.
    pub(super) runs: u64,
}

impl Transcript {
    /// Forgets the rows pi is about to reload, keeping the run counters.
    pub(super) fn clear_rows(&mut self) {
        self.rows.clear();
        self.tool_rows.clear();
        self.active_assistant = None;
    }

    pub(super) fn start_assistant(&mut self, message: &Value) -> usize {
        self.rows.push(Row::Assistant {
            at: message["timestamp"].as_i64().or(Some(now_ms())),
            text: String::new(),
            thinking: Vec::new(),
            streaming: true,
            error: None,
            thought_overrides: BTreeMap::new(),
        });
        let index = self.rows.len() - 1;
        self.active_assistant = Some(index);
        index
    }

    /// Applies one `assistantMessageEvent`; returns whether the row changed.
    pub(super) fn update_assistant(&mut self, event: &Value) -> bool {
        let Some(index) = self.active_assistant else {
            return false;
        };
        let Some(Row::Assistant { text, thinking, .. }) = self.rows.get_mut(index) else {
            return false;
        };
        let delta = event["delta"].as_str().unwrap_or_default();
        match event["type"].as_str() {
            Some("text_delta") => text.push_str(delta),
            Some("thinking_start") => thinking.push(String::new()),
            Some("thinking_delta") => match thinking.last_mut() {
                Some(block) => block.push_str(delta),
                None => thinking.push(delta.to_string()),
            },
            _ => return false,
        }
        true
    }

    /// `message_end` carries the authoritative message; it replaces whatever
    /// was reconstructed from deltas. Returns whether the row changed.
    pub(super) fn end_assistant(&mut self, message: &Value) -> Option<usize> {
        let index = self.active_assistant.take()?;
        let Some(Row::Assistant {
            text,
            thinking,
            streaming,
            error,
            ..
        }) = self.rows.get_mut(index)
        else {
            return None;
        };
        let (final_text, final_thinking) = assistant_blocks(message);
        if !final_text.is_empty() || message["content"].is_array() {
            *text = final_text;
        }
        if !final_thinking.is_empty() {
            *thinking = final_thinking;
        }
        *streaming = false;
        *error = stop_error(message);
        Some(index)
    }

    /// Stops the "still writing" state without replacing the text.
    pub(super) fn finish_streaming(&mut self) -> Option<usize> {
        let index = self.active_assistant.take()?;
        let Row::Assistant { streaming, .. } = self.rows.get_mut(index)? else {
            return None;
        };
        *streaming = false;
        Some(index)
    }

    /// Pushes a running tool row and returns its index. `links` are already
    /// collected by the caller, which owns the plugin registry.
    pub(super) fn start_tool(&mut self, record: &Value, links: Vec<LinkSpec>) -> usize {
        let name = record["toolName"].as_str().unwrap_or("tool").to_string();
        let detail = tool_detail(&record["args"]);
        self.rows.push(Row::Tool {
            name,
            detail,
            status: ToolStatus::Running,
            output: String::new(),
            images: Vec::new(),
            expanded: None,
            view: None,
            log: ToolLog {
                started: Some(Instant::now()),
                ..ToolLog::default()
            },
            links,
            details: Value::Null,
            dismissed: false,
        });
        self.rows.len() - 1
    }

    /// Applies `tool_execution_update` or `tool_execution_end` to the row pi's
    /// `toolCallId` points at. `log_viewer` is the row the log viewer shows,
    /// if any. Returns `None` when the row is gone or is not a tool.
    pub(super) fn apply_tool_result(
        &mut self,
        index: usize,
        record: &Value,
        finished: bool,
        rules: &[SessionLinkRule],
        log_viewer: Option<usize>,
    ) -> Option<ToolResultOutcome> {
        let result = if finished {
            &record["result"]
        } else {
            &record["partialResult"]
        };
        let Some(Row::Tool {
            name,
            status,
            output,
            images,
            log,
            links,
            details,
            ..
        }) = self.rows.get_mut(index)
        else {
            return None;
        };
        for link in session_links::collect(rules, name, &record["args"], &result["details"]) {
            if !links.contains(&link) {
                links.push(link);
            }
        }
        // Partial results carry the runs of a subagent card too.
        if !result["details"].is_null() {
            *details = result["details"].clone();
        }
        let text = content_text(result);
        // Live output shows its newest lines; a finished bash too, since the
        // end (errors, exit code) matters most.
        *output = if !finished || is_shell(name) {
            tail_lines(&text)
        } else {
            preview_lines(&text)
        };
        log.text = Arc::from(text);
        if let Some(file) = result["details"]["fullOutputPath"].as_str() {
            log.file = Some(PathBuf::from(file));
        }
        if finished {
            log.duration_ms = record["durationMs"].as_u64().or_else(|| {
                log.started
                    .map(|started| started.elapsed().as_millis() as u64)
            });
        }
        // Partial results may carry images too (a live preview, frames).
        let pictures = Picture::from_content(&result["content"]);
        if finished || !pictures.is_empty() {
            *images = pictures;
        }
        if finished {
            *status = if record["isError"].as_bool() == Some(true) {
                ToolStatus::Failed
            } else {
                ToolStatus::Done
            };
        }
        Some(ToolResultOutcome {
            log_finished: finished && log_viewer == Some(index),
        })
    }

    /// Pushes a running compaction row and returns its index.
    pub(super) fn start_compaction(&mut self) -> usize {
        self.rows.push(Row::Summary {
            kind: SummaryKind::Compaction,
            state: SummaryState::Running,
            summary: String::new(),
            tokens_before: None,
            tokens_after: None,
            expanded: false,
        });
        self.rows.len() - 1
    }

    pub(super) fn running_summary(&self) -> Option<usize> {
        self.rows.iter().rposition(|row| {
            matches!(
                row,
                Row::Summary {
                    state: SummaryState::Running,
                    ..
                }
            )
        })
    }

    /// Completes the running compaction row from a `compaction_end` result or
    /// the `compact` response, whichever comes first.
    pub(super) fn finish_summary(
        &mut self,
        new_state: SummaryState,
        result: &Value,
    ) -> Option<usize> {
        let index = self.running_summary()?;
        if let Some(Row::Summary {
            state,
            summary,
            tokens_before,
            tokens_after,
            ..
        }) = self.rows.get_mut(index)
        {
            *state = new_state;
            *summary = result["summary"].as_str().unwrap_or_default().to_string();
            *tokens_before = result["tokensBefore"].as_u64();
            *tokens_after = result["estimatedTokensAfter"].as_u64();
        }
        Some(index)
    }

    /// Appends a notice; blank text is not worth a row.
    pub(super) fn notice(&mut self, tone: Tone, text: String) {
        if !text.trim().is_empty() {
            self.rows.push(Row::Notice { tone, text });
        }
    }

    /// Applies one pi record that only changes the transcript. `response` and
    /// `extension_ui_request` stay with `ChatView`: they drive the composer,
    /// dialogs and session state, not rows. Effects are returned in the order
    /// the UI must apply them.
    pub(super) fn apply_event(
        &mut self,
        event: &AgentEvent,
        rules: &[SessionLinkRule],
        log_viewer: Option<usize>,
        changed: &mut Vec<usize>,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        match event {
            AgentEvent::TurnStarted(_) => {
                self.running = true;
                self.runs += 1;
                self.pending_prompt = false;
            }
            AgentEvent::TurnEnded(record) => {
                self.running = false;
                self.pending_prompt = false;
                if let Some(index) = self.finish_streaming() {
                    changed.push(index);
                }
                effects.push(Effect::DialogClosed);
                effects.push(Effect::RequestStats);
                if record["aborted"].as_bool() == Some(true) {
                    effects.push(Effect::Notice(Tone::Warning, "Run stopped.".into()));
                }
            }
            AgentEvent::AssistantStarted(record) => {
                if let Some(index) = self.finish_streaming() {
                    changed.push(index);
                }
                self.start_assistant(&record["message"]);
            }
            AgentEvent::AssistantUpdate(record) => {
                if self.update_assistant(&record["assistantMessageEvent"])
                    && let Some(index) = self.active_assistant
                {
                    changed.push(index);
                }
            }
            AgentEvent::AssistantEnded(record) => {
                if let Some(index) = self.end_assistant(&record["message"]) {
                    changed.push(index);
                }
            }
            AgentEvent::ToolStarted(record) => {
                let tool = record["toolName"].as_str().unwrap_or_default();
                let links = session_links::collect(rules, tool, &record["args"], &Value::Null);
                let index = self.start_tool(record, links);
                if let Some(call_id) = record["toolCallId"].as_str() {
                    self.tool_rows.insert(call_id.to_string(), index);
                    effects.push(Effect::OpenPluginView {
                        tool: tool.to_string(),
                        args: record["args"].clone(),
                        call_id: call_id.to_string(),
                    });
                    effects.push(Effect::PluginToolStarted {
                        tool: tool.to_string(),
                        call_id: call_id.to_string(),
                        args: record["args"].clone(),
                    });
                }
            }
            AgentEvent::ToolUpdated(record) | AgentEvent::ToolEnded(record) => {
                let finished = matches!(event, AgentEvent::ToolEnded(_));
                let index = record["toolCallId"]
                    .as_str()
                    .and_then(|call_id| self.tool_rows.get(call_id).copied());
                if let Some(index) = index
                    && let Some(outcome) =
                        self.apply_tool_result(index, record, finished, rules, log_viewer)
                {
                    changed.push(index);
                    if outcome.log_finished {
                        effects.push(Effect::LogFinished(index));
                    }
                }
                if finished && let Some(call_id) = record["toolCallId"].as_str() {
                    effects.push(Effect::CloseCallPrompts(call_id.to_string()));
                }
            }
            AgentEvent::RetryStarted(record) => effects.push(Effect::Notice(
                Tone::Warning,
                format!(
                    "Retry {}/{}: {}",
                    record["attempt"],
                    record["maxAttempts"],
                    record["errorMessage"].as_str().unwrap_or("provider error")
                ),
            )),
            AgentEvent::RetryEnded(record) if record["success"].as_bool() == Some(false) => {
                effects.push(Effect::Notice(
                    Tone::Error,
                    record["finalError"]
                        .as_str()
                        .unwrap_or("Retries did not help")
                        .to_string(),
                ));
            }
            AgentEvent::CompactionStarted(_) => {
                self.compacting = true;
                if self.running_summary().is_none() {
                    self.start_compaction();
                }
            }
            AgentEvent::CompactionEnded(record) => {
                self.compacting = false;
                let state = if record["result"].is_object() {
                    SummaryState::Done
                } else if record["aborted"].as_bool() == Some(true) {
                    SummaryState::Aborted
                } else {
                    SummaryState::Failed(
                        record["errorMessage"]
                            .as_str()
                            .unwrap_or("Compaction failed")
                            .to_string(),
                    )
                };
                if let Some(index) = self.finish_summary(state, &record["result"]) {
                    changed.push(index);
                }
                effects.push(Effect::RequestStats);
            }
            AgentEvent::ExtensionError(record) => effects.push(Effect::Notice(
                Tone::Error,
                format!(
                    "Extension error in {}: {}",
                    record["extensionPath"].as_str().unwrap_or("?"),
                    record["error"].as_str().unwrap_or("?")
                ),
            )),
            _ => {}
        }
        effects
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;

    fn assistant() -> Transcript {
        let mut transcript = Transcript::default();
        transcript.start_assistant(&json!({ "timestamp": 1_700_000_000_000i64 }));
        transcript
    }

    fn tool(transcript: &mut Transcript, name: &str, args: Value) -> usize {
        transcript.start_tool(
            &json!({ "toolCallId": "call-1", "toolName": name, "args": args }),
            Vec::new(),
        )
    }

    fn fifteen_lines() -> String {
        (1..=15).map(|line| format!("line {line}\n")).collect()
    }

    #[test]
    fn text_and_thinking_deltas_build_the_row() {
        let mut transcript = assistant();
        assert!(transcript.update_assistant(&json!({ "type": "thinking_start" })));
        assert!(transcript.update_assistant(&json!({ "type": "thinking_delta", "delta": "plan" })));
        assert!(transcript.update_assistant(&json!({ "type": "text_delta", "delta": "Hel" })));
        assert!(transcript.update_assistant(&json!({ "type": "text_delta", "delta": "lo" })));
        assert!(!transcript.update_assistant(&json!({ "type": "toolcall_delta", "delta": "no" })));
        let Row::Assistant {
            text,
            thinking,
            streaming,
            ..
        } = &transcript.rows[0]
        else {
            panic!("expected an assistant row")
        };
        assert_eq!(text, "Hello");
        assert_eq!(thinking, &["plan".to_string()]);
        assert!(*streaming);
    }

    #[test]
    fn message_end_replaces_deltas_and_reports_the_stop_reason() {
        let mut transcript = assistant();
        transcript.update_assistant(&json!({ "type": "text_delta", "delta": "par" }));
        assert!(
            transcript
                .end_assistant(&json!({
                    "stopReason": "stop",
                    "content": [
                        { "type": "thinking", "thinking": "checked" },
                        { "type": "text", "text": "final" }
                    ]
                }))
                .is_some()
        );
        let Row::Assistant {
            text,
            thinking,
            streaming,
            error,
            ..
        } = &transcript.rows[0]
        else {
            panic!("expected an assistant row")
        };
        assert_eq!(text, "final");
        assert_eq!(thinking, &["checked".to_string()]);
        assert!(!*streaming);
        assert_eq!(error, &None);

        let mut transcript = assistant();
        transcript.end_assistant(&json!({
            "stopReason": "error",
            "errorMessage": "provider exploded",
            "content": [{ "type": "text", "text": "half" }]
        }));
        let Row::Assistant { error, .. } = &transcript.rows[0] else {
            panic!("expected an assistant row")
        };
        assert_eq!(error.as_deref(), Some("provider exploded"));

        let mut transcript = assistant();
        transcript.end_assistant(&json!({ "stopReason": "aborted" }));
        let Row::Assistant {
            error, streaming, ..
        } = &transcript.rows[0]
        else {
            panic!("expected an assistant row")
        };
        assert_eq!(error.as_deref(), Some("Response interrupted."));
        // A message without content blocks keeps the text from the deltas.
        assert!(!*streaming);
    }

    #[test]
    fn finishing_streaming_keeps_the_text() {
        let mut transcript = assistant();
        transcript.update_assistant(&json!({ "type": "text_delta", "delta": "kept" }));
        assert_eq!(transcript.finish_streaming(), Some(0));
        let Row::Assistant {
            text, streaming, ..
        } = &transcript.rows[0]
        else {
            panic!("expected an assistant row")
        };
        assert_eq!(text, "kept");
        assert!(!*streaming);
        assert_eq!(transcript.finish_streaming(), None);
    }

    #[test]
    fn running_output_shows_its_newest_lines() {
        let mut transcript = Transcript::default();
        let index = tool(&mut transcript, "bash", json!({ "command": "cargo test" }));
        let record = json!({
            "type": "tool_execution_update",
            "toolCallId": "call-1",
            "args": { "command": "cargo test" },
            "partialResult": {
                "content": [{ "type": "text", "text": fifteen_lines() }]
            }
        });
        let outcome = transcript
            .apply_tool_result(index, &record, false, &[], None)
            .unwrap();
        assert!(!outcome.log_finished);
        let Row::Tool {
            output,
            status,
            log,
            ..
        } = &transcript.rows[index]
        else {
            panic!("expected a tool row")
        };
        assert!(matches!(status, ToolStatus::Running));
        assert!(output.starts_with("… 3 earlier lines"), "{output}");
        assert!(output.ends_with("line 15"));
        assert_eq!(log.text.as_ref(), fifteen_lines());
    }

    #[test]
    fn finished_shell_keeps_the_end_and_other_tools_the_start() {
        let record = json!({
            "type": "tool_execution_end",
            "toolCallId": "call-1",
            "args": { "command": "cargo test" },
            "result": { "content": [{ "type": "text", "text": fifteen_lines() }] },
            "isError": false,
            "durationMs": 5
        });

        let mut transcript = Transcript::default();
        let index = tool(&mut transcript, "bash", json!({ "command": "cargo test" }));
        let outcome = transcript
            .apply_tool_result(index, &record, true, &[], Some(index))
            .unwrap();
        assert!(outcome.log_finished);
        let Row::Tool {
            output,
            status,
            log,
            ..
        } = &transcript.rows[index]
        else {
            panic!("expected a tool row")
        };
        assert!(matches!(status, ToolStatus::Done));
        assert!(output.starts_with("… 3 earlier lines"), "{output}");
        assert!(output.ends_with("line 15"));
        assert_eq!(log.duration_ms, Some(5));

        let mut transcript = Transcript::default();
        let index = tool(&mut transcript, "read", json!({ "path": "src/main.rs" }));
        transcript
            .apply_tool_result(index, &record, true, &[], None)
            .unwrap();
        let Row::Tool { output, .. } = &transcript.rows[index] else {
            panic!("expected a tool row")
        };
        assert!(output.starts_with("line 1"), "{output}");
        assert!(output.ends_with("… 3 more lines"), "{output}");
    }

    #[test]
    fn a_finished_call_reports_done_or_failed() {
        let end = |is_error: bool| {
            json!({
                "type": "tool_execution_end",
                "toolCallId": "call-1",
                "args": { "command": "cargo test" },
                "result": { "content": [{ "type": "text", "text": "done" }] },
                "isError": is_error
            })
        };
        let mut transcript = Transcript::default();
        let index = tool(&mut transcript, "bash", json!({ "command": "cargo test" }));
        transcript
            .apply_tool_result(index, &end(false), true, &[], None)
            .unwrap();
        assert!(matches!(
            &transcript.rows[index],
            Row::Tool {
                status: ToolStatus::Done,
                ..
            }
        ));

        let mut transcript = Transcript::default();
        let index = tool(&mut transcript, "bash", json!({ "command": "cargo test" }));
        transcript
            .apply_tool_result(index, &end(true), true, &[], None)
            .unwrap();
        assert!(matches!(
            &transcript.rows[index],
            Row::Tool {
                status: ToolStatus::Failed,
                ..
            }
        ));
    }

    #[test]
    fn logs_and_images_reach_the_row() {
        // 1×1 PNG.
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let mut transcript = Transcript::default();
        let index = tool(&mut transcript, "read", json!({ "path": "shot.png" }));
        let record = json!({
            "type": "tool_execution_end",
            "toolCallId": "call-1",
            "args": { "path": "shot.png" },
            "result": {
                "content": [
                    { "type": "text", "text": "look" },
                    { "type": "image", "data": png, "mimeType": "image/png" }
                ],
                "details": { "fullOutputPath": "/tmp/full.log" }
            },
            "isError": false
        });
        transcript
            .apply_tool_result(index, &record, true, &[], None)
            .unwrap();
        let Row::Tool { log, images, .. } = &transcript.rows[index] else {
            panic!("expected a tool row")
        };
        assert_eq!(log.text.as_ref(), "look");
        assert_eq!(
            log.file.as_deref(),
            Some(std::path::Path::new("/tmp/full.log"))
        );
        assert_eq!(images.len(), 1);
    }

    #[test]
    fn links_from_the_result_are_kept_once() {
        let mut transcript = Transcript::default();
        let index = tool(&mut transcript, "bash", json!({ "command": "pi" }));
        let record = json!({
            "type": "tool_execution_update",
            "toolCallId": "call-1",
            "args": { "command": "pi" },
            "partialResult": {
                "content": [],
                "details": { "piGpui": { "sessionLinks": [
                    "/tmp/a.jsonl",
                    "/tmp/a.jsonl",
                    { "file": "/tmp/b.jsonl", "label": "Other" }
                ] } }
            }
        });
        transcript
            .apply_tool_result(index, &record, false, &[], None)
            .unwrap();
        // A later update repeats the same links; they are not added twice.
        transcript
            .apply_tool_result(index, &record, false, &[], None)
            .unwrap();
        let Row::Tool { links, .. } = &transcript.rows[index] else {
            panic!("expected a tool row")
        };
        let files: Vec<_> = links.iter().map(|link| link.file.as_path()).collect();
        assert_eq!(
            files,
            [Path::new("/tmp/a.jsonl"), Path::new("/tmp/b.jsonl")]
        );
        assert_eq!(links[1].label.as_deref(), Some("Other"));
    }

    #[test]
    fn a_compaction_row_finishes_once() {
        let mut transcript = Transcript::default();
        assert_eq!(transcript.start_compaction(), 0);
        assert_eq!(transcript.running_summary(), Some(0));
        let result = json!({
            "summary": "short",
            "tokensBefore": 1_000,
            "estimatedTokensAfter": 100
        });
        assert_eq!(
            transcript.finish_summary(SummaryState::Done, &result),
            Some(0)
        );
        let Row::Summary {
            state,
            summary,
            tokens_before,
            tokens_after,
            ..
        } = &transcript.rows[0]
        else {
            panic!("expected a summary row")
        };
        assert!(matches!(state, SummaryState::Done));
        assert_eq!(summary, "short");
        assert_eq!(*tokens_before, Some(1_000));
        assert_eq!(*tokens_after, Some(100));
        assert_eq!(transcript.running_summary(), None);
        // A second answer to the same compaction changes nothing.
        assert_eq!(
            transcript.finish_summary(SummaryState::Aborted, &Value::Null),
            None
        );
    }

    #[test]
    fn blank_notices_are_dropped() {
        let mut transcript = Transcript::default();
        transcript.notice(Tone::Info, "  \n ".to_string());
        assert!(transcript.rows.is_empty());
        transcript.notice(Tone::Error, "boom".to_string());
        let Row::Notice { tone, text } = &transcript.rows[0] else {
            panic!("expected a notice row")
        };
        assert!(matches!(tone, Tone::Error));
        assert_eq!(text, "boom");
    }

    /// The reducer alone drives a turn: no window, no plugin registry.
    #[test]
    fn records_build_a_turn_and_return_effects() {
        let mut transcript = Transcript::default();
        let mut changed = Vec::new();
        let rules = [];
        let apply = |transcript: &mut Transcript, record: Value, changed: &mut Vec<usize>| {
            transcript.apply_event(
                &crate::agent::pi::event_from_record(record),
                &rules,
                None,
                changed,
            )
        };

        assert!(
            apply(
                &mut transcript,
                json!({ "type": "agent_start" }),
                &mut changed
            )
            .is_empty()
        );
        assert!(transcript.running);
        assert_eq!(transcript.runs, 1);

        apply(
            &mut transcript,
            json!({ "type": "message_start", "message": { "role": "assistant", "timestamp": 1 } }),
            &mut changed,
        );
        apply(
            &mut transcript,
            json!({
                "type": "message_update",
                "assistantMessageEvent": { "type": "text_delta", "delta": "Hi" }
            }),
            &mut changed,
        );
        assert_eq!(changed.last(), Some(&0));
        apply(
            &mut transcript,
            json!({
                "type": "message_end",
                "message": { "role": "assistant", "stopReason": "stop",
                             "content": [{ "type": "text", "text": "Hi" }] }
            }),
            &mut changed,
        );
        assert!(matches!(
            &transcript.rows[0],
            Row::Assistant { text, streaming: false, .. } if text == "Hi"
        ));

        let effects = apply(
            &mut transcript,
            json!({ "type": "agent_settled", "aborted": true }),
            &mut changed,
        );
        assert!(!transcript.running);
        assert!(matches!(effects[0], Effect::DialogClosed));
        assert!(matches!(effects[1], Effect::RequestStats));
        assert!(matches!(effects[2], Effect::Notice(Tone::Warning, _)));
    }

    #[test]
    fn tool_and_compaction_records_ask_the_window_for_what_they_need() {
        let mut transcript = Transcript::default();
        let mut changed = Vec::new();
        let rules = [];
        let effects = transcript.apply_event(
            &crate::agent::pi::event_from_record(json!({
                "type": "tool_execution_start",
                "toolCallId": "call-1",
                "toolName": "bash",
                "args": { "command": "ls" }
            })),
            &rules,
            None,
            &mut changed,
        );
        assert_eq!(transcript.tool_rows.get("call-1"), Some(&0));
        assert!(matches!(effects[0], Effect::OpenPluginView { .. }));
        assert!(matches!(effects[1], Effect::PluginToolStarted { .. }));

        let effects = transcript.apply_event(
            &crate::agent::pi::event_from_record(json!({
                "type": "tool_execution_end",
                "toolCallId": "call-1",
                "args": { "command": "ls" },
                "result": { "content": [{ "type": "text", "text": "src" }] },
                "isError": false
            })),
            &rules,
            Some(0),
            &mut changed,
        );
        assert!(matches!(effects[0], Effect::LogFinished(0)));
        assert!(matches!(&effects[1], Effect::CloseCallPrompts(id) if id == "call-1"));

        let effects = transcript.apply_event(
            &crate::agent::pi::event_from_record(json!({ "type": "compaction_start" })),
            &rules,
            None,
            &mut changed,
        );
        assert!(effects.is_empty());
        assert!(transcript.compacting);
        assert_eq!(transcript.running_summary(), Some(1));
        let effects = transcript.apply_event(
            &crate::agent::pi::event_from_record(
                json!({ "type": "compaction_end", "result": { "summary": "s" } }),
            ),
            &rules,
            None,
            &mut changed,
        );
        assert!(matches!(effects[0], Effect::RequestStats));
        assert!(!transcript.compacting);
        assert_eq!(transcript.running_summary(), None);
    }
}
