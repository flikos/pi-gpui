//! NDJSON JSON-RPC 2.0 over a child process.
//!
//! One message per line on stdin and stdout; requests carry an id and are
//! matched to responses, notifications carry none. The agent may send requests
//! of its own. Permission requests are handed to the caller; the rest are
//! answered here (with `-32601` while the client exposes no other methods) so
//! they never block the request in flight. Malformed lines are reported, not
//! parsed, and never panic.

use std::collections::HashMap;
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::thread;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::oneshot;
use serde_json::{Value, json};

use crate::jsonl::{JsonlMessage, JsonlProcess};

pub const JSONRPC_VERSION: &str = "2.0";
/// JSON-RPC error code for a method the client does not implement.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// The agent's request for permission to run a tool. It is not answered here:
/// the backend queues it until the user chooses.
pub const PERMISSION_METHOD: &str = "session/request_permission";
/// How long the wait loop sleeps before checking cancellation again.
const WAIT_SLICE: Duration = Duration::from_millis(50);
/// How long the agent gets to exit after its stdin closes before it is killed.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

/// A request the agent answered with a JSON-RPC error. The error object is
/// kept whole, so the settings page can show it verbatim.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub error: Value,
}

impl RpcError {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn code(&self) -> Option<i64> {
        self.error.get("code").and_then(Value::as_i64)
    }
}

/// Something that went wrong while speaking ACP.
#[derive(Debug)]
pub enum AcpError {
    /// stdin no longer accepts messages.
    Write(String),
    /// The agent answered with a JSON-RPC error object.
    Remote { method: String, error: Value },
    /// The agent did not answer in time.
    Timeout {
        method: String,
        timeout: Duration,
        detail: Option<String>,
    },
    /// The agent process ended before it answered.
    Exited {
        status: Option<ExitStatus>,
        stderr_tail: String,
        detail: Option<String>,
    },
    /// The agent's answer was not what the protocol requires.
    Protocol(String),
    /// The test was cancelled because its page closed.
    Cancelled,
}

impl std::fmt::Display for AcpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Write(error) => write!(formatter, "the agent stopped accepting input: {error}"),
            Self::Remote { method, error } => {
                write!(
                    formatter,
                    "the agent answered {method} with an error: {error}"
                )
            }
            Self::Timeout {
                method,
                timeout,
                detail,
            } => {
                write!(
                    formatter,
                    "the agent did not answer {method} within {}",
                    describe(*timeout)
                )?;
                write_detail(formatter, detail)
            }
            Self::Exited {
                status,
                stderr_tail: _,
                detail,
            } => {
                match status {
                    Some(status) => write!(formatter, "the agent exited ({status})")?,
                    None => write!(formatter, "the agent exited")?,
                }
                write!(formatter, " before answering")?;
                write_detail(formatter, detail)
            }
            Self::Protocol(message) => formatter.write_str(message),
            Self::Cancelled => formatter.write_str("the test was cancelled"),
        }
    }
}

impl std::error::Error for AcpError {}

fn describe(timeout: Duration) -> String {
    if timeout.subsec_millis() == 0 {
        format!("{} s", timeout.as_secs())
    } else {
        format!("{} ms", timeout.as_millis())
    }
}

fn write_detail(
    formatter: &mut std::fmt::Formatter<'_>,
    detail: &Option<String>,
) -> std::fmt::Result {
    if let Some(detail) = detail {
        write!(formatter, " ({detail})")
    } else {
        Ok(())
    }
}

/// Everything the agent sent that needs an answer, plus what the client does
/// not handle yet.
#[derive(Debug, Default)]
pub struct Dispatch {
    /// Replies to server-to-client requests, ready to write.
    pub replies: Vec<Value>,
    /// Requests the caller answers later (permissions).
    pub requests: Vec<ServerRequest>,
    /// Notifications from the agent, by method.
    pub notifications: Vec<(String, Value)>,
}

/// A request the agent sent to the client, kept whole so the backend can
/// answer it with the same JSON-RPC id.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerRequest {
    pub id: i64,
    pub method: String,
    pub params: Value,
}

/// What one poll produced: notifications to map and requests to answer.
#[derive(Debug, Default)]
pub struct Incoming {
    pub notifications: Vec<(String, Value)>,
    pub requests: Vec<ServerRequest>,
}

