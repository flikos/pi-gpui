//! The scripted ACP agent the tests drive: one reusable fixture instead of a
//! shell script per scenario.
//!
//! The agent itself is `tests/fake_acp.py`, a stdlib-only JSON-RPC loop. The
//! tests start it through the real [`Transport`](super::transport::Transport)
//! and [`backend::spawn`], so the spawn, framing, timeout, permission and
//! reaping paths are the product paths. It logs every inbound message and its
//! pid, which lets a test assert that a permission was answered exactly once
//! and that no child survived the chat.
//!
//! This crate is a binary: `tests/*.rs` cannot import `crate::agent::acp`, so
//! the fixture is an in-crate `#[cfg(test)]` module rather than an integration
//! test. The script stays out of `src/` because it is not part of the app.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::channel::mpsc;
use serde_json::Value;

use super::client::ConnectionProfile;
use crate::agent::AgentEvent;

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

/// Drains the event queue until `done` matches, like the chat does.
pub(crate) fn collect_until(
    receiver: &mut mpsc::Receiver<AgentEvent>,
    timeout: Duration,
    done: impl Fn(&AgentEvent) -> bool,
) -> Vec<AgentEvent> {
    let deadline = Instant::now() + timeout;
    let mut events = Vec::new();
    while Instant::now() < deadline {
        while let Ok(event) = receiver.try_recv() {
            let finished = done(&event);
            events.push(event);
            if finished {
                return events;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the agent did not deliver the expected event in time");
}

/// A temporary directory, its request log, and the profile that starts the
/// scripted agent in it.
pub(crate) struct FakeAgent {
    directory: PathBuf,
    log: PathBuf,
    profile: ConnectionProfile,
}

impl FakeAgent {
    /// Writes nothing yet: the agent starts when the backend or client spawns
    /// [`profile`](Self::profile). `scenario` names one of the script's
    /// scenarios (`tests/fake_acp.py --list`).
    pub(crate) fn new(scenario: &str) -> Self {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_acp.py");
        assert!(
            script.is_file(),
            "the scripted ACP agent is missing: {}",
            script.display()
        );
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default();
        let directory = std::env::temp_dir().join(format!(
            "pi-gpui-fake-acp-{}-{stamp}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).expect("the fixture directory is writable");
        let log = directory.join("requests.jsonl");
        let profile = ConnectionProfile {
            command: "python3".to_string(),
            args: vec![
                "-u".to_string(),
                script.to_string_lossy().into_owned(),
                "--scenario".to_string(),
                scenario.to_string(),
                "--log".to_string(),
                log.to_string_lossy().into_owned(),
            ],
            env: Vec::new(),
            cwd: Some(directory.clone()),
        };
        Self {
            directory,
            log,
            profile,
        }
    }

    pub(crate) fn profile(&self) -> &ConnectionProfile {
        &self.profile
    }

    /// The working directory the agent is started in.
    pub(crate) fn workspace(&self) -> &Path {
        &self.directory
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Every message the client sent, in order. A line the agent wrote itself
    /// (its start marker) is not a client message.
    pub(crate) fn inbound(&self) -> Vec<Value> {
        self.log_text()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|entry| entry.get("in").cloned())
            .collect()
    }

    /// Requests the client sent for `method`, in order.
    pub(crate) fn requests(&self, method: &str) -> Vec<Value> {
        self.inbound()
            .into_iter()
            .filter(|message| message["method"].as_str() == Some(method))
            .collect()
    }

    /// Notifications (no id) the client sent for `method`, in order.
    pub(crate) fn notifications(&self, method: &str) -> Vec<Value> {
        self.requests(method)
            .into_iter()
            .filter(|message| message.get("id").is_none())
            .collect()
    }

    /// Answers the client sent for the agent's own request `id`.
    pub(crate) fn replies_to(&self, id: i64) -> Vec<Value> {
        self.inbound()
            .into_iter()
            .filter(|message| message.get("method").is_none() && message["id"].as_i64() == Some(id))
            .collect()
    }

    /// The child's pid, once it has logged its start marker.
    pub(crate) fn pid(&self) -> Option<u32> {
        self.log_text().lines().find_map(|line| {
            let entry: Value = serde_json::from_str(line).ok()?;
            (entry["fake"].as_str() == Some("start"))
                .then(|| entry["pid"].as_u64())
                .flatten()
                .and_then(|pid| u32::try_from(pid).ok())
        })
    }

    /// Waits until the child is gone. Panics when it never started or is still
    /// running at the deadline: a test that closes a chat must not leak one.
    pub(crate) fn wait_for_exit(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut pid = None;
        while Instant::now() < deadline {
            pid = pid.or_else(|| self.pid());
            if let Some(pid) = pid
                && !process_alive(pid)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the scripted agent (pid {pid:?}) was still running");
    }
}

impl Drop for FakeAgent {
    fn drop(&mut self) {
        // A failed assertion can skip `wait_for_exit`; never leave the child.
        if let Some(pid) = self.pid()
            && process_alive(pid)
        {
            let _ = std::process::Command::new("kill")
                .arg(pid.to_string())
                .stderr(std::process::Stdio::null())
                .status();
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn process_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use serde_json::json;

    use super::*;
    use crate::agent::acp::{backend, client, sessions};
    use crate::agent::{AgentBackend, AgentEvent};

    const WAIT: Duration = Duration::from_secs(6);

    fn open(
        scenario: &str,
        session: Option<&str>,
    ) -> (FakeAgent, Box<dyn AgentBackend>, mpsc::Receiver<AgentEvent>) {
        let fixture = FakeAgent::new(scenario);
        let (backend, events) = backend::spawn(
            fixture.profile(),
            fixture.workspace(),
            "fake".to_string(),
            session.map(str::to_string),
        )
        .expect("the scripted agent starts");
        (fixture, backend, events)
    }

    fn opened(events: &mut mpsc::Receiver<AgentEvent>) {
        collect_until(events, WAIT, |event| {
            matches!(event, AgentEvent::SessionOpened(_))
        });
    }

    /// Closes the chat and proves the child is reaped.
    fn close(fixture: &FakeAgent, backend: Box<dyn AgentBackend>) {
        drop(backend);
        fixture.wait_for_exit(WAIT);
    }

    fn text_of(record: &Value) -> String {
        record["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect()
    }

    fn assistant_endings(events: &[AgentEvent]) -> Vec<&Value> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::AssistantEnded(record) => Some(record),
                _ => None,
            })
            .collect()
    }

    fn assert_no_failure(events: &[AgentEvent]) {
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AgentEvent::Failed(_))),
            "no failed startup or session"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AgentEvent::Exited { .. })),
            "the agent is still alive"
        );
    }

    #[test]
    fn initialize_success_reports_the_agents_capabilities() {
        let fixture = FakeAgent::new("initialize");
        let report = client::test_connection(
            fixture.profile(),
            client::TEST_TIMEOUT,
            &AtomicBool::new(false),
        );
        let result = report.result.as_ref().expect("the agent initializes");
        let info = result.agent_info.as_ref().expect("agentInfo is reported");
        assert_eq!(info.name, "fake-acp");
        assert_eq!(info.version, "0.1");
        assert_eq!(result.protocol_version, 1);
        assert!(result.load_session);
        assert!(result.prompt_capabilities.image);
        assert!(result.session_capabilities.list);
        assert!(result.session_capabilities.close);
        assert!(result.auth_methods.is_empty());

        fixture.wait_for_exit(WAIT);
        let initialize = fixture.requests("initialize");
        assert_eq!(initialize.len(), 1, "one handshake, no duplicate");
        assert_eq!(initialize[0]["params"]["protocolVersion"], 1);
        assert_eq!(
            initialize[0]["params"]["clientCapabilities"]["terminal"],
            false
        );
    }

    #[test]
    fn an_initialize_error_is_reported_verbatim() {
        let fixture = FakeAgent::new("initialize-error");
        let report = client::test_connection(
            fixture.profile(),
            client::TEST_TIMEOUT,
            &AtomicBool::new(false),
        );
        let error = match report.result {
            Err(client::TestError::Initialize(error)) => error.to_string(),
            Err(other) => panic!("expected a JSON-RPC error, got {other}"),
            Ok(_) => panic!("the scripted initialize error must fail"),
        };
        assert!(error.contains("fake initialize failed"), "{error}");
        assert!(error.contains("-32000"), "{error}");
        fixture.wait_for_exit(WAIT);
    }

    #[test]
    fn an_unknown_server_request_is_answered_method_not_found_once() {
        let fixture = FakeAgent::new("unknown-method");
        let report = client::test_connection(
            fixture.profile(),
            client::TEST_TIMEOUT,
            &AtomicBool::new(false),
        );
        assert!(report.result.is_ok(), "a vendor request is not fatal");
        let replies = fixture.replies_to(900);
        assert_eq!(replies.len(), 1, "answered exactly once");
        assert_eq!(replies[0]["error"]["code"], -32601);
        assert!(
            replies[0]["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("vendor/ping"))
        );
        fixture.wait_for_exit(WAIT);
    }

    #[test]
    fn a_malformed_line_does_not_break_the_session() {
        let (fixture, backend, mut events) = open("malformed", None);
        opened(&mut events);
        backend
            .send(json!({ "type": "prompt", "message": "hello" }))
            .unwrap();
        let turn = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert_no_failure(&turn);
        assert!(
            assistant_endings(&turn)
                .iter()
                .any(|record| text_of(record) == "still here")
        );
        close(&fixture, backend);
    }

    #[test]
    fn a_prompt_streams_thought_text_and_tool_progress() {
        let (fixture, backend, mut events) = open("prompt", None);
        opened(&mut events);
        let new = fixture.requests("session/new");
        assert_eq!(new.len(), 1);
        assert_eq!(new[0]["params"]["mcpServers"], json!([]));
        assert_eq!(
            new[0]["params"]["cwd"],
            fixture.workspace().to_string_lossy().as_ref()
        );
        backend
            .send(json!({ "type": "prompt", "message": "hello" }))
            .unwrap();
        let turn = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert_no_failure(&turn);
        let turn_start = turn
            .iter()
            .position(|event| matches!(event, AgentEvent::TurnStarted(_)))
            .expect("the prompt starts a turn");

        let thought = turn.iter().position(|event| {
            matches!(
                event,
                AgentEvent::AssistantUpdate(record)
                    if record["assistantMessageEvent"]["type"] == "thinking_delta"
                        && record["assistantMessageEvent"]["delta"] == "thinking about it"
            )
        });
        let first_text = turn.iter().position(|event| {
            matches!(
                event,
                AgentEvent::AssistantUpdate(record)
                    if record["assistantMessageEvent"]["type"] == "text_delta"
                        && record["assistantMessageEvent"]["delta"] == "Hel"
            )
        });
        let tool_start = turn.iter().position(|event| {
            matches!(
                event,
                AgentEvent::ToolStarted(record)
                    if record["toolCallId"] == "t1"
                        && record["toolName"] == "shell · echo hi"
                        && record["args"]["command"] == "echo hi"
            )
        });
        let tool_update = turn.iter().position(|event| {
            matches!(
                event,
                AgentEvent::ToolUpdated(record)
                    if record["toolCallId"] == "t1"
                        && record["partialResult"]["content"][0]["text"] == "hi"
            )
        });
        let tool_end = turn.iter().position(|event| {
            matches!(
                event,
                AgentEvent::ToolEnded(record)
                    if record["toolCallId"] == "t1"
                        && record["isError"] == false
                        && record["result"]["content"][0]["text"] == "hi\n"
            )
        });
        let (thought, first_text, tool_start, tool_update, tool_end) = (
            thought.expect("a thought chunk is a thinking delta"),
            first_text.expect("the first text chunk starts the answer"),
            tool_start.expect("the tool call starts"),
            tool_update.expect("live tool output is an update"),
            tool_end.expect("the completed tool ends"),
        );
        assert!(thought < first_text);
        assert!(turn_start < thought);
        assert!(first_text < tool_start);
        assert!(tool_start < tool_update);
        assert!(tool_update < tool_end);

        let endings = assistant_endings(&turn);
        assert_eq!(endings.len(), 2, "one message around the tool, one after");
        assert_eq!(endings[0]["message"]["stopReason"], "toolUse");
        assert_eq!(text_of(endings[0]), "Hello");
        assert_eq!(endings[1]["message"]["stopReason"], "stop");
        assert_eq!(text_of(endings[1]), "done");
        assert!(matches!(
            turn.last(),
            Some(AgentEvent::TurnEnded(record)) if record["aborted"] == false
        ));
        close(&fixture, backend);
    }

    #[test]
    fn allowing_a_tool_answers_the_permission_exactly_once() {
        let (fixture, backend, mut events) = open("permission", None);
        opened(&mut events);
        backend
            .send(json!({ "type": "prompt", "message": "run it" }))
            .unwrap();
        let first = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::PermissionRequest(_))
        });
        let request = first
            .iter()
            .find_map(|event| match event {
                AgentEvent::PermissionRequest(request) => Some(request.clone()),
                _ => None,
            })
            .expect("the agent asks before the tool runs");
        assert_eq!(request.id, 100);
        assert_eq!(request.title, "shell · echo t1");
        assert_eq!(request.kind.as_deref(), Some("execute"));
        assert_eq!(request.tool_call_id.as_deref(), Some("t1"));
        assert_eq!(
            request
                .options
                .iter()
                .map(|option| option.option_id.as_str())
                .collect::<Vec<_>>(),
            ["allow", "reject"]
        );

        backend
            .send(json!({
                "type": "permission_response",
                "requestId": 100,
                "optionId": "allow",
            }))
            .unwrap();
        // A duplicate answer is ignored: the request is already settled.
        backend
            .send(json!({
                "type": "permission_response",
                "requestId": 100,
                "optionId": "reject",
            }))
            .unwrap();
        let turn = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert_no_failure(&turn);
        assert_eq!(
            turn.iter()
                .filter(|event| matches!(event, AgentEvent::PermissionClosed(100)))
                .count(),
            1
        );
        assert!(turn.iter().any(|event| matches!(
            event,
            AgentEvent::ToolEnded(record)
                if record["toolCallId"] == "t1" && record["isError"] == false
        )));
        let replies = fixture.replies_to(100);
        assert_eq!(replies.len(), 1, "one answer reaches the agent");
        assert_eq!(replies[0]["result"]["outcome"]["outcome"], "selected");
        assert_eq!(replies[0]["result"]["outcome"]["optionId"], "allow");
        close(&fixture, backend);
    }

    #[test]
    fn rejecting_a_tool_ends_it_as_an_error_once() {
        let (fixture, backend, mut events) = open("permission", None);
        opened(&mut events);
        backend
            .send(json!({ "type": "prompt", "message": "run it" }))
            .unwrap();
        collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::PermissionRequest(_))
        });
        backend
            .send(json!({
                "type": "permission_response",
                "requestId": 100,
                "optionId": "reject",
            }))
            .unwrap();
        let turn = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert_no_failure(&turn);
        assert_eq!(
            turn.iter()
                .filter(|event| matches!(event, AgentEvent::PermissionClosed(100)))
                .count(),
            1
        );
        assert!(turn.iter().any(|event| matches!(
            event,
            AgentEvent::ToolEnded(record)
                if record["toolCallId"] == "t1" && record["isError"] == true
        )));
        assert!(matches!(
            turn.last(),
            Some(AgentEvent::TurnEnded(record)) if record["aborted"] == false
        ));
        let replies = fixture.replies_to(100);
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["result"]["outcome"]["optionId"], "reject");
        close(&fixture, backend);
    }

    #[test]
    fn cancelling_a_turn_answers_an_open_permission_once() {
        let (fixture, backend, mut events) = open("permission", None);
        opened(&mut events);
        backend
            .send(json!({ "type": "prompt", "message": "run it" }))
            .unwrap();
        collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::PermissionRequest(_))
        });
        backend.send(json!({ "type": "abort" })).unwrap();
        let turn = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert_no_failure(&turn);
        assert_eq!(
            turn.iter()
                .filter(|event| matches!(event, AgentEvent::PermissionClosed(100)))
                .count(),
            1
        );
        assert!(matches!(
            turn.last(),
            Some(AgentEvent::TurnEnded(record)) if record["aborted"] == true
        ));
        let replies = fixture.replies_to(100);
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["result"]["outcome"]["outcome"], "cancelled");
        close(&fixture, backend);
    }

    #[test]
    fn queued_permissions_are_each_answered_once() {
        let (fixture, backend, mut events) = open("permission-queued", None);
        opened(&mut events);
        backend
            .send(json!({ "type": "prompt", "message": "run both" }))
            .unwrap();
        collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::PermissionRequest(_))
        });
        let second = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::PermissionRequest(_))
        });
        let ids: Vec<i64> = second
            .iter()
            .filter_map(|event| match event {
                AgentEvent::PermissionRequest(request) => Some(request.id),
                _ => None,
            })
            .collect();
        assert_eq!(ids, [101], "the second request arrived too");
        backend
            .send(json!({
                "type": "permission_response",
                "requestId": 100,
                "optionId": "allow",
            }))
            .unwrap();
        backend
            .send(json!({
                "type": "permission_response",
                "requestId": 101,
                "optionId": "reject",
            }))
            .unwrap();
        let turn = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert_no_failure(&turn);
        let closed: Vec<i64> = turn
            .iter()
            .filter_map(|event| match event {
                AgentEvent::PermissionClosed(id) => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(closed, [100, 101]);
        assert_eq!(fixture.replies_to(100).len(), 1);
        assert_eq!(fixture.replies_to(101).len(), 1);
        assert_eq!(
            fixture.replies_to(100)[0]["result"]["outcome"]["optionId"],
            "allow"
        );
        assert_eq!(
            fixture.replies_to(101)[0]["result"]["outcome"]["optionId"],
            "reject"
        );
        let ended: Vec<(bool, bool)> = turn
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ToolEnded(record) => {
                    Some((record["toolCallId"] == "t1", record["isError"] == true))
                }
                _ => None,
            })
            .collect();
        assert_eq!(ended, [(true, false), (false, true)]);
        close(&fixture, backend);
    }

    #[test]
    fn stop_cancels_a_turn_and_the_chat_can_prompt_again() {
        let (fixture, backend, mut events) = open("cancel-answer", None);
        opened(&mut events);
        backend
            .send(json!({ "type": "prompt", "message": "start" }))
            .unwrap();
        collect_until(&mut events, WAIT, |event| {
            matches!(
                event,
                AgentEvent::AssistantUpdate(record)
                    if record["assistantMessageEvent"]["delta"] == "partial"
            )
        });
        backend.send(json!({ "type": "abort" })).unwrap();
        let turn = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert!(matches!(
            turn.last(),
            Some(AgentEvent::TurnEnded(record)) if record["aborted"] == true
        ));
        assert_eq!(
            fixture.notifications("session/cancel").len(),
            1,
            "Stop sends one cancel"
        );

        backend
            .send(json!({ "type": "prompt", "message": "again" }))
            .unwrap();
        let turn = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert_no_failure(&turn);
        assert!(
            assistant_endings(&turn)
                .iter()
                .any(|record| text_of(record) == "after cancel")
        );
        close(&fixture, backend);
    }

    #[test]
    fn cancel_falls_back_when_the_agent_never_answers() {
        let (fixture, backend, mut events) = open("cancel-no-answer", None);
        opened(&mut events);
        backend
            .send(json!({ "type": "prompt", "message": "start" }))
            .unwrap();
        collect_until(&mut events, WAIT, |event| {
            matches!(
                event,
                AgentEvent::AssistantUpdate(record)
                    if record["assistantMessageEvent"]["delta"] == "partial"
            )
        });
        let started = Instant::now();
        backend.send(json!({ "type": "abort" })).unwrap();
        let turn = collect_until(&mut events, Duration::from_secs(8), |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(2_500),
            "the fallback waited for the agent: {waited:?}"
        );
        assert!(matches!(
            turn.last(),
            Some(AgentEvent::TurnEnded(record)) if record["aborted"] == true
        ));
        assert_no_failure(&turn);
        assert_eq!(fixture.notifications("session/cancel").len(), 1);
        close(&fixture, backend);
    }

    #[test]
    fn a_load_replays_user_assistant_and_tool_history() {
        let (fixture, backend, mut events) = open("load", Some("s1"));
        let replay = collect_until(
            &mut events,
            WAIT,
            |event| matches!(event, AgentEvent::SessionOpened(id) if id == "s1"),
        );
        assert_no_failure(&replay);
        let opened_at = replay.len() - 1;
        let user = replay
            .iter()
            .position(|event| {
                matches!(
                    event,
                    AgentEvent::UserMessage(record)
                        if text_of(record) == "hello"
                )
            })
            .expect("the user message is replayed");
        let assistant = replay
            .iter()
            .position(|event| {
                matches!(
                    event,
                    AgentEvent::AssistantEnded(record)
                        if text_of(record) == "hi there"
                )
            })
            .expect("the assistant answer is replayed");
        let tool_start = replay
            .iter()
            .position(|event| matches!(event, AgentEvent::ToolStarted(_)))
            .expect("the tool call is replayed");
        let tool_end = replay
            .iter()
            .position(|event| {
                matches!(
                    event,
                    AgentEvent::ToolEnded(record)
                        if record["result"]["content"][0]["text"] == "notes"
                )
            })
            .expect("the tool result is replayed");
        assert!(user < opened_at);
        assert!(assistant < opened_at);
        assert!(tool_start < tool_end);
        assert!(tool_end < opened_at);

        let meta = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::SessionMeta(_))
        });
        let label = meta.iter().find_map(|event| match event {
            AgentEvent::SessionMeta(meta) => meta.label(),
            _ => None,
        });
        assert_eq!(label.as_deref(), Some("fake/scripted"));

        backend
            .send(json!({ "type": "prompt", "message": "again" }))
            .unwrap();
        let turn = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert_no_failure(&turn);
        assert!(
            assistant_endings(&turn)
                .iter()
                .any(|record| text_of(record) == "continued")
        );
        let prompts = fixture.requests("session/prompt");
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0]["params"]["sessionId"], "s1");
        close(&fixture, backend);
        assert_eq!(fixture.requests("session/close").len(), 1);
    }

    #[test]
    fn a_failed_load_starts_a_new_session() {
        let (fixture, backend, mut events) = open("load-error", Some("missing"));
        let seen = collect_until(
            &mut events,
            WAIT,
            |event| matches!(event, AgentEvent::SessionOpened(id) if id == "s1"),
        );
        assert!(seen.iter().any(|event| matches!(
            event,
            AgentEvent::Notice(text)
                if text.contains("could not load session missing")
                    && text.contains("unknown session")
        )));
        assert!(
            !seen
                .iter()
                .any(|event| matches!(event, AgentEvent::Failed(_)))
        );
        let loads = fixture.requests("session/load");
        assert_eq!(loads.len(), 1);
        assert_eq!(loads[0]["params"]["sessionId"], "missing");
        close(&fixture, backend);
        assert_eq!(fixture.requests("session/close").len(), 1);
    }

    #[test]
    fn a_session_list_is_read_from_the_agent() {
        let fixture = FakeAgent::new("list");
        let listed = sessions::list_sessions(fixture.profile(), "fake-acp", 10)
            .expect("the scripted agent lists sessions");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].agent, "fake-acp");
        assert_eq!(listed[0].id, "s1");
        assert_eq!(listed[0].title, "Scripted session");
        assert_eq!(listed[0].message_count, Some(3));
        assert_eq!(
            listed[0].meta_label().as_deref(),
            Some("3 messages · fake/scripted")
        );
        fixture.wait_for_exit(WAIT);
    }

    #[test]
    fn a_prompt_error_is_a_notice_and_the_session_survives() {
        let (fixture, backend, mut events) = open("rpc-error", None);
        opened(&mut events);
        backend
            .send(json!({ "type": "prompt", "message": "one" }))
            .unwrap();
        let failed = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert!(failed.iter().any(|event| matches!(
            event,
            AgentEvent::Notice(text)
                if text.contains("prompt failed")
                    && text.contains("model exploded")
                    && text.contains("retryable")
        )));
        assert!(matches!(
            failed.last(),
            Some(AgentEvent::TurnEnded(record)) if record["aborted"] == false
        ));
        assert!(
            !failed
                .iter()
                .any(|event| matches!(event, AgentEvent::Exited { .. }))
        );

        backend
            .send(json!({ "type": "prompt", "message": "two" }))
            .unwrap();
        let recovered = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert!(
            assistant_endings(&recovered)
                .iter()
                .any(|record| text_of(record) == "recovered")
        );
        assert!(
            !recovered
                .iter()
                .any(|event| matches!(event, AgentEvent::Notice(_)))
        );
        close(&fixture, backend);
    }

    #[test]
    fn an_agent_that_exits_mid_turn_reports_the_exit_and_leaks_nothing() {
        let (fixture, backend, mut events) = open("exit-mid-turn", None);
        collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::SessionOpened(_))
        });
        backend
            .send(json!({ "type": "prompt", "message": "die" }))
            .unwrap();
        let seen = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::Exited { .. })
        });
        let (status, stderr_tail) = seen
            .iter()
            .find_map(|event| match event {
                AgentEvent::Exited {
                    status,
                    stderr_tail,
                } => Some((*status, stderr_tail.clone())),
                _ => None,
            })
            .expect("the exit is reported");
        assert_eq!(status.and_then(|status| status.code()), Some(7));
        assert!(stderr_tail.contains("fell over"), "{stderr_tail}");
        assert!(
            assistant_endings(&seen)
                .iter()
                .any(|record| text_of(record) == "dying"),
            "the streaming row is closed before the exit banner"
        );
        assert!(
            backend
                .send(json!({ "type": "prompt", "message": "again" }))
                .is_err(),
            "nothing is left to talk to"
        );
        fixture.wait_for_exit(Duration::from_secs(2));
    }

    /// Unconfigured goose: `session/new` fails with its provider error, and
    /// the chat gets the agent's auth method instead of a bare failure.
    #[test]
    fn a_provider_error_while_opening_asks_for_authentication() {
        let (fixture, backend, mut events) = open("auth-open", None);
        let seen = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::AuthRequired(_))
        });
        let auth = seen
            .iter()
            .find_map(|event| match event {
                AgentEvent::AuthRequired(auth) => Some(auth),
                _ => None,
            })
            .expect("an auth request, not a plain failure");
        assert!(auth.message.contains("provider and model"));
        assert_eq!(
            auth.methods[0].command().as_deref(),
            Some("goose configure")
        );
        assert!(
            !seen
                .iter()
                .any(|event| matches!(event, AgentEvent::Failed(_)))
        );
        close(&fixture, backend);
    }

    /// A prompt that fails for a missing provider surfaces the auth method and
    /// still settles the turn.
    #[test]
    fn a_provider_error_in_a_prompt_asks_for_authentication() {
        let (fixture, backend, mut events) = open("auth-prompt", None);
        opened(&mut events);
        backend
            .send(json!({ "type": "prompt", "message": "hi" }))
            .unwrap();
        let settled = collect_until(&mut events, WAIT, |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert!(settled.iter().any(|event| matches!(
            event,
            AgentEvent::AuthRequired(auth)
                if auth.methods[0].command().as_deref() == Some("goose configure")
        )));
        assert!(matches!(
            settled.last(),
            Some(AgentEvent::TurnEnded(record)) if record["aborted"] == false
        ));
        close(&fixture, backend);
    }
}
