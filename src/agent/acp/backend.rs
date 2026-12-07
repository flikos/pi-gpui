//! The ACP prompt turn as one [`AgentBackend`]: `initialize`, `session/new` or
//! `session/load` (with its replay), `session/prompt`, and the
//! `session/update` stream mapped into the app's records. Closing the chat
//! sends `session/close` and reaps the child.
//!
//! A worker thread owns the child and the JSON-RPC connection, so the UI only
//! hands over commands and reads [`AgentEvent`]s. When the worker ends, on any
//! path, it finishes the connection, which reaps the child.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use futures::SinkExt as _;
use futures::channel::{mpsc as futures_mpsc, oneshot};
use serde_json::{Value, json};

use super::client::{ConnectionProfile, InitializeResult, initialize_params};
use super::transport::{AcpError, PERMISSION_METHOD, RpcError, ServerRequest, Transport};
use crate::agent::{
    AgentBackend, AgentCapabilities, AgentEvent, AuthRequired, PermissionOption, PermissionRequest,
    SessionMeta, Spawned,
};
use crate::attachments;

/// Capacity of the worker → UI queue. The UI slowing down blocks the worker,
/// which stops reading the agent's stdout and slows the agent instead of
/// buffering without limit.
const EVENT_QUEUE_CAPACITY: usize = 1024;
/// How long `initialize` and `session/new` may take.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the turn waits for a prompt answer after `session/cancel`.
const CANCEL_FALLBACK: Duration = Duration::from_secs(3);
/// How long one poll waits while a turn runs.
const TURN_SLICE: Duration = Duration::from_millis(50);
/// How long one poll waits while no turn runs.
const IDLE_SLICE: Duration = Duration::from_millis(100);
/// How long the best-effort `session/list` lookup for provider/model may take.
/// A slow list must not hold up opening the chat.
const META_TIMEOUT: Duration = Duration::from_secs(5);

/// The ACP backend: a handle to its worker thread.
pub struct AcpBackend {
    commands: std_mpsc::Sender<Value>,
    shared: Arc<Shared>,
    label: String,
}

/// What the handle and the worker share: the stop signal and whether the
/// agent advertised session modes (the chat may then show a mode control).
struct Shared {
    stop: AtomicBool,
    modes: AtomicBool,
}

impl Shared {
    fn modes(&self) -> bool {
        self.modes.load(Ordering::Relaxed)
    }
}

impl AgentBackend for AcpBackend {
    fn send(&self, command: Value) -> Result<(), String> {
        self.commands
            .send(command)
            .map_err(|_| format!("{} is not connected", self.label))
    }

    fn forwards_records(&self) -> bool {
        false
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            thinking_level: self.shared.modes(),
            ..AgentCapabilities::NONE
        }
    }
}

impl Drop for AcpBackend {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Wake a worker parked in its poll; a full queue is not possible
        // because this channel is unbounded.
        let _ = self.commands.send(json!({ "type": "__stop" }));
    }
}

/// Starts the configured ACP agent and opens a session in `workspace`.
/// `label` is what notices and the exit banner call the agent. `session` is an
/// id to load and replay; `None` starts a new session.
pub fn spawn(
    profile: &ConnectionProfile,
    workspace: &Path,
    label: String,
    session: Option<String>,
) -> std::io::Result<Spawned> {
    let mut profile = profile.clone();
    profile.cwd = Some(workspace.to_path_buf());
    let mut command = profile.command();
    let transport = Transport::spawn(&mut command)?;
    let (sender, receiver) = futures_mpsc::channel(EVENT_QUEUE_CAPACITY);
    let (commands, command_receiver) = std_mpsc::channel();
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        modes: AtomicBool::new(false),
    });
    let worker_shared = shared.clone();
    let worker_label = label.clone();
    let workspace = workspace.to_path_buf();
    thread::spawn(move || {
        run_worker(
            transport,
            command_receiver,
            sender,
            worker_shared,
            worker_label,
            workspace,
            session,
        );
    });
    Ok((
        Box::new(AcpBackend {
            commands,
            shared,
            label,
        }),
        receiver,
    ))
}

struct Emitter {
    sender: futures_mpsc::Sender<AgentEvent>,
}

impl Emitter {
    /// Queues one event; false means the chat dropped it.
    fn send(&mut self, event: AgentEvent) -> bool {
        futures::executor::block_on(self.sender.send(event)).is_ok()
    }
}

struct PromptRun {
    id: i64,
    response: oneshot::Receiver<Result<Value, RpcError>>,
    cancel_sent: bool,
    cancel_deadline: Option<Instant>,
}

/// Permission requests the agent is blocked on, in arrival order. Removing a
/// request when it is answered is what guarantees each one is answered once.
#[derive(Default)]
struct PermissionQueue {
    pending: VecDeque<PermissionRequest>,
}

impl PermissionQueue {
    fn push(&mut self, request: PermissionRequest) {
        self.pending.push_back(request);
    }

    /// Removes `id` and returns its answer. A missing id means it was already
    /// answered or cancelled. An option the request did not offer is treated
    /// as a cancel, never as an allow.
    fn answer(&mut self, id: i64, option_id: Option<&str>) -> Option<(i64, Value)> {
        let position = self.pending.iter().position(|request| request.id == id)?;
        let request = self.pending.remove(position)?;
        let selected = option_id.filter(|option_id| {
            request
                .options
                .iter()
                .any(|option| option.option_id == *option_id)
        });
        let result = match selected {
            Some(option_id) => selected_permission(option_id),
            None => cancelled_permission(),
        };
        Some((id, result))
    }

    /// Answers every pending request as cancelled, in arrival order.
    fn cancel_all(&mut self) -> Vec<(i64, Value)> {
        self.pending
            .drain(..)
            .map(|request| (request.id, cancelled_permission()))
            .collect()
    }
}

/// The ACP result for a chosen option.
fn selected_permission(option_id: &str) -> Value {
    json!({ "outcome": { "outcome": "selected", "optionId": option_id } })
}

/// The ACP result for a request the client cancels.
fn cancelled_permission() -> Value {
    json!({ "outcome": { "outcome": "cancelled" } })
}

/// Parses the `session/request_permission` params. A request without a usable
/// option is answered as cancelled instead of leaving the agent blocked.
fn parse_permission(request: &ServerRequest) -> Result<PermissionRequest, String> {
    if request.method != PERMISSION_METHOD {
        return Err(format!("not a permission request: {}", request.method));
    }
    let params = &request.params;
    let tool_call = &params["toolCall"];
    let title = tool_call["title"]
        .as_str()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .or_else(|| tool_call["kind"].as_str())
        .unwrap_or("Tool call")
        .to_string();
    let options: Vec<PermissionOption> = params["options"]
        .as_array()
        .ok_or_else(|| "the permission request has no options".to_string())?
        .iter()
        .filter_map(|option| {
            let option_id = option["optionId"].as_str()?.to_string();
            let name = option["name"]
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(&option_id)
                .to_string();
            let kind = option["kind"].as_str().unwrap_or("allow_once").to_string();
            Some(PermissionOption {
                option_id,
                name,
                kind,
            })
        })
        .collect();
    if options.is_empty() {
        return Err("the permission request has no usable options".to_string());
    }
    Ok(PermissionRequest {
        id: request.id,
        title,
        kind: tool_call["kind"].as_str().map(str::to_string),
        tool_call_id: tool_call["toolCallId"].as_str().map(str::to_string),
        options,
    })
}

/// Answers one permission request and closes it in the UI. Returns false when
/// the chat is gone. A request whose id is no longer pending is ignored, so an
/// answer can never be written twice.
fn answer_permission(
    transport: &mut Transport,
    permissions: &mut PermissionQueue,
    events: &mut Emitter,
    id: i64,
    option_id: Option<&str>,
) -> bool {
    let Some((id, result)) = permissions.answer(id, option_id) else {
        return true;
    };
    if let Err(error) = transport.respond(id, result)
        && !events.send(AgentEvent::Notice(format!(
            "could not answer the permission request: {error}"
        )))
    {
        return false;
    }
    events.send(AgentEvent::PermissionClosed(id))
}

/// Cancels every pending request and tells the UI to close them. Returns false
/// when the chat is gone.
fn cancel_permissions(
    transport: &mut Transport,
    permissions: &mut PermissionQueue,
    events: &mut Emitter,
) -> bool {
    let mut alive = true;
    for (id, result) in permissions.cancel_all() {
        let _ = transport.respond(id, result);
        alive &= events.send(AgentEvent::PermissionClosed(id));
    }
    alive
}

enum Settlement {
    Response(Value),
    Error(String),
    Cancelled,
}