/// The JSON-RPC state: id allocation, pending requests, and the answers to the
/// agent's own requests. Free of I/O, so it can be tested with fixtures.
#[derive(Default)]
pub struct Dispatcher {
    next_id: i64,
    pending: HashMap<i64, oneshot::Sender<Result<Value, RpcError>>>,
    /// Lines that were not valid JSON-RPC, for the error message of a timeout.
    errors: Vec<String>,
}

impl Dispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// The wire message for a request, and the receiver its answer arrives on.
    pub fn begin(
        &mut self,
        method: &str,
        params: Value,
    ) -> (i64, Value, oneshot::Receiver<Result<Value, RpcError>>) {
        let id = self.next_id;
        self.next_id += 1;
        let (sender, receiver) = oneshot::channel();
        self.pending.insert(id, sender);
        (id, request(id, method, params), receiver)
    }

    /// Forgets a request that timed out, was cancelled, or never left: its
    /// entry would only wait for an answer nobody reads.
    pub fn abandon(&mut self, id: i64) {
        self.pending.remove(&id);
    }

    /// Classifies one stdout line and resolves a pending request or prepares a
    /// reply. A malformed line is recorded instead of ending the stream.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn accept_line(&mut self, line: &str) -> Dispatch {
        match serde_json::from_str::<Value>(line) {
            Ok(message) => self.accept(message),
            Err(_) => {
                self.errors
                    .push(format!("a stdout line is not JSON: {}", truncate(line)));
                Dispatch::default()
            }
        }
    }

    /// Classifies one decoded message.
    pub fn accept(&mut self, message: Value) -> Dispatch {
        let mut dispatch = Dispatch::default();
        let id = message.get("id").and_then(Value::as_i64);
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            match id {
                // Permission is the one request the client answers later.
                Some(id) if method == PERMISSION_METHOD => {
                    dispatch.requests.push(ServerRequest {
                        id,
                        method: method.to_string(),
                        params: params_of(&message),
                    });
                }
                // Every other request is answered as not found.
                Some(id) => dispatch.replies.push(error_reply(
                    id,
                    METHOD_NOT_FOUND,
                    format!("method not found: {method}"),
                )),
                None => dispatch
                    .notifications
                    .push((method.to_string(), params_of(&message))),
            }
            return dispatch;
        }
        let Some(id) = id else {
            self.errors
                .push(format!("a message has no method and no id: {message}"));
            return dispatch;
        };
        let Some(pending) = self.pending.remove(&id) else {
            self.errors
                .push(format!("a response arrived for unknown request {id}"));
            return dispatch;
        };
        let result = match message.get("error") {
            Some(error) => Err(RpcError {
                error: error.clone(),
            }),
            None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
        };
        // The receiver may be gone when a request was abandoned; that is fine.
        let _ = pending.send(result);
        dispatch
    }

    /// Diagnostics for a failure: what on the stream did not fit JSON-RPC.
    pub fn errors(&self) -> &[String] {
        &self.errors
    }
}

/// A JSON-RPC request.
pub fn request(id: i64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "method": method,
        "params": params,
    })
}

/// A JSON-RPC notification: no id, no answer.
pub fn notification(method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": JSONRPC_VERSION,
        "method": method,
        "params": params,
    })
}

/// An error answer to the agent's own request.
pub fn error_reply(id: i64, code: i64, message: String) -> Value {
    json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "error": { "code": code, "message": message },
    })
}

/// A result answer to the agent's own request.
pub fn result_reply(id: i64, result: Value) -> Value {
    json!({
        "jsonrpc": JSONRPC_VERSION,
        "id": id,
        "result": result,
    })
}

fn params_of(message: &Value) -> Value {
    message.get("params").cloned().unwrap_or(Value::Null)
}

fn truncate(line: &str) -> String {
    const MAX: usize = 200;
    let line = line.trim();
    if line.chars().count() <= MAX {
        return line.to_string();
    }
    let mut text: String = line.chars().take(MAX).collect();
    text.push('…');
    text
}

