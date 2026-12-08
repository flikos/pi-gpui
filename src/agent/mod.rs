//! The agent seam: one event stream for the chat, whichever protocol a
//! backend speaks.
//!
//! A backend translates its wire format into [`AgentEvent`]. The transcript
//! events carry the app's own record shapes (`message_start`'s `message`,
//! `tool_execution_*`, `response`), so the row builder and the pi plugin
//! bridge keep working unchanged; an ACP client maps its updates into the same
//! shapes.

use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use futures::channel::mpsc;
use serde_json::Value;

use crate::pi::Installation;
use crate::sessions::SessionKey;
use crate::settings::{self, Settings};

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

/// The provider and model a session runs on, as the agent reports them. v1
/// only displays this; switching models stays with the agent's own config.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionMeta {
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
}

impl SessionMeta {
    pub fn is_empty(&self) -> bool {
        self.provider_id.is_none() && self.model_id.is_none()
    }

    /// `provider/model`, or whichever half the agent reported.
    pub fn label(&self) -> Option<String> {
        match (&self.provider_id, &self.model_id) {
            (Some(provider), Some(model)) => Some(format!("{provider}/{model}")),
            (Some(provider), None) => Some(provider.clone()),
            (None, Some(model)) => Some(model.clone()),
            (None, None) => None,
        }
    }
}

/// The agent needs a provider configured before prompts can work.
pub struct AuthRequired {
    /// What the agent said when it failed, shown in the banner.
    pub message: String,
    /// The initialize result's `authMethods`, in the agent's order.
    pub methods: Vec<acp::client::AuthMethod>,
}

/// What a chat may offer, fixed when it opens. pi has every control the app
/// knows; an ACP agent starts with none, and turns one on only when it
/// advertises a matching session feature.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AgentCapabilities {
    /// The model picker and its chip.
    pub model_selection: bool,
    /// Thinking levels; ACP agents advertise these as session modes.
    pub thinking_level: bool,
    /// Composer plugin buttons and plugin views.
    pub plugins: bool,
    /// Fork and clone from a message; the session tree also needs [`Self::tree`].
    pub fork: bool,
    /// Export to HTML.
    pub export: bool,
    /// The session tree and moving within it.
    pub tree: bool,
    /// Compacting the context.
    pub compact: bool,
    /// The app's pi-only slash commands (`/model`, `/login`, `/tree`, …).
    pub pi_commands: bool,
}

impl AgentCapabilities {
    /// pi: everything.
    pub const PI: Self = Self {
        model_selection: true,
        thinking_level: true,
        plugins: true,
        fork: true,
        export: true,
        tree: true,
        compact: true,
        pi_commands: true,
    };

    /// An ACP agent: none of the pi controls unless the session says so.
    pub const NONE: Self = Self {
        model_selection: false,
        thinking_level: false,
        plugins: false,
        fork: false,
        export: false,
        tree: false,
        compact: false,
        pi_commands: false,
    };
}

/// The protocol a chat speaks. Chosen once, when the chat opens, so a
/// settings change never switches a running chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendProfile {
    Pi,
    /// An ACP agent; the label is its `acp_name`, shown in the badge.
    Acp {
        label: String,
    },
}

impl BackendProfile {
    /// The profile for a chat being created: a known session names its
    /// backend, a new chat follows the setting.
    pub fn choose(settings: &Settings, session: Option<&SessionKey>) -> Self {
        match session {
            Some(SessionKey::Pi(_)) => Self::Pi,
            Some(SessionKey::Acp { agent, .. }) => Self::acp(agent),
            None => Self::new_chat(settings),
        }
    }

    /// What a new chat uses right now; read at construction, not on restart.
    pub fn new_chat(settings: &Settings) -> Self {
        if settings.agent_kind == settings::AGENT_ACP {
            Self::acp(acp_label(settings))
        } else {
            Self::Pi
        }
    }

    pub fn acp(label: impl Into<String>) -> Self {
        Self::Acp {
            label: label.into(),
        }
    }

    /// The agent as the app calls it: `pi` or the configured name.
    pub fn label(&self) -> &str {
        match self {
            Self::Pi => "pi",
            Self::Acp { label } => label,
        }
    }

    pub fn is_acp(&self) -> bool {
        matches!(self, Self::Acp { .. })
    }

    pub fn capabilities(&self) -> AgentCapabilities {
        match self {
            Self::Pi => AgentCapabilities::PI,
            Self::Acp { .. } => AgentCapabilities::NONE,
        }
    }

    /// The composer's placeholder, naming the agent.
    pub fn placeholder(&self) -> String {
        format!("Message {}…", self.label())
    }
}

/// The agent label from Settings: the name, or the command when unnamed.
fn acp_label(settings: &Settings) -> String {
    settings
        .active_acp_profile()
        .map(settings::AcpProfile::label)
        .unwrap_or_default()
}

/// Everything a spawn needs that is not the chat's own choice.
pub struct SpawnRequest<'a> {
    pub settings: &'a Settings,
    pub workspace: &'a Path,
    pub installation: &'a Installation,
    pub session_file: Option<&'a Path>,
    pub acp_session: Option<&'a str>,
    pub extensions: &'a [PathBuf],
    pub permission_mode: &'a str,
    pub permission_file: Option<&'a Path>,
}