fn run_worker(
    mut transport: Transport,
    commands: std_mpsc::Receiver<Value>,
    sender: futures_mpsc::Sender<AgentEvent>,
    shared: Arc<Shared>,
    label: String,
    workspace: std::path::PathBuf,
    requested_session: Option<String>,
) {
    let mut events = Emitter { sender };
    let opened = match handshake(
        &mut transport,
        &label,
        &workspace,
        requested_session.as_deref(),
    ) {
        Ok(handshake) => handshake,
        Err(failure) => {
            let stderr_tail = transport.finish();
            match failure {
                OpenError::Failed(text) => {
                    let text = with_stderr(text, &stderr_tail);
                    eprintln!("pi-gpui: {text}");
                    events.send(AgentEvent::Failed(text));
                }
                OpenError::Auth(mut auth) => {
                    auth.message = with_stderr(auth.message, &stderr_tail);
                    eprintln!("pi-gpui: {} needs a provider", label);
                    events.send(AgentEvent::AuthRequired(auth));
                }
            }
            return;
        }
    };
    let Opened {
        session_id,
        capabilities,
        modes: advertises_modes,
        replay,
        notice,
        meta,
        needs_auth,
    } = opened;
    if advertises_modes {
        shared.modes.store(true, Ordering::Relaxed);
    }
    let close_supported = capabilities.session_capabilities.close;
    if let Some(notice) = notice
        && !events.send(AgentEvent::Notice(notice))
    {
        finish_connection(transport, &session_id, close_supported);
        return;
    }
    eprintln!("pi-gpui: ACP session {session_id} ready ({label})");
    // Replay first: when the chat learns the id, its history is already there.
    for event in replay {
        if !events.send(event) {
            finish_connection(transport, &session_id, close_supported);
            return;
        }
    }
    if !events.send(AgentEvent::SessionOpened(session_id.clone())) {
        finish_connection(transport, &session_id, close_supported);
        return;
    }
    if !meta.is_empty() && !events.send(AgentEvent::SessionMeta(meta)) {
        finish_connection(transport, &session_id, close_supported);
        return;
    }
    if needs_auth {
        let auth = AuthRequired {
            message: format!("{label} reports that a provider must be configured."),
            methods: capabilities.auth_methods.clone(),
        };
        if !events.send(AgentEvent::AuthRequired(auth)) {
            finish_connection(transport, &session_id, close_supported);
            return;
        }
    }
    if advertises_modes
        && !events.send(AgentEvent::Capabilities(AgentCapabilities {
            thinking_level: true,
            ..AgentCapabilities::NONE
        }))
    {
        finish_connection(transport, &session_id, close_supported);
        return;
    }
    let mut mapper = UpdateMapper::new(session_id.clone());
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut permissions = PermissionQueue::default();
    let mut active: Option<PromptRun> = None;
    let mut exit: Option<(Option<std::process::ExitStatus>, String)> = None;

    'worker: loop {
        if shared.stop.load(Ordering::Relaxed) {
            cancel_permissions(&mut transport, &mut permissions, &mut events);
            break;
        }

        let mut shut_down = false;
        while let Ok(command) = commands.try_recv() {
            match command["type"].as_str() {
                Some("__stop") => {
                    shut_down = true;
                    break;
                }
                Some("prompt") => {
                    let message = command["message"].as_str().unwrap_or_default().trim();
                    if !message.is_empty() {
                        queue.push_back(message.to_string());
                    }
                }
                Some("abort") => {
                    // A cancel must never leave the agent blocked on a dialog.
                    if !cancel_permissions(&mut transport, &mut permissions, &mut events) {
                        break 'worker;
                    }
                    if let Some(run) = &mut active
                        && !run.cancel_sent
                    {
                        match transport
                            .notify("session/cancel", json!({ "sessionId": session_id.clone() }))
                        {
                            Ok(()) => {
                                run.cancel_sent = true;
                                run.cancel_deadline = Some(Instant::now() + CANCEL_FALLBACK);
                            }
                            Err(error) => {
                                if !events.send(AgentEvent::Notice(format!(
                                    "{label}: could not cancel: {error}"
                                ))) {
                                    break 'worker;
                                }
                            }
                        }
                    }
                }
                Some("permission_response") => {
                    if let Some(request_id) = command["requestId"].as_i64() {
                        let option_id = if command["cancel"].as_bool() == Some(true) {
                            None
                        } else {
                            command["optionId"].as_str()
                        };
                        if !answer_permission(
                            &mut transport,
                            &mut permissions,
                            &mut events,
                            request_id,
                            option_id,
                        ) {
                            break 'worker;
                        }
                    }
                }
                // get_*, compact, set_model and the rest have no ACP answer
                // in this ticket.
                _ => {}
            }
        }
        if shut_down {
            cancel_permissions(&mut transport, &mut permissions, &mut events);
            break;
        }

        if active.is_none()
            && let Some(message) = queue.pop_front()
        {
            match begin_prompt(&mut transport, &session_id, &message, &capabilities) {
                Ok(run) => {
                    mapper.begin_turn();
                    active = Some(run);
                    if !events.send(AgentEvent::TurnStarted(json!({ "type": "agent_start" }))) {
                        break;
                    }
                }
                Err(error) => {
                    let text = format!("{label}: could not send the prompt: {error}");
                    if !events.send(AgentEvent::Notice(text)) {
                        break;
                    }
                    if !events.send(AgentEvent::TurnEnded(
                        json!({ "type": "agent_settled", "aborted": false }),
                    )) {
                        break;
                    }
                }
            }
        }

        let timeout = if active.is_some() {
            TURN_SLICE
        } else {
            IDLE_SLICE
        };
        match transport.poll(timeout) {
            Ok(incoming) => {
                for (method, params) in incoming.notifications {
                    for event in mapper.map_notification(&method, &params) {
                        if !events.send(event) {
                            break 'worker;
                        }
                    }
                }
                for request in incoming.requests {
                    let permission = match parse_permission(&request) {
                        Ok(permission) => permission,
                        Err(error) => {
                            let _ = transport.respond(request.id, cancelled_permission());
                            if !events.send(AgentEvent::Notice(format!(
                                "{label}: ignored a permission request: {error}"
                            ))) {
                                break 'worker;
                            }
                            continue;
                        }
                    };
                    // Outside a prompt turn there is no one to ask; the turn
                    // that would have consumed it is gone.
                    if active.is_none() {
                        let _ = transport.respond(permission.id, cancelled_permission());
                        continue;
                    }
                    permissions.push(permission.clone());
                    if !events.send(AgentEvent::PermissionRequest(permission)) {
                        break 'worker;
                    }
                }
            }
            Err(error) => {
                cancel_permissions(&mut transport, &mut permissions, &mut events);
                if active.is_some() {
                    for event in mapper.stop_stream() {
                        events.send(event);
                    }
                }
                exit = Some(describe_exit(error));
                break;
            }
        }

        let mut settlement = None;
        if let Some(run) = active.as_mut() {
            match response_outcome(run) {
                Some(Ok(result)) => settlement = Some(Settlement::Response(result)),
                Some(Err(message)) => settlement = Some(Settlement::Error(message)),
                None => {
                    let expired = run
                        .cancel_deadline
                        .is_some_and(|deadline| Instant::now() >= deadline);
                    if expired {
                        transport.abandon(run.id);
                        settlement = Some(Settlement::Cancelled);
                    }
                }
            }
        }
        let Some(settlement) = settlement else {
            continue;
        };
        // The prompt answer is final: nothing may stay blocked on a dialog.
        if !cancel_permissions(&mut transport, &mut permissions, &mut events) {
            break 'worker;
        }
        active = None;
        let events_for_turn = match settlement {
            Settlement::Response(result) => {
                let reason = result["stopReason"].as_str().unwrap_or("end_turn");
                mapper.finish_turn(reason)
            }
            Settlement::Error(message) => {
                let mut events_for_turn = Vec::new();
                if !capabilities.auth_methods.is_empty() && looks_like_auth_error(&message) {
                    events_for_turn.push(AgentEvent::AuthRequired(AuthRequired {
                        message: message.clone(),
                        methods: capabilities.auth_methods.clone(),
                    }));
                }
                let notice = format!("{label}: prompt failed: {message}");
                events_for_turn.extend(mapper.fail_turn(&notice, &message));
                events_for_turn
            }
            Settlement::Cancelled => mapper.cancel_turn(),
        };
        for event in events_for_turn {
            if !events.send(event) {
                break 'worker;
            }
        }
    }

    cancel_permissions(&mut transport, &mut permissions, &mut events);
    let tail = finish_connection(transport, &session_id, close_supported);
    if let Some((status, stderr_tail)) = exit {
        events.send(AgentEvent::Exited {
            status,
            stderr_tail: with_stderr(stderr_tail, &tail),
        });
    }
}

/// Ends the chat's session, then stops and reaps the child. `session/close`
/// is only sent when the agent advertised it.
fn finish_connection(mut transport: Transport, session_id: &str, close: bool) -> String {
    if close
        && let Err(error) = transport.notify("session/close", json!({ "sessionId": session_id }))
    {
        eprintln!("pi-gpui: could not close ACP session {session_id}: {error}");
    }
    transport.finish()
}

/// A session the handshake opened, with any history it replayed.
struct Opened {
    session_id: String,
    capabilities: InitializeResult,
    /// The session advertised modes (`availableModes`), so the chat may show
    /// a mode or thinking control.
    modes: bool,
    replay: Vec<AgentEvent>,
    /// Set when the requested session could not be loaded and a new one was
    /// started instead; the notice says why.
    notice: Option<String>,
    /// The provider and model the agent reported for this session.
    meta: SessionMeta,
    /// The initialize result said a provider must be configured.
    needs_auth: bool,
}

/// Why a session could not be opened.
enum OpenError {
    Failed(String),
    /// The agent's own auth flow can fix this.
    Auth(AuthRequired),
}

fn handshake(
    transport: &mut Transport,
    label: &str,
    workspace: &Path,
    requested_session: Option<&str>,
) -> Result<Opened, OpenError> {
    let cancelled = AtomicBool::new(false);
    let result = transport
        .request(
            "initialize",
            initialize_params(),
            HANDSHAKE_TIMEOUT,
            &cancelled,
        )
        .map_err(|error| OpenError::Failed(format!("{label} could not initialize: {error}")))?;
    let capabilities = InitializeResult::parse(&result).map_err(|error| {
        OpenError::Failed(format!(
            "{label} sent an invalid initialize result: {error}"
        ))
    })?;
    let needs_auth = capabilities.auth_required && !capabilities.auth_methods.is_empty();
    let mut notice = None;
    if let Some(session_id) = requested_session {
        let mut mapper = UpdateMapper::new(session_id.to_string());
        mapper.begin_replay();
        let mut replay = Vec::new();
        match load_session(transport, workspace, session_id, &mut mapper, &mut replay) {
            Ok((modes, result)) => {
                replay.extend(mapper.finish_replay());
                let meta = meta_after_open(
                    transport,
                    workspace,
                    session_id,
                    &capabilities,
                    &result,
                    &cancelled,
                );
                return Ok(Opened {
                    session_id: session_id.to_string(),
                    capabilities,
                    modes,
                    replay,
                    notice: None,
                    meta,
                    needs_auth,
                });
            }
            Err(error) => {
                if let Some(auth) = auth_needed(&capabilities, &error) {
                    return Err(OpenError::Auth(auth));
                }
                // A half-replayed history belongs to the failed load; drop it
                // and leave a usable empty session.
                notice = Some(format!(
                    "{label}: could not load session {session_id}: {error}. Started a new session."
                ));
            }
        }
    }
    let (session_id, modes, result) = match new_session(transport, label, workspace, &cancelled) {
        Ok(value) => value,
        Err(error) => {
            return Err(auth_needed(&capabilities, &error)
                .map_or_else(|| OpenError::Failed(error), OpenError::Auth));
        }
    };
    let meta = meta_after_open(
        transport,
        workspace,
        &session_id,
        &capabilities,
        &result,
        &cancelled,
    );
    Ok(Opened {
        session_id,
        capabilities,
        modes,
        replay: Vec::new(),
        notice,
        meta,
        needs_auth,
    })
}

