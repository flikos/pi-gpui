//! One pi session: transcript, composer and its own `pi --mode rpc` process.

mod agent;
mod checkpoints;
mod composer;
mod controls;
mod dialog;
mod find;
mod history;
mod input;
mod log_viewer;
mod mentions;
mod overlays;
mod plugin_form;
mod plugin_prompt;
mod plugin_view;
mod remote;
mod render;
mod slash;
mod stages;
mod stash;
mod transcript;
mod tree;
mod usage;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{
    Anchor, AnyElement, App, AsyncApp, Context, CursorStyle, ElementId, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, Global, KeyBinding, ListAlignment, ListState, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, ScrollHandle, SharedString, Subscription, Task,
    WeakEntity, Window, actions, anchored, deferred, div, list, px,
};
use serde_json::{Value, json};

use crate::agent::{
    AgentBackend, AgentCapabilities, AgentEvent, AuthRequired, BackendProfile, PermissionRequest,
    SessionMeta, SpawnRequest,
};
use crate::attachments::{self, Picture};
use crate::file_tree::DraggedFile;
use crate::markdown::{self, Node};
use crate::pi::Installation;
use crate::plugins::{self, CommandContext, PluginEvent, PluginRegistry};
use crate::selectable::{SelectableText, TextSelection};
use crate::session_links::{self, KnownProjects, LinkSpec, LinkState, SessionLinkRule};
use crate::sessions;
use crate::sessions::SessionKey;
use crate::text_input::{self, TextInput};
use crate::ui::AnimationTicker;
use crate::ui::prelude::*;
use gpui_kit::component::scroll::Scrollbar;

use transcript::{Effect, Transcript};

actions!(
    chat,
    [
        Submit,
        SubmitSteer,
        CancelRun,
        FindInChat,
        FindClose,
        StashDraft,
        ToggleModelPicker,
        CyclePermission,
        DismissModelPicker,
        CopySelection,
        ToggleTree,
        Compact,
        TreeUp,
        TreeDown,
        TreeFirst,
        TreeLast,
        TreePreviousBranch,
        TreeNextBranch,
        TreeGo,
        TreeGoWithSummary,
        TreeFork,
        TreeClose,
        LogClose,
        SlashUp,
        SlashDown,
        SlashComplete,
        SlashDismiss,
        DialogUp,
        DialogDown,
        DialogConfirm,
        DialogCancel,
        ReleasePluginView,
        PromptCancel,
    ]
);

const KEY_CONTEXT: &str = "Chat";
const MODEL_PICKER_CONTEXT: &str = "ModelPicker";
const TREE_CONTEXT: &str = "SessionTree";
const SLASH_CONTEXT: &str = "SlashMenu";

