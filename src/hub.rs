//! Root view: side panels (projects and sessions, files, changes)
//! around the active chat.
//!
//! Every opened session owns its own pi process. Switching between them never
//! stops work; closing the app closes stdin of each process.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use gpui::{
    AnyElement, AnyView, App, Bounds, ClickEvent, Context, CursorStyle, ElementId, Entity,
    FocusHandle, Focusable, FontWeight, KeyBinding, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, ScrollHandle, SharedString, StyleRefinement,
    Subscription, Task, Window, WindowControlArea, actions, anchored, deferred, div, point, px,
};
use serde_json::{Value, json};

use crate::agent::acp;
use crate::browser::BrowserView;
use crate::chat::{ChatEvent, ChatStatus, ChatView, DetailsExpanded};
use crate::diff::DiffPanel;
use crate::dock::{DockSide, Docks, PanelKind, right_share};
use crate::file_tree::{FilesEvent, FilesPanel};
use crate::pi::{self, Installation};
use crate::pi_updates;
use crate::platform;
use crate::plugins::{
    CommandContext, PluginEvent, PluginRegistry, PluginReply, PluginRequest, PluginSetting,
    RunPluginCommand, SettingKind,
};
use crate::sessions::{self as store, SessionKey, SessionSummary};
use crate::settings::{self, Settings};
use crate::terminal;
use crate::text_input::TextInput;
use crate::ui::AnimationTicker;
use crate::ui::prelude::*;
use crate::updater::{AutoUpdater, UPSTREAM_BASE, UPSTREAM_REPOSITORY, UpdateStatus};
use gpui_kit::component::scroll::ScrollableElement;

actions!(
    hub,
    [
        AddWorkspace,
        NewChat,
        NewWorktreeChat,
        CloseChat,
        ToggleDetails,
        CancelRename,
        OpenSettings,
        CloseSettings,
        Minimize,
        Zoom,
        ToggleFullScreen,
        ToggleLeftDock,
        ToggleRightDock,
        ToggleFiles,
        ToggleChanges,
        ReloadSessions,
        SearchSessions,
        CloseSessionSearch,
        ToggleSearchCase,
        ToggleSearchWord,
        ToggleSearchRegex,
        CloseBranchMenu,
        ToggleTerminal,
        NewTerminal,
        AddTerminalSelection,
        OpenInFavourite,
        ShowShortcuts,
        OpenPalette,
        ClosePalette
    ]
);

mod commands;
mod drawer;
mod file_view;
mod login;
mod open_in;
mod overview;
mod palette;
mod scripts;
mod search;
mod sessions;
mod settings_page;
mod shortcuts;
mod title_bar;
mod updater;
mod workspaces;

use drawer::TerminalTabs;

/// ⌘1…⌘9: the n-th open session tab (1-based).
#[derive(Clone, PartialEq, Debug, gpui::Action)]
#[action(namespace = hub, no_json)]
pub struct SelectSession {
    pub index: usize,
}

const KEY_CONTEXT: &str = "Hub";
const RENAME_CONTEXT: &str = "SessionRename";
const BRANCH_MENU_CONTEXT: &str = "BranchMenu";
/// The terminal drawer: never shorter than this, never taller than
/// `TERMINAL_MAX_SHARE` of the window.
const TERMINAL_MIN_HEIGHT: f32 = 120.;
const TERMINAL_DEFAULT_HEIGHT: f32 = 280.;
const TERMINAL_MAX_SHARE: f32 = 0.75;
const TERMINAL_HEADER_HEIGHT: f32 = 34.;
const SETTINGS_FIELD_CONTEXT: &str = "SettingsField";
/// Width of the chat width slider's track on the Settings page, and the
/// diameter of its knob.
const CHAT_WIDTH_TRACK: f32 = 180.;
const KNOB: f32 = 14.;
/// The preset a press at `x` on the chat width slider picks: the slider has
/// three stops, and only the field or the chat's own edges set anything else.
fn set_preset_width(x: Pixels, track: Bounds<Pixels>, room: f32, cx: &mut Context<HubView>) {
    let knob = f32::from(Settings::get(cx).scaled(KNOB));
    let along = ((f32::from(x) - f32::from(track.left()) - knob / 2.)
        / (f32::from(track.size.width) - knob).max(1.))
    .clamp(0., 1.);
    let share = settings::snap_chat_share(
        settings::MIN_CHAT_WIDTH_SHARE + along * (1. - settings::MIN_CHAT_WIDTH_SHARE),
    );
    let width = (share * room).round();
    if (width - Settings::get(cx).chat_width).abs() > 0.5 {
        settings::set(cx, "chat_width", json!(width));
    }
}