/// The agent's own flow, when this failure is one it can fix.
fn auth_needed(capabilities: &InitializeResult, message: &str) -> Option<AuthRequired> {
    (!capabilities.auth_methods.is_empty() && looks_like_auth_error(message)).then(|| {
        AuthRequired {
            message: message.to_string(),
            methods: capabilities.auth_methods.clone(),
        }
    })
}

/// Whether an error means the agent has no provider, key or login yet. The
/// check is deliberately narrower than "mentions a provider": only the
/// agent's auth vocabulary counts, and it is used only when the agent
/// advertised auth methods.
pub(crate) fn looks_like_auth_error(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "authentication",
        "unauthenticated",
        "auth required",
        "not authenticated",
        "not logged in",
        "login required",
        "unauthorized",
        "api key",
        "api_key",
        "credential",
        "no provider",
        "provider and model",
        "resolve provider",
        "configuration value not found",
        "not configured",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// The session's provider and model: from the `session/new` or `session/load`
/// result when it carries them, otherwise from the agent's session list.
fn meta_after_open(
    transport: &mut Transport,
    workspace: &Path,
    session_id: &str,
    capabilities: &InitializeResult,
    result: &Value,
    cancelled: &AtomicBool,
) -> SessionMeta {
    let meta = parse_session_meta(result);
    if !meta.is_empty() || !capabilities.session_capabilities.list {
        return meta;
    }
    list_session_meta(transport, workspace, session_id, cancelled).unwrap_or_default()
}

/// `providerId`/`modelId` from `_meta`, or goose's `configOptions` (provider
/// and model entries with a `currentValue`).
pub(crate) fn parse_session_meta(value: &Value) -> SessionMeta {
    let meta = &value["_meta"];
    let mut session = SessionMeta {
        provider_id: meta["providerId"].as_str().map(str::to_string),
        model_id: meta["modelId"].as_str().map(str::to_string),
    };
    for option in value["configOptions"].as_array().into_iter().flatten() {
        let current = option["currentValue"]
            .as_str()
            .filter(|value| !value.trim().is_empty());
        match option["id"].as_str() {
            Some("provider") if session.provider_id.is_none() => {
                session.provider_id = current.map(str::to_string);
            }
            Some("model") if session.model_id.is_none() => {
                session.model_id = current.map(str::to_string);
            }
            _ => {}
        }
    }
    session
}

/// Finds `session_id` in `session/list` and reads its metadata. The list is
/// only a fallback: one page and a short timeout, so a failure leaves the
/// header without provider/model instead of delaying the chat.
fn list_session_meta(
    transport: &mut Transport,
    workspace: &Path,
    session_id: &str,
    cancelled: &AtomicBool,
) -> Option<SessionMeta> {
    let project = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let page = transport
        .request(
            "session/list",
            json!({ "cwd": project.to_string_lossy() }),
            META_TIMEOUT,
            cancelled,
        )
        .ok()?;
    for entry in page["sessions"].as_array().into_iter().flatten() {
        if entry["sessionId"].as_str() == Some(session_id) {
            return Some(parse_session_meta(entry));
        }
    }
    None
}

/// `session/load` with its replay: notifications are mapped while the answer
/// is pending, so the rows exist before the chat becomes usable.
fn load_session(
    transport: &mut Transport,
    workspace: &Path,
    session_id: &str,
    mapper: &mut UpdateMapper,
    replay: &mut Vec<AgentEvent>,
) -> Result<(bool, Value), String> {
    let (request_id, mut response) = transport
        .begin(
            "session/load",
            json!({
                "sessionId": session_id,
                "cwd": workspace.to_string_lossy(),
                "mcpServers": [],
            }),
        )
        .map_err(|error| error.to_string())?;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    loop {
        match response.try_recv() {
            Ok(Some(Ok(result))) => return Ok((advertises_modes(&result), result)),
            Ok(Some(Err(error))) => return Err(rpc_error_message(&error.error)),
            Ok(None) => {}
            Err(_) => return Err("the agent dropped the session/load request".to_string()),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            transport.abandon(request_id);
            return Err(format!(
                "no answer within {} s",
                HANDSHAKE_TIMEOUT.as_secs()
            ));
        }
        match transport.poll(remaining.min(TURN_SLICE)) {
            Ok(incoming) => {
                for (method, params) in incoming.notifications {
                    replay.extend(mapper.map_notification(&method, &params));
                }
                // There is no turn to ask about permissions while loading; a
                // request from the agent is refused so it cannot block.
                for request in incoming.requests {
                    let _ = transport.respond(request.id, cancelled_permission());
                }
            }
            Err(error) => {
                transport.abandon(request_id);
                return Err(error.to_string());
            }
        }
    }
}

fn new_session(
    transport: &mut Transport,
    label: &str,
    workspace: &Path,
    cancelled: &AtomicBool,
) -> Result<(String, bool, Value), String> {
    let result = transport
        .request(
            "session/new",
            json!({
                "cwd": workspace.to_string_lossy(),
                "mcpServers": [],
            }),
            HANDSHAKE_TIMEOUT,
            cancelled,
        )
        .map_err(|error| match &error {
            AcpError::Remote { error, .. } => {
                format!(
                    "{label} could not open a session: {}",
                    rpc_error_message(error)
                )
            }
            _ => format!("{label} could not open a session: {error}"),
        })?;
    let session_id = result["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| format!("{label} did not return a session id"))?
        .to_string();
    Ok((session_id, advertises_modes(&result), result))
}

/// Whether a `session/new` or `session/load` answer offers modes to switch.
fn advertises_modes(result: &Value) -> bool {
    result["modes"]["availableModes"]
        .as_array()
        .is_some_and(|modes| !modes.is_empty())
}

fn describe_exit(error: AcpError) -> (Option<std::process::ExitStatus>, String) {
    match error {
        AcpError::Exited {
            status,
            stderr_tail,
            detail,
        } => (status, with_detail(stderr_tail, detail)),
        other => (None, other.to_string()),
    }
}

fn with_detail(mut text: String, detail: Option<String>) -> String {
    if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&detail);
    }
    text
}

fn with_stderr(mut text: String, stderr: &str) -> String {
    let stderr = stderr.trim();
    if !stderr.is_empty() && !text.contains(stderr) {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(stderr);
    }
    text
}

fn begin_prompt(
    transport: &mut Transport,
    session_id: &str,
    message: &str,
    capabilities: &InitializeResult,
) -> Result<PromptRun, String> {
    let blocks = prompt_blocks(message, capabilities.prompt_capabilities.image);
    let (id, response) = transport
        .begin(
            "session/prompt",
            json!({
                "sessionId": session_id,
                "prompt": blocks,
            }),
        )
        .map_err(|error| error.to_string())?;
    Ok(PromptRun {
        id,
        response,
        cancel_sent: false,
        cancel_deadline: None,
    })
}

fn response_outcome(run: &mut PromptRun) -> Option<Result<Value, String>> {
    match run.response.try_recv() {
        Ok(Some(Ok(result))) => Some(Ok(result)),
        Ok(Some(Err(error))) => Some(Err(rpc_error_message(&error.error))),
        Ok(None) => None,
        Err(_) => Some(Err("the agent dropped the prompt request".to_string())),
    }
}

fn rpc_error_message(error: &Value) -> String {
    let message = error["message"]
        .as_str()
        .unwrap_or("the agent refused the request");
    match &error["data"] {
        Value::Null => message.to_string(),
        data => format!("{message} ({data})"),
    }
}

/// Content blocks for one prompt: the text, then the images its paths name.
/// Images need `promptCapabilities.image`; a path that cannot be read is
/// skipped, because a missing attachment must not fail the turn.
pub(crate) fn prompt_blocks(message: &str, images: bool) -> Vec<Value> {
    let mut blocks = vec![json!({ "type": "text", "text": message })];
    if !images {
        return blocks;
    }
    for path in attachments::image_paths_in(message) {
        let Some(mime_type) = image_mime(&path) else {
            continue;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            eprintln!("pi-gpui: could not read an attachment: {}", path.display());
            continue;
        };
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        blocks.push(json!({
            "type": "image",
            "data": data,
            "mimeType": mime_type,
        }));
    }
    blocks
}

