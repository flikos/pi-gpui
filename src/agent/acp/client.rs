//! The ACP v1 client: the `initialize` handshake and the Test connection the
//! settings page runs.
//!
//! The client advertises no filesystem and no terminal delegation, so every
//! file and command stays with the agent. What the agent reports in its
//! initialize result is kept as capabilities for the parts of the app that
//! need them (attachments, session lists).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde_json::{Value, json};

use crate::settings::{self, Settings};

use super::transport::{AcpError, Transport};

/// The ACP protocol version this client speaks.
pub const PROTOCOL_VERSION: u32 = 1;
/// How long Test connection waits for `initialize` before it gives up.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentInfo {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    /// The agent's instructions. goose puts the terminal command in backticks.
    pub description: Option<String>,
}

impl AuthMethod {
    /// The terminal command this method advertises, when there is one. The
    /// description is the agent's own text, so only a backticked span is taken
    /// as a command; goose's provider method also has a known command.
    pub fn command(&self) -> Option<String> {
        self.description
            .as_deref()
            .and_then(backticked)
            .or_else(|| (self.id == "goose-provider").then(|| "goose configure".to_string()))
    }
}

/// The first backticked span in `text`, trimmed, when it is not empty.
fn backticked(text: &str) -> Option<String> {
    let rest = &text[text.find('`')? + 1..];
    let end = rest.find('`')?;
    let command = rest[..end].trim();
    let single_line = !command.contains(['\n', '\r']);
    (!command.is_empty() && single_line).then(|| command.to_string())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptCapabilities {
    pub image: bool,
    pub embedded_context: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionCapabilities {
    pub list: bool,
    pub delete: bool,
    pub close: bool,
}

/// What the agent said about itself and what it can do.
#[derive(Clone, Debug, PartialEq)]
pub struct InitializeResult {
    pub protocol_version: u32,
    pub agent_info: Option<AgentInfo>,
    pub auth_methods: Vec<AuthMethod>,
    /// The agent said a provider must be configured before prompts work.
    pub auth_required: bool,
    pub load_session: bool,
    pub prompt_capabilities: PromptCapabilities,
    pub session_capabilities: SessionCapabilities,
}

impl InitializeResult {
    /// Parses the `initialize` result. Only `protocolVersion` is required by
    /// the protocol; the rest is optional and defaults to unsupported.
    pub fn parse(result: &Value) -> Result<Self, String> {
        let protocol_version = result
            .get("protocolVersion")
            .and_then(Value::as_u64)
            .and_then(|version| u32::try_from(version).ok())
            .ok_or_else(|| "the agent did not report a protocolVersion".to_string())?;
        let capabilities = result.get("agentCapabilities").unwrap_or(&Value::Null);
        let prompt = capabilities
            .get("promptCapabilities")
            .unwrap_or(&Value::Null);
        let sessions = capabilities
            .get("sessionCapabilities")
            .unwrap_or(&Value::Null);
        let agent_info = result.get("agentInfo").and_then(|info| {
            let name = info.get("name")?.as_str()?;
            let version = info.get("version")?.as_str()?;
            Some(AgentInfo {
                name: name.to_string(),
                version: version.to_string(),
            })
        });
        let auth_methods = result
            .get("authMethods")
            .and_then(Value::as_array)
            .map(|methods| {
                methods
                    .iter()
                    .filter_map(|method| {
                        let id = method.get("id")?.as_str()?;
                        let description = method
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|text| !text.is_empty())
                            .map(str::to_string);
                        let name = method
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(id)
                            .to_string();
                        Some(AuthMethod {
                            id: id.to_string(),
                            name,
                            description,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let auth_required = result
            .get("authRequired")
            .and_then(Value::as_bool)
            .or_else(|| {
                result
                    .get("_meta")
                    .and_then(|meta| meta.get("authRequired"))
                    .and_then(Value::as_bool)
            })
            .unwrap_or(false);
        Ok(Self {
            protocol_version,
            agent_info,
            auth_methods,
            auth_required,
            load_session: capabilities
                .get("loadSession")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            prompt_capabilities: PromptCapabilities {
                image: prompt
                    .get("image")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                embedded_context: prompt
                    .get("embeddedContext")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            },
            session_capabilities: SessionCapabilities {
                list: advertised(sessions, "list"),
                delete: advertised(sessions, "delete"),
                close: advertised(sessions, "close"),
            },
        })
    }

    /// One line for the settings page: the capabilities the agent advertised.
    pub fn capability_summary(&self) -> String {
        let mut parts = Vec::new();
        if self.load_session {
            parts.push("loadSession".to_string());
        }
        let mut prompts = Vec::new();
        if self.prompt_capabilities.image {
            prompts.push("image");
        }
        if self.prompt_capabilities.embedded_context {
            prompts.push("embedded context");
        }
        if !prompts.is_empty() {
            parts.push(format!("prompts: {}", prompts.join(", ")));
        }
        let mut sessions = Vec::new();
        if self.session_capabilities.list {
            sessions.push("list");
        }
        if self.session_capabilities.delete {
            sessions.push("delete");
        }
        if self.session_capabilities.close {
            sessions.push("close");
        }
        if !sessions.is_empty() {
            parts.push(format!("sessions: {}", sessions.join(", ")));
        }
        if !self.auth_methods.is_empty() {
            let names: Vec<&str> = self
                .auth_methods
                .iter()
                .map(|method| method.name.as_str())
                .collect();
            parts.push(format!("auth: {}", names.join(", ")));
        }
        if parts.is_empty() {
            "no optional capabilities advertised".to_string()
        } else {
            parts.join(" · ")
        }
    }
}

/// A capability map entry counts as advertised when it is an object, a list or
/// `true`; ACP sends `{}` for each supported one.
fn advertised(capabilities: &Value, key: &str) -> bool {
    match capabilities.get(key) {
        Some(Value::Bool(on)) => *on,
        None | Some(Value::Null) => false,
        Some(_) => true,
    }
}

/// How to start the configured ACP service.
#[derive(Clone, Debug)]
pub struct ConnectionProfile {
    pub command: String,
    pub args: Vec<String>,
    /// `KEY=VALUE` pairs, added to the inherited environment.
    pub env: Vec<(String, String)>,
    /// The active project, when there is one; otherwise the process's cwd.
    pub cwd: Option<PathBuf>,
}

impl ConnectionProfile {
    /// The profile new chats use.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_settings(settings: &Settings, cwd: Option<PathBuf>) -> Result<Self, String> {
        let profile = settings.active_acp_profile().ok_or_else(|| {
            "No ACP profile is configured: add one in Settings, Agent.".to_string()
        })?;
        Self::from_profile(profile, cwd)
    }

    /// The profile a session was started with; a running chat keeps it even
    /// when another profile becomes active.
    pub fn from_settings_for(
        settings: &Settings,
        label: &str,
        cwd: Option<PathBuf>,
    ) -> Result<Self, String> {
        let profile = settings
            .acp_profile(label)
            .ok_or_else(|| format!("The ACP profile `{label}` is no longer configured."))?;
        Self::from_profile(profile, cwd)
    }

    pub fn from_profile(
        profile: &settings::AcpProfile,
        cwd: Option<PathBuf>,
    ) -> Result<Self, String> {
        let command = profile.command.trim().to_string();
        if command.is_empty() {
            return Err("An ACP service needs a command, like goose.".to_string());
        }
        Ok(Self {
            command,
            args: settings::split_args(&profile.args),
            env: settings::parse_env(&profile.env)
                .map_err(|error| format!("The environment has a problem: {error}"))?,
            cwd,
        })
    }

    /// The command line as the settings page shows it.
    pub fn label(&self) -> String {
        let mut label = self.command.clone();
        for argument in &self.args {
            label.push(' ');
            label.push_str(argument);
        }
        label
    }

    /// The command to start. A bare name is looked up in the PATH our children
    /// get (a Finder-started app has a bare PATH); a path is used as typed.
    pub(crate) fn command(&self) -> Result<Command, String> {
        let executable = resolve_executable(&self.command).ok_or_else(|| {
            format!(
                "`{}` was not found in PATH or the usual install folders; set Command to its full path",
                self.command
            )
        })?;
        let mut command = Command::new(executable);
        command.args(&self.args);
        // The agent starts its own tools (node, shells): give it the same
        // folders pi's children get, whether or not the app came from Finder.
        command.env("PATH", crate::pi::standard_path());
        for (key, value) in &self.env {
            command.env(key, value);
        }
        if let Some(cwd) = &self.cwd
            && cwd.is_dir()
        {
            command.current_dir(cwd);
        }
        Ok(command)
    }
}

/// The executable for a command line: a name with a slash is taken as typed
/// (relative to its cwd), a bare name comes from the child PATH.
fn resolve_executable(command: &str) -> Option<PathBuf> {
    let path = Path::new(command);
    if path.components().count() > 1 {
        return Some(path.to_path_buf());
    }
    crate::pi::find_on_standard_path(command)
}

/// The result of Test connection, including stderr for the failure banner.
pub struct TestReport {
    pub result: Result<InitializeResult, TestError>,
    /// The last lines the agent wrote to stderr, when there are any.
    pub stderr_tail: String,
}

#[derive(Debug)]
pub enum TestError {
    /// The profile itself cannot run, e.g. an empty command.
    Configuration(String),
    Spawn {
        command: String,
        error: String,
    },
    Initialize(AcpError),
}

impl std::fmt::Display for TestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Configuration(message) => formatter.write_str(message),
            Self::Spawn { command, error } => {
                write!(formatter, "could not start `{command}`: {error}")
            }
            Self::Initialize(error) => error.fmt(formatter),
        }
    }
}

/// Starts the agent, runs `initialize`, and always stops and reaps it again.
pub fn test_connection(
    profile: &ConnectionProfile,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> TestReport {
    let mut command = match profile.command() {
        Ok(command) => command,
        Err(error) => {
            return TestReport {
                result: Err(TestError::Spawn {
                    command: profile.label(),
                    error,
                }),
                stderr_tail: String::new(),
            };
        }
    };
    let transport = match Transport::spawn(&mut command) {
        Ok(transport) => transport,
        Err(error) => {
            return TestReport {
                result: Err(TestError::Spawn {
                    command: profile.label(),
                    error: error.to_string(),
                }),
                stderr_tail: String::new(),
            };
        }
    };
    let mut client = AcpClient { transport };
    let result = client.initialize(timeout, cancelled);
    let stderr_tail = client.finish();
    let stderr_tail = match &result {
        Err(AcpError::Exited { stderr_tail, .. }) if !stderr_tail.is_empty() => stderr_tail.clone(),
        _ => stderr_tail,
    };
    TestReport {
        result: result.map_err(TestError::Initialize),
        stderr_tail,
    }
}

/// A connection to an ACP agent. Owns the child until it is finished.
pub struct AcpClient {
    transport: Transport,
}

impl AcpClient {
    pub fn initialize(
        &mut self,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<InitializeResult, AcpError> {
        let result =
            self.transport
                .request("initialize", initialize_params(), timeout, cancelled)?;
        InitializeResult::parse(&result).map_err(AcpError::Protocol)
    }

    /// Stops and reaps the agent; returns the last lines it wrote to stderr.
    pub fn finish(self) -> String {
        self.transport.finish()
    }
}

/// The `initialize` parameters: ACP v1, no filesystem or terminal delegation.
pub fn initialize_params() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "clientCapabilities": {
            "fs": {
                "readTextFile": false,
                "writeTextFile": false,
            },
            "terminal": false,
        },
        "clientInfo": {
            "name": env!("CARGO_PKG_NAME"),
            "version": env!("CARGO_PKG_VERSION"),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_command_resolves_through_the_child_path() {
        let missing = ConnectionProfile {
            command: "pi-gpui-no-such-acp-agent".into(),
            args: Vec::new(),
            env: Vec::new(),
            cwd: None,
        };
        let error = missing
            .command()
            .expect_err("a missing command must not produce a spawnable process");
        assert!(error.contains("full path"), "{error}");

        // A bare name that exists resolves to an absolute program; this is
        // what Finder-started apps need, since they inherit launchd's PATH.
        let shell = ConnectionProfile {
            command: "sh".into(),
            args: vec!["-c".into(), "true".into()],
            env: Vec::new(),
            cwd: None,
        };
        let command = shell.command().expect("sh is on the standard PATH");
        assert!(Path::new(command.get_program()).is_absolute());
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == std::ffi::OsStr::new("PATH") && value.is_some()),
            "the agent gets the app's child PATH"
        );
    }

    const GOOSE_INITIALIZE: &str = r#"{
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": true,
            "promptCapabilities": { "image": true, "audio": false, "embeddedContext": true },
            "mcpCapabilities": { "http": true, "sse": false },
            "sessionCapabilities": { "list": {}, "delete": {}, "close": {} }
        },
        "authMethods": [
            { "id": "goose-provider", "name": "Configure Provider", "description": "Run `goose configure` to set up your AI provider and API key" }
        ],
        "agentInfo": { "name": "goose", "version": "1.61.1" }
    }"#;

    #[test]
    fn initialize_advertises_only_the_protocol() {
        let params = initialize_params();
        assert_eq!(params["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(params["clientCapabilities"]["fs"]["readTextFile"], false);
        assert_eq!(params["clientCapabilities"]["fs"]["writeTextFile"], false);
        assert_eq!(params["clientCapabilities"]["terminal"], false);
        assert_eq!(params["clientInfo"]["name"], env!("CARGO_PKG_NAME"));
    }

    #[test]
    fn the_initialize_result_keeps_the_capabilities_the_app_uses() {
        let result = InitializeResult::parse(&serde_json::from_str(GOOSE_INITIALIZE).unwrap())
            .expect("the fixture is a valid initialize result");
        assert_eq!(result.protocol_version, 1);
        assert_eq!(
            result.agent_info,
            Some(AgentInfo {
                name: "goose".to_string(),
                version: "1.61.1".to_string(),
            })
        );
        assert!(result.load_session);
        assert_eq!(
            result.prompt_capabilities,
            PromptCapabilities {
                image: true,
                embedded_context: true,
            }
        );
        assert_eq!(
            result.session_capabilities,
            SessionCapabilities {
                list: true,
                delete: true,
                close: true,
            }
        );
        assert_eq!(result.auth_methods[0].id, "goose-provider");
        assert_eq!(
            result.auth_methods[0].command().as_deref(),
            Some("goose configure")
        );
        assert_eq!(
            result.capability_summary(),
            "loadSession · prompts: image, embedded context · sessions: list, delete, close · auth: Configure Provider"
        );
    }

    #[test]
    fn an_initialize_result_without_optional_fields_still_parses() {
        let result = InitializeResult::parse(&json!({ "protocolVersion": 1 })).unwrap();
        assert_eq!(result.protocol_version, 1);
        assert_eq!(result.agent_info, None);
        assert!(!result.load_session);
        assert!(!result.session_capabilities.list);
        assert_eq!(
            result.capability_summary(),
            "no optional capabilities advertised"
        );
    }

    #[test]
    fn an_initialize_result_without_a_protocol_version_is_an_error() {
        let error = InitializeResult::parse(&json!({ "agentInfo": { "name": "x" } })).unwrap_err();
        assert!(error.contains("protocolVersion"));
    }

    #[test]
    fn an_auth_command_comes_from_a_backticked_description() {
        let method = AuthMethod {
            id: "some-agent".to_string(),
            name: "Configure".to_string(),
            description: Some("Run `agent setup --provider` first.".to_string()),
        };
        assert_eq!(method.command().as_deref(), Some("agent setup --provider"));
    }

    #[test]
    fn goose_provider_falls_back_to_goose_configure() {
        let method = AuthMethod {
            id: "goose-provider".to_string(),
            name: "Configure Provider".to_string(),
            description: Some("Set up your AI provider and API key".to_string()),
        };
        assert_eq!(method.command().as_deref(), Some("goose configure"));
    }

    #[test]
    fn an_auth_method_without_a_command_has_none() {
        let method = AuthMethod {
            id: "device-code".to_string(),
            name: "Sign in".to_string(),
            description: Some("Sign in through the browser".to_string()),
        };
        assert_eq!(method.command(), None);
    }

    #[test]
    fn an_initialize_result_can_say_auth_is_required() {
        let result = InitializeResult::parse(&json!({
            "protocolVersion": 1,
            "authRequired": true,
            "authMethods": [{ "id": "m", "name": "Configure" }]
        }))
        .unwrap();
        assert!(result.auth_required);
        assert_eq!(result.auth_methods[0].description, None);
    }

    #[test]
    fn the_profile_splits_args_and_parses_env() {
        let settings = Settings::default();
        let profile = ConnectionProfile::from_settings(
            &Settings {
                acp_profiles: vec![crate::settings::AcpProfile {
                    name: "goose".into(),
                    command: "goose".into(),
                    args: "acp --verbose".into(),
                    env: "GOOSE_MODE=auto\nLOG=debug".into(),
                }],
                acp_active: "goose".into(),
                ..settings
            },
            Some(PathBuf::from("/tmp")),
        )
        .unwrap();
        assert_eq!(profile.args, ["acp", "--verbose"]);
        assert_eq!(
            profile.env,
            vec![
                ("GOOSE_MODE".to_string(), "auto".to_string()),
                ("LOG".to_string(), "debug".to_string()),
            ]
        );
        assert_eq!(profile.label(), "goose acp --verbose");
    }

    #[test]
    fn an_empty_command_is_rejected_before_spawning() {
        let settings = Settings {
            acp_profiles: vec![crate::settings::AcpProfile {
                name: "goose".into(),
                command: "   ".into(),
                args: "acp".into(),
                env: String::new(),
            }],
            ..Settings::default()
        };
        assert!(ConnectionProfile::from_settings(&settings, None).is_err());
    }

    #[test]
    fn a_chat_finds_its_own_profile_by_label() {
        let settings = Settings {
            acp_profiles: vec![
                crate::settings::AcpProfile::goose(),
                crate::settings::AcpProfile::rpi(),
            ],
            acp_active: "rpi".into(),
            ..Settings::default()
        };
        let active = ConnectionProfile::from_settings(&settings, None).unwrap();
        assert_eq!(active.command, "rpi");
        assert_eq!(active.args, ["--acp"]);
        let goose = ConnectionProfile::from_settings_for(&settings, "goose", None).unwrap();
        assert_eq!(goose.command, "goose");
        assert!(ConnectionProfile::from_settings_for(&settings, "gone", None).is_err());
    }

    /// Run with `cargo test -- --ignored live_goose --nocapture`. It needs
    /// `goose` in PATH and leaves nothing running: the report is finished
    /// through the same code path as Test connection.
    #[test]
    #[ignore = "starts the real goose agent"]
    fn live_goose_handshake() {
        let profile = ConnectionProfile {
            command: "goose".into(),
            args: vec!["acp".into()],
            env: Vec::new(),
            cwd: None,
        };
        let report = test_connection(&profile, TEST_TIMEOUT, &AtomicBool::new(false));
        let result = report.result.as_ref().expect("goose must initialize");
        println!(
            "agentInfo: {:?}\nprotocol: {}\ncapabilities: {}",
            result.agent_info,
            result.protocol_version,
            result.capability_summary()
        );
        let info = result.agent_info.as_ref().expect("goose reports agentInfo");
        assert_eq!(info.name, "goose");
        assert_eq!(result.protocol_version, 1);
        assert!(result.load_session);
        assert!(result.session_capabilities.list);
        assert!(result.session_capabilities.delete);
        assert!(result.session_capabilities.close);
    }
}