/// Ignore the chip click that arrives right after a click outside closed the picker.
const PICKER_REOPEN_GUARD: Duration = Duration::from_millis(250);
/// Upper bound of pi records applied per UI update, so a burst cannot hold
/// the foreground thread long enough to delay input.
const MAX_RECORDS_PER_UPDATE: usize = 256;
const LIST_OVERDRAW: f32 = 600.;
/// Horizontal row padding; the fork button sits in the left one.
const ROW_GUTTER: f32 = 28.;
const ROW_GROUP: &str = "chat-row";
const TOOL_OUTPUT_PREVIEW_LINES: usize = 12;
const TOOL_OUTPUT_PREVIEW_CHARS: usize = 2_000;

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", Submit, Some(text_input::KEY_CONTEXT)),
        KeyBinding::new(
            crate::keys::binding("cmd-enter"),
            SubmitSteer,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new("escape", CancelRun, Some(KEY_CONTEXT)),
        KeyBinding::new(crate::keys::binding("cmd-f"), FindInChat, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", FindClose, Some(find::FIND_CONTEXT)),
        KeyBinding::new(crate::keys::binding("cmd-s"), StashDraft, Some(KEY_CONTEXT)),
        KeyBinding::new(
            crate::keys::binding("cmd-shift-m"),
            ToggleModelPicker,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new("shift-tab", CyclePermission, Some(KEY_CONTEXT)),
        // Text selected in the transcript; the composer has its own cmd-c.
        KeyBinding::new(
            crate::keys::binding("cmd-c"),
            CopySelection,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new("escape", DismissModelPicker, Some(MODEL_PICKER_CONTEXT)),
        KeyBinding::new(
            crate::keys::binding("cmd-shift-t"),
            ToggleTree,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new(
            crate::keys::binding("cmd-shift-c"),
            Compact,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new("up", TreeUp, Some(TREE_CONTEXT)),
        KeyBinding::new("k", TreeUp, Some(TREE_CONTEXT)),
        KeyBinding::new("down", TreeDown, Some(TREE_CONTEXT)),
        KeyBinding::new("j", TreeDown, Some(TREE_CONTEXT)),
        KeyBinding::new(
            crate::keys::binding("cmd-up"),
            TreeFirst,
            Some(TREE_CONTEXT),
        ),
        KeyBinding::new("home", TreeFirst, Some(TREE_CONTEXT)),
        KeyBinding::new(
            crate::keys::binding("cmd-down"),
            TreeLast,
            Some(TREE_CONTEXT),
        ),
        KeyBinding::new("end", TreeLast, Some(TREE_CONTEXT)),
        KeyBinding::new("left", TreePreviousBranch, Some(TREE_CONTEXT)),
        KeyBinding::new("right", TreeNextBranch, Some(TREE_CONTEXT)),
        KeyBinding::new("enter", TreeGo, Some(TREE_CONTEXT)),
        KeyBinding::new("alt-enter", TreeGoWithSummary, Some(TREE_CONTEXT)),
        KeyBinding::new(
            crate::keys::binding("cmd-enter"),
            TreeFork,
            Some(TREE_CONTEXT),
        ),
        KeyBinding::new("escape", TreeClose, Some(TREE_CONTEXT)),
        KeyBinding::new("escape", LogClose, Some(log_viewer::LOG_CONTEXT)),
        KeyBinding::new("up", SlashUp, Some(SLASH_CONTEXT)),
        KeyBinding::new("down", SlashDown, Some(SLASH_CONTEXT)),
        KeyBinding::new("tab", SlashComplete, Some(SLASH_CONTEXT)),
        KeyBinding::new("escape", SlashDismiss, Some(SLASH_CONTEXT)),
        KeyBinding::new("up", DialogUp, Some(dialog::DIALOG_CONTEXT)),
        KeyBinding::new("down", DialogDown, Some(dialog::DIALOG_CONTEXT)),
        KeyBinding::new("enter", DialogConfirm, Some(dialog::DIALOG_CONTEXT)),
        KeyBinding::new("escape", DialogCancel, Some(dialog::DIALOG_CONTEXT)),
        KeyBinding::new(
            "escape",
            ReleasePluginView,
            Some(plugin_view::PLUGIN_VIEW_CONTEXT),
        ),
        KeyBinding::new("escape", PromptCancel, Some(plugin_prompt::PROMPT_CONTEXT)),
    ]);
    // The terminal's copy shortcut on Linux; compact is Ctrl+Alt+C there (keys.rs).
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([KeyBinding::new(
        "ctrl-shift-c",
        CopySelection,
        Some(KEY_CONTEXT),
    )]);
}

/// Whether step details (thought text, tool output) start expanded, for all
/// chats. Steps themselves are always shown. Toggled from the title bar and
/// remembered by the hub; toggling also resets per-item choices.
pub struct DetailsExpanded {
    pub expanded: bool,
}

impl Global for DetailsExpanded {}

fn details_expanded(cx: &App) -> bool {
    cx.try_global::<DetailsExpanded>()
        .is_some_and(|details| details.expanded)
        || crate::settings::Settings::get(cx).verbosity == "everything"
}

#[derive(Clone, PartialEq)]
struct ModelInfo {
    provider: SharedString,
    id: SharedString,
    name: SharedString,
    context_window: Option<u64>,
}

impl ModelInfo {
    fn from_value(value: &Value) -> Option<Self> {
        let provider = value["provider"].as_str()?;
        let id = value["id"].as_str()?;
        Some(Self {
            provider: SharedString::from(provider.to_string()),
            id: SharedString::from(id.to_string()),
            name: SharedString::from(value["name"].as_str().unwrap_or(id).to_string()),
            context_window: value["contextWindow"].as_u64(),
        })
    }

    fn matches(&self, query: &str) -> bool {
        let haystack = format!("{} {} {}", self.name, self.id, self.provider).to_lowercase();
        query
            .split_whitespace()
            .all(|token| haystack.contains(&token.to_lowercase()))
    }
}

struct ModelPicker {
    filter: Entity<TextInput>,
    highlighted: usize,
    scroll: ScrollHandle,
    scroll_to_highlight: bool,
    _filter_subscription: Subscription,
}

enum Connection {
    Ready(Box<dyn AgentBackend>),
    Failed(String),
    Exited(String),
    /// The agent needs its own provider configured; see [`AuthPrompt`].
    NeedsAuth(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ChatStatus {
    Ready,
    Busy,
    Stopped,
}

/// Semantic changes the sidebar cares about. Streaming text does not emit.
pub enum ChatEvent {
    /// Title, session file or running state changed.
    Changed,
    /// pi finished all automatic work; the session file is up to date.
    Settled,
    /// `/new`: start a new session in the same project.
    NewSession,
    /// A session link in a tool call was clicked; `workspace` is a project
    /// in the sidebar.
    OpenSession { workspace: PathBuf, file: PathBuf },
    /// `/login [provider]` or `/logout`: the app's provider settings.
    Login { provider: Option<String> },
    /// pi is waiting on an answer; `question` is the dialog's title.
    NeedsInput(String),
    /// A run ended, so the app can tell the user when it is in the background.
    Finished,
    /// Files changed outside a run (a checkpoint restore): panels refresh.
    FilesChanged,
    /// `/btw <question>`: ask it in a copy of this session, in its own tab.
    SideChat(String),
    /// The agent's auth flow should run in the terminal drawer.
    Authenticate { command: String },
}

/// The agent's own first-run flow, shown as a banner until a reconnect.
struct AuthPrompt {
    /// The terminal command the advertised auth method names, if any.
    command: Option<String>,
    /// The method's description, when it has one.
    description: Option<String>,
    /// What the agent said when it asked for a provider.
    message: String,
}

impl AuthPrompt {
    fn new(auth: AuthRequired) -> Self {
        let (command, description) = match auth
            .methods
            .iter()
            .find_map(|method| method.command().map(|command| (method, command)))
        {
            Some((method, command)) => (Some(command), method.description.clone()),
            None => (
                None,
                auth.methods
                    .first()
                    .and_then(|method| method.description.clone()),
            ),
        };
        Self {
            command,
            description,
            message: auth.message,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SummaryKind {
    Compaction,
    Branch,
}

#[derive(Clone, PartialEq)]
enum SummaryState {
    Running,
    Done,
    Failed(String),
    Aborted,
}

/// A tool call's output beyond the row's preview.
#[derive(Clone, Default)]
struct ToolLog {
    /// The latest output pi reported. bash sends its last 2,000 lines or
    /// 50 KB, whichever is less, and saves the whole output to `file`.
    text: Arc<str>,
    /// The complete output, when pi saved it because it was cut.
    file: Option<PathBuf>,
    started: Option<Instant>,
    duration_ms: Option<u64>,
}

/// The session tree overlay (`/tree`, ⌘⇧T).
struct TreeView {
    /// `None` until `get_entries` answers.
    lines: Option<Vec<tree::TreeLine>>,
    selected: usize,
    scroll: ScrollHandle,
    scroll_to_selected: bool,
    focus: FocusHandle,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolStatus {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Info,
    Warning,
    Error,
}

/// Rows are append-only. Indices therefore stay stable, which keeps
/// `ListState::splice` bookkeeping trivial.
enum Row {
    User {
        text: SharedString,
        steering: bool,
        /// Pasted images (their paths are in the text) and inline images.
        images: Vec<Picture>,
        /// When it was sent, Unix ms.
        at: Option<i64>,
    },
    Assistant {
        /// When pi started answering, Unix ms.
        at: Option<i64>,
        text: String,
        /// Thinking content blocks, in order.
        thinking: Vec<String>,
        streaming: bool,
        error: Option<String>,
        /// Thoughts the user opened or closed (index into `split_thoughts`),
        /// overriding the global default. Kept in the row so they survive
        /// scrolling the virtualized list.
        thought_overrides: BTreeMap<usize, bool>,
    },
    Tool {
        name: String,
        detail: String,
        status: ToolStatus,
        output: String,
        /// Images the tool returned (e.g. `read` on a picture).
        images: Vec<Picture>,
        /// The user's choice; `None` follows the global default.
        expanded: Option<bool>,
        /// The tool call id when a plugin draws a live view in this row.
        view: Option<SharedString>,
        /// Everything the tool printed, for the log viewer.
        log: ToolLog,
        /// Other pi sessions this call points to (see `session_links`).
        links: Vec<LinkSpec>,
        /// The result's `details`, for the tools the agent draws as cards.
        details: Value,
        /// The plan card's "Keep planning": the row is a plain tool line again.
        dismissed: bool,
    },
    Notice {
        tone: Tone,
        text: String,
    },
    /// A compaction (manual or automatic) or a branch summary.
    Summary {
        kind: SummaryKind,
        state: SummaryState,
        summary: String,
        tokens_before: Option<u64>,
        tokens_after: Option<u64>,
        expanded: bool,
    },
    /// A question from an extension (see `dialog`).
    Dialog(dialog::DialogRow),
}

/// A fork in progress: pi forks only from a user message, so a fork from
/// any other item continues after its turn (or clones the whole branch when
/// it is in the last turn).
enum Forking {
    /// Waiting for `get_fork_messages` to find the entry id of a user message.
    Resolving {
        /// Position among user messages, counted from the last one.
        from_end: usize,
        text: String,
        /// Put the message back in the composer (a fork from that message).
        edit: bool,
    },
    /// `fork` or `clone` was sent.
    Switching { edit: bool },
}

/// A move to a transcript message (the row's "go back here" button), waiting
/// for `get_entries` to find the message's entry.
struct Jumping {
    kind: tree::NodeKind,
    /// Position among the transcript's messages of this kind, counted from
    /// the last one.
    from_end: usize,
    text: String,
}

pub struct ChatView {
    /// How plugins name this open session (`sessions.*`).
    handle: String,
    /// pi commands sent for plugins, by request id.
    plugin_calls: HashMap<String, remote::PluginCall>,
    workspace: PathBuf,
    /// Branch of the workspace, for the title bar; see `refresh_branch`.
    branch: Option<SharedString>,
    /// Local branches, for the title bar menu; read with `branch`.
    branches: Vec<SharedString>,
    session_file: Option<PathBuf>,
    /// The protocol this chat speaks, chosen when it opened. A setting change
    /// applies to new chats, never to this one.
    profile: BackendProfile,
    /// What the agent offers, snapshotted with the backend; the UI gates on it.
    capabilities: AgentCapabilities,
    /// The ACP session to continue; `None` until `session/new` answers.
    acp_session_id: Option<String>,
    session_name: Option<String>,
    installation: Installation,
    connection: Connection,
    /// The agent's provider setup, when it cannot work without one.
    auth: Option<AuthPrompt>,
    /// The opened session's provider/model, as the agent reported them.
    session_meta: SessionMeta,
    loading_history: bool,
    /// Set when rows were replaced wholesale; the list must be reset, not spliced.
    needs_list_reset: bool,
    /// The history from `get_messages` is in `rows`.
    history_loaded: bool,
    /// A line from session search to scroll to once the history is shown.
    reveal: Option<String>,
    /// After scrolling to the message: move this far into it (share of its
    /// height) once it has been laid out, so the line itself is in view.
    reveal_within: Option<(usize, f32)>,
    /// Width of the chat's pane from the last paint, and the press that started
    /// a width drag: where it began and the width it began with.
    pane_width: Option<Pixels>,
    width_drag: Option<(Pixels, f32, bool)>,
    /// The width while an edge is dragged: not saved until the mouse is up.
    width_preview: Option<f32>,
    model: Option<ModelInfo>,
    thinking_level: Option<String>,
    thinking_levels: Vec<SharedString>,
    available_models: Option<Vec<ModelInfo>>,
    model_picker: Option<ModelPicker>,
    /// `set_model` was sent and not answered yet.
    switching_model: bool,
    forking: Option<Forking>,
    jumping: Option<Jumping>,
    /// The session switched to a fork; the sidebar should reload its list.
    forked: bool,
    /// Built-in commands plus pi's (`get_commands`).
    slash_commands: Vec<slash::SlashCommand>,
    slash_highlight: usize,
    /// Composer text at which the user closed the menu with Esc.
    slash_dismissed: Option<SharedString>,
    slash_scroll: ScrollHandle,
    tree: Option<TreeView>,
    /// The full output of one tool call (the row's log button).
    log_viewer: Option<log_viewer::LogViewer>,
    /// The tool call the log viewer shows just ended: load its full log.
    log_finished: Option<usize>,
    /// A tree navigation prompt in flight: request id and the text to put
    /// back into the composer (when moving to a user message).
    navigating: Option<(String, Option<String>)>,
    usage_stats: Option<usage::Stats>,
    usage_extra: Option<usage::Extra>,
    /// Free tokens below which pi compacts, `None` when auto-compaction is off.
    compaction_reserve: Option<u64>,
    usage_open: bool,
    usage_closed_at: Option<Instant>,
    /// `/session` asked for the stats; show them as a notice too.
    stats_notice: bool,
    /// Re-renders the open popover every second for the cache countdown.
    _usage_tick: Task<()>,
    picker_closed_at: Option<Instant>,
    /// pi's records turned into rows; the reducer itself is `transcript`.
    transcript: Transcript,
    list_state: ListState,
    /// The stage column's list of questions is open under the pointer.
    stages_open: bool,
    stages_scroll: ScrollHandle,
    /// Closes the list a moment after the pointer leaves it.
    stages_close: Option<Task<()>>,
    next_request_id: u64,
    composer: Entity<TextInput>,
    focus_handle: FocusHandle,
    _events_task: Task<()>,
    _composer_subscription: Subscription,
    plugins: Entity<PluginRegistry>,
    _plugins_subscription: Subscription,
    /// What each linked session file turned out to be (see `session_links`).
    link_states: HashMap<PathBuf, LinkState>,
    /// Links can open once their project is added to the sidebar.
    _projects_subscription: Subscription,
    _details_subscription: Subscription,
    /// Fonts and the theme change row heights and colors: re-measure.
    _appearance_subscriptions: [Subscription; 2],
    /// Parsed answer per assistant row, keyed by a hash of its text.
    markdown_cache: HashMap<usize, (u64, Rc<[Node]>)>,
    selection: Entity<TextSelection>,
    _selection_subscription: Subscription,
    animation: AnimationTicker,
    /// The extension dialog pi is waiting on.
    dialog: Option<dialog::PendingDialog>,
    /// The ACP permission request the agent is blocked on.
    permission: Option<dialog::PendingPermission>,
    /// Permission requests that arrived while another one was open.
    permission_queue: VecDeque<PermissionRequest>,
    /// Prompt history (↑/↓ in the composer): steps back from the newest
    /// prompt to the draft.
    history: Option<(usize, SharedString)>,
    /// Project files for `@` mentions; `None` until first loaded.
    /// Runs pi-subagents keeps going after their call returned, read from
    /// their own `status.json` while they work.
    external_runs: HashMap<String, Vec<agent::Subagent>>,
    external_polling: bool,
    _external_task: Task<()>,
    /// Messages waiting for the running turn to end.
    queued: Vec<String>,
    /// Comments on diff lines, sent with the next message.
    review_comments: Vec<crate::diff::ReviewComment>,
    /// When this chat's pi may act on its own. Starts from the setting, and
    /// lives in its own file so the extension can follow a change without a
    /// restart (it reads the file on every tool call).
    permission_mode: String,
    /// The question of a `/btw` side chat, sent once its copy of the session is ready.
    side_question: Option<String>,
    /// classic / everyday / agentic, per chat like the permission mode.
    experience: String,
    autopilot: bool,
    permission_file: PathBuf,
    /// The agent's task list, as the extension last published it.
    tasks: Vec<controls::Task>,
    /// The `/goal` text, empty when there is none.
    goal: String,
    /// The task list is unfolded under the goal strip.
    tasks_open: bool,
    permission_menu: bool,
    experience_menu: bool,
    /// When a chip menu was last dismissed by a click outside it.
    menus_closed_at: Option<Instant>,
    /// The mode `plan` was turned on from.
    mode_before_plan: String,
    /// Checkpoint refs saved for this session.
    checkpoints: HashSet<String>,
    /// The row whose files a restore changed, and how to undo it.
    restore_undo: Option<(usize, String)>,
    mention_files: Option<std::sync::Arc<Vec<String>>>,
    mention_open: bool,
    mention_highlight: usize,
    mention_dismissed: Option<SharedString>,
    mention_scroll: ScrollHandle,
    _mention_task: Task<()>,
    find: Option<find::FindBar>,
    stash: Vec<stash::StashEntry>,
    stash_open: bool,
    /// Move focus to the new dialog on the next render.
    focus_dialog: bool,
    /// Free text typed for a select; answers the input it leads to.
    queued_dialog_answer: Option<String>,
    /// Keyboard focus of the plugin view the user clicked into.
    view_focus: FocusHandle,
    /// The call whose view has the keyboard, and the modifiers it last saw.
    focused_view: Option<(SharedString, gpui::Modifiers)>,
    _frames_subscription: Subscription,
    /// Fields of plugin prompts open in this chat's tool calls.
    prompt_fields: Vec<plugin_prompt::PromptField>,
    /// Move focus to the newest prompt on the next render.
    focus_prompt: bool,
}

impl EventEmitter<ChatEvent> for ChatView {}

impl ChatView {
    /// Starts the agent right away: a new session, a pi file resumed with its
    /// history, or an ACP session loaded and replayed.
    pub fn new(
        workspace: PathBuf,
        session: Option<SessionKey>,
        installation: Installation,
        plugins: Entity<PluginRegistry>,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = crate::settings::Settings::get(cx);
        let profile = BackendProfile::choose(settings, session.as_ref());
        let capabilities = profile.capabilities();
        let (session_file, acp_session_id) = match session {
            Some(SessionKey::Pi(path)) => (Some(path), None),
            Some(SessionKey::Acp { id, .. }) => (None, Some(id)),
            None => (None, None),
        };
        let permission_mode = settings.permission_mode.clone();
        let experience = settings.pi_experience.clone();
        let autopilot = settings.autopilot;
        let permission_file = permission_file_path();
        write_modes(&permission_file, &permission_mode, &experience, autopilot);
        let composer = cx.new(|cx| TextInput::new(profile.placeholder(), cx).with_attachments());
        // The send button's state depends on the composer text.
        let composer_subscription = cx.observe(&composer, |this, composer, cx| {
            this.slash_highlight = 0;
            this.mention_highlight = 0;
            let mention_open = this.mention_matches(cx).is_some();
            if mention_open && !this.mention_open {
                this.load_mention_files(cx);
            }
            this.mention_open = mention_open;
            let menu_open = mention_open || !this.slash_matches(cx).is_empty();
            composer.update(cx, |composer, _| {
                composer.set_vertical_passthrough(menu_open)
            });
            cx.notify();
        });
        // Plugin buttons in the composer reflect plugin state (e.g. recording),
        // and plugin prompts open and close in tool calls.
        let plugins_subscription = cx.observe(&plugins, |this, _, cx| {
            this.sync_plugin_prompts(cx);
            cx.notify();
        });
        // Plugin views repaint with every frame.
        let frames = plugins.read(cx).frames().clone();
        let frames_subscription = cx.observe(&frames, |_, _, cx| cx.notify());
        // The global default wins again: forget per-item choices. Heights change.
        let details_subscription = cx.observe_global::<DetailsExpanded>(|this, cx| {
            for row in &mut this.transcript.rows {
                match row {
                    Row::Assistant {
                        thought_overrides, ..
                    } => thought_overrides.clear(),
                    Row::Tool { expanded, .. } => *expanded = None,
                    _ => {}
                }
            }
            this.list_state.reset(this.transcript.rows.len());
            cx.notify();
        });
        let appearance_subscriptions = [
            cx.observe_global::<crate::settings::Settings>(|this, cx| {
                this.list_state.reset(this.transcript.rows.len());
                cx.notify();
            }),
            cx.observe_global::<crate::ui::Theme>(|this, cx| {
                this.list_state.reset(this.transcript.rows.len());
                cx.notify();
            }),
        ];
        let focus_handle = cx.focus_handle();
        // Relative file links in answers point into the project.
        let link_base = workspace.clone();
        let selection =
            cx.new(|_| TextSelection::new(focus_handle.clone()).with_link_base(link_base));
        let selection_subscription = cx.observe(&selection, |_, _, cx| cx.notify());
        let mut this = Self {
            handle: remote::next_handle(),
            plugin_calls: HashMap::new(),
            workspace,
            branch: None,
            branches: Vec::new(),
            session_file,
            profile,
            capabilities,
            acp_session_id,
            session_name: None,
            installation,
            connection: Connection::Failed(String::new()),
            auth: None,
            session_meta: SessionMeta::default(),
            loading_history: false,
            forking: None,
            jumping: None,
            forked: false,
            slash_commands: slash::builtin(capabilities),
            slash_highlight: 0,
            slash_dismissed: None,
            slash_scroll: ScrollHandle::new(),
            tree: None,
            log_viewer: None,
            log_finished: None,
            navigating: None,
            usage_stats: None,
            usage_extra: None,
            compaction_reserve: None,
            usage_open: false,
            usage_closed_at: None,
            stats_notice: false,
            _usage_tick: Task::ready(()),
            needs_list_reset: false,
            history_loaded: false,
            reveal: None,
            reveal_within: None,
            pane_width: None,
            width_drag: None,
            width_preview: None,
            model: None,
            thinking_level: None,
            thinking_levels: Vec::new(),
            available_models: None,
            model_picker: None,
            switching_model: false,
            picker_closed_at: None,
            transcript: Transcript::default(),
            list_state: ListState::new(0, ListAlignment::Bottom, px(LIST_OVERDRAW)),
            stages_open: false,
            stages_scroll: ScrollHandle::default(),
            stages_close: None,
            next_request_id: 0,
            composer,
            focus_handle,
            _events_task: Task::ready(()),
            _composer_subscription: composer_subscription,
            plugins,
            _plugins_subscription: plugins_subscription,
            link_states: HashMap::new(),
            _projects_subscription: cx.observe_global::<KnownProjects>(|_, cx| cx.notify()),
            _details_subscription: details_subscription,
            _appearance_subscriptions: appearance_subscriptions,
            markdown_cache: HashMap::new(),
            selection,
            _selection_subscription: selection_subscription,
            animation: AnimationTicker::default(),
            dialog: None,
            permission: None,
            permission_queue: VecDeque::new(),
            history: None,
            external_runs: HashMap::new(),
            external_polling: false,
            _external_task: Task::ready(()),
            queued: Vec::new(),
            review_comments: Vec::new(),
            permission_mode,
            side_question: None,
            experience,
            autopilot,
            permission_file,
            tasks: Vec::new(),
            goal: String::new(),
            tasks_open: false,
            permission_menu: false,
            experience_menu: false,
            menus_closed_at: None,
            mode_before_plan: "full".to_string(),
            checkpoints: HashSet::new(),
            restore_undo: None,
            mention_files: None,
            mention_open: false,
            mention_highlight: 0,
            mention_dismissed: None,
            mention_scroll: ScrollHandle::default(),
            _mention_task: Task::ready(()),
            find: None,
            stash: stash::load(),
            stash_open: false,
            focus_dialog: false,
            queued_dialog_answer: None,
            view_focus: cx.focus_handle(),
            focused_view: None,
            _frames_subscription: frames_subscription,
            prompt_fields: Vec::new(),
            focus_prompt: false,
        };
        this.start_process(cx);
        this.refresh_branch(cx);
        this
    }

    pub fn add_review_comment(
        &mut self,
        comment: crate::diff::ReviewComment,
        cx: &mut Context<Self>,
    ) {
        self.review_comments.push(comment);
        cx.notify();
    }

    pub fn composer_text(&self, cx: &App) -> SharedString {
        self.composer.read(cx).text()
    }

    pub fn composer_focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.read(cx).focus_handle(cx)
    }

    /// Text a plugin sends to the composer of the active chat.
    pub fn apply_plugin_edit(&mut self, event: &PluginEvent, cx: &mut Context<Self>) {
        match event {
            PluginEvent::ComposerInsert {
                text,
                replace_last,
                space_before,
            } => self.composer.update(cx, |composer, cx| {
                composer.insert_text(text, *replace_last, *space_before, cx)
            }),
            PluginEvent::ComposerSetText(text) => {
                let text = text.clone();
                self.composer
                    .update(cx, |composer, cx| composer.set_text(text, cx));
            }
            PluginEvent::Notify { .. } | PluginEvent::Request(_) => {}
        }
    }

    /// Attaches dropped files as chips and puts the caret back in the composer.
    fn attach_files(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        self.composer
            .update(cx, |composer, cx| composer.attach_paths(&paths, cx));
        let focus = self.composer.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    fn run_plugin_command(&mut self, command: &str, cx: &mut Context<Self>) {
        // Plugin buttons and views belong to pi's extension stream.
        if !self.capabilities.plugins {
            return;
        }
        let context = CommandContext {
            workspace: Some(self.workspace.clone()),
            session: self.session_file.clone(),
        };
        self.plugins.update(cx, |registry, cx| {
            registry.run_command(command, context, cx)
        });
    }

    /// Renames the session through pi (`set_session_name`).
    pub fn rename(&mut self, name: &str) {
        // The agent owns an ACP session's title.
        if self.is_acp() {
            return;
        }
        self.send_all([json!({ "type": "set_session_name", "name": name })]);
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Branch the workspace is on; none outside a repository.
    pub fn branch(&self) -> Option<&SharedString> {
        self.branch.as_ref()
    }

    /// Local branches of the workspace; empty outside a repository.
    pub fn branches(&self) -> &[SharedString] {
        &self.branches
    }

    /// Scrolls to the newest message containing `line` (from session
    /// search), now or once the history has loaded. A line on another branch
    /// of the tree is not in the transcript; then nothing moves.
    pub fn reveal_line(&mut self, line: String, cx: &mut Context<Self>) {
        self.reveal = Some(line);
        if self.history_loaded || self.session_file.is_none() {
            self.apply_reveal();
        }
        cx.notify();
    }

    /// Reads the workspace branch and its local branches in the background:
    /// both are shown in the title bar.
    pub fn refresh_branch(&mut self, cx: &mut Context<Self>) {
        let load = cx.background_spawn({
            let workspace = self.workspace.clone();
            async move {
                (
                    crate::diff::branch(&workspace),
                    crate::diff::branches(&workspace),
                )
            }
        });
        cx.spawn(async move |this, cx| {
            let (branch, branches) = load.await;
            let branch = branch.map(SharedString::from);
            let branches: Vec<SharedString> =
                branches.into_iter().map(SharedString::from).collect();
            this.update(cx, |this, cx| {
                if this.branch != branch || this.branches != branches {
                    this.branch = branch;
                    this.branches = branches;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Starts reading the header of every linked session file not seen yet.
    fn inspect_new_links(&mut self, cx: &mut Context<Self>) {
        let new: Vec<PathBuf> = self
            .transcript
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Tool { links, details, .. } => Some(
                    links
                        .iter()
                        .map(|link| link.file.clone())
                        .chain(agent::session_files(details))
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .filter(|file| !self.link_states.contains_key(file))
            .collect();
        for file in new {
            self.link_states.insert(file.clone(), LinkState::Checking);
            let inspect = cx.background_spawn({
                let file = file.clone();
                async move { session_links::inspect(&file) }
            });
            cx.spawn(async move |this, cx| {
                let state = inspect.await;
                this.update(cx, |this, cx| {
                    this.link_states.insert(file, state);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// The session links of a tool row: a button per link, or the reason it
    /// can't open.
    fn render_session_links(
        &self,
        index: usize,
        links: &[LinkSpec],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if links.is_empty() {
            return None;
        }
        let colors = cx.theme().colors.clone();
        let projects = cx.try_global::<KnownProjects>();
        let items = links.iter().enumerate().map(|(position, link)| {
            let state = self.link_states.get(&link.file).cloned().unwrap_or(LinkState::Checking);
            let shown = sessions::display_path(&link.file);
            // (label, sidebar project, short reason, tooltip)
            let (title, target, reason, tooltip_text) = match state {
                LinkState::Checking => (
                    link.label.clone().unwrap_or(shown.clone()),
                    None,
                    None,
                    format!("Checking {shown}"),
                ),
                LinkState::Unavailable { short, long } => (
                    link.label.clone().unwrap_or(shown.clone()),
                    None,
                    Some(short),
                    long,
                ),
                LinkState::Session { workspace, title } => {
                    let label = link.label.as_ref().map_or(title.clone(), |label| {
                        if title.is_empty() {
                            label.clone()
                        } else {
                            format!("{label}: {title}")
                        }
                    });
                    match projects.and_then(|projects| projects.find(&workspace)) {
                        Some(project) => (label, Some(project.clone()), None, format!("Open {shown}")),
                        None => {
                            let name = workspace
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_else(|| sessions::display_path(&workspace));
                            (
                                label,
                                None,
                                Some(format!("project {name} isn't in the sidebar")),
                                format!(
                                    "This session belongs to {}. Add that project to the sidebar to open it here.",
                                    sessions::display_path(&workspace)
                                ),
                            )
                        }
                    }
                }
            };
            let is_current = self.session_file.as_deref() == Some(link.file.as_path());
            let openable = target.is_some() && !is_current;
            let tooltip_text = if is_current {
                "This is the session you're in".to_string()
            } else {
                tooltip_text
            };
            let file = link.file.clone();
            h_flex()
                .gap(px(8.))
                .min_w(px(0.))
                .child(
                    h_flex()
                        .id(ElementId::Name(format!("session-link:{index}:{position}").into()))
                        .flex_none()
                        .max_w(px(360.))
                        .gap(px(5.))
                        .h(px(22.))
                        .px(px(7.))
                        .rounded(px(5.))
                        .border_1()
                        .border_color(colors.border_variant)
                        .when(openable, |this| {
                            this.cursor_pointer()
                                .bg(colors.element_background)
                                .hover(|style| style.bg(colors.element_hover))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    if let Some(workspace) = target.clone() {
                                        cx.emit(ChatEvent::OpenSession {
                                            workspace,
                                            file: file.clone(),
                                        });
                                    }
                                }))
                        })
                        .when(!openable, |this| this.opacity(0.6))
                        .tooltip(Tooltip::text(tooltip_text))
                        .child(
                            Icon::new(IconName::Message)
                                .size(IconSize::XSmall)
                                .color(if openable { Color::Accent } else { Color::Muted }),
                        )
                        .child(
                            Label::new(title)
                                .size(LabelSize::XSmall)
                                .color(if openable { Color::Default } else { Color::Muted })
                                .truncate(),
                        ),
                )
                .when_some(reason, |this, reason| {
                    this.child(
                        div().flex_1().min_w(px(0.)).child(
                            Label::new(reason)
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder)
                                .truncate(),
                        ),
                    )
                })
        });
        Some(
            v_flex()
                .gap(px(4.))
                .px(px(8.))
                .py(px(6.))
                .border_t_1()
                .border_color(colors.border_variant)
                .children(items)
                .into_any_element(),
        )
    }

    fn apply_reveal(&mut self) {
        let Some(line) = self.reveal.take() else {
            return;
        };
        let found = self
            .transcript
            .rows
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, row)| {
                let text: &str = match row {
                    Row::User { text, .. } => text,
                    Row::Assistant { text, .. } => text,
                    _ => return None,
                };
                let at = text.find(line.as_str())?;
                Some((index, at as f32 / text.len().max(1) as f32))
            });
        if let Some((item_ix, share)) = found {
            self.list_state.scroll_to(gpui::ListOffset {
                item_ix,
                offset_in_item: px(0.),
            });
            self.reveal_within = (share > 0.05).then_some((item_ix, share));
        }
    }

    pub fn session_file(&self) -> Option<&Path> {
        self.session_file.as_deref()
    }

    /// The sidebar's identity for this chat: a pi file, or the ACP agent and
    /// session id. `None` for a new ACP chat until `session/new` answers.
    pub fn session_key(&self) -> Option<SessionKey> {
        if let Some(file) = &self.session_file {
            return Some(SessionKey::Pi(file.clone()));
        }
        match (&self.profile, &self.acp_session_id) {
            (BackendProfile::Acp { label }, Some(id)) => Some(SessionKey::acp(label, id)),
            _ => None,
        }
    }

    /// The agent as the header, notices and the session key name it.
    pub fn agent_label(&self) -> &str {
        self.profile.label()
    }

    /// The composer placeholder, restored after a dialog used the field.
    pub(super) fn composer_placeholder(&self) -> String {
        self.profile.placeholder()
    }

    /// True once this chat has an ACP backend, even if the setting has
    /// changed since.
    pub fn is_acp(&self) -> bool {
        self.profile.is_acp()
    }

    /// Runs started so far: the hub announces each finished one once, however
    /// often pi settles again for the title.
    pub fn runs(&self) -> u64 {
        self.transcript.runs
    }

    /// True from the moment a prompt is sent, so the sidebar reacts immediately.
    pub fn is_running(&self) -> bool {
        self.transcript.running || self.transcript.pending_prompt
    }

    pub fn title(&self) -> String {
        if let Some(name) = &self.session_name {
            return name.clone();
        }
        self.transcript
            .rows
            .iter()
            .find_map(|row| match row {
                Row::User { text, .. } => {
                    Some(sessions::one_line(&attachments::display_text(text), 80))
                }
                _ => None,
            })
            .unwrap_or_else(|| "New session".to_string())
    }

    /// The opened session's `provider/model`, when the agent reported them.
    pub fn session_meta_label(&self) -> Option<String> {
        self.session_meta.label()
    }

    /// Starts a fresh pi for the same session, so it picks up updated pi,
    /// extensions, skills and settings. The transcript is read again from
    /// the session file; the composer keeps its text.
    pub fn restart(&mut self, installation: Installation, cx: &mut Context<Self>) {
        // Stop reading the old pi first: its exit must not show as a failure.
        self._events_task = Task::ready(());
        self.connection = Connection::Failed(String::new());
        self.installation = installation;
        self.fail_plugin_calls(cx);
        // Restores the composer if a question was using it; the rows go anyway.
        self.close_dialog(dialog::DialogState::Closed, &mut Vec::new(), cx);
        self.queued_dialog_answer = None;
        self.focused_view = None;
        self.transcript.running = false;
        self.transcript.pending_prompt = false;
        self.switching_model = false;
        self.forking = None;
        self.jumping = None;
        self.forked = false;
        self.transcript.compacting = false;
        self.navigating = None;
        self.tree = None;
        self.log_viewer = None;
        self.model_picker = None;
        self.transcript.clear_rows();
        self.markdown_cache.clear();
        self.selection
            .update(cx, |selection, cx| selection.clear(cx));
        self.list_state.reset(0);
        self.start_process(cx);
        self.list_state.reset(self.transcript.rows.len());
    }

    fn start_process(&mut self, cx: &mut Context<Self>) {
        // Replacing the task drops the previous pump before a new process starts.
        self._events_task = Task::ready(());
        self.transcript.running = false;
        // A reconnect re-reads the agent's auth and session from scratch.
        self.auth = None;
        self.session_meta = SessionMeta::default();
        let settings = crate::settings::Settings::get(cx).clone();
        let extensions = match &self.profile {
            BackendProfile::Pi => self.plugins.read(cx).pi_extensions().to_vec(),
            BackendProfile::Acp { .. } => Vec::new(),
        };
        match crate::agent::spawn_agent(
            &self.profile,
            SpawnRequest {
                settings: &settings,
                workspace: &self.workspace,
                installation: &self.installation,
                session_file: self.session_file.as_deref(),
                acp_session: self.acp_session_id.as_deref(),
                extensions: &extensions,
                permission_mode: &self.permission_mode,
                permission_file: Some(&self.permission_file),
            },
        ) {
            Ok((backend, receiver)) => {
                self.capabilities = backend.capabilities();
                eprintln!(
                    "pi-gpui: started {} in {}",
                    self.agent_label(),
                    self.workspace.display()
                );
                self.connection = Connection::Ready(backend);
                self._events_task =
                    cx.spawn(async move |this, cx| pump_events(this, receiver, cx).await);
                // pi's state, commands and history; an ACP agent owns them.
                if !self.is_acp() {
                    let mut commands = vec![
                        json!({ "type": "get_state" }),
                        json!({ "type": "get_commands" }),
                    ];
                    if self.transcript.rows.is_empty() && self.session_file.is_some() {
                        self.loading_history = true;
                        commands.push(json!({ "type": "get_messages" }));
                        self.load_checkpoints(cx);
                    }
                    for command in commands {
                        if let Err(error) = self.send(command) {
                            self.push_notice(Tone::Error, error);
                        }
                    }
                }
            }
            Err(message) => {
                eprintln!("pi-gpui: {message}");
                self.connection = Connection::Failed(message);
            }
        }
        cx.emit(ChatEvent::Changed);
        cx.notify();
    }

    /// Sends a command with a fresh request id and returns the id.
    fn send(&mut self, mut command: Value) -> Result<String, String> {
        let Connection::Ready(backend) = &self.connection else {
            return Err("the agent is not connected".to_string());
        };
        self.next_request_id += 1;
        let id = format!("ui-{}", self.next_request_id);
        if let Some(object) = command.as_object_mut() {
            object.insert("id".into(), json!(id));
        }
        backend.send(command).map(|()| id)
    }

    fn apply_batch(&mut self, batch: Vec<AgentEvent>, cx: &mut Context<Self>) {
        let previous_len = self.transcript.rows.len();
        let summary_before = (
            self.is_running(),
            self.title(),
            self.session_file.clone(),
            self.session_key(),
        );
        let agent_label = self.agent_label().to_string();
        let mut changed = Vec::new();
        let mut settled = false;
        let mut stopped = false;
        self.forward_to_plugins(&batch, cx);
        for event in batch {
            if let AgentEvent::TurnEnded(record) = &event {
                settled = true;
                stopped |= record["aborted"].as_bool() == Some(true);
            }
            match event {
                AgentEvent::Response(record) => self.apply_response(&record, cx),
                AgentEvent::UiRequest(record) => {
                    self.apply_extension_request(&record, &mut changed, cx)
                }
                AgentEvent::Malformed(line) => self.push_notice(
                    Tone::Warning,
                    format!("Unrecognized line from pi: {}", truncate_chars(&line, 300)),
                ),
                AgentEvent::Failed(message) => self.on_backend_failed(message, &mut changed, cx),
                AgentEvent::Notice(message) => self.push_notice(Tone::Error, message),
                AgentEvent::Commands(record) => {
                    self.slash_commands = slash::with_agent(
                        slash::builtin(self.capabilities),
                        slash::from_acp(&record),
                    );
                }
                AgentEvent::Usage(usage) => self.apply_acp_usage(&usage, cx),
                AgentEvent::PermissionRequest(request) => self.show_permission_request(request, cx),
                AgentEvent::AuthRequired(auth) => self.on_auth_required(auth, &mut changed, cx),
                AgentEvent::PermissionClosed(id) => self.close_permission(id, cx),
                AgentEvent::SessionOpened(id) => self.acp_session_id = Some(id),
                AgentEvent::SessionMeta(meta) => {
                    self.session_meta = meta;
                    cx.emit(ChatEvent::Changed);
                }
                AgentEvent::Capabilities(capabilities) => {
                    self.capabilities = capabilities;
                }
                AgentEvent::UserMessage(record) => self.apply_replayed_user(&record),
                AgentEvent::Exited {
                    status,
                    stderr_tail,
                } => self.on_process_exited(&agent_label, status, stderr_tail, &mut changed, cx),
                event => self.apply_event(event, &mut changed, cx),
            }
        }
        self.inspect_new_links(cx);
        if std::mem::take(&mut self.needs_list_reset) {
            self.list_state.reset(self.transcript.rows.len());
            self.apply_reveal();
        } else {
            self.sync_list(previous_len, changed);
        }
        if summary_before
            != (
                self.is_running(),
                self.title(),
                self.session_file.clone(),
                self.session_key(),
            )
        {
            cx.emit(ChatEvent::Changed);
        }
        let was_running = summary_before.0;
        if settled || std::mem::take(&mut self.forked) {
            // The agent may have committed or switched branch.
            self.refresh_branch(cx);
            cx.emit(ChatEvent::Settled);
        }
        if was_running && !self.is_running() {
            cx.emit(ChatEvent::Finished);
        }
        // A stopped run keeps the queue: you stopped for a reason.
        if settled && !stopped && !self.is_running() && !self.queued.is_empty() {
            let next = self.queued.remove(0);
            self.send_prompt(&next, false, cx);
        }
        cx.notify();
    }

    /// Tells the list which rows need re-measuring: changed existing rows are
    /// replaced one-for-one, new rows are appended. Never resets the list, so
    /// the reader's scroll position survives streaming.
    fn sync_list(&mut self, previous_len: usize, mut changed: Vec<usize>) {
        changed.sort_unstable();
        changed.dedup();
        for index in changed.into_iter().filter(|index| *index < previous_len) {
            self.list_state.splice(index..index + 1, 1);
        }
        if self.transcript.rows.len() > previous_len {
            self.list_state.splice(
                previous_len..previous_len,
                self.transcript.rows.len() - previous_len,
            );
        }
    }

    /// Applies what the reducer owns; responses, dialogs and exits were handled
    /// before the event got here.
    fn apply_event(&mut self, event: AgentEvent, changed: &mut Vec<usize>, cx: &mut Context<Self>) {
        // Only tool events read link rules; streaming deltas must not copy them.
        let reads_rules = matches!(
            event,
            AgentEvent::ToolStarted(_) | AgentEvent::ToolUpdated(_) | AgentEvent::ToolEnded(_)
        );
        let effects = if reads_rules {
            let rules = self.plugins.read(cx).session_link_rules();
            self.transcript.apply_event(
                &event,
                rules,
                self.log_viewer.as_ref().map(|viewer| viewer.row),
                changed,
            )
        } else {
            self.transcript.apply_event(
                &event,
                &[],
                self.log_viewer.as_ref().map(|viewer| viewer.row),
                changed,
            )
        };
        let ended = matches!(event, AgentEvent::TurnEnded(_));
        for effect in effects {
            self.apply_effect(effect, changed, cx);
        }
        if ended {
            self.queued_dialog_answer = None;
        }
    }

    /// A user message from a replayed ACP session: the live path adds this row
    /// in the composer, so replay adds it here.
    fn apply_replayed_user(&mut self, record: &Value) {
        let message = &record["message"];
        let text = sessions::message_text(message);
        if text.trim().is_empty() {
            return;
        }
        self.transcript.rows.push(Row::User {
            at: message["timestamp"].as_i64(),
            images: Picture::of_message(&message["content"], &text),
            text: SharedString::from(text),
            steering: false,
        });
    }

    /// Does the window-side work a record asked for, in the reducer's order.
    fn apply_effect(&mut self, effect: Effect, changed: &mut Vec<usize>, cx: &mut Context<Self>) {
        match effect {
            Effect::RequestStats => self.request_stats(),
            Effect::DialogClosed => self.close_dialog(dialog::DialogState::Closed, changed, cx),
            Effect::Notice(tone, text) => self.push_notice(tone, text),
            Effect::LogFinished(index) => self.log_finished = Some(index),
            Effect::OpenPluginView {
                tool,
                args,
                call_id,
            } => self.open_plugin_view(&tool, &args, &call_id, cx),
            Effect::PluginToolStarted {
                tool,
                call_id,
                args,
            } => {
                let context = CommandContext {
                    workspace: Some(self.workspace.clone()),
                    session: self.session_file.clone(),
                };
                self.plugins.update(cx, |registry, cx| {
                    registry.tool_started(&tool, &call_id, &args, &context, cx)
                });
            }
            Effect::CloseCallPrompts(call_id) => self.close_call_prompts(&call_id, cx),
        }
    }

    fn apply_response(&mut self, record: &Value, cx: &mut Context<Self>) {
        if self.finish_plugin_call(record, cx) {
            return;
        }
        let command = record["command"].as_str().unwrap_or("?");
        // Only "started" leads to agent_start; anything else ends the wait here.
        if command == "prompt" && record["data"]["disposition"] != "started" {
            self.transcript.pending_prompt = false;
        }
        if command == "set_model" {
            self.switching_model = false;
        }
        let is_navigation = self
            .navigating
            .as_ref()
            .is_some_and(|(id, _)| record["id"].as_str() == Some(id.as_str()));
        if record["success"].as_bool() == Some(false) {
            if matches!(command, "get_fork_messages" | "fork" | "clone") {
                self.forking = None;
            }
            if command == "get_entries" {
                self.jumping = None;
            }
            if is_navigation {
                self.navigating = None;
            }
            if command == "compact" {
                self.transcript.compacting = false;
                let error = record["error"]
                    .as_str()
                    .unwrap_or("unknown error")
                    .to_string();
                self.finish_summary(SummaryState::Failed(error), &Value::Null);
                return;
            }
            let error = record["error"].as_str().unwrap_or("unknown error");
            self.push_notice(Tone::Error, format!("{command}: {error}"));
            return;
        }
        let data = &record["data"];
        match command {
            "get_state" => {
                self.model = ModelInfo::from_value(&data["model"]);
                self.thinking_level = data["thinkingLevel"].as_str().map(str::to_string);
                self.transcript.running = data["isStreaming"].as_bool().unwrap_or(false);
                self.session_name = data["sessionName"].as_str().map(str::to_string);
                if let Some(file) = data["sessionFile"].as_str() {
                    self.session_file = Some(PathBuf::from(file));
                }
            }
            "get_messages" if self.loading_history => {
                self.loading_history = false;
                let messages = data["messages"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                // Notices that arrived during startup stay after the history.
                let rules = self.plugins.read(cx).session_link_rules().to_vec();
                let mut rows = history_rows(messages, &rules);
                rows.append(&mut self.transcript.rows);
                self.transcript.rows = rows;
                self.needs_list_reset = true;
                self.history_loaded = true;
                self.request_stats();
            }
            "get_available_models" => {
                let mut models: Vec<ModelInfo> = data["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(ModelInfo::from_value)
                    .collect();
                // Group by provider, keeping pi's order inside each group.
                models.sort_by(|left, right| left.provider.cmp(&right.provider));
                self.available_models = Some(models);
            }
            "set_model" => {
                if let Some(model) = ModelInfo::from_value(data) {
                    eprintln!("pi-gpui: switched model to {}/{}", model.provider, model.id);
                    self.model = Some(model);
                }
                // The new model may support other thinking levels.
                self.send_all([
                    json!({ "type": "get_available_thinking_levels" }),
                    json!({ "type": "get_state" }),
                    json!({ "type": "get_session_stats" }),
                ]);
            }
            "get_available_thinking_levels" => {
                self.thinking_levels = data["levels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|level| level.as_str())
                    .map(|level| SharedString::from(level.to_string()))
                    .collect();
            }
            "set_thinking_level" => self.send_all([json!({ "type": "get_state" })]),
            "get_fork_messages" => self.continue_fork(data),
            "fork" | "clone" => self.finish_fork(data, cx),
            "prompt" if is_navigation => {
                if let Some((_, text)) = self.navigating.take() {
                    if let Some(text) = text {
                        self.composer
                            .update(cx, |composer, cx| composer.set_text(text, cx));
                    }
                    self.reload_transcript(cx);
                }
            }
            "get_commands" => {
                self.slash_commands = slash::builtin(self.capabilities);
                self.slash_commands.extend(slash::from_pi(data));
            }
            "get_entries" => {
                if let Some(jump) = self.jumping.take() {
                    let previous_len = self.transcript.rows.len();
                    match tree::jump_target(data, jump.kind, jump.from_end, &jump.text) {
                        Some(line) => self.navigate_to(&line, false),
                        None => self.push_notice(
                            Tone::Error,
                            "Could not go there: this message is not in pi's session tree."
                                .to_string(),
                        ),
                    }
                    self.sync_list(previous_len, Vec::new());
                }
                if let Some(view) = &mut self.tree {
                    let (lines, current) = tree::flatten(data);
                    view.selected = current.unwrap_or(lines.len().saturating_sub(1));
                    view.lines = Some(lines);
                    view.scroll_to_selected = true;
                }
            }
            "compact" => {
                self.transcript.compacting = false;
                self.finish_summary(SummaryState::Done, data);
            }
            "set_session_name" => self.send_all([json!({ "type": "get_state" })]),
            "get_session_stats" => {
                self.usage_stats = Some(usage::Stats::from_session_stats(data));
                if let Some(model) = &self.model {
                    self.compaction_reserve =
                        usage::compaction_reserve(&self.workspace, &model.provider, &model.id);
                }
                if !std::mem::take(&mut self.stats_notice) {
                    return;
                }
                let context = match (
                    data["contextUsage"]["tokens"].as_u64(),
                    data["contextUsage"]["contextWindow"].as_u64(),
                ) {
                    (Some(tokens), Some(window)) => format!(
                        "Context: {} of {} ({}%).",
                        format_tokens(tokens),
                        format_tokens(window),
                        data["contextUsage"]["percent"]
                            .as_f64()
                            .unwrap_or_default()
                            .round()
                    ),
                    _ => "Context: unknown until the next answer.".to_string(),
                };
                self.push_notice(
                    Tone::Info,
                    format!(
                        "Session: {}\nMessages: {} from you, {} answers, {} tool calls.\nTokens: {} in, {} out, {} cache read.\nCost: ${:.2}.\n{context}",
                        data["sessionFile"].as_str().unwrap_or("not saved yet"),
                        data["userMessages"],
                        data["assistantMessages"],
                        data["toolCalls"],
                        format_tokens(data["tokens"]["input"].as_u64().unwrap_or_default()),
                        format_tokens(data["tokens"]["output"].as_u64().unwrap_or_default()),
                        format_tokens(data["tokens"]["cacheRead"].as_u64().unwrap_or_default()),
                        data["cost"].as_f64().unwrap_or_default(),
                    ),
                );
            }
            "get_last_assistant_text" => match data["text"].as_str() {
                Some(text) if !text.is_empty() => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_string()));
                    self.push_notice(Tone::Info, "Copied the last answer.".to_string());
                }
                _ => self.push_notice(Tone::Info, "There is no answer to copy yet.".to_string()),
            },
            "export_html" => {
                if let Some(path) = data["path"].as_str() {
                    self.push_notice(Tone::Info, format!("Exported to {path}"));
                    cx.open_with_system(Path::new(path));
                }
            }
            _ => {}
        }
    }

    fn send_all(&mut self, commands: impl IntoIterator<Item = Value>) {
        for command in commands {
            if let Err(error) = self.send(command) {
                self.push_notice(Tone::Error, error);
                return;
            }
        }
    }

    /// Refreshes the numbers behind the context ring (silently).
    fn request_stats(&mut self) {
        if matches!(self.connection, Connection::Ready(_)) {
            let _ = self.send(json!({ "type": "get_session_stats" }));
        }
    }

    fn toggle_usage(&mut self, cx: &mut Context<Self>) {
        if self.usage_open {
            self.close_usage(cx);
            return;
        }
        // The click that closed it via "mouse down outside" must not reopen it.
        if self
            .usage_closed_at
            .is_some_and(|closed| closed.elapsed() < PICKER_REOPEN_GUARD)
        {
            return;
        }
        self.usage_open = true;
        self.request_stats();
        self._usage_tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        });
        cx.notify();
    }

    fn close_usage(&mut self, cx: &mut Context<Self>) {
        if self.usage_open {
            self.usage_open = false;
            self.usage_closed_at = Some(Instant::now());
            self._usage_tick = Task::ready(());
            cx.notify();
        }
    }

    /// Reloads the transcript after pi moved to another point or session.
    fn reload_transcript(&mut self, cx: &mut Context<Self>) {
        self.log_viewer = None;
        self.transcript.clear_rows();
        self.markdown_cache.clear();
        self.selection
            .update(cx, |selection, cx| selection.clear(cx));
        self.loading_history = true;
        self.needs_list_reset = true;
        self.forked = true;
        self.send_all([
            json!({ "type": "get_state" }),
            json!({ "type": "get_messages" }),
        ]);
    }

    fn toggle_model_picker(
        &mut self,
        _: &ToggleModelPicker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.capabilities.model_selection {
            return;
        }
        if self.model_picker.is_some() {
            self.close_model_picker(window, cx);
            return;
        }
        if self
            .picker_closed_at
            .is_some_and(|closed| closed.elapsed() < PICKER_REOPEN_GUARD)
            || !matches!(self.connection, Connection::Ready(_))
        {
            return;
        }
        let filter = cx.new(|cx| TextInput::single_line("Search models…", cx));
        let filter_subscription = cx.observe(&filter, |this, _, cx| {
            if let Some(picker) = &mut this.model_picker {
                picker.highlighted = 0;
                picker.scroll_to_highlight = true;
            }
            cx.notify();
        });
        window.focus(&filter.read(cx).focus_handle(cx), cx);
        self.model_picker = Some(ModelPicker {
            filter,
            highlighted: self.current_model_index(cx).unwrap_or(0),
            scroll: ScrollHandle::new(),
            scroll_to_highlight: true,
            _filter_subscription: filter_subscription,
        });
        let mut commands = vec![json!({ "type": "get_available_thinking_levels" })];
        if self.available_models.is_none() {
            commands.push(json!({ "type": "get_available_models" }));
        }
        self.send_all(commands);
        cx.notify();
    }

    fn dismiss_model_picker(
        &mut self,
        _: &DismissModelPicker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_model_picker(window, cx);
    }

    fn close_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model_picker.take().is_some() {
            self.picker_closed_at = Some(Instant::now());
            window.focus(&self.composer_focus_handle(cx), cx);
            cx.notify();
        }
    }

    fn filtered_models(&self, cx: &App) -> Vec<ModelInfo> {
        let query = self
            .model_picker
            .as_ref()
            .map(|picker| picker.filter.read(cx).text())
            .unwrap_or_default();
        self.available_models
            .iter()
            .flatten()
            .filter(|model| model.matches(&query))
            .cloned()
            .collect()
    }

    fn current_model_index(&self, cx: &App) -> Option<usize> {
        let current = self.model.as_ref()?;
        self.filtered_models(cx)
            .iter()
            .position(|model| model.provider == current.provider && model.id == current.id)
    }

    fn move_model_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.filtered_models(cx).len();
        if let Some(picker) = &mut self.model_picker
            && count > 0
        {
            let next = (picker.highlighted as isize + delta).rem_euclid(count as isize);
            picker.highlighted = next as usize;
            picker.scroll_to_highlight = true;
            cx.notify();
        }
    }

    fn confirm_model(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.model_picker else {
            return;
        };
        let highlighted = picker.highlighted;
        if let Some(model) = self.filtered_models(cx).get(highlighted).cloned() {
            self.select_model(model, window, cx);
        }
    }

    fn select_model(&mut self, model: ModelInfo, window: &mut Window, cx: &mut Context<Self>) {
        self.close_model_picker(window, cx);
        if self.model.as_ref() == Some(&model) {
            return;
        }
        self.switching_model = true;
        self.send_all([json!({
            "type": "set_model",
            "provider": model.provider,
            "modelId": model.id,
        })]);
        cx.notify();
    }

    fn select_thinking_level(&mut self, level: SharedString, cx: &mut Context<Self>) {
        self.thinking_level = Some(level.to_string());
        self.send_all([json!({ "type": "set_thinking_level", "level": level })]);
        cx.notify();
    }

    fn finish_streaming(&mut self, changed: &mut Vec<usize>) {
        if let Some(index) = self.transcript.finish_streaming() {
            changed.push(index);
        }
    }

    fn apply_extension_request(
        &mut self,
        record: &Value,
        changed: &mut Vec<usize>,
        cx: &mut Context<Self>,
    ) {
        if self.open_dialog(record, changed, cx) {
            return;
        }
        let method = record["method"].as_str().unwrap_or_default();
        match method {
            "notify" => {
                let tone = match record["notifyType"].as_str() {
                    Some("error") => Tone::Error,
                    Some("warning") => Tone::Warning,
                    _ => Tone::Info,
                };
                let text = record["message"].as_str().unwrap_or_default().to_string();
                self.push_notice(tone, text);
            }
            "set_editor_text" => {
                if let Some(text) = record["text"].as_str() {
                    let text = text.to_string();
                    self.composer
                        .update(cx, |composer, cx| composer.set_text(text, cx));
                }
            }
            "setStatus" if record["statusKey"] == usage::STATUS_KEY => {
                if let Some(extra) = record["statusText"].as_str().and_then(usage::Extra::parse) {
                    self.usage_extra = Some(extra);
                }
            }
            "setStatus" if record["statusKey"] == controls::TODOS_KEY => {
                self.tasks =
                    controls::parse_tasks(record["statusText"].as_str().unwrap_or_default());
                // Open while pi works through it; folds away once all is done.
                self.tasks_open = self.transcript.running
                    && !self.tasks.iter().all(|task| task.status == "completed");
                cx.notify();
            }
            "setStatus" if record["statusKey"] == controls::GOAL_KEY => {
                self.goal = record["statusText"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                cx.notify();
            }
            // Other statuses, setWidget, setTitle: no UI for them yet.
            _ => {}
        }
    }

    fn on_process_exited(
        &mut self,
        agent: &str,
        status: Option<std::process::ExitStatus>,
        stderr_tail: String,
        changed: &mut Vec<usize>,
        cx: &mut Context<Self>,
    ) {
        self.transcript.running = false;
        self.transcript.pending_prompt = false;
        self.finish_streaming(changed);
        self.close_dialog(dialog::DialogState::Closed, changed, cx);
        self.queued_dialog_answer = None;
        self.fail_plugin_calls(cx);
        let status =
            status.map_or_else(|| "unknown status".to_string(), |status| status.to_string());
        let mut text = format!("{agent} exited ({status}).");
        let stderr_tail = stderr_tail.trim();
        if !stderr_tail.is_empty() {
            text.push('\n');
            text.push_str(stderr_tail);
        }
        self.connection = Connection::Exited(text.clone());
        self.push_notice(Tone::Error, text);
    }

    /// The backend gave up before a session existed: show its stderr tail in
    /// the banner, the same way a missing pi does.
    fn on_backend_failed(
        &mut self,
        message: String,
        changed: &mut Vec<usize>,
        cx: &mut Context<Self>,
    ) {
        self.transcript.running = false;
        self.transcript.pending_prompt = false;
        self.finish_streaming(changed);
        self.close_dialog(dialog::DialogState::Closed, changed, cx);
        self.queued_dialog_answer = None;
        self.fail_plugin_calls(cx);
        self.connection = Connection::Failed(message.clone());
        self.push_notice(Tone::Error, message);
    }

    /// The agent cannot work without a provider: show its own setup, never
    /// run it hidden. The backend is dropped: a provider configured elsewhere
    /// takes effect on Reconnect.
    fn on_auth_required(
        &mut self,
        auth: AuthRequired,
        changed: &mut Vec<usize>,
        cx: &mut Context<Self>,
    ) {
        self.transcript.running = false;
        self.transcript.pending_prompt = false;
        self.finish_streaming(changed);
        self.close_dialog(dialog::DialogState::Closed, changed, cx);
        self.queued_dialog_answer = None;
        self.fail_plugin_calls(cx);
        let message = auth.message.clone();
        self.auth = Some(AuthPrompt::new(auth));
        self.connection = Connection::NeedsAuth(message);
        cx.emit(ChatEvent::Changed);
    }

    /// ACP `usage_update`: context tokens and, when the agent reports it, cost.
    fn apply_acp_usage(&mut self, usage: &Value, cx: &mut Context<Self>) {
        let mut stats = self.usage_stats.take().unwrap_or_default();
        if let Some(used) = usage["used"].as_u64() {
            stats.context_tokens = Some(used);
        }
        if let Some(size) = usage["size"].as_u64() {
            stats.context_window = Some(size);
        }
        if let Some(cost) = usage["cost"].as_f64() {
            stats.cost = cost;
        }
        self.usage_stats = Some(stats);
        cx.notify();
    }

    fn push_notice(&mut self, tone: Tone, text: String) {
        if tone != Tone::Info {
            eprintln!("pi-gpui: {text}");
        }
        self.transcript.notice(tone, text);
    }

    /// What pi is doing right now, shown above the composer.
    fn activity(&self) -> Option<String> {
        if self.forking.is_some() {
            return Some("Forking…".to_string());
        }
        if self.navigating.is_some() || self.jumping.is_some() {
            return Some("Moving in the session tree…".to_string());
        }
        if self.transcript.compacting {
            return Some("Compacting context…".to_string());
        }
        if self.loading_history {
            return Some("Loading history…".to_string());
        }
        if !self.transcript.running {
            return self
                .transcript
                .pending_prompt
                .then(|| "Sending…".to_string());
        }
        if self.dialog.is_some() {
            return Some("Waiting for your answer…".to_string());
        }
        let running_tool = self
            .transcript
            .rows
            .iter()
            .rev()
            .take(64)
            .find_map(|row| match row {
                Row::Tool {
                    name,
                    status: ToolStatus::Running,
                    ..
                } => Some(name.clone()),
                _ => None,
            });
        if let Some(name) = running_tool {
            return Some(format!("Running {name}…"));
        }
        let streaming = self
            .transcript
            .active_assistant
            .and_then(|index| self.transcript.rows.get(index));
        Some(match streaming {
            Some(Row::Assistant { text, .. }) if !text.is_empty() => "Writing…".to_string(),
            Some(Row::Assistant { thinking, .. })
                if thinking.iter().any(|block| !block.is_empty()) =>
            {
                "Thinking…".to_string()
            }
            _ => "Working…".to_string(),
        })
    }

    pub fn model_label(&self) -> String {
        match (&self.model, &self.thinking_level) {
            (Some(model), Some(level)) => format!("{} · {level}", model.name),
            (Some(model), None) => model.name.to_string(),
            _ => "Model".to_string(),
        }
    }

    /// Coarse state for the window title bar.
    pub fn status(&self) -> ChatStatus {
        match &self.connection {
            Connection::Failed(_) | Connection::Exited(_) | Connection::NeedsAuth(_) => {
                ChatStatus::Stopped
            }
            Connection::Ready(_)
                if self.transcript.running
                    || self.transcript.pending_prompt
                    || self.loading_history =>
            {
                ChatStatus::Busy
            }
            Connection::Ready(_) => ChatStatus::Ready,
        }
    }
}

async fn pump_events(
    this: WeakEntity<ChatView>,
    mut receiver: mpsc::Receiver<AgentEvent>,
    cx: &mut AsyncApp,
) {
    while let Some(first) = receiver.next().await {
        let mut batch = vec![first];
        while batch.len() < MAX_RECORDS_PER_UPDATE {
            match receiver.try_recv() {
                Ok(message) => batch.push(message),
                _ => break,
            }
        }
        if this
            .update(cx, |this, cx| this.apply_batch(batch, cx))
            .is_err()
        {
            return;
        }
    }
}

/// A per-chat file the agent extension reads its permission mode from.
fn permission_file_path() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!("{}-{n}.txt", std::process::id());
    crate::sessions::app_data_directory()
        .unwrap_or_default()
        .join("permissions")
        .join(name)
}

/// The agent modes of one chat, as the extension reads them.
fn write_modes(path: &Path, permission: &str, experience: &str, autopilot: bool) {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory).ok();
    }
    let modes = serde_json::json!({
        "permission_mode": permission,
        "pi_experience": experience,
        "autopilot": autopilot,
    });
    if let Err(error) = std::fs::write(path, modes.to_string()) {
        eprintln!("pi-gpui: could not write this chat's agent modes: {error}");
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|age| age.as_millis() as i64)
        .unwrap_or_default()
}

/// Local time of a Unix ms timestamp: "14:05" today, "12 Nov 14:05" on other
/// days (with the year when it is not this one); `full` always gives the
/// date with seconds.
fn format_time(at: i64, full: bool) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let local = |ms: i64| {
        let seconds = (ms / 1000) as libc::time_t;
        // SAFETY: localtime_r only writes into the struct we pass.
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&seconds, &mut tm);
            tm
        }
    };
    let tm = local(at);
    let today = local(now_ms());
    let time = format!("{:02}:{:02}", tm.tm_hour, tm.tm_min);
    let month = MONTHS[tm.tm_mon.clamp(0, 11) as usize];
    let year = 1900 + tm.tm_year;
    if full {
        return format!("{} {month} {year}, {time}:{:02}", tm.tm_mday, tm.tm_sec);
    }
    if (tm.tm_year, tm.tm_yday) == (today.tm_year, today.tm_yday) {
        time
    } else if tm.tm_year == today.tm_year {
        format!("{} {month} {time}", tm.tm_mday)
    } else {
        format!("{} {month} {year} {time}", tm.tm_mday)
    }
}

/// Rebuilds rows from `get_messages`. Tool calls come from the assistant's
/// `toolCall` blocks and are completed by the matching `toolResult` message,
/// the same shape the live stream produces from `tool_execution_*` events.
fn history_rows(messages: &[Value], link_rules: &[SessionLinkRule]) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut tool_rows = HashMap::new();
    for message in messages {
        match message["role"].as_str().unwrap_or_default() {
            "user" => {
                let text = sessions::message_text(message);
                rows.push(Row::User {
                    at: message["timestamp"].as_i64(),
                    images: Picture::of_message(&message["content"], &text),
                    text: SharedString::from(text),
                    steering: false,
                })
            }
            "assistant" => {
                let (text, thinking) = assistant_blocks(message);
                let error = stop_error(message);
                if !text.is_empty() || !thinking.is_empty() || error.is_some() {
                    rows.push(Row::Assistant {
                        at: message["timestamp"].as_i64(),
                        text,
                        thinking,
                        streaming: false,
                        error,
                        thought_overrides: BTreeMap::new(),
                    });
                }
                for block in message["content"].as_array().into_iter().flatten() {
                    if block["type"] != "toolCall" {
                        continue;
                    }
                    let name = block["name"].as_str().unwrap_or("tool").to_string();
                    rows.push(Row::Tool {
                        links: session_links::collect(
                            link_rules,
                            &name,
                            &block["arguments"],
                            &Value::Null,
                        ),
                        name,
                        detail: tool_detail(&block["arguments"]),
                        status: ToolStatus::Running,
                        output: String::new(),
                        images: Vec::new(),
                        expanded: None,
                        view: None,
                        log: ToolLog::default(),
                        details: Value::Null,
                        dismissed: false,
                    });
                    if let Some(id) = block["id"].as_str() {
                        tool_rows.insert(id.to_string(), rows.len() - 1);
                    }
                }
            }
            "toolResult" => {
                let index = message["toolCallId"]
                    .as_str()
                    .and_then(|id| tool_rows.get(id).copied());
                if let Some(index) = index
                    && let Some(Row::Tool {
                        name,
                        status,
                        output,
                        images,
                        log,
                        links,
                        details,
                        ..
                    }) = rows.get_mut(index)
                {
                    for link in
                        session_links::collect(link_rules, name, &Value::Null, &message["details"])
                    {
                        if !links.contains(&link) {
                            links.push(link);
                        }
                    }
                    *details = message["details"].clone();
                    let text = content_text(message);
                    *output = if is_shell(name) {
                        tail_lines(&text)
                    } else {
                        preview_lines(&text)
                    };
                    log.text = Arc::from(text);
                    log.file = message["details"]["fullOutputPath"]
                        .as_str()
                        .map(PathBuf::from);
                    *images = Picture::from_content(&message["content"]);
                    *status = if message["isError"].as_bool() == Some(true) {
                        ToolStatus::Failed
                    } else {
                        ToolStatus::Done
                    };
                }
            }
            "bashExecution" => {
                let text = message["output"].as_str().unwrap_or_default();
                rows.push(Row::Tool {
                    name: "bash (manual)".to_string(),
                    detail: tool_detail(&json!({ "command": message["command"] })),
                    status: if message["exitCode"].as_i64() == Some(0) {
                        ToolStatus::Done
                    } else {
                        ToolStatus::Failed
                    },
                    output: tail_lines(text),
                    images: Vec::new(),
                    expanded: None,
                    view: None,
                    log: ToolLog {
                        text: Arc::from(text),
                        file: message["fullOutputPath"].as_str().map(PathBuf::from),
                        ..ToolLog::default()
                    },
                    links: Vec::new(),
                    details: Value::Null,
                    dismissed: false,
                })
            }
            "compactionSummary" => rows.push(Row::Summary {
                kind: SummaryKind::Compaction,
                state: SummaryState::Done,
                summary: message["summary"].as_str().unwrap_or_default().to_string(),
                tokens_before: message["tokensBefore"].as_u64(),
                tokens_after: None,
                expanded: false,
            }),
            "branchSummary" => rows.push(Row::Summary {
                kind: SummaryKind::Branch,
                state: SummaryState::Done,
                summary: message["summary"].as_str().unwrap_or_default().to_string(),
                tokens_before: None,
                tokens_after: None,
                expanded: false,
            }),
            "custom" if message["display"].as_bool() == Some(true) => rows.push(Row::Notice {
                tone: Tone::Info,
                text: sessions::message_text(message),
            }),
            _ => {}
        }
    }
    // A call without a result was interrupted; do not show it as still running.
    for row in &mut rows {
        if let Row::Tool { status, .. } = row
            && *status == ToolStatus::Running
        {
            *status = ToolStatus::Failed;
        }
    }
    rows
}

fn tool_icon(name: &str) -> IconName {
    match name {
        "bash" | "bash (manual)" => IconName::Terminal,
        "read" | "write" | "edit" | "ls" | "find" | "grep" => IconName::File,
        _ => IconName::Tool,
    }
}

fn stop_error(message: &Value) -> Option<String> {
    match message["stopReason"].as_str() {
        Some("error") => Some(
            message["errorMessage"]
                .as_str()
                .unwrap_or("Provider error")
                .to_string(),
        ),
        Some("aborted") => Some("Response interrupted.".to_string()),
        _ => None,
    }
}

/// Text and thinking blocks of an assistant message.
fn assistant_blocks(message: &Value) -> (String, Vec<String>) {
    if let Some(text) = message["content"].as_str() {
        return (text.to_string(), Vec::new());
    }
    let mut text = Vec::new();
    let mut thinking = Vec::new();
    for block in message["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => text.extend(block["text"].as_str()),
            Some("thinking") => thinking.extend(
                block["thinking"]
                    .as_str()
                    .filter(|thought| !thought.trim().is_empty())
                    .map(str::to_string),
            ),
            _ => {}
        }
    }
    (text.join("\n\n"), thinking)
}

struct Thought {
    /// From a `**Heading**` line; untitled thoughts preview their first line.
    title: Option<String>,
    body: String,
}

impl Thought {
    fn preview(&self) -> String {
        self.title
            .clone()
            .unwrap_or_else(|| sessions::one_line(&self.body, 200))
    }

    /// Worth a disclosure button: there is more text than the one-line preview.
    fn is_expandable(&self) -> bool {
        if self.title.is_some() {
            !self.body.is_empty()
        } else {
            self.body
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count()
                > 1
                || self.body.chars().count() > 90
        }
    }
}

fn text_hash(text: &str) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Image previews under a message or tool result. A click on an image file
/// opens it.
fn thumbnails(row: usize, images: &[Picture], colors: &crate::ui::ThemeColors) -> AnyElement {
    h_flex()
        .flex_wrap()
        .gap(px(8.))
        .children(images.iter().enumerate().map(|(position, picture)| {
            let path = match picture {
                Picture::File(path) => Some(path.clone()),
                Picture::Data(_) => None,
            };
            div()
                .id(ElementId::Name(format!("thumb-{row}-{position}").into()))
                .rounded(px(6.))
                .border_1()
                .border_color(colors.border_variant)
                .overflow_hidden()
                .when_some(path, |this, path| {
                    this.cursor_pointer()
                        .on_click(move |_, _, cx| cx.open_with_system(&path))
                })
                .child(
                    gpui::img(picture.source())
                        .max_w(px(320.))
                        .max_h(px(200.))
                        .object_fit(gpui::ObjectFit::Contain),
                )
        }))
        .into_any_element()
}

/// A small chevron button that opens or closes a detail section.
fn disclosure_button(
    id: impl Into<ElementId>,
    open: bool,
    what: &str,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> IconButton {
    IconButton::new(
        id,
        if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        },
    )
    .size(ButtonSize::Compact)
    .icon_size(IconSize::XSmall)
    .tooltip(Tooltip::text(if open {
        format!("Hide {what}")
    } else {
        format!("Show {what}")
    }))
    .on_click(on_click)
}

/// Splits thinking into separate thoughts: every block is a thought, and
/// inside a block a line that is entirely `**Title**` starts a new one (the
/// format reasoning summaries use). Untitled thoughts take their first line.
fn split_thoughts(blocks: &[String]) -> Vec<Thought> {
    let mut thoughts = Vec::new();
    for block in blocks {
        let mut current: Option<Thought> = None;
        for line in block.lines() {
            let trimmed = line.trim();
            let heading = trimmed
                .strip_prefix("**")
                .and_then(|rest| rest.strip_suffix("**"))
                .filter(|title| !title.is_empty() && !title.contains("**"));
            if let Some(title) = heading {
                thoughts.extend(current.take());
                current = Some(Thought {
                    title: Some(title.trim().to_string()),
                    body: String::new(),
                });
            } else {
                let thought = current.get_or_insert_with(|| Thought {
                    title: None,
                    body: String::new(),
                });
                thought.body.push_str(line);
                thought.body.push('\n');
            }
        }
        thoughts.extend(current.take());
    }
    thoughts
        .into_iter()
        .filter_map(|mut thought| {
            thought.body = thought.body.trim().to_string();
            (thought.title.is_some() || !thought.body.is_empty()).then_some(thought)
        })
        .collect()
}

/// `200000` → `200K`, `1000000` → `1M`.
/// "850", "128k", "7.9M", "155M".
fn format_tokens(tokens: u64) -> String {
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..1_000_000 => format!("{}k", tokens / 1_000),
        1_000_000..10_000_000 => {
            let tenths = tokens / 100_000;
            if tenths.is_multiple_of(10) {
                format!("{}M", tenths / 10)
            } else {
                format!("{}.{}M", tenths / 10, tenths % 10)
            }
        }
        _ => format!("{}M", tokens / 1_000_000),
    }
}

fn content_text(result: &Value) -> String {
    if let Some(text) = result.as_str() {
        return text.to_string();
    }
    result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_detail(args: &Value) -> String {
    const PREFERRED_KEYS: [&str; 7] = [
        "command",
        "path",
        "file_path",
        "pattern",
        "query",
        "url",
        "task",
    ];
    let detail = PREFERRED_KEYS
        .iter()
        .find_map(|key| args[*key].as_str())
        .map(|value| value.lines().next().unwrap_or_default().to_string())
        .unwrap_or_else(|| {
            if args.is_null() {
                String::new()
            } else {
                args.to_string()
            }
        });
    truncate_chars(&detail, 160)
}

fn preview_lines(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut preview = truncate_chars(
        &lines
            .iter()
            .take(TOOL_OUTPUT_PREVIEW_LINES)
            .copied()
            .collect::<Vec<_>>()
            .join("\n"),
        TOOL_OUTPUT_PREVIEW_CHARS,
    );
    if lines.len() > TOOL_OUTPUT_PREVIEW_LINES {
        preview.push_str(&format!(
            "\n… {} more lines",
            lines.len() - TOOL_OUTPUT_PREVIEW_LINES
        ));
    }
    preview
}

/// The newest lines of output, for a command that is still running (or a
/// finished one, whose end says how it went).
fn tail_lines(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(TOOL_OUTPUT_PREVIEW_LINES);
    let tail = lines[start..].join("\n");
    // Keep the end of an overlong line, not its start.
    let tail = match tail.char_indices().rev().nth(TOOL_OUTPUT_PREVIEW_CHARS) {
        Some((index, _)) => format!("…{}", &tail[index..]),
        None => tail,
    };
    if start > 0 {
        format!("… {start} earlier lines\n{tail}")
    } else {
        tail
    }
}

fn is_shell(tool: &str) -> bool {
    tool == "bash" || tool == "bash (manual)" || tool == "powershell"
}

/// "850 ms", "4.2 s", "3 m 05 s".
fn format_duration(ms: u64) -> String {
    match ms {
        0..1_000 => format!("{ms} ms"),
        1_000..60_000 => format!("{:.1} s", ms as f64 / 1000.),
        _ => format!("{} m {:02} s", ms / 60_000, ms / 1000 % 60),
    }
}

fn truncate_chars(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((index, _)) => format!("{}…", &text[..index]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn tail_keeps_the_newest_lines() {
        let text: String = (1..=30).map(|line| format!("line {line}\n")).collect();
        let tail = tail_lines(&text);
        assert!(tail.starts_with("… 18 earlier lines\nline 19"));
        assert!(tail.ends_with("line 30"));
        assert_eq!(tail_lines("one\ntwo"), "one\ntwo");
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(format_duration(850), "850 ms");
        assert_eq!(format_duration(4_210), "4.2 s");
        assert_eq!(format_duration(185_000), "3 m 05 s");
    }

    use super::*;

    #[test]
    fn assistant_blocks_split_text_and_thinking() {
        let message = json!({
            "content": [
                { "type": "thinking", "thinking": "plan" },
                { "type": "text", "text": "one" },
                { "type": "toolCall", "id": "x", "name": "bash", "arguments": {} },
                { "type": "text", "text": "two" }
            ]
        });
        assert_eq!(
            assistant_blocks(&message),
            ("one\n\ntwo".to_string(), vec!["plan".to_string()])
        );
    }

    #[test]
    fn previews_respect_char_boundaries() {
        assert_eq!(truncate_chars("größe", 3), "grö…");
        let long = (1..=20)
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(preview_lines(&long).ends_with("… 8 more lines"));
    }

    #[test]
    fn history_pairs_tool_calls_with_results() {
        let messages = vec![
            json!({ "role": "system", "content": "" }),
            json!({ "role": "user", "content": "list files" }),
            json!({ "role": "assistant", "stopReason": "toolUse", "content": [
                { "type": "text", "text": "Checking" },
                { "type": "toolCall", "id": "a", "name": "bash", "arguments": { "command": "ls" } },
                { "type": "toolCall", "id": "b", "name": "read", "arguments": { "path": "x" } }
            ]}),
            json!({ "role": "toolResult", "toolCallId": "a", "isError": false,
                    "content": [{ "type": "text", "text": "src" }] }),
            json!({ "role": "assistant", "stopReason": "stop", "content": [{ "type": "text", "text": "done" }] }),
        ];
        let rows = history_rows(&messages, &[]);
        assert_eq!(rows.len(), 5);
        assert!(matches!(&rows[0], Row::User { text, .. } if text.as_ref() == "list files"));
        assert!(
            matches!(&rows[2], Row::Tool { status: ToolStatus::Done, output, .. } if output == "src")
        );
        // No result for "b": shown as interrupted, not running forever.
        assert!(matches!(
            &rows[3],
            Row::Tool {
                status: ToolStatus::Failed,
                ..
            }
        ));
        assert!(matches!(&rows[4], Row::Assistant { text, .. } if text == "done"));
    }

    #[test]
    fn history_keeps_the_details_agent_cards_read() {
        let messages = vec![
            json!({ "role": "assistant", "content": [
                { "type": "toolCall", "id": "p", "name": "propose_plan", "arguments": {} }
            ]}),
            json!({ "role": "toolResult", "toolCallId": "p", "isError": false,
                    "content": [{ "type": "text", "text": "Plan ready" }],
                    "details": { "plan": { "title": "Ship it", "markdown": "1. Do it" } } }),
        ];
        let rows = history_rows(&messages, &[]);
        let Row::Tool { details, .. } = &rows[0] else {
            panic!("expected a tool row")
        };
        assert_eq!(agent::plan_of(details).unwrap().title, "Ship it");
    }

    #[test]
    fn thoughts_split_by_block_and_heading() {
        let blocks = vec![
            "**Inspecting the repo**\nLooking at src first.\n\n**Planning**\nThen tests."
                .to_string(),
            "Plain thought without a heading.\nSecond line.".to_string(),
        ];
        let thoughts = split_thoughts(&blocks);
        let previews: Vec<String> = thoughts.iter().map(Thought::preview).collect();
        assert_eq!(
            previews,
            [
                "Inspecting the repo",
                "Planning",
                "Plain thought without a heading."
            ]
        );
        assert_eq!(thoughts[0].body, "Looking at src first.");
        // The untitled thought keeps its full text and is not duplicated as a title.
        assert_eq!(thoughts[2].title, None);
        assert_eq!(
            thoughts[2].body,
            "Plain thought without a heading.\nSecond line."
        );
        assert!(thoughts[2].is_expandable());
        let short = split_thoughts(&["Short thought.".to_string()]);
        assert!(!short[0].is_expandable());
        assert!(split_thoughts(&["  ".to_string()]).is_empty());
    }

    #[test]
    fn token_counts_are_short() {
        assert_eq!(format_tokens(850), "850");
        assert_eq!(format_tokens(200_000), "200k");
        assert_eq!(format_tokens(1_000_000), "1M");
        assert_eq!(format_tokens(7_940_000), "7.9M");
        assert_eq!(format_tokens(155_300_000), "155M");
    }

    #[test]
    fn tool_detail_prefers_command() {
        assert_eq!(tool_detail(&json!({ "command": "ls -la\npwd" })), "ls -la");
        assert_eq!(
            tool_detail(&json!({ "path": "src/main.rs" })),
            "src/main.rs"
        );
    }
}