fn image_mime(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "tiff" => Some("image/tiff"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

/// True for the updates that belong to a prompt turn. Usage and command
/// updates may arrive outside one.
fn update_is_turn(update: &Value) -> bool {
    matches!(
        update["sessionUpdate"].as_str(),
        Some(
            "user_message_chunk"
                | "agent_message_chunk"
                | "agent_thought_chunk"
                | "tool_call"
                | "tool_call_update"
                | "plan"
        )
    )
}

fn settled(aborted: bool) -> Value {
    json!({ "type": "agent_settled", "aborted": aborted })
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|age| age.as_millis() as i64)
        .unwrap_or_default()
}

#[derive(Default)]
enum Block {
    #[default]
    Empty,
    Text(String),
    Thinking(String),
}

#[derive(Default)]
struct AssistantMessage {
    blocks: Vec<Block>,
    thinking_started: bool,
}

struct ToolState {
    args: Value,
    started: Instant,
    live_output: String,
}

/// ACP `session/update` → the app's records. Pure, so fixtures drive it.
pub(crate) struct UpdateMapper {
    session_id: String,
    in_turn: bool,
    /// `session/load` is replaying history: turn updates are accepted and
    /// user chunks become user rows.
    replaying: bool,
    /// Text of the user message being replayed; flushed before the next row.
    replay_user: String,
    assistant: Option<AssistantMessage>,
    tools: HashMap<String, ToolState>,
    plan_number: u64,
}

impl UpdateMapper {
    pub(crate) fn new(session_id: String) -> Self {
        Self {
            session_id,
            in_turn: false,
            replaying: false,
            replay_user: String::new(),
            assistant: None,
            tools: HashMap::new(),
            plan_number: 0,
        }
    }

    /// A prompt starts: turn updates are accepted again and stale tools go.
    pub(crate) fn begin_turn(&mut self) {
        self.in_turn = true;
        self.replaying = false;
        self.replay_user.clear();
        self.tools.clear();
    }

    /// `session/load` starts: history updates are mapped until
    /// [`finish_replay`](Self::finish_replay).
    pub(crate) fn begin_replay(&mut self) {
        self.replaying = true;
        self.replay_user.clear();
        self.tools.clear();
    }

    /// The load answer arrived: flush the last user message and close the
    /// last assistant message so no row streams forever.
    pub(crate) fn finish_replay(&mut self) -> Vec<AgentEvent> {
        self.replaying = false;
        let mut events = self.flush_replay_user();
        events.extend(self.close_open_tools(false, None));
        events.extend(self.end_assistant("end_turn", None));
        events
    }

    /// Maps one JSON-RPC notification. Only `session/update` for this session
    /// is understood; turn updates outside a prompt are dropped.
    pub(crate) fn map_notification(&mut self, method: &str, params: &Value) -> Vec<AgentEvent> {
        if method != "session/update" {
            eprintln!("pi-gpui: ACP: ignoring notification {method}");
            return Vec::new();
        }
        if params["sessionId"].as_str() != Some(self.session_id.as_str()) {
            return Vec::new();
        }
        let update = &params["update"];
        if !self.in_turn && !self.replaying && update_is_turn(update) {
            return Vec::new();
        }
        self.map_update(update)
    }

    /// Maps one `session/update` object.
    pub(crate) fn map_update(&mut self, update: &Value) -> Vec<AgentEvent> {
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        let mut events = if kind == "user_message_chunk" {
            self.user_chunk(&update["content"])
        } else {
            self.flush_replay_user()
        };
        events.extend(match kind {
            "agent_message_chunk" => self.chunk(&update["content"], false),
            "agent_thought_chunk" => self.chunk(&update["content"], true),
            "tool_call" => self.tool_start(update),
            "tool_call_update" => self.tool_update(update),
            "plan" => self.plan(update),
            "available_commands_update" => self.commands(update),
            "usage_update" => self.usage(update),
            // Live turns show the user's own row from the composer; the mode
            // picker is out of scope.
            "user_message_chunk" | "current_mode_update" | "session_info_update" => Vec::new(),
            other => {
                eprintln!("pi-gpui: ACP: ignoring session update {other}");
                Vec::new()
            }
        });
        events
    }

    /// Replayed user text becomes one user row; consecutive chunks join.
    fn user_chunk(&mut self, content: &Value) -> Vec<AgentEvent> {
        if !self.replaying || content["type"].as_str() != Some("text") {
            return Vec::new();
        }
        self.replay_user
            .push_str(content["text"].as_str().unwrap_or_default());
        Vec::new()
    }

    fn flush_replay_user(&mut self) -> Vec<AgentEvent> {
        if self.replay_user.is_empty() {
            return Vec::new();
        }
        let text = std::mem::take(&mut self.replay_user);
        vec![AgentEvent::UserMessage(json!({
            "type": "message",
            "message": {
                "role": "user",
                "timestamp": now_ms(),
                "content": [{ "type": "text", "text": text }],
            },
        }))]
    }

    fn chunk(&mut self, content: &Value, thought: bool) -> Vec<AgentEvent> {
        if content["type"].as_str() != Some("text") {
            return Vec::new();
        }
        let text = content["text"].as_str().unwrap_or_default();
        if text.is_empty() {
            return Vec::new();
        }
        let mut events = Vec::new();
        if self.assistant.is_none() {
            self.assistant = Some(AssistantMessage::default());
            events.push(AgentEvent::AssistantStarted(json!({
                "type": "message_start",
                "message": { "role": "assistant", "timestamp": now_ms() },
            })));
        }
        let assistant = self.assistant.as_mut().expect("just started");
        if thought && !assistant.thinking_started {
            assistant.thinking_started = true;
            events.push(AgentEvent::AssistantUpdate(json!({
                "type": "message_update",
                "assistantMessageEvent": { "type": "thinking_start" },
            })));
        }
        if thought {
            match assistant.blocks.last_mut() {
                Some(Block::Thinking(existing)) => existing.push_str(text),
                _ => assistant.blocks.push(Block::Thinking(text.to_string())),
            }
        } else {
            match assistant.blocks.last_mut() {
                Some(Block::Text(existing)) => existing.push_str(text),
                _ => assistant.blocks.push(Block::Text(text.to_string())),
            }
        }
        events.push(AgentEvent::AssistantUpdate(json!({
            "type": "message_update",
            "assistantMessageEvent": {
                "type": if thought { "thinking_delta" } else { "text_delta" },
                "delta": text,
            },
        })));
        events
    }

    fn tool_start(&mut self, update: &Value) -> Vec<AgentEvent> {
        let id = update["toolCallId"].as_str().unwrap_or_default();
        if id.is_empty() {
            return Vec::new();
        }
        // A tool call ends the assistant message it followed, as pi's
        // `toolUse` message end does.
        let mut events = self.end_assistant("toolUse", None);
        let name = tool_name(update);
        let args = update.get("rawInput").cloned().unwrap_or(Value::Null);
        self.tools.insert(
            id.to_string(),
            ToolState {
                args: args.clone(),
                started: Instant::now(),
                live_output: String::new(),
            },
        );
        events.push(AgentEvent::ToolStarted(json!({
            "type": "tool_execution_start",
            "toolCallId": id,
            "toolName": name,
            "args": args,
        })));
        if is_finished(update) {
            events.extend(self.end_tool(id, update));
        } else {
            events.extend(self.tool_progress(id, update));
        }
        events
    }

    fn tool_update(&mut self, update: &Value) -> Vec<AgentEvent> {
        let id = update["toolCallId"].as_str().unwrap_or_default();
        if id.is_empty() {
            return Vec::new();
        }
        // Some agents announce a call only through its first update.
        if !self.tools.contains_key(id) {
            return self.tool_start(update);
        }
        if is_finished(update) {
            self.end_tool(id, update)
        } else {
            self.tool_progress(id, update)
        }
    }

    fn tool_progress(&mut self, id: &str, update: &Value) -> Vec<AgentEvent> {
        let Some(call) = self.tools.get_mut(id) else {
            return Vec::new();
        };
        // goose sends each live chunk once, so keep the earlier ones.
        let blocks = if let Some(delta) = live_output_text(update) {
            call.live_output.push_str(&delta);
            vec![json!({ "type": "text", "text": call.live_output.clone() })]
        } else {
            tool_blocks(update)
        };
        if blocks.is_empty() {
            return Vec::new();
        }
        let args = call.args.clone();
        vec![AgentEvent::ToolUpdated(json!({
            "type": "tool_execution_update",
            "toolCallId": id,
            "args": args,
            "partialResult": { "content": blocks },
        }))]
    }

    fn end_tool(&mut self, id: &str, update: &Value) -> Vec<AgentEvent> {
        let Some(call) = self.tools.remove(id) else {
            return Vec::new();
        };
        let mut blocks = tool_blocks(update);
        if blocks.is_empty() && !call.live_output.is_empty() {
            blocks.push(json!({ "type": "text", "text": call.live_output }));
        }
        let failed = update["status"].as_str() == Some("failed")
            || update["isError"].as_bool() == Some(true)
            || update["rawOutput"]["exit_code"]
                .as_i64()
                .is_some_and(|code| code != 0);
        let duration_ms = call.started.elapsed().as_millis() as u64;
        vec![AgentEvent::ToolEnded(json!({
            "type": "tool_execution_end",
            "toolCallId": id,
            "args": call.args,
            "result": { "content": blocks },
            "isError": failed,
            "durationMs": duration_ms,
        }))]
    }

    fn plan(&mut self, update: &Value) -> Vec<AgentEvent> {
        let todos: Vec<Value> = update["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|entry| {
                json!({
                    "content": entry["content"].as_str().unwrap_or_default(),
                    "status": entry["status"].as_str().unwrap_or("pending"),
                })
            })
            .collect();
        self.plan_number += 1;
        // The task list above the composer is the app's plan block; the
        // extension publishes it as `setStatus` with a JSON array.
        vec![AgentEvent::UiRequest(json!({
            "type": "extension_ui_request",
            "id": format!("acp-plan-{}", self.plan_number),
            "method": "setStatus",
            "statusKey": "pi-gpui:todos",
            "statusText": Value::Array(todos).to_string(),
        }))]
    }

    fn commands(&mut self, update: &Value) -> Vec<AgentEvent> {
        let commands: Vec<Value> = update["availableCommands"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|command| {
                let name = command["name"].as_str()?.trim_start_matches('/');
                Some(json!({
                    "name": name,
                    "description": command["description"].as_str().unwrap_or_default(),
                }))
            })
            .collect();
        vec![AgentEvent::Commands(json!({ "commands": commands }))]
    }

    fn usage(&mut self, update: &Value) -> Vec<AgentEvent> {
        let cost = update["cost"]
            .as_f64()
            .or_else(|| update["cost"]["amount"].as_f64());
        vec![AgentEvent::Usage(json!({
            "used": update["used"].as_u64(),
            "size": update["size"].as_u64(),
            "cost": cost,
        }))]
    }

    /// Ends the active assistant message, if any, with a final content list.
    fn end_assistant(&mut self, stop_reason: &str, error: Option<&str>) -> Vec<AgentEvent> {
        let Some(assistant) = self.assistant.take() else {
            return Vec::new();
        };
        if assistant.blocks.is_empty() {
            return Vec::new();
        }
        let content: Vec<Value> = assistant
            .blocks
            .into_iter()
            .filter_map(|block| match block {
                Block::Text(text) => Some(json!({ "type": "text", "text": text })),
                Block::Thinking(thinking) => {
                    Some(json!({ "type": "thinking", "thinking": thinking }))
                }
                Block::Empty => None,
            })
            .collect();
        let mut message = json!({
            "role": "assistant",
            "stopReason": stop_reason,
            "content": content,
        });
        if let Some(error) = error {
            message["errorMessage"] = json!(error);
        }
        vec![AgentEvent::AssistantEnded(json!({
            "type": "message_end",
            "message": message,
        }))]
    }

    /// The prompt answer arrived: end the message and the turn.
    pub(crate) fn finish_turn(&mut self, stop_reason: &str) -> Vec<AgentEvent> {
        self.in_turn = false;
        let (reason, aborted, error) = map_stop_reason(stop_reason);
        let mut events = self.close_open_tools(false, None);
        events.extend(self.end_assistant(reason, error.as_deref()));
        events.push(AgentEvent::TurnEnded(settled(aborted)));
        events
    }

    /// The prompt answer is an error, but the agent keeps running.
    pub(crate) fn fail_turn(&mut self, notice: &str, error: &str) -> Vec<AgentEvent> {
        self.in_turn = false;
        let mut events = self.close_open_tools(true, Some("The prompt failed."));
        events.extend(self.end_assistant("error", Some(error)));
        events.push(AgentEvent::Notice(notice.to_string()));
        events.push(AgentEvent::TurnEnded(settled(false)));
        events
    }

    /// Stop was pressed and the answer did not come back in time.
    pub(crate) fn cancel_turn(&mut self) -> Vec<AgentEvent> {
        let mut events = self.stop_stream();
        events.push(AgentEvent::TurnEnded(settled(true)));
        events
    }

    /// Ends the streaming message and every open tool without a turn end.
    /// Used by a cancel fallback and when the agent goes away.
    pub(crate) fn stop_stream(&mut self) -> Vec<AgentEvent> {
        self.in_turn = false;
        let mut events = self.close_open_tools(true, Some("Cancelled."));
        events.extend(self.end_assistant("aborted", None));
        events
    }

    /// Closes tool rows the agent never finished, so no spinner outlives the
    /// turn. `text` is the output shown for the missing result.
    fn close_open_tools(&mut self, is_error: bool, text: Option<&str>) -> Vec<AgentEvent> {
        let ids: Vec<String> = self.tools.keys().cloned().collect();
        let mut events = Vec::new();
        for id in ids {
            let Some(call) = self.tools.remove(&id) else {
                continue;
            };
            let content = match text {
                Some(text) => vec![json!({ "type": "text", "text": text })],
                None if !call.live_output.is_empty() => {
                    vec![json!({ "type": "text", "text": call.live_output })]
                }
                None => Vec::new(),
            };
            events.push(AgentEvent::ToolEnded(json!({
                "type": "tool_execution_end",
                "toolCallId": id,
                "args": call.args,
                "result": { "content": content },
                "isError": is_error,
                "durationMs": call.started.elapsed().as_millis() as u64,
            })));
        }
        events
    }
}