/// Starts the backend `profile` names. The one place the per-chat choice is
/// turned into a process, so no caller can re-read the live setting.
pub fn spawn_agent(profile: &BackendProfile, request: SpawnRequest<'_>) -> Result<Spawned, String> {
    match profile {
        BackendProfile::Pi => pi::spawn(
            request.installation,
            request.workspace,
            request.session_file,
            request.extensions,
            request.permission_mode,
            request.permission_file,
        )
        .map_err(|error| {
            format!(
                "Could not start {}: {error}",
                request.installation.executable.display()
            )
        }),
        BackendProfile::Acp { label } => {
            let connection = acp::client::ConnectionProfile::from_settings_for(
                request.settings,
                label,
                Some(request.workspace.to_path_buf()),
            )
            .map_err(|error| format!("Could not start the ACP agent: {error}"))?;
            acp::backend::spawn(
                &connection,
                request.workspace,
                label.clone(),
                request.acp_session.map(str::to_string),
            )
            .map_err(|error| format!("Could not start {label}: {error}"))
        }
    }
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
    /// A provider must be configured; the banner offers the agent's own flow.
    AuthRequired(AuthRequired),
    /// A permission request was answered or cancelled by the backend; the id
    /// is the JSON-RPC request id.
    PermissionClosed(i64),
    /// A user message from replayed history (`session/load`), as the app's
    /// `message` record with a `user` role.
    UserMessage(Value),
    /// The ACP session behind this chat: the id `session/new` returned or the
    /// id `session/load` was asked to load.
    SessionOpened(String),
    /// The provider and model of the opened session, when reported.
    SessionMeta(SessionMeta),
    /// What the agent now offers; an ACP session that advertises modes can
    /// turn on more than its backend started with.
    Capabilities(AgentCapabilities),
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
            | Self::AuthRequired(_)
            | Self::PermissionClosed(_)
            | Self::UserMessage(_)
            | Self::SessionOpened(_)
            | Self::SessionMeta(_)
            | Self::Capabilities(_)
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

    /// What the UI may offer for this backend.
    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities::NONE
    }
}

/// What a backend hands the chat: the process to talk to and its events.
pub type Spawned = (Box<dyn AgentBackend>, mpsc::Receiver<AgentEvent>);

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn acp_settings() -> Settings {
        Settings {
            agent_kind: settings::AGENT_ACP.to_string(),
            acp_profiles: vec![settings::AcpProfile::goose()],
            acp_active: "goose".to_string(),
            ..Settings::default()
        }
    }

    #[test]
    fn a_new_chat_follows_the_setting_and_names_the_agent() {
        let pi = Settings::default();
        assert_eq!(BackendProfile::new_chat(&pi), BackendProfile::Pi);
        assert_eq!(BackendProfile::new_chat(&pi).placeholder(), "Message pi…");

        let acp = acp_settings();
        assert_eq!(BackendProfile::new_chat(&acp), BackendProfile::acp("goose"));
        assert_eq!(
            BackendProfile::new_chat(&acp).placeholder(),
            "Message goose…"
        );

        // An unnamed service falls back to its command.
        let unnamed = Settings {
            acp_profiles: vec![settings::AcpProfile {
                name: "  ".to_string(),
                command: "my-agent".to_string(),
                args: "acp".to_string(),
                env: String::new(),
            }],
            acp_active: "my-agent".to_string(),
            ..acp_settings()
        };
        assert_eq!(
            BackendProfile::new_chat(&unnamed),
            BackendProfile::acp("my-agent")
        );
    }

    #[test]
    fn an_existing_chat_keeps_the_backend_it_was_created_with() {
        // A pi chat opens while the setting says pi, so its profile is pi.
        let mut settings = Settings::default();
        let profile = BackendProfile::choose(&settings, None);
        assert_eq!(profile, BackendProfile::Pi);

        // Switching the setting does not change the recorded profile, and a
        // pi session still chooses pi whatever the setting says.
        settings.agent_kind = settings::AGENT_ACP.to_string();
        assert_eq!(profile, BackendProfile::Pi);
        let file = PathBuf::from("/tmp/pi-session.jsonl");
        assert_eq!(
            BackendProfile::choose(&settings, Some(&SessionKey::Pi(file))),
            BackendProfile::Pi
        );

        // An ACP chat keeps ACP after switching back.
        let session = SessionKey::acp("goose", "session-1");
        let profile = BackendProfile::choose(&settings, Some(&session));
        settings.agent_kind = settings::AGENT_PI.to_string();
        assert_eq!(profile, BackendProfile::acp("goose"));
        assert_eq!(
            BackendProfile::choose(&settings, Some(&session)),
            BackendProfile::acp("goose")
        );
    }

    #[test]
    fn pi_offers_every_control_and_acp_offers_none() {
        assert_eq!(BackendProfile::Pi.capabilities(), AgentCapabilities::PI);
        let acp = BackendProfile::acp("goose");
        assert_eq!(acp.capabilities(), AgentCapabilities::NONE);
        assert!(!acp.capabilities().model_selection);
        assert!(!acp.capabilities().thinking_level);
        assert!(!acp.capabilities().plugins);
        assert!(!acp.capabilities().fork);
        assert!(!acp.capabilities().export);
        assert!(!acp.capabilities().tree);
        assert!(!acp.capabilities().compact);
        assert!(BackendProfile::Pi.capabilities().tree);
    }

    #[test]
    fn a_session_meta_label_names_the_provider_and_model_it_has() {
        let both = SessionMeta {
            provider_id: Some("openai".to_string()),
            model_id: Some("gpt-5".to_string()),
        };
        assert_eq!(both.label().as_deref(), Some("openai/gpt-5"));

        let provider = SessionMeta {
            provider_id: Some("anthropic".to_string()),
            model_id: None,
        };
        assert_eq!(provider.label().as_deref(), Some("anthropic"));

        let model = SessionMeta {
            provider_id: None,
            model_id: Some("claude".to_string()),
        };
        assert_eq!(model.label().as_deref(), Some("claude"));

        assert_eq!(SessionMeta::default().label(), None);
        assert!(SessionMeta::default().is_empty());
    }
}
