//! The agent seam: one event stream for the chat, whichever protocol a
//! backend speaks.
//!
//! A backend translates its wire format into [`AgentEvent`]. The transcript
//! events carry the app's own record shapes (`message_start`'s `message`,
//! `tool_execution_*`, `response`), so the row builder and the pi plugin
//! bridge keep working unchanged; an ACP client maps its updates into the same
//! shapes.

use std::process::ExitStatus;

use futures::channel::mpsc;
use serde_json::Value;

pub mod acp;
pub mod pi;

/// One choice a permission request offers. `kind` is ACP's hint for the UI:
/// `allow_once`, `allow_always`, `reject_once` or `reject_always`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}

/// A `session/request_permission` the agent is blocked on. `id` is the
/// JSON-RPC request id, which the backend answers exactly once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    pub id: i64,
    pub title: String,
    pub kind: Option<String>,
    pub tool_call_id: Option<String>,
    pub options: Vec<PermissionOption>,
}

/// One thing an agent did, as the chat understands it.
pub enum AgentEvent {
    /// A run began (`agent_start`).
    TurnStarted(Value),
    /// The run ended; the record says whether it was aborted (`agent_settled`).
    TurnEnded(Value),
    /// An assistant message began; the record carries `message`.
    AssistantStarted(Value),
    /// An assistant delta; `assistantMessageEvent` carries the kind and text.
    AssistantUpdate(Value),
    /// An assistant message ended; `message` is authoritative.
    AssistantEnded(Value),
    /// A tool call began.
    ToolStarted(Value),
    /// A tool call reported progress.
    ToolUpdated(Value),
    /// A tool call ended.
    ToolEnded(Value),
    /// A provider retry began (`auto_retry_start`).
    RetryStarted(Value),
    /// The retries gave up (`auto_retry_end`).
    RetryEnded(Value),
    /// Context compaction began.
    CompactionStarted(Value),
    /// Context compaction ended.
    CompactionEnded(Value),
    /// The agent's extension failed.
    ExtensionError(Value),
    /// The answer to a command, in the app's `response` envelope.
    Response(Value),
    /// pi's extension UI request (dialogs).
    UiRequest(Value),
    /// A record the transcript does not show; the plugin bridge still gets it.
    Other(Value),
    /// A stdout line that was not JSON.
    Malformed(String),
    /// The backend could not start, initialize or open a session. No process
    /// is left to talk to.
    Failed(String),
    /// A problem worth a notice that is not fatal: an error answer to a
    /// command, while the process keeps running.
    Notice(String),
    /// Slash commands the agent advertises, in the app's `commands` envelope.
    Commands(Value),
    /// Context usage: `used`, `size` and optionally `cost` tokens.
    Usage(Value),
    /// The agent asks permission to run a tool and waits for the answer.
    PermissionRequest(PermissionRequest),
    /// A permission request was answered or cancelled by the backend; the id
    /// is the JSON-RPC request id.
    PermissionClosed(i64),
    /// A user message from replayed history (`session/load`), as the app's
    /// `message` record with a `user` role.
    UserMessage(Value),
    /// The ACP session behind this chat: the id `session/new` returned or the
    /// id `session/load` was asked to load.
    SessionOpened(String),
    /// The agent process ended.
    Exited {
        status: Option<ExitStatus>,
        stderr_tail: String,
    },
}

impl AgentEvent {
    /// The raw record, for the parts of the app that speak the agent's own
    /// protocol (the plugin bridge). `None` when there is nothing to forward.
    pub fn record(&self) -> Option<&Value> {
        match self {
            Self::Response(_)
            | Self::Malformed(_)
            | Self::Failed(_)
            | Self::Notice(_)
            | Self::Commands(_)
            | Self::Usage(_)
            | Self::PermissionRequest(_)
            | Self::PermissionClosed(_)
            | Self::UserMessage(_)
            | Self::SessionOpened(_)
            | Self::Exited { .. } => None,
            Self::TurnStarted(record)
            | Self::TurnEnded(record)
            | Self::AssistantStarted(record)
            | Self::AssistantUpdate(record)
            | Self::AssistantEnded(record)
            | Self::ToolStarted(record)
            | Self::ToolUpdated(record)
            | Self::ToolEnded(record)
            | Self::RetryStarted(record)
            | Self::RetryEnded(record)
            | Self::CompactionStarted(record)
            | Self::CompactionEnded(record)
            | Self::ExtensionError(record)
            | Self::UiRequest(record)
            | Self::Other(record) => Some(record),
        }
    }
}

/// A running agent process the chat sends commands to.
pub trait AgentBackend {
    /// Queues one command. The envelope stays protocol-shaped: the chat sends
    /// pi's commands today, and an ACP backend maps the ones it understands.
    fn send(&self, command: Value) -> Result<(), String>;

    /// Whether the plugin bridge should receive this backend's raw records.
    fn forwards_records(&self) -> bool;

    /// What the app calls this agent in notices and exit banners.
    fn label(&self) -> &str {
        "pi"
    }
}

/// What a backend hands the chat: the process to talk to and its events.
pub type Spawned = (Box<dyn AgentBackend>, mpsc::Receiver<AgentEvent>);