/// ACP stop reasons → pi's stop reasons. Cancellation also settles the turn
/// as aborted so the queue and the Stop button reset.
fn map_stop_reason(reason: &str) -> (&'static str, bool, Option<String>) {
    match reason {
        "cancelled" => ("aborted", true, None),
        "max_tokens" => ("length", false, None),
        "refusal" => (
            "error",
            false,
            Some("The agent refused the request.".to_string()),
        ),
        _ => ("stop", false, None),
    }
}

fn is_finished(update: &Value) -> bool {
    matches!(update["status"].as_str(), Some("completed" | "failed"))
}

fn tool_name(update: &Value) -> String {
    update["title"]
        .as_str()
        .filter(|title| !title.trim().is_empty())
        .or_else(|| update["kind"].as_str())
        .unwrap_or("tool")
        .to_string()
}

/// The app's content blocks for a tool update: text, diffs and images the
/// transcript already knows how to draw.
fn tool_blocks(update: &Value) -> Vec<Value> {
    let mut blocks = Vec::new();
    if let Some(content) = update["content"].as_array() {
        for item in content {
            match item["type"].as_str() {
                Some("content") => {
                    if let Some(block) = item.get("content") {
                        push_tool_block(block, &mut blocks);
                    }
                }
                Some("text") => push_tool_block(item, &mut blocks),
                Some("diff") => {
                    let path = item["path"].as_str().unwrap_or_default();
                    let old = item["oldText"].as_str().unwrap_or_default();
                    let new = item["newText"].as_str().unwrap_or_default();
                    let mut text = path.to_string();
                    if !old.is_empty() {
                        text.push_str("\n--- old\n");
                        text.push_str(old);
                    }
                    if !new.is_empty() {
                        text.push_str("\n+++ new\n");
                        text.push_str(new);
                    }
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                // A terminal handle needs the terminal delegation the client
                // does not advertise.
                _ => {}
            }
        }
    }
    if blocks.is_empty()
        && let Some(text) =
            raw_output_text(&update["rawOutput"]).or_else(|| live_output_text(update))
    {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    blocks
}

fn push_tool_block(block: &Value, blocks: &mut Vec<Value>) {
    match block["type"].as_str() {
        Some("text") => {
            if let Some(text) = block["text"].as_str().filter(|text| !text.is_empty()) {
                blocks.push(json!({ "type": "text", "text": text }));
            }
        }
        Some("image") if block["data"].is_string() && block["mimeType"].is_string() => {
            blocks.push(block.clone());
        }
        _ => {}
    }
}

fn raw_output_text(output: &Value) -> Option<String> {
    match output {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Object(map) => {
            let mut parts = Vec::new();
            for key in ["stdout", "stderr", "output", "text"] {
                if let Some(text) = map.get(key).and_then(Value::as_str)
                    && !text.is_empty()
                {
                    parts.push(text.to_string());
                }
            }
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        _ => None,
    }
}

/// goose streams a tool's live output in `_meta.goose.toolNotification`;
/// other agents put it in `content` or `rawOutput`, handled above.
fn live_output_text(update: &Value) -> Option<String> {
    let notification = &update["_meta"]["goose"]["toolNotification"];
    if notification["type"].as_str() != Some("live_output") {
        return None;
    }
    let mut text = String::new();
    for chunk in notification["params"]["chunks"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(output) = chunk["output"].as_str() {
            text.push_str(output);
        }
    }
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_errors_are_recognized_by_the_agents_own_words() {
        assert!(looks_like_auth_error(
            "Internal error (Failed to resolve provider and model: Configuration value not found: GOOSE_PROVIDER)"
        ));
        assert!(looks_like_auth_error("Authentication required"));
        assert!(looks_like_auth_error("not logged in"));
        assert!(looks_like_auth_error("missing API key for openai"));
        assert!(!looks_like_auth_error(
            "the agent dropped the prompt request"
        ));
        assert!(!looks_like_auth_error("provider returned 500"));
        assert!(!looks_like_auth_error("authoring a plan failed"));
    }

    #[test]
    fn provider_and_model_come_from_config_options_or_session_meta() {
        let from_options = parse_session_meta(&json!({
            "sessionId": "s1",
            "configOptions": [
                { "id": "provider", "currentValue": "openai" },
                { "id": "model", "currentValue": "deepseek-v4.1" },
                { "id": "other", "currentValue": "ignored" }
            ]
        }));
        assert_eq!(from_options.provider_id.as_deref(), Some("openai"));
        assert_eq!(from_options.model_id.as_deref(), Some("deepseek-v4.1"));
        assert_eq!(
            from_options.label().as_deref(),
            Some("openai/deepseek-v4.1")
        );

        let from_meta = parse_session_meta(&json!({
            "sessionId": "s1",
            "_meta": { "providerId": "anthropic", "modelId": "claude-sonnet-4" }
        }));
        assert_eq!(from_meta.provider_id.as_deref(), Some("anthropic"));
        assert_eq!(from_meta.model_id.as_deref(), Some("claude-sonnet-4"));

        // `_meta` wins over a config option that repeats it.
        let both = parse_session_meta(&json!({
            "_meta": { "providerId": "anthropic", "modelId": "claude" },
            "configOptions": [{ "id": "provider", "currentValue": "openai" }]
        }));
        assert_eq!(both.provider_id.as_deref(), Some("anthropic"));
        assert_eq!(both.model_id.as_deref(), Some("claude"));

        assert!(parse_session_meta(&json!({ "sessionId": "s1" })).is_empty());
    }

    fn mapper() -> UpdateMapper {
        let mut mapper = UpdateMapper::new("s1".to_string());
        mapper.begin_turn();
        mapper
    }

    fn notification(update: Value) -> Value {
        json!({ "sessionId": "s1", "update": update })
    }

    fn send(mapper: &mut UpdateMapper, update: Value) -> Vec<AgentEvent> {
        mapper.map_notification("session/update", &notification(update))
    }

    fn message_chunk(text: &str) -> Value {
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
        })
    }

    fn thought_chunk(text: &str) -> Value {
        json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": text },
        })
    }

    fn tool_call(id: &str) -> Value {
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": id,
            "title": "shell · echo hello",
            "rawInput": { "command": "echo hello" },
        })
    }

    #[test]
    fn only_a_session_with_modes_turns_on_the_thinking_control() {
        assert!(!advertises_modes(&json!({})));
        assert!(!advertises_modes(
            &json!({ "modes": { "availableModes": [] } })
        ));
        assert!(advertises_modes(&json!({
            "modes": { "availableModes": [{ "id": "auto", "name": "Auto" }] }
        })));
    }

    fn temp_image() -> std::path::PathBuf {
        use std::sync::atomic::AtomicU64;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |age| age.as_nanos());
        std::env::temp_dir().join(format!(
            "pi-gpui-acp-image-{}-{nanos}-{}.png",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn agent_chunks_start_the_message_and_append_text() {
        let mut mapper = mapper();
        let events = send(&mut mapper, message_chunk("Hel"));
        assert!(matches!(events[0], AgentEvent::AssistantStarted(_)));
        let AgentEvent::AssistantStarted(start) = &events[0] else {
            unreachable!()
        };
        assert_eq!(start["message"]["role"], "assistant");
        assert!(start["message"]["timestamp"].as_i64().is_some());
        assert_eq!(
            events[1].record().unwrap()["assistantMessageEvent"]["delta"],
            "Hel"
        );

        let events = send(&mut mapper, message_chunk("lo"));
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].record().unwrap()["assistantMessageEvent"]["delta"],
            "lo"
        );
        assert_eq!(
            events[0].record().unwrap()["assistantMessageEvent"]["type"],
            "text_delta"
        );
    }

    #[test]
    fn thought_chunks_become_thinking_updates() {
        let mut mapper = mapper();
        let events = send(&mut mapper, thought_chunk("plan"));
        assert_eq!(events.len(), 3);
        assert!(matches!(events[0], AgentEvent::AssistantStarted(_)));
        assert_eq!(
            events[1].record().unwrap()["assistantMessageEvent"]["type"],
            "thinking_start"
        );
        assert_eq!(
            events[2].record().unwrap()["assistantMessageEvent"]["type"],
            "thinking_delta"
        );

        let events = send(&mut mapper, thought_chunk(" more"));
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].record().unwrap()["assistantMessageEvent"]["type"],
            "thinking_delta"
        );
    }

    #[test]
    fn a_tool_call_ends_the_text_before_it_and_starts_a_row() {
        let mut mapper = mapper();
        send(&mut mapper, message_chunk("running"));
        let events = send(&mut mapper, tool_call("call-1"));
        assert_eq!(events.len(), 2);
        let AgentEvent::AssistantEnded(end) = &events[0] else {
            panic!("expected the assistant message to end")
        };
        assert_eq!(end["message"]["stopReason"], "toolUse");
        assert_eq!(end["message"]["content"][0]["text"], "running");
        let AgentEvent::ToolStarted(start) = &events[1] else {
            panic!("expected a tool start")
        };
        assert_eq!(start["toolCallId"], "call-1");
        assert_eq!(start["toolName"], "shell · echo hello");
        assert_eq!(start["args"]["command"], "echo hello");
    }

    #[test]
    fn tool_progress_uses_content_and_goose_live_output() {
        let mut mapper = mapper();
        send(&mut mapper, tool_call("call-1"));

        let events = send(
            &mut mapper,
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "status": "in_progress",
                "content": [{ "type": "content", "content": { "type": "text", "text": "first" } }],
            }),
        );
        let AgentEvent::ToolUpdated(update) = &events[0] else {
            panic!("expected a tool update")
        };
        assert_eq!(update["partialResult"]["content"][0]["text"], "first");

        let events = send(
            &mut mapper,
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "status": "in_progress",
                "_meta": { "goose": { "toolNotification": {
                    "type": "live_output",
                    "params": { "chunks": [{ "output": "live\n" }] },
                } } },
            }),
        );
        let AgentEvent::ToolUpdated(update) = &events[0] else {
            panic!("expected a tool update")
        };
        assert_eq!(update["partialResult"]["content"][0]["text"], "live\n");
        let events = send(
            &mut mapper,
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "status": "in_progress",
                "_meta": { "goose": { "toolNotification": {
                    "type": "live_output",
                    "params": { "chunks": [{ "output": "more\n" }] },
                } } },
            }),
        );
        let AgentEvent::ToolUpdated(update) = &events[0] else {
            panic!("expected a tool update")
        };
        assert_eq!(
            update["partialResult"]["content"][0]["text"],
            "live\nmore\n"
        );
    }

    #[test]
    fn a_completed_tool_ends_with_its_output_and_duration() {
        let mut mapper = mapper();
        send(&mut mapper, tool_call("call-1"));
        let events = send(
            &mut mapper,
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "status": "completed",
                "content": [{ "type": "content", "content": { "type": "text", "text": "hello" } }],
                "rawOutput": { "stdout": "hello", "stderr": "", "exit_code": 0 },
            }),
        );
        let AgentEvent::ToolEnded(end) = &events[0] else {
            panic!("expected a tool end")
        };
        assert_eq!(end["result"]["content"][0]["text"], "hello");
        assert_eq!(end["isError"], false);
        assert!(end["durationMs"].as_u64().is_some());
    }

    #[test]
    fn a_failed_tool_is_an_error_and_a_nonzero_exit_fails_too() {
        let mut mapper = mapper();
        send(&mut mapper, tool_call("call-1"));
        let events = send(
            &mut mapper,
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "status": "failed",
                "rawOutput": { "stdout": "", "stderr": "bad", "exit_code": 2 },
            }),
        );
        let AgentEvent::ToolEnded(end) = &events[0] else {
            panic!("expected a tool end")
        };
        assert_eq!(end["isError"], true);
        assert_eq!(end["result"]["content"][0]["text"], "bad");
    }

    #[test]
    fn a_plan_updates_the_task_list() {
        let mut mapper = mapper();
        let events = send(
            &mut mapper,
            json!({
                "sessionUpdate": "plan",
                "entries": [
                    { "content": "read", "priority": "high", "status": "completed" },
                    { "content": "edit", "priority": "medium", "status": "in_progress" },
                ],
            }),
        );
        let AgentEvent::UiRequest(record) = &events[0] else {
            panic!("expected a status request")
        };
        assert_eq!(record["method"], "setStatus");
        assert_eq!(record["statusKey"], "pi-gpui:todos");
        let tasks: Vec<Value> =
            serde_json::from_str(record["statusText"].as_str().unwrap()).unwrap();
        assert_eq!(tasks[0]["content"], "read");
        assert_eq!(tasks[1]["status"], "in_progress");
    }

    #[test]
    fn available_commands_and_usage_update_arrive_outside_turns_too() {
        let mut mapper = UpdateMapper::new("s1".to_string());
        let events = send(
            &mut mapper,
            json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    { "name": "/compact", "description": "Compact" },
                    { "name": "clear", "description": "Clear" },
                ],
            }),
        );
        let AgentEvent::Commands(commands) = &events[0] else {
            panic!("expected commands")
        };
        assert_eq!(commands["commands"][0]["name"], "compact");
        assert_eq!(commands["commands"][1]["description"], "Clear");

        let events = send(
            &mut mapper,
            json!({ "sessionUpdate": "usage_update", "used": 12, "size": 100 }),
        );
        let AgentEvent::Usage(usage) = &events[0] else {
            panic!("expected usage")
        };
        assert_eq!(usage["used"], 12);
        assert_eq!(usage["size"], 100);
        assert!(usage["cost"].is_null());
    }

    #[test]
    fn current_mode_user_chunks_and_unknown_updates_are_ignored() {
        let mut mapper = mapper();
        for update in [
            json!({ "sessionUpdate": "current_mode_update", "currentModeId": "auto" }),
            json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "text", "text": "x" } }),
            json!({ "sessionUpdate": "session_info_update", "title": "x" }),
            json!({ "sessionUpdate": "mystery_update" }),
        ] {
            assert!(send(&mut mapper, update).is_empty());
        }
        // Notifications for other sessions and other methods are ignored.
        assert!(
            mapper
                .map_notification(
                    "session/update",
                    &json!({ "sessionId": "other", "update": message_chunk("x") })
                )
                .is_empty()
        );
        assert!(
            mapper
                .map_notification("other/notification", &json!({}))
                .is_empty()
        );
    }

    #[test]
    fn turn_updates_outside_a_prompt_are_dropped() {
        let mut mapper = UpdateMapper::new("s1".to_string());
        assert!(send(&mut mapper, message_chunk("late")).is_empty());
        assert!(
            !send(
                &mut mapper,
                json!({ "sessionUpdate": "usage_update", "used": 1, "size": 2 })
            )
            .is_empty()
        );
    }

    #[test]
    fn stop_reasons_map_to_the_apps_reasons() {
        let cases = [
            ("end_turn", "stop", false, None),
            ("max_tokens", "length", false, None),
            ("max_turn_requests", "stop", false, None),
            (
                "refusal",
                "error",
                false,
                Some("The agent refused the request."),
            ),
            ("cancelled", "aborted", true, None),
        ];
        for (acp, reason, aborted, error) in cases {
            let mut mapper = mapper();
            send(&mut mapper, message_chunk("text"));
            let events = mapper.finish_turn(acp);
            let AgentEvent::AssistantEnded(end) = &events[0] else {
                panic!("expected an assistant end for {acp}")
            };
            assert_eq!(end["message"]["stopReason"], reason, "{acp}");
            assert_eq!(
                end["message"].get("errorMessage").and_then(Value::as_str),
                error,
                "{acp}"
            );
            let AgentEvent::TurnEnded(turn) = &events[1] else {
                panic!("expected a turn end for {acp}")
            };
            assert_eq!(turn["type"], "agent_settled");
            assert_eq!(turn["aborted"], aborted, "{acp}");
        }
    }

    #[test]
    fn an_error_answer_settles_the_turn_with_a_notice() {
        let mut mapper = mapper();
        send(&mut mapper, message_chunk("half"));
        let events = mapper.fail_turn("goose: prompt failed: boom", "boom");
        assert!(matches!(events[0], AgentEvent::AssistantEnded(_)));
        let AgentEvent::Notice(notice) = &events[1] else {
            panic!("expected a notice")
        };
        assert_eq!(notice, "goose: prompt failed: boom");
        let AgentEvent::TurnEnded(turn) = &events[2] else {
            panic!("expected a turn end")
        };
        assert_eq!(turn["aborted"], false);
        let AgentEvent::AssistantEnded(end) = &events[0] else {
            unreachable!()
        };
        assert_eq!(end["message"]["stopReason"], "error");
        assert_eq!(end["message"]["errorMessage"], "boom");
    }

    #[test]
    fn cancel_settles_even_without_a_prompt_answer() {
        let mut mapper = mapper();
        send(&mut mapper, message_chunk("half"));
        send(&mut mapper, tool_call("call-1"));
        send(&mut mapper, message_chunk("after the tool"));
        let events = mapper.cancel_turn();
        let AgentEvent::ToolEnded(tool) = &events[0] else {
            panic!("the open tool row must not keep its spinner")
        };
        assert_eq!(tool["isError"], true);
        assert_eq!(tool["result"]["content"][0]["text"], "Cancelled.");
        let AgentEvent::AssistantEnded(end) = &events[1] else {
            panic!("expected an assistant end")
        };
        assert_eq!(end["message"]["stopReason"], "aborted");
        let AgentEvent::TurnEnded(turn) = &events[2] else {
            panic!("expected a turn end")
        };
        assert_eq!(turn["aborted"], true);
        // Late updates after the fallback do not open a new row.
        assert!(send(&mut mapper, message_chunk("late")).is_empty());
    }

    #[test]
    fn an_agent_exit_before_the_end_stops_the_streaming_row() {
        let mut mapper = mapper();
        send(&mut mapper, message_chunk("half"));
        send(&mut mapper, tool_call("call-1"));
        send(&mut mapper, message_chunk("after the tool"));
        let events = mapper.stop_stream();
        assert!(matches!(events[0], AgentEvent::ToolEnded(_)));
        let AgentEvent::AssistantEnded(end) = &events[1] else {
            panic!("expected an assistant end")
        };
        assert_eq!(end["message"]["stopReason"], "aborted");
    }

    #[test]
    fn a_prompt_is_text_then_readable_images() {
        let blocks = prompt_blocks("hello", false);
        assert_eq!(blocks, vec![json!({ "type": "text", "text": "hello" })]);

        let path = temp_image();
        std::fs::write(&path, [0x89, b'P', b'N', b'G']).unwrap();
        let message = format!("see {}", path.display());
        let blocks = prompt_blocks(&message, true);
        let _ = std::fs::remove_file(&path);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert_eq!(blocks[1]["data"], "iVBORw==");
    }

    #[test]
    fn a_prompt_without_image_capability_omits_images() {
        let path = temp_image();
        std::fs::write(&path, b"png").unwrap();
        let message = format!("see {}", path.display());
        let blocks = prompt_blocks(&message, false);
        let _ = std::fs::remove_file(&path);
        assert_eq!(blocks.len(), 1);
    }

    #[test]
    fn rpc_errors_keep_their_message_and_data() {
        let text = rpc_error_message(&json!({
            "code": -32602,
            "message": "Invalid params",
            "data": { "detail": "prompt" },
        }));
        assert!(text.contains("Invalid params"));
        assert!(text.contains("prompt"));
    }

    fn permission_params(id: &str) -> Value {
        json!({
            "sessionId": "s1",
            "toolCall": {
                "toolCallId": id,
                "title": "shell · rm -rf build",
                "kind": "execute",
            },
            "options": [
                { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
                { "optionId": "allow-always", "name": "Always allow", "kind": "allow_always" },
                { "optionId": "reject-once", "name": "Reject", "kind": "reject_once" },
            ],
        })
    }

    fn permission_request(id: i64) -> PermissionRequest {
        PermissionRequest {
            id,
            title: "shell · rm -rf build".to_string(),
            kind: Some("execute".to_string()),
            tool_call_id: Some("call-1".to_string()),
            options: vec![
                PermissionOption {
                    option_id: "allow-once".to_string(),
                    name: "Allow once".to_string(),
                    kind: "allow_once".to_string(),
                },
                PermissionOption {
                    option_id: "reject-once".to_string(),
                    name: "Reject".to_string(),
                    kind: "reject_once".to_string(),
                },
            ],
        }
    }

    #[test]
    fn a_permission_request_keeps_its_id_tool_and_options() {
        let request = parse_permission(&ServerRequest {
            id: 7,
            method: PERMISSION_METHOD.to_string(),
            params: permission_params("call-1"),
        })
        .unwrap();
        assert_eq!(request.id, 7);
        assert_eq!(request.title, "shell · rm -rf build");
        assert_eq!(request.kind.as_deref(), Some("execute"));
        assert_eq!(request.tool_call_id.as_deref(), Some("call-1"));
        assert_eq!(request.options.len(), 3);
        assert_eq!(request.options[2].option_id, "reject-once");
        assert_eq!(request.options[2].kind, "reject_once");

        let missing = parse_permission(&ServerRequest {
            id: 8,
            method: PERMISSION_METHOD.to_string(),
            params: json!({ "toolCall": {}, "options": [] }),
        });
        assert!(missing.is_err());
    }

    #[test]
    fn permission_outcomes_use_the_acp_envelopes() {
        assert_eq!(
            selected_permission("allow-once"),
            json!({ "outcome": { "outcome": "selected", "optionId": "allow-once" } })
        );
        assert_eq!(
            cancelled_permission(),
            json!({ "outcome": { "outcome": "cancelled" } })
        );
    }

    #[test]
    fn permission_queue_answers_in_order_and_only_once() {
        let mut queue = PermissionQueue::default();
        queue.push(permission_request(10));
        queue.push(permission_request(11));

        // The second request is answered first; nothing about order is lost.
        assert_eq!(
            queue.answer(11, Some("reject-once")),
            Some((
                11,
                json!({ "outcome": { "outcome": "selected", "optionId": "reject-once" } })
            ))
        );
        // A second answer for the same request is dropped.
        assert_eq!(queue.answer(11, Some("allow-once")), None);
        // An option the request did not offer cancels, never allows.
        assert_eq!(
            queue.answer(10, Some("allow-once-forged")),
            Some((10, cancelled_permission()))
        );
        assert_eq!(queue.answer(10, None), None);
    }

    #[test]
    fn cancelling_drains_every_pending_permission_in_order() {
        let mut queue = PermissionQueue::default();
        queue.push(permission_request(1));
        queue.push(permission_request(2));
        assert_eq!(
            queue.cancel_all(),
            vec![(1, cancelled_permission()), (2, cancelled_permission())]
        );
        assert_eq!(queue.answer(1, Some("allow-once")), None);
    }

    #[test]
    fn prompt_answers_and_errors_come_from_the_request_channel() {
        let (sender, response) = oneshot::channel();
        sender
            .send(Ok(json!({ "stopReason": "end_turn" })))
            .unwrap();
        let mut run = PromptRun {
            id: 3,
            response,
            cancel_sent: false,
            cancel_deadline: None,
        };
        assert_eq!(
            response_outcome(&mut run),
            Some(Ok(json!({ "stopReason": "end_turn" })))
        );

        let (sender, response) = oneshot::channel();
        sender
            .send(Err(RpcError {
                error: json!({ "code": -32000, "message": "boom" }),
            }))
            .unwrap();
        let mut run = PromptRun {
            id: 4,
            response,
            cancel_sent: false,
            cancel_deadline: None,
        };
        assert_eq!(response_outcome(&mut run), Some(Err("boom".to_string())));

        let (sender, response) = oneshot::channel::<Result<Value, RpcError>>();
        drop(sender);
        let mut run = PromptRun {
            id: 5,
            response,
            cancel_sent: false,
            cancel_deadline: None,
        };
        assert!(response_outcome(&mut run).unwrap().is_err());
    }

    #[test]
    fn a_replayed_session_becomes_user_assistant_and_tool_rows() {
        let mut mapper = UpdateMapper::new("s1".to_string());
        mapper.begin_replay();
        let mut events = mapper.map_update(&json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "text", "text": "hello" },
        }));
        events.extend(mapper.map_update(&message_chunk("working")));
        events.extend(mapper.map_update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-1",
            "title": "shell · true",
            "status": "completed",
            "rawInput": { "command": "true" },
            "content": [{ "type": "text", "text": "ok" }],
        })));
        events.extend(mapper.finish_replay());

        let user = events
            .iter()
            .find_map(|event| match event {
                AgentEvent::UserMessage(record) => Some(record),
                _ => None,
            })
            .expect("the replayed user message is a row");
        assert_eq!(user["message"]["role"], "user");
        assert_eq!(user["message"]["content"][0]["text"], "hello");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AgentEvent::AssistantStarted(_)))
        );
        let ended = events
            .iter()
            .find_map(|event| match event {
                AgentEvent::AssistantEnded(record) => Some(record),
                _ => None,
            })
            .expect("the replayed assistant message is closed");
        assert_eq!(ended["message"]["content"][0]["text"], "working");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AgentEvent::ToolStarted(_)))
        );
        let tool = events
            .iter()
            .find_map(|event| match event {
                AgentEvent::ToolEnded(record) => Some(record),
                _ => None,
            })
            .expect("the replayed tool call is finished");
        assert_eq!(tool["toolCallId"], "call-1");
        assert_eq!(tool["result"]["content"][0]["text"], "ok");
        assert_eq!(tool["isError"], false);
    }

    #[test]
    fn user_chunks_outside_a_replay_are_still_ignored() {
        let mut mapper = mapper();
        assert!(
            send(
                &mut mapper,
                json!({
                    "sessionUpdate": "user_message_chunk",
                    "content": { "type": "text", "text": "mine" },
                })
            )
            .is_empty()
        );
    }

    #[cfg(unix)]
    fn scripted_agent(
        name: &str,
        script: &str,
    ) -> (std::path::PathBuf, ConnectionProfile, std::path::PathBuf) {
        let directory = std::env::temp_dir().join(format!(
            "pi-gpui-acp-{name}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let log = directory.join("requests.log");
        let script_path = directory.join("agent.sh");
        let script = script.replace("__LOG__", &log.to_string_lossy());
        std::fs::write(&script_path, script).unwrap();
        let profile = ConnectionProfile {
            command: "/bin/sh".to_string(),
            args: vec![script_path.to_string_lossy().into_owned()],
            env: Vec::new(),
            cwd: Some(directory.clone()),
        };
        (directory, profile, log)
    }

    #[cfg(unix)]
    fn collect_until(
        receiver: &mut futures_mpsc::Receiver<AgentEvent>,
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
        panic!("the scripted agent did not deliver the expected event");
    }

    /// A load that the agent refuses leaves a notice and a new, usable session.
    #[cfg(unix)]
    #[test]
    fn a_failed_load_starts_a_new_session() {
        let script = r#"
read line
printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true,"sessionCapabilities":{"close":{}}}}}'
read line
printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"unknown session"}}'
read line
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"fresh-1"}}'
while read line; do printf '%s\n' "$line" >> "__LOG__"; done
"#;
        let (directory, profile, log) = scripted_agent("load-error", script);
        let (backend, mut events) = spawn(
            &profile,
            &directory,
            "fake".to_string(),
            Some("missing".to_string()),
        )
        .unwrap();
        let seen = collect_until(
            &mut events,
            Duration::from_secs(5),
            |event| matches!(event, AgentEvent::SessionOpened(id) if id == "fresh-1"),
        );
        assert!(seen.iter().any(|event| matches!(
            event,
            AgentEvent::Notice(text)
                if text.contains("could not load session missing") && text.contains("unknown session")
        )));
        assert!(
            !seen
                .iter()
                .any(|event| matches!(event, AgentEvent::Failed(_)))
        );
        drop(backend);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if std::fs::read_to_string(&log).is_ok_and(|text| text.contains("session/close")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let requests = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(requests.contains("session/close"), "requests: {requests}");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A load replays history before the chat is usable, and the follow-up
    /// prompt keeps the loaded session id.
    #[cfg(unix)]
    #[test]
    fn a_load_replays_history_and_the_prompt_keeps_the_session() {
        let script = r#"
read line
printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true,"sessionCapabilities":{"close":{}}}}}'
read line
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"hello"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi there"}}}}'
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"configOptions":[{"id":"provider","currentValue":"openai"},{"id":"model","currentValue":"gpt-5"}]}}'
read line
printf '%s\n' "$line" >> "__LOG__"
case "$line" in
  *'"sessionId":"s1"'*) printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}}' ;;
  *) printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"wrong session"}}' ;;