/// Height of the strip of open session tabs above the chat.
const TAB_BAR_HEIGHT: f32 = 34.;
const SESSIONS_PER_WORKSPACE: usize = 20;
/// How long the first sessions wait for plugin manifests to be read.
const PLUGIN_LOAD_PATIENCE: std::time::Duration = std::time::Duration::from_secs(3);
/// Our own title bar replaces the native one (see `main.rs`). The traffic
/// lights are placed at (12, 11) so they sit centered in this height.
pub const TITLE_BAR_HEIGHT: f32 = 38.;
/// Room for the macOS traffic lights, as in Zed's `TRAFFIC_LIGHT_PADDING`.
const TRAFFIC_LIGHT_PADDING: f32 = 84.;

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(
            crate::keys::binding("cmd-o"),
            AddWorkspace,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new(crate::keys::binding("cmd-n"), NewChat, Some(KEY_CONTEXT)),
        KeyBinding::new(
            crate::keys::binding("cmd-shift-n"),
            NewWorktreeChat,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new(crate::keys::binding("cmd-w"), CloseChat, Some(KEY_CONTEXT)),
        KeyBinding::new(
            crate::keys::binding("cmd-shift-e"),
            ToggleDetails,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new("escape", CancelRename, Some(RENAME_CONTEXT)),
        KeyBinding::new("escape", CloseBranchMenu, Some(BRANCH_MENU_CONTEXT)),
        KeyBinding::new(
            crate::keys::binding("cmd-,"),
            OpenSettings,
            Some(KEY_CONTEXT),
        ),
        // Esc closes the settings page; the page lives at the hub's context.
        KeyBinding::new("escape", CloseSettings, Some(KEY_CONTEXT)),
        KeyBinding::new(
            crate::keys::binding("cmd-b"),
            ToggleLeftDock,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new(
            crate::keys::binding("cmd-r"),
            ToggleRightDock,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new(
            crate::keys::binding("cmd-shift-r"),
            ReloadSessions,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new(
            crate::keys::binding("cmd-e"),
            OpenInFavourite,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new(
            crate::keys::binding("cmd-shift-f"),
            SearchSessions,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new("escape", CloseSessionSearch, Some(search::SEARCH_CONTEXT)),
        KeyBinding::new(
            crate::keys::binding("alt-cmd-c"),
            ToggleSearchCase,
            Some(search::SEARCH_CONTEXT),
        ),
        KeyBinding::new(
            crate::keys::binding("alt-cmd-w"),
            ToggleSearchWord,
            Some(search::SEARCH_CONTEXT),
        ),
        KeyBinding::new(
            crate::keys::binding("alt-cmd-x"),
            ToggleSearchRegex,
            Some(search::SEARCH_CONTEXT),
        ),
    ]);
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-m", Minimize, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, Some(KEY_CONTEXT)),
    ]);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([KeyBinding::new("f11", ToggleFullScreen, Some(KEY_CONTEXT))]);
    cx.bind_keys((1..=9).map(|index| {
        KeyBinding::new(
            crate::keys::binding(&format!("cmd-{index}")),
            SelectSession { index },
            Some(KEY_CONTEXT),
        )
    }));
    cx.bind_keys([KeyBinding::new(
        crate::keys::binding("cmd-j"),
        ToggleTerminal,
        Some(KEY_CONTEXT),
    )]);
    cx.bind_keys([
        KeyBinding::new(
            crate::keys::binding("cmd-k"),
            OpenPalette,
            Some(KEY_CONTEXT),
        ),
        KeyBinding::new("escape", ClosePalette, Some(palette::PALETTE_CONTEXT)),
    ]);
    // Ctrl+Shift+`: gpui reports the shifted key as `~` on a real keyboard and
    // as shift+` elsewhere; bind both.
    cx.bind_keys([
        KeyBinding::new("ctrl-~", NewTerminal, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-shift-`", NewTerminal, Some(KEY_CONTEXT)),
    ]);
    cx.bind_keys([KeyBinding::new(
        crate::keys::binding("cmd-/"),
        ShowShortcuts,
        Some(KEY_CONTEXT),
    )]);
    // Add the terminal selection to the message, like copy in a terminal.
    cx.bind_keys([KeyBinding::new(
        crate::keys::binding("cmd-shift-a"),
        AddTerminalSelection,
        Some(terminal::KEY_CONTEXT),
    )]);
}

enum InstallationState {
    Checking,
    Ready(Installation),
    Failed(pi::CheckError),
}

#[derive(PartialEq, Eq)]
enum SessionsState {
    NotLoaded,
    Loading,
    Loaded,
}

/// One session line in the sidebar.
#[derive(Clone)]
struct SessionRow {
    id: ElementId,
    title: String,
    open_chat: Option<Entity<ChatView>>,
    workspace: PathBuf,
    /// A pi file or an ACP session; `None` for a new chat that has no id yet.
    key: Option<SessionKey>,
    /// "3h" for listed sessions.
    age: Option<String>,
    /// Agent metadata, shown in the row's tooltip (ACP lists it).
    detail: Option<SharedString>,
    hidden: bool,
}

impl SessionRow {
    fn pi_file(&self) -> Option<&Path> {
        self.key.as_ref().and_then(SessionKey::pi_file)
    }
}

struct SessionMenu {
    row: SessionRow,
    position: Point<Pixels>,
}

struct Renaming {
    row: SessionRow,
    input: Entity<TextInput>,
}

impl Renaming {
    fn matches(&self, row: &SessionRow) -> bool {
        match (&self.row.key, &row.key) {
            (Some(left), Some(right)) => left == right,
            _ => self.row.open_chat.is_some() && self.row.open_chat == row.open_chat,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdatePopover {
    Upstream,
    Pi,
    Extensions,
}

/// Text fields of the open Settings page (the other controls need no state).
struct SettingsPage {
    /// The section the left panel highlights and the main area shows.
    section: SettingsSection,
    /// Scroll position of the theme cards in the Appearance section.
    theme_scroll: ScrollHandle,
    ui_font: Entity<TextInput>,
    code_font: Entity<TextInput>,
    /// The chat width as the field shows it, e.g. "70%".
    chat_width: Entity<TextInput>,
    /// Text and number fields of plugin settings, by settings.json key.
    plugin_fields: std::collections::HashMap<String, Entity<TextInput>>,
    /// The ACP profiles, in the order the page lists them.
    acp_profiles: Vec<AcpProfileFields>,
    /// The label of the profile new chats use.
    acp_active: String,
    /// Test connection: idle, running, or its last outcome.
    acp_test: AcpTest,
}

/// The text fields of one ACP profile in the open Settings page.
struct AcpProfileFields {
    name: Entity<TextInput>,
    command: Entity<TextInput>,
    args: Entity<TextInput>,
    /// One `KEY=VALUE` per line.
    env: Entity<TextInput>,
}

/// The ACP Test connection as the settings page shows it.
enum AcpTest {
    Idle,
    Running {
        id: u64,
        profile: usize,
        cancel: Arc<AtomicBool>,
    },
    Done {
        profile: usize,
        report: acp::TestReport,
    },
}

impl AcpTest {
    fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    fn is_running_id(&self, id: u64) -> bool {
        matches!(self, Self::Running { id: running, .. } if *running == id)
    }

    /// Which profile the running or finished test belongs to.
    fn profile(&self) -> Option<usize> {
        match self {
            Self::Idle => None,
            Self::Running { profile, .. } | Self::Done { profile, .. } => Some(*profile),
        }
    }

    /// Keeps the outcome attached to its profile after one is removed.
    fn after_remove(self, index: usize) -> Self {
        match self {
            Self::Running { profile, .. } if profile == index => Self::Idle,
            Self::Running {
                id,
                profile,
                cancel,
            } if profile > index => Self::Running {
                id,
                profile: profile - 1,
                cancel,
            },
            Self::Done { profile, .. } if profile == index => Self::Idle,
            Self::Done { profile, report } if profile > index => Self::Done {
                profile: profile - 1,
                report,
            },
            other => other,
        }
    }

    /// Tells the handshake thread to stop; it kills and reaps the agent.
    fn cancel(&self) {
        if let Self::Running { cancel, .. } = self {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// Sections of the Settings page: the left panel lists them and the main
/// area shows one at a time.
#[derive(Clone, Default, PartialEq, Eq)]
enum SettingsSection {
    #[default]
    Providers,
    Agent,
    Appearance,
    Notifications,
    Fonts,
    Version,
    /// A plugin's own settings, named after the plugin.
    Plugin(SharedString),
}

impl SettingsSection {
    /// Stable id for the navigation row and the scroll position.
    fn key(&self) -> SharedString {
        match self {
            Self::Providers => "providers".into(),
            Self::Agent => "agent".into(),
            Self::Appearance => "appearance".into(),
            Self::Notifications => "notifications".into(),
            Self::Fonts => "fonts".into(),
            Self::Version => "version".into(),
            Self::Plugin(name) => format!("plugin:{name}").into(),
        }
    }

    fn title(&self) -> SharedString {
        match self {
            Self::Providers => "Model providers".into(),
            Self::Agent => "Agent".into(),
            Self::Appearance => "Appearance".into(),
            Self::Notifications => "Notifications".into(),
            Self::Fonts => "Fonts".into(),
            Self::Version => "Version".into(),
            Self::Plugin(name) => name.clone(),
        }
    }

    fn icon(&self) -> IconName {
        match self {
            Self::Providers => IconName::Sparkle,
            Self::Agent => IconName::Terminal,
            Self::Appearance => IconName::Eye,
            Self::Notifications => IconName::Info,
            Self::Fonts => IconName::File,
            Self::Version => IconName::Fork,
            Self::Plugin(_) => IconName::Tool,
        }
    }
}

struct OpenChat {
    view: Entity<ChatView>,
    _subscription: Subscription,
}

/// Which store the sidebar lists: pi's session files or the configured ACP
/// agent's sessions. Chats keep their own backend either way.
pub(super) fn sidebar_lists_acp(settings: &Settings) -> bool {
    settings.agent_kind == settings::AGENT_ACP
}

/// A project being dragged in the sidebar to reorder it; also its drag preview.
#[derive(Clone)]
struct DraggedWorkspace {
    path: PathBuf,
    name: SharedString,
    index: usize,
}

impl Render for DraggedWorkspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        h_flex()
            .gap(px(6.))
            .h(px(26.))
            .px(px(8.))
            .rounded(px(5.))
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border)
            .shadow_md()
            .child(
                Icon::new(IconName::Folder)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Label::new(self.name.clone())
                    .size(LabelSize::Small)
                    .weight(FontWeight::MEDIUM),
            )
    }
}

/// A session tab being dragged to reorder it; also its drag preview.
#[derive(Clone)]
struct DraggedTab {
    id: gpui::EntityId,
    title: SharedString,
    index: usize,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        h_flex()
            .h(px(26.))
            .max_w(px(220.))
            .px(px(10.))
            .rounded(px(5.))
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border)
            .shadow_md()
            .child(
                Label::new(self.title.clone())
                    .size(LabelSize::Small)
                    .truncate(),
            )
    }
}

struct WorkspaceEntry {
    path: PathBuf,
    name: SharedString,
    expanded: bool,
    sessions: Vec<SessionSummary>,
    /// `session/list` results for this project, when the agent is an ACP
    /// service.
    acp_sessions: Vec<acp::sessions::AcpSessionSummary>,
    /// Why the last ACP list failed; the sidebar shows it instead of rows.
    acp_error: Option<String>,
    sessions_state: SessionsState,
    /// A listing is in flight; the previous list stays visible meanwhile.
    refreshing: bool,
    chats: Vec<OpenChat>,
    _load_task: Task<()>,
}

impl WorkspaceEntry {
    fn new(path: PathBuf, expanded: bool) -> Self {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        Self {
            path,
            name: name.into(),
            expanded,
            sessions: Vec::new(),
            acp_sessions: Vec::new(),
            acp_error: None,
            sessions_state: SessionsState::NotLoaded,
            refreshing: false,
            chats: Vec::new(),
            _load_task: Task::ready(()),
        }
    }

    fn has_running_chat(&self, cx: &App) -> bool {
        self.chats
            .iter()
            .any(|chat| chat.view.read(cx).is_running())
    }
}

pub struct HubView {
    workspaces: Vec<WorkspaceEntry>,
    active_chat: Option<Entity<ChatView>>,
    installation: InstallationState,
    /// The `agent_kind` the sidebar's sessions were listed for; a change
    /// reloads every expanded project.
    agent_kind: String,
    /// Message bar above the main area; the color picks its style.
    notice: Option<(String, Color)>,
    /// Session whose lease check is in flight; its row shows a spinner.
    opening_session: Option<PathBuf>,
    state_path: Option<PathBuf>,
    /// Workspace from the command line or an open link, and the session to
    /// open in it (a new one when absent), started once pi is verified.
    pending_open: Option<(PathBuf, Option<SessionKey>)>,
    focus_active_chat: bool,
    /// Mouse went down in the title bar; the next move starts a window drag.
    title_bar_drag_pending: bool,
    /// Hidden from the sidebar by the user (app state, pi's files untouched).
    hidden_sessions: HashSet<PathBuf>,
    /// Pinned session files: listed above their project's other sessions.
    pinned_sessions: HashSet<PathBuf>,
    /// Workspaces whose hidden sessions are shown for now.
    show_hidden: HashSet<PathBuf>,
    /// Chats pi waits on a question in: their row shows an accent dot.
    needs_input: HashSet<gpui::EntityId>,
    /// Chats whose run finished while the user was in another chat: their row
    /// shows a success dot until the chat is shown.
    unread: HashSet<gpui::EntityId>,
    session_menu: Option<SessionMenu>,
    /// Whether the window has focus: the `background` notifications setting
    /// reads it.
    window_active: bool,
    /// The run each chat was last announced for (`ChatView::runs`), so a
    /// finished run is announced once even when pi settles again.
    notified: HashMap<gpui::EntityId, u64>,
    /// Linux has no menu bar: Settings, updates and Quit live in this menu,
    /// opened from the title bar. Holds where it opens.
    app_menu: Option<Point<Pixels>>,
    /// The "Open in" menu of the title bar, where it opens.
    open_in_menu: Option<Point<Pixels>>,
    renaming: Option<Renaming>,
    /// Sessions being renamed through a short-lived pi process.
    renaming_sessions: HashSet<PathBuf>,
    /// ⌘ is held: the tabs show ⌘1…⌘9.
    command_held: bool,
    /// The Settings page replaces the main area while open.
    settings_page: Option<SettingsPage>,
    /// Width of the pane the chat sits in, from the last paint: the room the
    /// Settings page reads its shares of.
    chat_pane: Option<Pixels>,
    /// Model providers on the Settings page (logging pi in), once opened.
    providers: Option<login::Providers>,
    /// `/login` asked for the providers; `Some(None)` without a provider.
    pending_login: Option<Option<String>>,
    /// The agent's auth command to run in the terminal drawer, from the chat
    /// banner. Runs in the next render, where the drawer has a window.
    pending_terminal_command: Option<String>,
    /// Session search (⌘⇧F); kept when hidden, so it comes back as it was.
    search: Option<search::SearchPage>,
    /// The command palette (⌘K); nothing is kept while it is closed.
    palette: Option<palette::Palette>,
    /// The search page replaces the main area.
    search_open: bool,
    /// The ⌘/ overlay lists every shortcut.
    shortcuts_open: bool,
    /// A session opened from search: scroll to this line once it is shown.
    pending_reveal: Option<(PathBuf, String)>,
    docks: Docks,
    diff_panel: Entity<DiffPanel>,
    files_panel: Entity<FilesPanel>,
    /// The File tab: one file of the project, highlighted.
    file_view: Entity<file_view::FileView>,
    browser: Entity<BrowserView>,
    /// px0 for the open project, while its page is shown.
    px0: Option<crate::px0::Px0>,
    /// Right-click menu of a side panel.
    panel_menu: Option<PanelMenu>,
    /// Branch menu of the title bar.
    branch_menu: Option<BranchMenu>,
    /// Left edge of the branch chip, measured in the last frame: the menu opens
    /// exactly under it, not under the pointer.
    branch_chip_left: Rc<Cell<f32>>,
    /// Keeps the hub redrawing while the branch filter changes.
    _branch_filter_subscription: Option<Subscription>,
    /// A dock edge is being dragged.
    resizing_dock: Option<DockSide>,
    /// Terminal drawer below the chat: shells per project, kept while the app
    /// runs.
    terminals: HashMap<PathBuf, TerminalTabs>,
    terminal_open: bool,
    terminal_height: f32,
    /// The drawer's top edge is being dragged.
    resizing_terminal: bool,
    /// Overview sections folded closed.
    overview_folded: HashSet<&'static str>,
    /// The active session's project and its scripts, read when the Overview
    /// is shown.
    scripts: Option<(PathBuf, Vec<scripts::Script>)>,
    /// The chat the panels last followed; they catch up in the next render.
    panels_follow: Option<gpui::EntityId>,
    /// Tab order set by dragging; open sessions missing here go last.
    tab_order: Vec<gpui::EntityId>,

    /// Available pi and extension updates (applied only on request).
    pi_updates: pi_updates::Updates,
    update_popover: Option<UpdatePopover>,
    update_popover_closed_at: Option<std::time::Instant>,
    /// What `pi update` is doing right now.
    pi_updating: Option<String>,
    _pi_updates_task: Task<()>,
    focus_handle: FocusHandle,
    plugins: Entity<PluginRegistry>,
    _plugin_subscriptions: Vec<Subscription>,
    _check_task: Task<()>,
    _prompt_task: Task<()>,
    _open_task: Task<()>,
    /// Checking pi before every open session gets a fresh pi.
    reloading_sessions: bool,
    _reload_task: Task<()>,
    _save_task: Task<()>,
    animation: AnimationTicker,
}

impl HubView {
    pub fn new(
        initial_workspace: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // "theme": "system" follows the system light and dark mode.
        cx.observe_window_appearance(window, |_, window, cx| {
            settings::apply_theme_for(window.appearance(), cx)
        })
        .detach();
        // The page shows the current values; refresh fields not being edited.
        cx.observe_global::<Settings>(|this: &mut Self, cx| {
            if let Some(page) = &this.settings_page {
                let settings = Settings::get(cx).clone();
                for (key, input) in &page.plugin_fields {
                    let Some(setting) = this.plugins.read(cx).setting(key).cloned() else {
                        continue;
                    };
                    let value = setting.text(&setting.value(&settings));
                    input.update(cx, |input, cx| {
                        if input.text() != value {
                            input.set_text(value, cx);
                        }
                    });
                }
                for (input, value) in [
                    (page.ui_font.clone(), settings.ui_font_family),
                    (page.code_font.clone(), settings.buffer_font_family),
                ] {
                    input.update(cx, |input, cx| {
                        if input.text() != value {
                            input.set_text(value, cx);
                        }
                    });
                }
            }
            let agent_kind = Settings::get(cx).agent_kind.clone();
            if agent_kind != this.agent_kind {
                // The sidebar switches stores with the setting.
                this.agent_kind = agent_kind;
                for entry in &mut this.workspaces {
                    entry.sessions_state = SessionsState::NotLoaded;
                }
                let expanded: Vec<PathBuf> = this
                    .workspaces
                    .iter()
                    .filter(|entry| entry.expanded)
                    .map(|entry| entry.path.clone())
                    .collect();
                for path in expanded {
                    this.load_sessions(&path, cx);
                }
            }
            cx.notify();
        })
        .detach();
        // Installed or updated pi in a terminal? Coming back checks again.
        cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            this.window_active = window.is_window_active();
            if window.is_window_active()
                && matches!(this.installation, InstallationState::Failed(_))
            {
                this.check_installation(cx);
            }
        })
        .detach();
        let state_path = state_file_path();
        let expanded = state_path.as_deref().is_some_and(load_expand_details);
        let terminal_height = state_path
            .as_deref()
            .and_then(load_terminal_height)
            .unwrap_or(TERMINAL_DEFAULT_HEIGHT);
        cx.set_global(DetailsExpanded { expanded });
        let plugins = cx.new(|cx| PluginRegistry::new(KEY_CONTEXT, cx));
        let plugin_subscriptions = vec![
            cx.subscribe(&plugins, Self::on_plugin_event),
            // Plugin statuses live in the title bar.
            cx.observe(&plugins, |this, _, cx| {
                // Plugins load after the window opens; their fields may be new.
                this.ensure_plugin_fields(cx);
                cx.notify();
            }),
            // Upstream news lives in the footer; manual checks report here.
            cx.observe(&AutoUpdater::global(cx), |this, updater, cx| {
                let result = updater.update(cx, |updater, _| updater.take_manual_result());
                if let Some(result) = result {
                    this.notice = match result {
                        UpdateStatus::UpToDate | UpdateStatus::Idle => {
                            Some(("Nothing new upstream.".to_string(), Color::Default))
                        }
                        UpdateStatus::Upstream { version, .. } => Some((
                            format!("Upstream {version} is out."),
                            Color::Default,
                        )),
                        UpdateStatus::Ready(version) => Some((
                            format!("Pi GPUI {version} is ready: use \"Restart to update\" in the title bar."),
                            Color::Default,
                        )),
                        UpdateStatus::Failed(error) => {
                            Some((format!("Update check failed: {error}"), Color::Warning))
                        }
                        UpdateStatus::Checking | UpdateStatus::Downloading(_) => None,
                    };
                }
                cx.notify();
            }),
        ];
        let docks = state_path
            .as_deref()
            .map(|path| load_docks(path, f32::from(window.viewport_size().width)))
            .unwrap_or_default();
        let diff_panel = cx.new(DiffPanel::new);
        // A comment on a diff line goes into the chat's next message.
        cx.subscribe(
            &diff_panel,
            |this: &mut Self, _, comment: &crate::diff::ReviewComment, cx| {
                if let Some(chat) = &this.active_chat {
                    chat.update(cx, |chat, cx| chat.add_review_comment(comment.clone(), cx));
                    this.focus_active_chat = true;
                    cx.notify();
                }
            },
        )
        .detach();
        // The Overview lists the loaded changes too, and the diff panel loads
        // them in the background.
        cx.subscribe(
            &diff_panel,
            |_: &mut Self, _, _: &crate::diff::DiffRefreshed, cx| cx.notify(),
        )
        .detach();
        let files_panel = cx.new(FilesPanel::new);
        let file_view = cx.new(file_view::FileView::new);
        let browser = cx.new(BrowserView::new);
        // The File panel's Edit button hands its file to px0.
        cx.subscribe_in(
            &file_view,
            window,
            |this: &mut Self, _, event: &file_view::FileViewEvent, window, cx| {
                let file_view::FileViewEvent::OpenInPx0(path) = event;
                this.open_in_px0(path.clone(), window, cx);
            },
        )
        .detach();
        cx.subscribe_in(
            &files_panel,
            window,
            |this: &mut Self, _, event: &FilesEvent, window, cx| {
                if let FilesEvent::Open(path) = event {
                    this.open_file_view(path.clone(), window, cx);
                    return;
                }
                if let FilesEvent::EditInPx0(path) = event {
                    this.open_in_px0(path.clone(), window, cx);
                    return;
                }
                let FilesEvent::InsertPath(path) = event else {
                    return;
                };
                if let Some(chat) = &this.active_chat {
                    let edit = PluginEvent::ComposerInsert {
                        text: format!("{path} "),
                        replace_last: false,
                        space_before: true,
                    };
                    chat.update(cx, |chat, cx| chat.apply_plugin_edit(&edit, cx));
                    this.focus_active_chat = true;
                    cx.notify();
                }
            },
        )
        .detach();
        // Changes made in an editor show up when coming back to the app.
        cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            this.window_active = window.is_window_active();
            if window.is_window_active() {
                this.refresh_visible_panels(cx);
                // A checkout in a terminal changes the branch, not the files.
                if let Some(chat) = &this.active_chat {
                    chat.update(cx, |chat, cx| chat.refresh_branch(cx));
                }
            }
        })
        .detach();
        let mut this = Self {
            workspaces: Vec::new(),
            active_chat: None,
            installation: InstallationState::Checking,
            agent_kind: Settings::get(cx).agent_kind.clone(),
            notice: None,
            opening_session: None,
            state_path,
            pending_open: None,
            focus_active_chat: false,
            title_bar_drag_pending: false,
            hidden_sessions: HashSet::new(),
            pinned_sessions: HashSet::new(),
            show_hidden: HashSet::new(),
            needs_input: HashSet::new(),
            unread: HashSet::new(),
            session_menu: None,
            window_active: window.is_window_active(),
            notified: HashMap::new(),
            app_menu: None,
            open_in_menu: None,
            renaming: None,
            renaming_sessions: HashSet::new(),
            command_held: false,
            settings_page: None,
            chat_pane: None,
            providers: None,
            pending_login: None,
            pending_terminal_command: None,
            search: None,
            palette: None,
            search_open: false,
            shortcuts_open: false,
            pending_reveal: None,
            docks,
            diff_panel,
            files_panel,
            file_view,
            browser,
            px0: None,
            panel_menu: None,
            branch_menu: None,
            branch_chip_left: Rc::new(Cell::new(TRAFFIC_LIGHT_PADDING)),
            _branch_filter_subscription: None,
            resizing_dock: None,
            terminals: HashMap::new(),
            terminal_open: false,
            terminal_height,
            resizing_terminal: false,
            overview_folded: HashSet::new(),
            scripts: None,
            panels_follow: None,
            tab_order: Vec::new(),

            pi_updates: pi_updates::Updates::default(),
            update_popover: None,
            update_popover_closed_at: None,
            pi_updating: None,
            _pi_updates_task: Task::ready(()),
            focus_handle: cx.focus_handle(),
            plugins,
            _plugin_subscriptions: plugin_subscriptions,
            _check_task: Task::ready(()),
            _prompt_task: Task::ready(()),
            _open_task: Task::ready(()),
            reloading_sessions: false,
            _reload_task: Task::ready(()),
            _save_task: Task::ready(()),
            animation: AnimationTicker::default(),
        };

        // The state file is tiny; reading it before the first frame avoids an
        // empty flash. Project folders are not touched here: they may need a
        // macOS permission prompt, which must not block startup.
        for (path, expanded) in this
            .state_path
            .as_deref()
            .map(load_state)
            .unwrap_or_default()
        {
            this.workspaces.push(WorkspaceEntry::new(path, expanded));
        }
        this.hidden_sessions = this
            .state_path
            .as_deref()
            .map(|path| load_session_paths(path, "hiddenSessions"))
            .unwrap_or_default();
        this.pinned_sessions = this
            .state_path
            .as_deref()
            .map(|path| load_session_paths(path, "pinnedSessions"))
            .unwrap_or_default();
        if let Some(path) = initial_workspace {
            this.add_workspace(path.clone(), cx);
            this.pending_open = Some((path, None));
            this.save(cx);
        }
        this.publish_projects(cx);
        let expanded: Vec<PathBuf> = this
            .workspaces
            .iter()
            .filter(|entry| entry.expanded)
            .map(|entry| entry.path.clone())
            .collect();
        for path in expanded {
            this.load_sessions(&path, cx);
        }
        this.check_installation(cx);
        let updated_from =
            AutoUpdater::global(cx).update(cx, |updater, _| updater.take_updated_from());
        if let Some(previous) = updated_from {
            this.notice = Some((
                format!(
                    "Updated to Pi GPUI {} (from {previous}).",
                    env!("CARGO_PKG_VERSION")
                ),
                Color::Default,
            ));
        }
        this
    }

    fn restart_to_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let running = self
            .workspaces
            .iter()
            .filter(|entry| entry.has_running_chat(cx))
            .count();
        let updater = AutoUpdater::global(cx);
        if running == 0 {
            updater.update(cx, |updater, cx| updater.restart_to_update(cx));
            return;
        }
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            "pi is still working. Restart anyway?",
            Some("Running work stops; the sessions themselves are saved."),
            &["Restart", "Cancel"],
            cx,
        );
        cx.spawn(async move |_, cx| {
            if answer.await.ok() == Some(0) {
                updater.update(cx, |updater, cx| updater.restart_to_update(cx));
            }
        })
        .detach();
    }

    fn open_chats(&self) -> Vec<Entity<ChatView>> {
        self.workspaces
            .iter()
            .flat_map(|entry| entry.chats.iter().map(|chat| chat.view.clone()))
            .collect()
    }

    fn toggle_details(&mut self, _: &ToggleDetails, _: &mut Window, cx: &mut Context<Self>) {
        let expanded = !cx.global::<DetailsExpanded>().expanded;
        cx.set_global(DetailsExpanded { expanded });
        self.save(cx);
        cx.notify();
    }

    fn check_installation(&mut self, cx: &mut Context<Self>) {
        self.installation = InstallationState::Checking;
        let check = cx.background_spawn(async { pi::check_installation() });
        // Sessions start once plugins are known, so pi gets their extensions.
        // Reading a plugin folder can wait on a macOS permission prompt; do
        // not hold the sessions for that.
        let plugins_loaded = self.plugins.read(cx).loaded();
        let patience = cx.background_executor().timer(PLUGIN_LOAD_PATIENCE);
        self._check_task = cx.spawn(async move |this, cx| {
            let result = check.await;
            futures::future::select(Box::pin(plugins_loaded), Box::pin(patience)).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(installation) => {
                        eprintln!(
                            "pi-gpui: using pi {} from {}",
                            installation.version,
                            installation.executable.display()
                        );
                        this.installation = InstallationState::Ready(installation);
                        this.check_pi_updates(cx);
                        match this.pending_open.take() {
                            Some((path, Some(session))) => this.open_session(&path, session, cx),
                            Some((path, None)) => this.start_chat(&path, None, cx),
                            None => {}
                        }
                    }
                    Err(error) => {
                        eprintln!("pi-gpui: {error}");
                        this.installation = InstallationState::Failed(error);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    /// Tells plugins that follow this session about its new summary.
    fn report_session_state(&mut self, chat: &Entity<ChatView>, cx: &mut Context<Self>) {
        let handle = chat.read(cx).handle().to_string();
        if !self.plugins.read(cx).wants_session_events(&handle) {
            return;
        }
        let info = self.session_info(chat, cx);
        self.plugins
            .update(cx, |registry, cx| registry.session_state(&handle, info, cx));
    }

    fn session_info(&self, chat: &Entity<ChatView>, cx: &App) -> Value {
        let mut info = chat.read(cx).info();
        info["active"] = json!(self.active_chat.as_ref() == Some(chat));
        info
    }

    fn chat_by_handle(&self, handle: &str, cx: &App) -> Option<Entity<ChatView>> {
        self.workspaces
            .iter()
            .flat_map(|entry| entry.chats.iter())
            .find(|chat| chat.view.read(cx).handle() == handle)
            .map(|chat| chat.view.clone())
    }

    fn activate(&mut self, view: Entity<ChatView>, cx: &mut Context<Self>) {
        self.settings_page = None;
        self.search_open = false;
        self.unread.remove(&view.entity_id());
        self.active_chat = Some(view);
        self.focus_active_chat = true;
        self.notice = None;
        cx.notify();
    }

    fn on_chat_event(&mut self, chat: Entity<ChatView>, event: &ChatEvent, cx: &mut Context<Self>) {
        match event {
            ChatEvent::SideChat(question) => {
                // pi clones the session file itself: the original chat stays
                // exactly as it is, and the copy is asked the question.
                let workspace = chat.read(cx).workspace().to_path_buf();
                let file = chat.read(cx).session_file().map(Path::to_path_buf);
                if let Some(view) =
                    self.start_chat_with(&workspace, file.map(SessionKey::Pi), true, cx)
                {
                    let question = question.clone();
                    view.update(cx, |side, cx| side.start_side_chat(question, cx));
                }
            }
            ChatEvent::Changed => {
                self.report_session_state(&chat, cx);
                // A dialog was answered: pi works again, so the accent dot goes.
                if chat.read(cx).is_running() {
                    self.needs_input.remove(&chat.entity_id());
                }
                // A prompt was sent: the Changes panel can now diff the last turn.
                if self.active_chat.as_ref() == Some(&chat) {
                    self.refresh_diff(cx);
                }
                cx.notify();
            }
            ChatEvent::Login { provider } => {
                // Needs the window: done in the next render.
                self.pending_login = Some(provider.clone());
                cx.notify();
            }
            ChatEvent::Authenticate { command } => {
                // Needs the window: the drawer is opened in the next render.
                self.pending_terminal_command = Some(command.clone());
                cx.notify();
            }
            ChatEvent::OpenSession { workspace, file } => {
                let (workspace, file) = (workspace.clone(), file.clone());
                self.open_session(&workspace, SessionKey::Pi(file), cx);
            }
            ChatEvent::NewSession => {
                let workspace = chat.read(cx).workspace().to_path_buf();
                self.start_chat(&workspace, None, cx);
            }
            ChatEvent::FilesChanged => {
                if self.active_chat.as_ref() == Some(&chat) {
                    self.refresh_visible_panels(cx);
                }
            }
            ChatEvent::NeedsInput(question) => {
                self.needs_input.insert(chat.entity_id());
                cx.notify();
                if settings::Settings::get(cx).should_notify(self.window_active) {
                    let title = format!(
                        "{} needs you · {}",
                        chat.read(cx).agent_label(),
                        chat.read(cx).title()
                    );
                    crate::platform::notify(&title, question);
                }
            }
            ChatEvent::Finished => {
                self.needs_input.remove(&chat.entity_id());
                if self.active_chat.as_ref() != Some(&chat) {
                    self.unread.insert(chat.entity_id());
                    cx.notify();
                }
                // Once per run: pi can settle again (title update) before the
                // next run starts.
                let run = chat.read(cx).runs();
                if settings::Settings::get(cx).should_notify(self.window_active)
                    && !chat.read(cx).is_running()
                    && self.notified.insert(chat.entity_id(), run) != Some(run)
                {
                    crate::platform::notify(
                        &format!("{} is done", chat.read(cx).agent_label()),
                        &chat.read(cx).title(),
                    );
                }
            }
            ChatEvent::Settled => {
                // The run is written to disk now; refresh titles and order.
                self.needs_input.remove(&chat.entity_id());
                let workspace = chat.read(cx).workspace().to_path_buf();
                self.load_sessions(&workspace, cx);
                // The agent may have changed files.
                if self.diff_panel.read(cx).workspace() == Some(workspace.as_path()) {
                    self.refresh_diff(cx);
                }
                if self.files_panel.read(cx).workspace() == Some(workspace.as_path()) {
                    self.refresh_files(cx);
                }
            }
        }
    }

    /// Tells session links in the transcripts which projects are in the sidebar.
    fn publish_projects(&self, cx: &mut Context<Self>) {
        let projects: Vec<PathBuf> = self
            .workspaces
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        if cx
            .try_global::<crate::session_links::KnownProjects>()
            .is_none_or(|known| known.0 != projects)
        {
            cx.set_global(crate::session_links::KnownProjects(projects));
        }
    }

    /// Esc: closes every open menu and popover that has no key context of its
    /// own, then focuses the composer. True when one was open.
    fn close_menus(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.session_menu.take().is_some()
            | self.app_menu.take().is_some()
            | self.open_in_menu.take().is_some()
            | self.panel_menu.take().is_some()
            | self.update_popover.take().is_some();
        if open {
            self.focus_active_chat = true;
            cx.notify();
        }
        open
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.publish_projects(cx);
        let Some(state_path) = self.state_path.clone() else {
            return;
        };
        let state = json!({
            "version": 1,
            "expandDetails": cx.global::<DetailsExpanded>().expanded,
            "docks": self.docks.to_json(),
            "terminalHeight": self.terminal_height,
            "hiddenSessions": self.hidden_sessions.iter().collect::<Vec<_>>(),
            "pinnedSessions": self.pinned_sessions.iter().collect::<Vec<_>>(),
            "workspaces": self.workspaces.iter().map(|entry| json!({
                "path": entry.path,
                "expanded": entry.expanded,
            })).collect::<Vec<_>>(),
        });
        let write = cx.background_spawn(async move { write_atomically(&state_path, &state) });
        self._save_task = cx.spawn(async move |this, cx| {
            if let Err(error) = write.await {
                eprintln!("pi-gpui: saving workspaces failed: {error}");
                this.update(cx, |this, cx| {
                    this.notice = Some((
                        format!("Could not save the project list: {error}"),
                        Color::Warning,
                    ));
                    cx.notify();
                })
                .ok();
            }
        });
    }

    /// Spinners in the sidebar. A running active chat already re-renders the
    /// hub (notifying a view also dirties its ancestors), so it does not count.
    fn sidebar_is_animating(&self, cx: &App) -> bool {
        matches!(self.installation, InstallationState::Checking)
            || self.pi_updating.is_some()
            || self.reloading_sessions
            || self.opening_session.is_some()
            || self.plugins.read(cx).has_busy_status()
            || self.workspaces.iter().any(|entry| {
                entry.refreshing
                    || entry.chats.iter().any(|chat| {
                        Some(&chat.view) != self.active_chat.as_ref()
                            && chat.view.read(cx).is_running()
                    })
            })
    }

    /// Both docks are plain sidebars, flush with the window edges.
    fn render_dock(
        &self,
        side: DockSide,
        corners: gpui::Corners<Pixels>,
        viewport: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dock = self.docks.dock(side);
        // While Settings is open, the left dock holds its section list even if
        // the user closed the Sessions dock.
        let settings_nav = side == DockSide::Left && self.settings_page.is_some();
        if !settings_nav && !dock.is_shown() {
            return None;
        }
        let (left_width, right_width) = if self.settings_page.is_some() {
            // The section list stands in for the Sessions dock, so the right
            // dock is capped as if the left one were open.
            self.docks.widths_for(viewport, true)
        } else {
            self.docks.widths(viewport)
        };
        let width = match side {
            DockSide::Left => left_width,
            DockSide::Right => right_width,
        };
        // The left dock steps aside on a small window; the right one never does.
        if width <= 0. {
            return None;
        }
        let colors = cx.theme().colors.clone();
        let (header, content) = if settings_nav {
            (
                self.render_settings_nav_header(cx),
                self.render_settings_nav(cx),
            )
        } else {
            let active = dock.active?;
            let content = match active {
                PanelKind::Sessions => self.render_sessions_panel(cx),
                PanelKind::Files => AnyView::from(self.files_panel.clone())
                    .cached(StyleRefinement::default().size_full())
                    .into_any_element(),
                PanelKind::File => AnyView::from(self.file_view.clone())
                    .cached(StyleRefinement::default().size_full())
                    .into_any_element(),
                PanelKind::Diff => AnyView::from(self.diff_panel.clone())
                    .cached(StyleRefinement::default().size_full())
                    .into_any_element(),
                PanelKind::Overview => self.render_overview(cx),
                PanelKind::Browser => AnyView::from(self.browser.clone())
                    .cached(StyleRefinement::default().size_full())
                    .into_any_element(),
            };
            (self.render_dock_header(side, cx), content)
        };
        let body = v_flex()
            .size_full()
            .child(header)
            .child(v_flex().flex_1().min_h(px(0.)).child(content));
        // The left dock's width is fixed, so only the right one has a handle.
        let handle = (side == DockSide::Right).then(|| {
            div()
                .id("right-dock-resize")
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(5.))
                .cursor_col_resize()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.resizing_dock = Some(DockSide::Right);
                        cx.stop_propagation();
                    }),
                )
        });
        Some(
            div()
                .relative()
                .flex_none()
                .w(px(width))
                .h_full()
                .bg(colors.panel_background)
                .map(|this| match side {
                    DockSide::Left => this.rounded_bl(corners.bottom_left),
                    DockSide::Right => this.rounded_br(corners.bottom_right),
                })
                .border_color(colors.border_variant)
                .map(|this| match side {
                    DockSide::Left => this.border_r_1(),
                    DockSide::Right => this.border_l_1(),
                })
                .child(body)
                .children(handle)
                .into_any_element(),
        )
    }

    /// Tabs for the open sessions only, in sidebar order. Hidden while no
    /// session is open.
    fn render_tab_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = cx.theme().colors.clone();
        let tabs: Vec<AnyElement> = self
            .tab_chats()
            .into_iter()
            .enumerate()
            .map(|(index, (name, view))| self.render_tab(index + 1, &name, view, cx))
            .collect();
        if tabs.is_empty() {
            return None;
        }
        let close_all = (tabs.len() > 1).then(|| {
            div()
                .flex_none()
                .h_full()
                .px(px(4.))
                .flex()
                .items_center()
                .border_r_1()
                .border_b_1()
                .border_color(colors.border_variant)
                .child(
                    IconButton::new("close-all-tabs", IconName::CloseAll)
                        .size(ButtonSize::Compact)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("Close all sessions"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.confirm_close_all(window, cx);
                        })),
                )
        });
        Some(
            h_flex()
                .id("session-tabs")
                .flex_none()
                .w_full()
                .h(px(TAB_BAR_HEIGHT))
                .bg(colors.panel_background)
                .overflow_x_scroll()
                .children(close_all)
                .children(tabs)
                // Fills the rest of the strip and carries its bottom border.
                // Dropping a tab here moves it to the end.
                .child(
                    div()
                        .id("session-tabs-end")
                        .on_drop(cx.listener(|this, dragged: &DraggedTab, _, cx| {
                            this.move_tab(dragged.id, usize::MAX, cx);
                        }))
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .border_b_1()
                        .border_color(colors.border_variant),
                )
                .into_any_element(),
        )
    }

    /// Open sessions in tab order, with their project names.
    fn tab_chats(&self) -> Vec<(SharedString, Entity<ChatView>)> {
        let mut chats: Vec<_> = self
            .workspaces
            .iter()
            .flat_map(|entry| {
                entry
                    .chats
                    .iter()
                    .map(|chat| (entry.name.clone(), chat.view.clone()))
            })
            .collect();
        // Stable: sessions never dragged keep sidebar order at the end.
        chats.sort_by_key(|(_, view)| {
            self.tab_order
                .iter()
                .position(|id| *id == view.entity_id())
                .unwrap_or(usize::MAX)
        });
        chats
    }

    /// Moves a tab to `target`'s place (`usize::MAX`: the end).
    fn move_tab(&mut self, id: gpui::EntityId, target: usize, cx: &mut Context<Self>) {
        let mut order: Vec<_> = self
            .tab_chats()
            .iter()
            .map(|(_, view)| view.entity_id())
            .collect();
        let Some(from) = order.iter().position(|tab| *tab == id) else {
            return;
        };
        let target = target.min(order.len() - 1);
        if from == target {
            return;
        }
        let tab = order.remove(from);
        order.insert(target, tab);
        self.tab_order = order;
        cx.notify();
    }

    fn render_tab(
        &self,
        number: usize,
        workspace_name: &SharedString,
        view: Entity<ChatView>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let is_active = self.settings_page.is_none()
            && !self.search_open
            && self.active_chat.as_ref() == Some(&view);
        let chat = view.read(cx);
        let title = chat.title();
        let marker = match chat.status() {
            ChatStatus::Busy => Spinner::new()
                .size(IconSize::XSmall)
                .color(Color::Accent)
                .into_any_element(),
            ChatStatus::Stopped => Indicator::dot(Color::Error).into_any_element(),
            ChatStatus::Ready => Icon::new(IconName::Message)
                .size(IconSize::XSmall)
                .color(Color::Muted)
                .into_any_element(),
        };
        let id = view.entity_id();
        let group: SharedString = format!("session-tab:{id}").into();
        let tooltip = format!("{workspace_name} › {title}");
        let index = number - 1;
        let dragged = DraggedTab {
            id,
            title: title.clone().into(),
            index,
        };
        let drop_target = colors.text_accent.opacity(0.12);
        // While ⌘ is held, the shortcut takes the close button's place.
        let end = if self.command_held && number <= 9 {
            KeyHint::new(format!("⌘{number}")).into_any_element()
        } else {
            div()
                .flex_none()
                .when(!is_active, |this| {
                    this.opacity(0.)
                        .group_hover(group.clone(), |style| style.opacity(1.))
                })
                .child(
                    IconButton::new(ElementId::from(("session-tab-close", id)), IconName::Close)
                        .size(ButtonSize::Compact)
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::with_optional_keys(
                            "Close session",
                            is_active.then(|| "⌘W".into()),
                        ))
                        .on_click(cx.listener({
                            let view = view.clone();
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.confirm_close(view.clone(), window, cx);
                            }
                        })),
                )
                .into_any_element()
        };
        h_flex()
            .id(ElementId::from(("session-tab", id)))
            .group(group.clone())
            .flex_none()
            .max_w(px(220.))
            .h_full()
            .pl(px(10.))
            .pr(px(4.))
            .gap(px(6.))
            .border_r_1()
            .border_color(colors.border_variant)
            .cursor_pointer()
            .map(|this| {
                if is_active {
                    this.bg(colors.editor_background)
                } else {
                    this.border_b_1()
                        .hover(|style| style.bg(colors.ghost_element_hover))
                }
            })
            .tooltip(Tooltip::text(tooltip))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<DraggedTab>(move |style, dragged, _, _| {
                if dragged.index == index {
                    style
                } else {
                    style.bg(drop_target)
                }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| {
                this.move_tab(dragged.id, index, cx);
            }))
            .on_click(cx.listener({
                let view = view.clone();
                move |this, _, _, cx| this.activate(view.clone(), cx)
            }))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener({
                    let view = view.clone();
                    move |this, _, window, cx| this.confirm_close(view.clone(), window, cx)
                }),
            )
            .child(div().flex_none().child(marker))
            .child(
                div().min_w(px(0.)).child(
                    Label::new(title)
                        .size(LabelSize::Small)
                        .color(if is_active {
                            Color::Default
                        } else {
                            Color::Muted
                        })
                        .truncate(),
                ),
            )
            .child(end)
            .into_any_element()
    }

    /// A dock with one panel shows its title; with several, a tab per panel.
    /// Right-click a tab or the title to move the panel.
    fn render_dock_header(&self, side: DockSide, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let dock = self.docks.dock(side);
        let active = dock.active;
        let tabbed = dock.panels.len() > 1;
        // A browser page is a native view drawn above everything gpui paints,
        // so a tooltip opening down into the body comes out cut in half.
        let tips = !(active == Some(PanelKind::Browser) && self.browser.read(cx).page().is_some());
        let title =
            if tabbed {
                h_flex()
                    .gap(px(2.))
                    .children(dock.panels.iter().map(|&kind| {
                        let selected = active == Some(kind);
                        h_flex()
                            .id(ElementId::Name(format!("dock-tab:{kind:?}").into()))
                            .flex_none()
                            .h(px(24.))
                            .px(px(6.))
                            .gap(px(5.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .when(selected, |this| this.bg(colors.ghost_element_selected))
                            .hover(|style| style.bg(colors.ghost_element_hover))
                            .when(!selected && tips, |this| {
                                this.tooltip(Tooltip::text(kind.title()))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| this.show_panel(kind, cx)))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.open_panel_menu(kind, event.position, cx);
                                }),
                            )
                            .child(Icon::new(kind.icon()).size(IconSize::Small).color(
                                if selected {
                                    Color::Default
                                } else {
                                    Color::Muted
                                },
                            ))
                            .when(selected, |this| {
                                this.child(
                                    Label::new(kind.title())
                                        .size(LabelSize::Small)
                                        .weight(FontWeight::MEDIUM),
                                )
                            })
                    }))
                    .into_any_element()
            } else {
                Label::new(active.map(PanelKind::title).unwrap_or_default())
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .weight(FontWeight::MEDIUM)
                    .into_any_element()
            };
        let page = (active == Some(PanelKind::Browser))
            .then(|| self.browser.read(cx).page().map(str::to_string))
            .flatten();
        let actions = (active == Some(PanelKind::Browser) && page.is_some()).then(|| {
            let url = page.clone().unwrap_or_default();
            h_flex().gap(px(2.)).child(
                IconButton::new("browser-open", IconName::FolderOpen)
                    .when(tips, |this| {
                        this.tooltip(Tooltip::text("Open in the browser"))
                    })
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            )
        });
        let actions = actions.or_else(|| {
            (active == Some(PanelKind::Sessions)).then(|| {
                h_flex()
                    .gap(px(2.))
                    .child(
                        IconButton::new("search-sessions", IconName::Search)
                            .when(tips, |this| {
                                this.tooltip(Tooltip::with_keys("Search sessions", "⌘⇧F"))
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_session_search(&SearchSessions, window, cx)
                            })),
                    )
                    .child(
                        IconButton::new("add-workspace", IconName::Plus)
                            .when(tips, |this| {
                                this.tooltip(Tooltip::with_keys("Add project", "⌘O"))
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.prompt_add_workspace(&AddWorkspace, window, cx)
                            })),
                    )
            })
        });
        let _ = page;
        h_flex()
            .id(match side {
                DockSide::Left => "left-dock-header",
                DockSide::Right => "right-dock-header",
            })
            .flex_none()
            .h(px(40.))
            .pl(px(if tabbed { 8. } else { 12. }))
            .pr(px(8.))
            .gap(px(4.))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if let Some(kind) = active {
                        this.open_panel_menu(kind, event.position, cx);
                    }
                }),
            )
            .child(div().flex_1().min_w(px(0.)).flex().child(title))
            .children(actions)
            .into_any_element()
    }

    fn open_panel_menu(
        &mut self,
        kind: PanelKind,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.panel_menu = Some(PanelMenu { kind, position });
        cx.notify();
    }

    fn render_panel_menu(&self, menu: &PanelMenu, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let kind = menu.kind;
        let target = self.docks.side_of(kind).other();
        let item = |id: &'static str, icon: IconName, label: &'static str| {
            h_flex()
                .id(id)
                .h(px(28.))
                .px(px(8.))
                .gap(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|style| style.bg(colors.element_hover))
                .child(Icon::new(icon).size(IconSize::XSmall).color(Color::Default))
                .child(Label::new(label).size(LabelSize::Small))
        };
        let move_item = match target {
            DockSide::Left => item("menu-move-panel", IconName::PanelLeft, "Move to the left"),
            DockSide::Right => item("menu-move-panel", IconName::PanelRight, "Move to the right"),
        }
        .on_click(cx.listener(move |this, _, _, cx| {
            this.panel_menu = None;
            this.move_panel(kind, target, cx);
        }));
        let hide = item("menu-hide-panel", IconName::Close, "Hide panel").on_click(cx.listener(
            move |this, _, _, cx| {
                this.panel_menu = None;
                let side = this.docks.side_of(kind);
                this.set_dock_open(side, false, cx);
            },
        ));
        deferred(
            anchored().position(menu.position).child(
                v_flex()
                    .id("panel-menu")
                    .w(px(180.))
                    .p(px(4.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.elevated_surface_background)
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.panel_menu = None;
                        cx.notify();
                    }))
                    .child(move_item)
                    .child(hide),
            ),
        )
        .with_priority(1)
        .into_any_element()
    }

    /// The branches the filter lets through, in git's order.
    fn branch_matches(&self, cx: &App) -> Vec<SharedString> {
        let (needle, branches) = match (&self.active_chat, &self.branch_menu) {
            (Some(chat), Some(menu)) => (
                menu.filter.read(cx).text().to_lowercase(),
                chat.read(cx).branches().to_vec(),
            ),
            _ => return Vec::new(),
        };
        branches
            .into_iter()
            .filter(|branch| branch.to_lowercase().contains(&needle))
            .collect()
    }

    /// The branch the filter would create: offered as the menu's first row
    /// when the filter names no existing branch.
    fn branch_to_create(&self, cx: &App) -> Option<SharedString> {
        let (name, branches) = match (&self.active_chat, &self.branch_menu) {
            (Some(chat), Some(menu)) => (
                menu.filter.read(cx).text().trim().to_owned(),
                chat.read(cx).branches().to_vec(),
            ),
            _ => return None,
        };
        if name.is_empty() || branches.iter().any(|branch| branch.as_ref() == name) {
            return None;
        }
        Some(name.into())
    }

    /// Rows the menu draws: the create row, then the branches the filter lets
    /// through.
    fn branch_row_count(&self, cx: &App) -> usize {
        self.branch_matches(cx).len() + usize::from(self.branch_to_create(cx).is_some())
    }

    /// The local branches of the project, opened from the title bar; a click
    /// or Enter runs the highlighted row, the arrows move it.
    fn render_branch_menu(&self, menu: &BranchMenu, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let current = self
            .active_chat
            .as_ref()
            .and_then(|chat| chat.read(cx).branch().cloned());
        let create = self.branch_to_create(cx);
        let matches = self.branch_matches(cx);
        if matches.is_empty() && create.is_none() {
            return div().into_any_element();
        }
        let rows = matches.len() + usize::from(create.is_some());
        let highlighted = menu.selected.min(rows.saturating_sub(1));
        let mut labels: Vec<(SharedString, bool)> = create
            .map(|name| (format!("Create branch “{name}”").into(), false))
            .into_iter()
            .collect();
        labels.extend(
            matches
                .into_iter()
                .map(|branch| (branch.clone(), current.as_ref() == Some(&branch))),
        );
        let mut items = Vec::new();
        for (index, (label, checked)) in labels.into_iter().enumerate() {
            items.push(
                h_flex()
                    .id(("branch-menu-item", index))
                    .h(px(28.))
                    .px(px(8.))
                    .gap(px(8.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(index == highlighted, |this| {
                        this.bg(colors.element_selected)
                            .border_l_2()
                            .border_color(colors.text_accent)
                    })
                    .hover(|style| style.bg(colors.element_hover))
                    .child(
                        div()
                            .flex_1()
                            .child(Label::new(label).size(LabelSize::Small).color(
                                if index == highlighted {
                                    Color::Accent
                                } else {
                                    Color::Default
                                },
                            )),
                    )
                    .when(checked, |this| {
                        this.child(
                            Icon::new(IconName::Check)
                                .size(IconSize::XSmall)
                                .color(Color::Accent),
                        )
                    })
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.activate_branch_row(index, cx)),
                    )
                    .into_any_element(),
            );
        }
        deferred(
            anchored().position(menu.position).child(
                v_flex()
                    .id("branch-menu")
                    .w(px(220.))
                    .p(px(4.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.elevated_surface_background)
                    .shadow_lg()
                    .occlude()
                    .key_context(BRANCH_MENU_CONTEXT)
                    .on_action(
                        cx.listener(|this, _: &CloseBranchMenu, _, cx| this.close_branch_menu(cx)),
                    )
                    .on_action(cx.listener(|this, _: &crate::chat::Submit, _, cx| {
                        this.switch_to_selected_branch(cx)
                    }))
                    .capture_action(cx.listener(|this, _: &crate::text_input::Up, _, cx| {
                        this.move_branch_selection(-1, cx)
                    }))
                    .capture_action(cx.listener(|this, _: &crate::text_input::Down, _, cx| {
                        this.move_branch_selection(1, cx)
                    }))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_branch_menu(cx)))
                    .child(div().w_full().pb(px(4.)).child(menu.filter.clone()))
                    .child(
                        div()
                            .id("branch-menu-list")
                            .w_full()
                            .max_h(px(320.))
                            .overflow_y_scroll()
                            .track_scroll(&menu.list_scroll)
                            .when(items.is_empty(), |this| {
                                this.child(
                                    div().px(px(8.)).py(px(4.)).child(
                                        Label::new("No branch matches")
                                            .size(LabelSize::Small)
                                            .color(Color::Placeholder),
                                    ),
                                )
                            })
                            .children(items),
                    )
                    .when_some(menu.error.clone(), |this, error| {
                        this.child(
                            div().px(px(8.)).py(px(4.)).child(
                                Label::new(error).size(LabelSize::Small).color(Color::Error),
                            ),
                        )
                    }),
            ),
        )
        .with_priority(1)
        .into_any_element()
    }

    fn close_branch_menu(&mut self, cx: &mut Context<Self>) {
        self.branch_menu = None;
        self._branch_filter_subscription = None;
        cx.notify();
    }

    /// Moves the highlighted row and keeps it in view.
    fn move_branch_selection(&mut self, delta: i32, cx: &mut Context<Self>) {
        let count = self.branch_row_count(cx);
        if count == 0 {
            return;
        }
        let Some(menu) = self.branch_menu.as_mut() else {
            return;
        };
        let last = (count - 1) as i32;
        menu.selected = (menu.selected as i32 + delta).clamp(0, last) as usize;
        menu.list_scroll.scroll_to_item(menu.selected);
        cx.notify();
    }

    /// Enter: the highlighted row, or the first one the filter lets through.
    fn switch_to_selected_branch(&mut self, cx: &mut Context<Self>) {
        let count = self.branch_row_count(cx);
        let Some(menu) = &self.branch_menu else {
            return;
        };
        let index = menu.selected.min(count.saturating_sub(1));
        self.activate_branch_row(index, cx);
    }

    /// Runs the row at `index`: the create row when the filter offers one,
    /// otherwise the branch it points at.
    fn activate_branch_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let create = self.branch_to_create(cx);
        let offset = usize::from(create.is_some());
        match create {
            Some(name) if index == 0 => self.create_branch(name, cx),
            _ => {
                if let Some(branch) = self
                    .branch_matches(cx)
                    .get(index.saturating_sub(offset))
                    .cloned()
                {
                    self.switch_branch(branch, cx);
                }
            }
        }
    }

    /// Runs `git checkout` off the UI thread; git's own refusal (dirty tree) is
    /// shown as a notice instead of a panic.
    fn switch_branch(&mut self, branch: SharedString, cx: &mut Context<Self>) {
        let Some(chat) = self.active_chat.clone() else {
            return;
        };
        self.branch_menu = None;
        self._branch_filter_subscription = None;
        let workspace = chat.read(cx).workspace().to_path_buf();
        let name = branch.clone();
        let run = cx.background_spawn(async move { crate::diff::checkout(&workspace, &name) });
        cx.spawn(async move |this, cx| {
            let result = run.await;
            this.update(cx, |this, cx| {
                match result {
                    // Another branch means other files on disk.
                    Ok(()) => {
                        chat.update(cx, |chat, cx| chat.refresh_branch(cx));
                        this.refresh_diff(cx);
                        this.refresh_files(cx);
                    }
                    Err(message) => {
                        this.notice = Some((
                            format!("Could not switch to {branch}: {message}"),
                            Color::Warning,
                        ));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Runs `git switch -c` off the UI thread; git's own refusal (an invalid
    /// name, a branch that already exists) stays in the menu as an error line,
    /// so the filter can be edited instead of retyped.
    fn create_branch(&mut self, branch: SharedString, cx: &mut Context<Self>) {
        let Some(chat) = self.active_chat.clone() else {
            return;
        };
        let workspace = chat.read(cx).workspace().to_path_buf();
        let name = branch.clone();
        let run = cx.background_spawn(async move { crate::diff::create_branch(&workspace, &name) });
        cx.spawn(async move |this, cx| {
            let result = run.await;
            this.update(cx, |this, cx| {
                match result {
                    // Another branch means other files on disk.
                    Ok(()) => {
                        this.close_branch_menu(cx);
                        chat.update(cx, |chat, cx| chat.refresh_branch(cx));
                        this.refresh_diff(cx);
                        this.refresh_files(cx);
                    }
                    Err(message) => {
                        if let Some(menu) = this.branch_menu.as_mut() {
                            menu.error = Some(message.into());
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// What the macOS menu bar holds, for platforms without one.
    fn render_app_menu(&self, position: Point<Pixels>, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let item = |id: &'static str, label: &'static str, keys: Option<&'static str>| {
            h_flex()
                .id(id)
                .h(px(28.))
                .px(px(8.))
                .gap(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|style| style.bg(colors.element_hover))
                .child(
                    div()
                        .flex_1()
                        .child(Label::new(label).size(LabelSize::Small)),
                )
                .children(keys.map(KeyHint::new))
        };
        let settings = item("app-menu-settings", "Settings", Some("⌘,")).on_click(cx.listener(
            |this, _, window, cx| {
                this.app_menu = None;
                this.open_settings(&OpenSettings, window, cx);
            },
        ));
        let updates = item("app-menu-updates", "Check for Updates", None).on_click(cx.listener(
            |this, _, _, cx| {
                this.app_menu = None;
                AutoUpdater::global(cx).update(cx, |updater, cx| updater.check(true, cx));
                cx.notify();
            },
        ));
        let about = item("app-menu-about", "About Pi GPUI", None).on_click(cx.listener(
            |this, _, _, cx| {
                this.app_menu = None;
                cx.open_url("https://github.com/flikos/pi-gpui");
                cx.notify();
            },
        ));
        let quit = item("app-menu-quit", "Quit", Some("⌘Q")).on_click(|_, _, cx| cx.quit());
        deferred(
            anchored()
                .position(position)
                .anchor(gpui::Anchor::TopRight)
                .child(
                    v_flex()
                        .id("app-menu")
                        .w(px(220.))
                        .p(px(4.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.elevated_surface_background)
                        .shadow_lg()
                        .occlude()
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.app_menu = None;
                            cx.notify();
                        }))
                        .child(settings)
                        .child(updates)
                        .child(about)
                        .child(div().my(px(4.)).h(px(1.)).bg(colors.border_variant))
                        .child(quit),
                ),
        )
        .with_priority(1)
        .into_any_element()
    }

    fn move_panel(&mut self, kind: PanelKind, to: DockSide, cx: &mut Context<Self>) {
        self.docks.move_panel(kind, to);
        self.save(cx);
        self.refresh_visible_panels(cx);
        cx.notify();
    }

    fn set_dock_open(&mut self, side: DockSide, open: bool, cx: &mut Context<Self>) {
        let dock = self.docks.dock_mut(side);
        if dock.panels.is_empty() || dock.open == open {
            return;
        }
        dock.open = open;
        if open {
            self.refresh_visible_panels(cx);
        } else {
            // The keyboard may have been inside the closed panel.
            self.focus_active_chat = true;
        }
        self.save(cx);
        cx.notify();
    }

    fn toggle_left_dock(&mut self, _: &ToggleLeftDock, _: &mut Window, cx: &mut Context<Self>) {
        let open = !self.docks.left.open;
        self.set_dock_open(DockSide::Left, open, cx);
    }

    fn toggle_right_dock(&mut self, _: &ToggleRightDock, _: &mut Window, cx: &mut Context<Self>) {
        let open = !self.docks.right.open;
        self.set_dock_open(DockSide::Right, open, cx);
    }

    /// Shows the panel, or hides its dock when the panel is already showing.
    fn toggle_panel(&mut self, kind: PanelKind, cx: &mut Context<Self>) {
        if self.docks.is_visible(kind) {
            let side = self.docks.side_of(kind);
            self.set_dock_open(side, false, cx);
        } else {
            self.show_panel(kind, cx);
        }
    }

    fn toggle_files(&mut self, _: &ToggleFiles, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_panel(PanelKind::Files, cx);
    }

    fn toggle_changes(&mut self, _: &ToggleChanges, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_panel(PanelKind::Diff, cx);
    }

    fn show_panel(&mut self, kind: PanelKind, cx: &mut Context<Self>) {
        self.docks.show(kind);
        self.save(cx);
        match kind {
            PanelKind::Files => self.refresh_files(cx),
            PanelKind::File => {}
            PanelKind::Diff => self.refresh_diff(cx),
            // The Overview lists the same changes, and the scripts.
            PanelKind::Overview => {
                self.refresh_diff(cx);
                self.refresh_scripts(cx);
            }
            PanelKind::Sessions | PanelKind::Browser => {}
        }
        cx.notify();
    }

    /// Follows the active session's project; reads the disk only while visible.
    /// Shows `path` in the File tab, switching the dock to it.
    fn open_file_view(
        &mut self,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.active_chat.clone() else {
            return;
        };
        let workspace = chat.read(cx).workspace().to_path_buf();
        // A page is worth seeing rather than editing.
        if crate::browser::is_page(&path) {
            self.show_panel(PanelKind::Browser, cx);
            self.browser
                .update(cx, |browser, cx| browser.open_file(&path, window, cx));
            return;
        }
        self.file_view
            .update(cx, |view, cx| view.open(&workspace, path, window, cx));
        self.show_panel(PanelKind::File, cx);
    }

    /// Shows `path` in px0's page, starting px0 for the project when it is not
    /// running yet. Without px0 installed the file goes to the external editor,
    /// which is what the Edit button did before.
    fn open_in_px0(
        &mut self,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.active_chat.clone() else {
            return;
        };
        let workspace = chat.read(cx).workspace().to_path_buf();
        if crate::platform::px0_program().is_none() {
            eprintln!(
                "pi-gpui: px0 is not installed, opening {} in the editor",
                path.display()
            );
            crate::platform::open_in_editor(&path);
            return;
        }
        // The panel has to be on screen first: px0 is killed whenever it is not.
        self.show_panel(PanelKind::Browser, cx);
        // Another project needs another px0: the page is served per folder.
        if self
            .px0
            .as_ref()
            .is_some_and(|px0| px0.workspace() != workspace)
        {
            self.px0 = None;
        }
        if self.px0.is_none() {
            let Some(px0) = crate::px0::Px0::start(&workspace) else {
                self.notice = Some(("px0 did not start".into(), Color::Warning));
                cx.notify();
                return;
            };
            self.px0 = Some(px0);
        }
        let Some(px0) = self.px0.as_mut() else {
            return;
        };
        if let Some(address) = px0.address().map(str::to_string) {
            let url = crate::px0::file_address(&address, &workspace, &path);
            self.browser
                .update(cx, |browser, cx| browser.open(&url, window, cx));
            return;
        }
        // The address comes with the first line px0 prints: wait for it off the
        // foreground thread.
        let Some(ready) = px0.ready() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let address = ready.await.ok().flatten();
            this.update_in(cx, move |hub, window, cx| {
                let Some(address) = address else {
                    hub.notice = Some(("px0 did not start".into(), Color::Warning));
                    cx.notify();
                    return;
                };
                if let Some(px0) = hub.px0.as_mut() {
                    px0.set_address(address.clone());
                }
                let url = crate::px0::file_address(&address, &workspace, &path);
                hub.show_panel(PanelKind::Browser, cx);
                hub.browser
                    .update(cx, |browser, cx| browser.open(&url, window, cx));
            })
            .ok();
        })
        .detach();
    }

    fn refresh_files(&mut self, cx: &mut Context<Self>) {
        let workspace = self
            .active_chat
            .as_ref()
            .map(|chat| chat.read(cx).workspace().to_path_buf());
        let visible = self.docks.is_visible(PanelKind::Files);
        self.files_panel.update(cx, |panel, cx| {
            panel.set_workspace(workspace, cx);
            if visible {
                panel.refresh(cx);
            }
        });
    }

    /// Follows the active session's project; reads git only while visible.
    fn refresh_diff(&mut self, cx: &mut Context<Self>) {
        let workspace = self
            .active_chat
            .as_ref()
            .map(|chat| chat.read(cx).workspace().to_path_buf());
        let visible =
            self.docks.is_visible(PanelKind::Diff) || self.docks.is_visible(PanelKind::Overview);
        let checkpoint = self
            .active_chat
            .as_ref()
            .and_then(|chat| chat.read(cx).latest_checkpoint());
        self.diff_panel.update(cx, |panel, cx| {
            panel.set_workspace(workspace, cx);
            panel.set_last_turn(checkpoint, cx);
            if visible {
                panel.refresh(cx);
            }
        });
    }

    fn refresh_visible_panels(&mut self, cx: &mut Context<Self>) {
        self.refresh_files(cx);
        self.refresh_diff(cx);
        self.refresh_scripts(cx);
    }
}

impl Focusable for HubView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for HubView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let corners = crate::window_frame::content_corners(window);
        if let Some(provider) = self.pending_login.take() {
            self.show_providers(provider, window, cx);
        }
        if let Some(command) = self.pending_terminal_command.take() {
            // A fresh tab: the auth flow must not land in a shell the user is
            // working in, and it still runs visibly in the project's folder.
            self.terminal_open = true;
            if let Some(workspace) = self.terminal_workspace(cx) {
                self.add_terminal(&workspace, window, cx);
            }
            if self.terminal_open
                && let Some(terminal) = self.active_terminal(cx)
            {
                terminal.read(cx).run(&command);
            }
        }
        if std::mem::take(&mut self.focus_active_chat) {
            match &self.active_chat {
                Some(chat) => window.focus(&chat.read(cx).composer_focus_handle(cx), cx),
                // Keep hub shortcuts (⌘N, ⌘1…) working without a chat.
                None => window.focus(&self.focus_handle, cx),
            }
        }

        // Panels follow the active session, wherever it was switched.
        let active_id = self.active_chat.as_ref().map(|chat| chat.entity_id());
        if self.panels_follow != active_id {
            self.panels_follow = active_id;
            cx.defer_in(window, |this, _, cx| this.refresh_visible_panels(cx));
        }
        let colors = cx.theme().colors.clone();
        let viewport = f32::from(window.viewport_size().width);
        // A native web view draws over everything gpui draws, so it steps
        // behind the menus, the palette and the shortcuts sheet.
        let covered = self.session_menu.is_some()
            || self.panel_menu.is_some()
            || self.branch_menu.is_some()
            || self.app_menu.is_some()
            || self.open_in_menu.is_some()
            || self.palette.is_some()
            || self.shortcuts_open
            // Another panel in front of the page hides it too: a native view
            // knows nothing about the dock.
            || !self.docks.is_visible(PanelKind::Browser);
        self.browser
            .update(cx, |browser, _| browser.set_covered(covered));
        // px0 lives only while its page is on screen.
        if self.px0.is_some() && !self.docks.is_visible(PanelKind::Browser) {
            self.px0 = None;
        }
        self.animation.set_active(self.sidebar_is_animating(cx), cx);

        let notice = self.notice.clone().map(|(message, color)| {
            let (icon, background, border) = match color {
                Color::Error => (IconName::Warning, colors.error_background, colors.error),
                Color::Warning => (IconName::Warning, colors.warning_background, colors.warning),
                _ => (IconName::Info, colors.info_background, colors.info),
            };
            h_flex()
                .flex_none()
                .gap(px(8.))
                .px(px(12.))
                .py(px(6.))
                .bg(background)
                .border_b_1()
                .border_color(border.opacity(0.3))
                .child(Icon::new(icon).size(IconSize::XSmall).color(color))
                .child(
                    div()
                        .flex_1()
                        .child(Label::new(message).size(LabelSize::Small)),
                )
                .child(
                    IconButton::new("dismiss-notice", IconName::Close)
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::text("Dismiss"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.notice = None;
                            cx.notify();
                        })),
                )
        });

        // Cached: sidebar ticks and hub updates reuse the chat's last frame
        // unless the chat itself was notified.
        let search_page = if self.settings_page.is_none() && self.search_open {
            self.render_search_page(cx)
        } else {
            None
        };
        // The drawer belongs to the chat view: hidden on settings and search.
        let terminal_drawer = if self.settings_page.is_none() && !self.search_open {
            self.render_terminal_drawer(window, cx)
        } else {
            None
        };
        let main = if let Some(page) = &self.settings_page {
            self.render_settings_page(page, window, cx)
        } else if let Some(search_page) = search_page {
            search_page
        } else {
            match &self.active_chat {
                Some(chat) => v_flex()
                    .flex_1()
                    .min_h(px(0.))
                    .child(div().flex_1().min_h(px(0.)).child(
                        AnyView::from(chat.clone()).cached(StyleRefinement::default().size_full()),
                    ))
                    .children(terminal_drawer)
                    .into_any_element(),
                None => match &self.installation {
                    InstallationState::Failed(error) => self.render_pi_setup(error, cx),
                    _ => self.render_placeholder(cx).into_any_element(),
                },
            }
        };

        let palette = self.render_palette(window, cx);

        let content = v_flex()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::prompt_add_workspace))
            .on_action(cx.listener(Self::new_chat))
            .on_action(cx.listener(Self::new_worktree_chat))
            .on_action(cx.listener(Self::close_active_chat))
            .on_action(cx.listener(Self::run_plugin_command))
            .on_action(cx.listener(Self::toggle_details))
            .on_action(cx.listener(Self::select_session))
            .on_action(cx.listener(Self::open_settings))
            // Esc closes the shortcuts overlay first, then the settings page.
            .on_action(cx.listener(|this, _: &CloseSettings, window, cx| {
                if this.shortcuts_open {
                    this.toggle_shortcuts(window, cx);
                } else {
                    this.close_settings(cx);
                }
            }))
            .on_action(cx.listener(Self::open_session_search))
            .on_action(cx.listener(Self::toggle_left_dock))
            .on_action(cx.listener(Self::toggle_right_dock))
            .on_action(cx.listener(Self::toggle_files))
            .on_action(cx.listener(Self::toggle_changes))
            .on_action(cx.listener(Self::reload_sessions))
            .on_action(cx.listener(Self::toggle_terminal))
            .on_action(cx.listener(Self::toggle_palette))
            .on_action(cx.listener(Self::open_in_favourite))
            .on_action(
                cx.listener(|this, _: &ShowShortcuts, window, cx| {
                    this.toggle_shortcuts(window, cx)
                }),
            )
            .on_key_down(cx.listener(Self::on_shortcuts_key))
            // Esc in the composer stops the run; an open menu closes first.
            .capture_action(cx.listener(|this, _: &crate::chat::CancelRun, _, cx| {
                if this.close_menus(cx) {
                    cx.stop_propagation();
                }
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if this.resizing_terminal {
                    if event.pressed_button != Some(MouseButton::Left) {
                        this.resizing_terminal = false;
                        this.save(cx);
                        return;
                    }
                    let height = f32::from(window.viewport_size().height - event.position.y);
                    this.terminal_height = height.max(TERMINAL_MIN_HEIGHT);
                    cx.notify();
                    return;
                }
                let Some(side) = this.resizing_dock else {
                    return;
                };
                if event.pressed_button != Some(MouseButton::Left) {
                    this.resizing_dock = None;
                    this.save(cx);
                    return;
                }
                let x = f32::from(event.position.x);
                let viewport = f32::from(window.viewport_size().width).max(1.);
                let width = match side {
                    DockSide::Left => x,
                    DockSide::Right => viewport - x,
                };
                let left_shown = this.docks.left.is_shown();
                this.docks.right.share = right_share(width / viewport, viewport, left_shown);
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.resizing_terminal {
                        this.resizing_terminal = false;
                        this.save(cx);
                    }
                    if this.resizing_dock.take().is_some() {
                        this.save(cx);
                    }
                }),
            )
            .on_action(|_: &Minimize, window, _| window.minimize_window())
            .on_action(|_: &Zoom, window, _| window.zoom_window())
            .on_action(|_: &ToggleFullScreen, window, _| window.toggle_fullscreen())
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                // ⌘ on macOS, Ctrl elsewhere, and nothing else held.
                let modifiers = &event.modifiers;
                let other = if cfg!(target_os = "macos") {
                    modifiers.control
                } else {
                    modifiers.platform
                };
                let held = modifiers.secondary(cx) && !modifiers.shift && !modifiers.alt && !other;
                if held != this.command_held {
                    this.command_held = held;
                    cx.notify();
                }
            }))
            .size_full()
            .font_family(crate::settings::Settings::get(cx).ui_font_family.clone())
            .bg(colors.editor_background)
            .rounded_tl(corners.top_left)
            .rounded_tr(corners.top_right)
            .rounded_bl(corners.bottom_left)
            .rounded_br(corners.bottom_right)
            .text_color(colors.text)
            .text_size(crate::settings::Settings::get(cx).scaled(14.))
            .line_height(crate::settings::Settings::get(cx).scaled(21.))
            .child(self.render_title_bar(window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.))
                    .children(self.render_dock(DockSide::Left, corners, viewport, cx))
                    .child({
                        let view = cx.entity();
                        v_flex()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            // Every child spans the pane: its width is the room
                            // the chat has, measured once per paint.
                            .on_children_prepainted(move |bounds, _, cx| {
                                if let Some(bounds) = bounds.first() {
                                    view.update(cx, |this, _| {
                                        this.chat_pane = Some(bounds.size.width)
                                    });
                                }
                            })
                            .children(self.render_tab_bar(cx))
                            .children(notice)
                            .child(main)
                    })
                    .children(self.render_dock(DockSide::Right, corners, viewport, cx)),
            )
            .children(
                self.session_menu
                    .as_ref()
                    .map(|menu| self.render_session_menu(menu, cx)),
            )
            .children(
                self.panel_menu
                    .as_ref()
                    .map(|menu| self.render_panel_menu(menu, cx)),
            )
            .children(
                self.branch_menu
                    .as_ref()
                    .map(|menu| self.render_branch_menu(menu, cx)),
            )
            .children(
                self.app_menu
                    .map(|position| self.render_app_menu(position, cx)),
            )
            .children(
                self.open_in_menu
                    .map(|position| self.render_open_in_menu(position, cx)),
            )
            .children(self.render_shortcuts(window, cx))
            .children(palette);
        crate::window_frame::decorate(content, window, cx)
    }
}

struct PanelMenu {
    kind: PanelKind,
    position: Point<Pixels>,
}

/// Local branches of the active session's project, opened from the title bar.
struct BranchMenu {
    position: Point<Pixels>,
    /// Narrows the list as the user types.
    filter: Entity<TextInput>,
    /// git's reason the last create failed, shown under the list.
    error: Option<SharedString>,
    /// Row the arrows point at, an index into the rows the menu draws.
    selected: usize,
    /// Keeps the selected row in view while the arrows move it.
    list_scroll: ScrollHandle,
}

fn load_docks(path: &Path, window_width: f32) -> Docks {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map(|state| Docks::from_json(&state["docks"], window_width))
        .unwrap_or_default()
}

fn load_terminal_height(path: &Path) -> Option<f32> {
    let state: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let height = state["terminalHeight"].as_f64()? as f32;
    Some(height.max(TERMINAL_MIN_HEIGHT))
}

/// `state.json` in the app data directory. App data lives apart from pi's own
/// files, as the principles require.
fn state_file_path() -> Option<PathBuf> {
    Some(store::app_data_directory()?.join("state.json"))
}

fn load_state(path: &Path) -> Vec<(PathBuf, bool)> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let state: Value = match serde_json::from_slice(&bytes) {
        Ok(state) => state,
        Err(error) => {
            eprintln!("pi-gpui: ignoring unreadable {}: {error}", path.display());
            return Vec::new();
        }
    };
    state["workspaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|workspace| {
            let path = PathBuf::from(workspace["path"].as_str()?);
            Some((path, workspace["expanded"].as_bool().unwrap_or(true)))
        })
        .collect()
}

fn load_session_paths(path: &Path, key: &str) -> HashSet<PathBuf> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|state| {
            state[key].as_array().map(|paths| {
                paths
                    .iter()
                    .filter_map(|path| path.as_str().map(PathBuf::from))
                    .collect()
            })
        })
        .unwrap_or_default()
}

/// Step details start collapsed unless the user expanded them last time.
fn load_expand_details(path: &Path) -> bool {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|state| state["expandDetails"].as_bool())
        .unwrap_or(false)
}

pub(crate) fn write_atomically(path: &Path, value: &Value) -> Result<(), String> {
    let directory = path.parent().ok_or("no parent folder")?;
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let temporary = path.with_extension("json.tmp");
    let contents = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    fs::write(&temporary, contents).map_err(|error| error.to_string())?;
    fs::rename(&temporary, path).map_err(|error| error.to_string())
}

pub(crate) use crate::platform::open_in_editor;

#[cfg(test)]
mod tests {
    use super::*;

    /// An older `state.json` without `pinnedSessions` reads as nothing pinned.
    #[test]
    fn session_paths_tolerate_a_missing_key() {
        let directory = std::env::temp_dir().join(format!("pi-gpui-hub-{}", std::process::id()));
        fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("state.json");
        fs::write(
            &path,
            r#"{"hiddenSessions":["/a.jsonl"],"pinnedSessions":["/b.jsonl"]}"#,
        )
        .expect("write");
        assert_eq!(
            load_session_paths(&path, "pinnedSessions"),
            HashSet::from([PathBuf::from("/b.jsonl")])
        );
        fs::write(&path, r#"{"hiddenSessions":["/a.jsonl"]}"#).expect("write");
        assert!(load_session_paths(&path, "pinnedSessions").is_empty());
        fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn the_sidebar_source_follows_the_agent_kind() {
        let pi = Settings {
            agent_kind: settings::AGENT_PI.to_string(),
            ..Settings::default()
        };
        let acp = Settings {
            agent_kind: settings::AGENT_ACP.to_string(),
            ..Settings::default()
        };
        assert!(!sidebar_lists_acp(&pi));
        assert!(sidebar_lists_acp(&acp));
    }
}