/// A running ACP agent process. Blocking, so the caller runs it off the UI
/// thread; [`finish`](Self::finish) reaps the child on every path.
pub struct Transport {
    process: Option<JsonlProcess>,
    inbox: std_mpsc::Receiver<JsonlMessage>,
    dispatcher: Dispatcher,
    /// Requests that arrived while a blocking `request` was waiting; the next
    /// `poll` hands them to the caller instead of answering them here.
    deferred: Vec<ServerRequest>,
    /// Notifications that arrived while a blocking `request` was waiting; the
    /// next `poll` hands them to the caller instead of dropping them.
    deferred_notifications: Vec<(String, Value)>,
}

impl Transport {
    /// Spawns `command` and starts reading its stdout. Messages are handed to
    /// a plain channel, so waiting for one can time out and be cancelled.
    pub fn spawn(command: &mut Command) -> std::io::Result<Self> {
        let (process, events) = JsonlProcess::spawn(command)?;
        let (sender, inbox) = std_mpsc::channel();
        thread::spawn(move || {
            let mut events = events;
            while let Some(message) = futures::executor::block_on(events.next()) {
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            process: Some(process),
            inbox,
            dispatcher: Dispatcher::new(),
            deferred: Vec::new(),
            deferred_notifications: Vec::new(),
        })
    }

    /// Sends a request and waits for its answer. Requests from the agent are
    /// answered while waiting; notifications are dropped until ACP-4 maps them.
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<Value, AcpError> {
        let (id, wire, response) = self.dispatcher.begin(method, params);
        if let Err(error) = self.write(&wire) {
            self.dispatcher.abandon(id);
            return Err(error);
        }
        let result = self.wait(method, response, timeout, cancelled);
        if result.is_err() {
            self.dispatcher.abandon(id);
        }
        result
    }

    /// Sends a request without waiting for its answer. The answer resolves
    /// `response`; [`poll`](Self::poll) delivers it.
    pub fn begin(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<(i64, oneshot::Receiver<Result<Value, RpcError>>), AcpError> {
        let (id, wire, response) = self.dispatcher.begin(method, params);
        if let Err(error) = self.write(&wire) {
            self.dispatcher.abandon(id);
            return Err(error);
        }
        Ok((id, response))
    }

    /// Forgets a request whose answer nobody reads any more.
    pub fn abandon(&mut self, id: i64) {
        self.dispatcher.abandon(id);
    }

    /// Sends a notification, which has no answer.
    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), AcpError> {
        self.write(&notification(method, params))
    }

    /// Answers a request from the agent with a result.
    pub fn respond(&mut self, id: i64, result: Value) -> Result<(), AcpError> {
        self.write(&result_reply(id, result))
    }

    /// Handles at most one incoming message, waiting up to `timeout` for it.
    /// Responses resolve their request; notifications and malformed lines are
    /// returned or recorded. An ended agent is an error on every path.
    pub fn poll(&mut self, timeout: Duration) -> Result<Incoming, AcpError> {
        match self.inbox.recv_timeout(timeout) {
            Ok(JsonlMessage::Record(message)) => {
                let dispatch = self.dispatcher.accept(message);
                for reply in dispatch.replies {
                    self.write(&reply)?;
                }
                let mut requests = std::mem::take(&mut self.deferred);
                requests.extend(dispatch.requests);
                let mut notifications = std::mem::take(&mut self.deferred_notifications);
                notifications.extend(dispatch.notifications);
                Ok(Incoming {
                    notifications,
                    requests,
                })
            }
            Ok(JsonlMessage::Malformed(line)) => {
                self.dispatcher
                    .errors
                    .push(format!("a stdout line is not JSON: {}", truncate(&line)));
                Ok(Incoming::default())
            }
            Ok(JsonlMessage::Exited {
                status,
                stderr_tail,
            }) => Err(AcpError::Exited {
                status,
                stderr_tail,
                detail: self.detail(),
            }),
            Err(std_mpsc::RecvTimeoutError::Timeout) => Ok(Incoming {
                requests: std::mem::take(&mut self.deferred),
                notifications: std::mem::take(&mut self.deferred_notifications),
            }),
            Err(std_mpsc::RecvTimeoutError::Disconnected) => Err(AcpError::Exited {
                status: None,
                stderr_tail: String::new(),
                detail: self.detail(),
            }),
        }
    }

    fn write(&self, message: &Value) -> Result<(), AcpError> {
        self.process
            .as_ref()
            .ok_or_else(|| AcpError::Write("the process has stopped".to_string()))?
            .send(message.clone())
            .map_err(AcpError::Write)
    }

    fn wait(
        &mut self,
        method: &str,
        mut response: oneshot::Receiver<Result<Value, RpcError>>,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<Value, AcpError> {
        let deadline = Instant::now() + timeout;
        loop {
            match response.try_recv() {
                Ok(Some(Ok(result))) => return Ok(result),
                Ok(Some(Err(error))) => {
                    return Err(AcpError::Remote {
                        method: method.to_string(),
                        error: error.error,
                    });
                }
                Err(_) => {
                    return Err(AcpError::Exited {
                        status: None,
                        stderr_tail: String::new(),
                        detail: self.detail(),
                    });
                }
                Ok(None) => {}
            }
            if cancelled.load(Ordering::Relaxed) {
                return Err(AcpError::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(AcpError::Timeout {
                    method: method.to_string(),
                    timeout,
                    detail: self.detail(),
                });
            }
            match self.inbox.recv_timeout(remaining.min(WAIT_SLICE)) {
                Ok(JsonlMessage::Record(message)) => {
                    let dispatch = self.dispatcher.accept(message);
                    for reply in dispatch.replies {
                        self.write(&reply)?;
                    }
                    self.deferred.extend(dispatch.requests);
                    self.deferred_notifications.extend(dispatch.notifications);
                }
                Ok(JsonlMessage::Malformed(line)) => self
                    .dispatcher
                    .errors
                    .push(format!("a stdout line is not JSON: {}", truncate(&line))),
                Ok(JsonlMessage::Exited {
                    status,
                    stderr_tail,
                }) => {
                    return Err(AcpError::Exited {
                        status,
                        stderr_tail,
                        detail: self.detail(),
                    });
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => {
                    if cancelled.load(Ordering::Relaxed) {
                        return Err(AcpError::Cancelled);
                    }
                }
                Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(AcpError::Exited {
                        status: None,
                        stderr_tail: String::new(),
                        detail: self.detail(),
                    });
                }
            }
        }
    }

    fn detail(&self) -> Option<String> {
        if self.dispatcher.errors().is_empty() {
            None
        } else {
            Some(self.dispatcher.errors().join("; "))
        }
    }

    /// Stops the agent: closes stdin, kills it if it lingers, and waits for it,
    /// so no child is left running or unreaped.
    pub fn finish(mut self) -> String {
        match self.process.take() {
            Some(process) => process.terminate(SHUTDOWN_GRACE),
            None => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;

    use super::*;

    #[test]
    fn a_request_carries_an_id_and_resolves_on_its_response() {
        let mut dispatcher = Dispatcher::new();
        let (_, wire, mut response) =
            dispatcher.begin("initialize", json!({ "protocolVersion": 1 }));
        assert_eq!(wire["jsonrpc"], JSONRPC_VERSION);
        assert_eq!(wire["id"], 0);
        assert_eq!(wire["method"], "initialize");
        assert_eq!(wire["params"]["protocolVersion"], 1);

        let dispatch =
            dispatcher.accept_line(r#"{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":1}}"#);
        assert!(dispatch.replies.is_empty());
        assert_eq!(
            block_on(&mut response).unwrap().unwrap(),
            json!({ "protocolVersion": 1 })
        );

        // Ids keep increasing, so a late answer cannot resolve the wrong request.
        let (_, wire, _) = dispatcher.begin("session/list", json!({}));
        assert_eq!(wire["id"], 1);
    }

    #[test]
    fn a_notification_has_no_id_and_is_not_answered() {
        let wire = notification("session/update", json!({ "sessionId": "s1" }));
        assert!(wire.get("id").is_none());
        assert_eq!(wire["method"], "session/update");

        let mut dispatcher = Dispatcher::new();
        let dispatch = dispatcher.accept(wire);
        assert!(dispatch.replies.is_empty());
        assert_eq!(
            dispatch.notifications,
            vec![("session/update".to_string(), json!({ "sessionId": "s1" })),]
        );
    }

    #[test]
    fn a_server_request_gets_method_not_found() {
        let mut dispatcher = Dispatcher::new();
        let dispatch = dispatcher
            .accept_line(r#"{"jsonrpc":"2.0","id":7,"method":"fs/read_text_file","params":{}}"#);
        assert_eq!(dispatch.replies.len(), 1);
        assert_eq!(dispatch.replies[0]["jsonrpc"], JSONRPC_VERSION);
        assert_eq!(dispatch.replies[0]["id"], 7);
        assert_eq!(dispatch.replies[0]["error"]["code"], METHOD_NOT_FOUND);
        assert!(dispatcher.errors().is_empty());
    }

    #[test]
    fn a_permission_request_is_surfaced_with_its_id() {
        let mut dispatcher = Dispatcher::new();
        let dispatch = dispatcher.accept_line(
            r#"{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"c1"},"options":[{"optionId":"a","name":"Allow","kind":"allow_once"}]}}"#,
        );
        assert!(dispatch.replies.is_empty());
        assert_eq!(
            dispatch.requests,
            vec![ServerRequest {
                id: 7,
                method: PERMISSION_METHOD.to_string(),
                params: json!({
                    "sessionId": "s1",
                    "toolCall": { "toolCallId": "c1" },
                    "options": [{ "optionId": "a", "name": "Allow", "kind": "allow_once" }],
                }),
            }]
        );
        assert_eq!(
            result_reply(7, json!({ "outcome": { "outcome": "cancelled" } }))["result"]["outcome"]
                ["outcome"],
            "cancelled"
        );
    }

    #[test]
    fn a_malformed_line_is_reported_not_panicking() {
        let mut dispatcher = Dispatcher::new();
        let dispatch = dispatcher.accept_line("{not json");
        assert!(dispatch.replies.is_empty());
        assert_eq!(dispatcher.errors().len(), 1);
        assert!(dispatcher.errors()[0].contains("not JSON"));

        // The stream keeps working after a bad line.
        let (_, wire, mut response) = dispatcher.begin("initialize", json!({}));
        let id = wire["id"].as_i64().unwrap();
        dispatcher.accept_line(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"protocolVersion":1}}}}"#
        ));
        assert_eq!(
            block_on(&mut response).unwrap().unwrap(),
            json!({ "protocolVersion": 1 })
        );
    }

    /// A notification that arrives while a request waits is handed to the
    /// next `poll`; a blocking request must not drop session updates.
    #[cfg(unix)]
    #[test]
    fn a_notification_during_a_request_is_kept_for_poll() {
        let script = r#"
read line
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionUpdate":"usage_update","used":3}}'
printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{}}'
while read line; do :; done
"#;
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        let mut transport = Transport::spawn(&mut command).unwrap();
        let cancelled = AtomicBool::new(false);
        transport
            .request("initialize", json!({}), Duration::from_secs(5), &cancelled)
            .unwrap();
        let incoming = transport.poll(Duration::from_millis(200)).unwrap();
        assert_eq!(incoming.notifications.len(), 1);
        assert_eq!(incoming.notifications[0].0, "session/update");
        transport.finish();
    }

    #[test]
    fn an_error_response_is_kept_verbatim() {
        let mut dispatcher = Dispatcher::new();
        let (_, wire, mut response) = dispatcher.begin("initialize", json!({}));
        let id = wire["id"].as_i64().unwrap();
        let error = json!({
            "code": -32602,
            "message": "Invalid params",
            "data": { "detail": "protocolVersion" }
        });
        dispatcher.accept_line(
            &json!({ "jsonrpc": "2.0", "id": id, "error": error.clone() }).to_string(),
        );
        let error = block_on(&mut response).unwrap().unwrap_err();
        assert_eq!(error.error, error_object());
        assert_eq!(error.code(), Some(-32602));

        fn error_object() -> Value {
            json!({
                "code": -32602,
                "message": "Invalid params",
                "data": { "detail": "protocolVersion" }
            })
        }
    }

    #[test]
    fn an_answer_to_an_unknown_request_is_reported() {
        let mut dispatcher = Dispatcher::new();
        dispatcher.accept_line(r#"{"jsonrpc":"2.0","id":99,"result":{}}"#);
        assert_eq!(dispatcher.errors().len(), 1);
        assert!(dispatcher.errors()[0].contains("unknown request 99"));
    }
}