esac
while read line; do printf '%s\n' "$line" >> "__LOG__"; done
"#;
        let (directory, profile, log) = scripted_agent("load", script);
        let (backend, mut events) = spawn(
            &profile,
            &directory,
            "fake".to_string(),
            Some("s1".to_string()),
        )
        .unwrap();
        let replay = collect_until(&mut events, Duration::from_secs(5), |event| {
            matches!(event, AgentEvent::SessionMeta(_))
        });
        assert!(
            replay
                .iter()
                .any(|event| matches!(event, AgentEvent::SessionOpened(_)))
        );
        assert!(replay.iter().any(|event| matches!(
            event,
            AgentEvent::UserMessage(record)
                if record["message"]["content"][0]["text"] == "hello"
        )));
        assert!(replay.iter().any(|event| matches!(
            event,
            AgentEvent::AssistantEnded(record)
                if record["message"]["content"][0]["text"] == "hi there"
        )));
        let meta = replay
            .iter()
            .find_map(|event| match event {
                AgentEvent::SessionMeta(meta) => Some(meta),
                _ => None,
            })
            .expect("the session's provider and model are reported");
        assert_eq!(meta.label().as_deref(), Some("openai/gpt-5"));
        assert!(
            !replay
                .iter()
                .any(|event| matches!(event, AgentEvent::Failed(_)))
        );

        backend
            .send(json!({ "type": "prompt", "message": "again" }))
            .unwrap();
        let turn = collect_until(&mut events, Duration::from_secs(5), |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert!(!turn.iter().any(|event| matches!(
            event,
            AgentEvent::Notice(text) if text.contains("prompt failed")
        )));
        drop(backend);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if std::fs::read_to_string(&log).is_ok_and(|text| text.contains("session/close")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let requests = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            requests.contains("\"sessionId\":\"s1\""),
            "the prompt kept the loaded session: {requests}"
        );
        assert!(requests.contains("session/close"), "requests: {requests}");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// Unconfigured goose: `session/new` fails with its provider error, and
    /// the chat gets the agent's auth method instead of a bare failure.
    #[cfg(unix)]
    #[test]
    fn a_provider_error_while_opening_asks_for_authentication() {
        let script = r#"
read line
printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":1,"authMethods":[{"id":"goose-provider","name":"Configure Provider","description":"Run `goose configure` to set up your AI provider and API key"}]}}'
read line
printf '%s\n' '{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"Internal error","data":"Failed to resolve provider and model: Configuration value not found: GOOSE_PROVIDER"}}'
while read line; do :; done
"#;
        let (directory, profile, _) = scripted_agent("auth-open", script);
        let (backend, mut events) = spawn(&profile, &directory, "goose".to_string(), None).unwrap();
        let seen = collect_until(&mut events, Duration::from_secs(5), |event| {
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
        drop(backend);
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A prompt that fails for a missing provider surfaces the auth method and
    /// still settles the turn.
    #[cfg(unix)]
    #[test]
    fn a_provider_error_in_a_prompt_asks_for_authentication() {
        let script = r#"
read line
printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":1,"authMethods":[{"id":"goose-provider","name":"Configure Provider","description":"Run `goose configure`"}]}}'
read line
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"sessionId":"s1"}}'
read line
printf '%s\n' '{"jsonrpc":"2.0","id":2,"error":{"code":-32603,"message":"Internal error","data":"Failed to resolve provider and model: Configuration value not found: GOOSE_PROVIDER"}}'
while read line; do :; done
"#;
        let (directory, profile, _) = scripted_agent("auth-prompt", script);
        let (backend, mut events) = spawn(&profile, &directory, "goose".to_string(), None).unwrap();
        collect_until(&mut events, Duration::from_secs(5), |event| {
            matches!(event, AgentEvent::SessionOpened(_))
        });
        backend
            .send(json!({ "type": "prompt", "message": "hi" }))
            .unwrap();
        let settled = collect_until(&mut events, Duration::from_secs(5), |event| {
            matches!(event, AgentEvent::TurnEnded(_))
        });
        assert!(settled.iter().any(|event| matches!(
            event,
            AgentEvent::AuthRequired(auth) if auth.methods[0].command().as_deref() == Some("goose configure")
        )));
        drop(backend);
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// Run with `cargo test live_goose_prompt -- --ignored --nocapture`.
    /// It needs `goose` in PATH and a configured provider; the workspace is
    /// temporary and the backend reaps the child when dropped.
    #[test]
    #[ignore = "starts the real goose agent"]
    fn live_goose_loads_a_session_without_prompting() {
        let profile = ConnectionProfile {
            command: "goose".to_string(),
            args: vec!["acp".to_string()],
            env: Vec::new(),
            cwd: None,
        };
        let sessions = crate::agent::acp::sessions::list_sessions(&profile, "goose", 5)
            .expect("goose lists its sessions");
        let session = sessions
            .iter()
            .find(|session| session.message_count.unwrap_or(0) > 0)
            .expect("a goose session with history");
        let workspace = session.cwd.clone().unwrap_or_else(std::env::temp_dir);
        let (backend, mut events) = spawn(
            &profile,
            &workspace,
            "goose".to_string(),
            Some(session.id.clone()),
        )
        .unwrap();
        let seen = collect_until(
            &mut events,
            Duration::from_secs(60),
            |event| matches!(event, AgentEvent::SessionOpened(id) if id == &session.id),
        );
        let replayed = seen.iter().any(|event| {
            matches!(
                event,
                AgentEvent::UserMessage(_)
                    | AgentEvent::AssistantStarted(_)
                    | AgentEvent::ToolStarted(_)
            )
        });
        println!("loaded {}: {} events replayed", session.id, seen.len());
        assert!(replayed, "the history was replayed as rows");
        assert!(
            !seen
                .iter()
                .any(|event| matches!(event, AgentEvent::Failed(_)))
        );
        // No prompt is sent: dropping the backend closes and reaps the child.
        drop(backend);
    }

    /// Run with `cargo test live_goose_prompt -- --ignored --nocapture`.
    /// It needs `goose` in PATH and a configured provider; the workspace is
    /// temporary and the backend reaps the child when dropped.
    #[test]
    #[ignore = "starts the real goose agent"]
    fn live_goose_prompt_streams_and_settles() {
        let workspace = std::env::temp_dir().join(format!(
            "pi-gpui-acp-live-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let profile = ConnectionProfile {
            command: "goose".to_string(),
            args: vec!["acp".to_string()],
            env: Vec::new(),
            cwd: Some(workspace.clone()),
        };
        let (backend, mut events) = spawn(&profile, &workspace, "goose".to_string(), None).unwrap();
        backend
            .send(json!({ "type": "prompt", "message": "Reply with the single word: ok" }))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(180);
        let mut text = String::new();
        let mut stop_reason = None;
        let mut settled = None;
        let mut meta = None;
        loop {
            while let Ok(event) = events.try_recv() {
                match event {
                    AgentEvent::AssistantUpdate(record) => {
                        let update = &record["assistantMessageEvent"];
                        if update["type"] == "text_delta" {
                            text.push_str(update["delta"].as_str().unwrap_or_default());
                        }
                    }
                    AgentEvent::AssistantEnded(record) => {
                        stop_reason = record["message"]["stopReason"].as_str().map(str::to_string);
                    }
                    AgentEvent::TurnEnded(record) => settled = Some(record.clone()),
                    AgentEvent::SessionMeta(reported) => meta = Some(reported),
                    AgentEvent::Failed(message) | AgentEvent::Notice(message) => {
                        panic!("the live agent failed: {message}")
                    }
                    AgentEvent::Exited { stderr_tail, .. } => {
                        panic!("the live agent exited: {stderr_tail}")
                    }
                    _ => {}
                }
            }
            if let Some(settled) = &settled {
                let meta = meta.expect("goose reports the session's provider and model");
                println!(
                    "live ACP: text={text:?} stopReason={stop_reason:?} settled={settled} meta={meta:?}"
                );
                assert!(meta.provider_id.is_some());
                assert!(meta.model_id.is_some());
                assert!(text.to_lowercase().contains("ok"), "text: {text:?}");
                assert_eq!(stop_reason.as_deref(), Some("stop"));
                assert_eq!(settled["aborted"], false);
                break;
            }
            assert!(Instant::now() < deadline, "timed out; text={text:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(backend);
        let _ = std::fs::remove_dir_all(&workspace);
    }
}
