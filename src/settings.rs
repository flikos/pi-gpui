//! App settings, as in Zed: a JSON file (comments and trailing commas
//! allowed) is the source of truth. The app watches it and applies changes
//! as soon as it is saved, so a person, the Settings page or a pi agent can
//! all edit it. The Settings page rewrites only the value it changes and
//! keeps everything else, comments included.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use gpui::{App, Global, SharedString, Task};
use serde_json::Value;

use crate::platform;
use crate::ui::Theme;
use crate::ui::user_theme::{self, UserTheme};

pub const THEME_SYSTEM: &str = "system";
pub const THEME_DARK: &str = "Ayu Dark";
pub const THEME_LIGHT: &str = "Ayu Light";
/// `agent_kind` values: the built-in pi agent, or an Agent Client Protocol
/// service started from `acp_command`.
pub const AGENT_PI: &str = "pi";
pub const AGENT_ACP: &str = "acp";
const DEFAULT_BUFFER_FONT: &str = "JetBrains Mono NL";
/// Ships with macOS; used when the configured code font is missing.
const FALLBACK_BUFFER_FONT: &str = "Menlo";
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// `chat_width` when it is not set, in pixels.
pub const DEFAULT_CHAT_WIDTH: f32 = 820.;
/// Room the chat is taken to have before its pane has been measured: the
/// window's width less the projects panel.
pub const DEFAULT_CHAT_ROOM: f32 = 980.;
/// Narrowest the transcript column gets, as a share of the room the chat has:
/// the composer's controls stop fitting below this.
pub const MIN_CHAT_WIDTH_SHARE: f32 = 0.5;
/// `ui_scale` when it is not set: text as it is in px settings.
const DEFAULT_UI_SCALE: f32 = 1.;

const DEFAULT_FILE: &str = r#"// Pi GPUI settings.
//
// This file is the source of truth: the app applies changes as soon as it is
// saved, and the Settings page (⌘, or Ctrl+,) writes here too.
// Comments and trailing commas are allowed.
{
  // "system" follows the system light or dark mode, or pick a theme: "Ayu Dark",
  // "Ayu Light", or the name of one of your themes (JSON files in the themes
  // folder next to this file; the Settings page can create one).
  "theme": "system",

  // Font of the interface. ".SystemUIFont" is the system font.
  "ui_font_family": ".SystemUIFont",

  // Scales all text of the interface, like zooming a page: 1.0 is the size
  // below, 1.5 is half again as large. From 0.8 to 1.5: rows keep fixed
  // heights, so beyond that the text starts to clip.
  "ui_scale": 1.0,

  // Text size of messages and answers, in pixels.
  "agent_font_size": 14,

  // How wide the messages and the message field get, in pixels. A panel that
  // opens beside the chat leaves the width alone, and the share of the room it
  // takes is what changes; it is always at least half of that room. Drag the
  // edges of the chat or use the Settings page to change it.
  "chat_width": 820,

  // Font and size of code blocks, tool output and inline code. JetBrains
  // Mono NL comes with the app; another font that is not installed falls
  // back to Menlo.
  "buffer_font_family": "JetBrains Mono NL",
  "buffer_font_size": 12,

  // What Pi GPUI adds to pi: "classic" (pi as it ships), "everyday" (plan
  // mode, /goal and a pinned task list) or "agentic" (everyday plus subagents).
  "pi_experience": "classic",
  // Agentic pi with a goal set: keep going on its own until the goal is met.
  "autopilot": false,

  // When pi asks before a tool runs: "full" (never), "auto" (a model decides),
  // "edits" (edits run, commands ask), "ask" (all changes ask) or "plan" (read only).
  "permission_mode": "full",
  // Model for auto mode as "provider/model"; empty uses the session's model.
  "auto_model": "",

  // Which agent new chats use: "pi" (the agent this app ships with) or "acp"
  // (an Agent Client Protocol service). The choice applies to chats opened
  // from now on; chats that are already running keep their agent.
  "agent_kind": "pi",

  // ACP services: a profile is a label, an executable, its arguments (split on
  // whitespace; there is no shell, so quotes are literal) and "KEY=VALUE" lines
  // added to its environment. New chats use the profile named by "acp_active".
  // The agent's own configuration, not this file, owns its providers and keys
  // (for goose: `goose configure`).
  "acp_profiles": [
    { "name": "goose", "command": "goose", "args": "acp", "env": "" }
  ],
  "acp_active": "goose",
  // Working directory for an ACP session; "workspace" is the project's folder.
  "acp_cwd": "workspace",

  // "Open in" (⌘E): an editor installed on this machine ("cursor", "vscode",
  // "zed", "sublime", "nova"), "files" for the file manager, or "terminal"
  // for the terminal drawer. Empty picks the first editor found.
  "verbosity": "balanced",       // "everything", "balanced" or "essentials": how much of pi's work the transcript shows
  "open_in": "",

  // Desktop notifications for a finished run or a question from pi: "always",
  // "background" (only while the window is not focused) or "off".
  "notifications": "always",

  // The newest upstream release (bytesbay/pi-gpui) you looked at. This build
  // is a fork and only watches upstream: a newer release shows in the sidebar
  // footer until it is marked as reviewed here.
  "upstream_reviewed": "",
}
"#;

/// One ACP service: the label shown in the app, and how to start it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpProfile {
    /// The label; empty falls back to the command.
    pub name: String,
    /// The executable; a bare name is looked up in PATH and the usual folders.
    pub command: String,
    /// Arguments, split on whitespace (see [`split_args`]).
    pub args: String,
    /// `KEY=VALUE` lines added to the child's environment (see [`parse_env`]).
    pub env: String,
}

impl AcpProfile {
    /// The label the app shows and the session key stores.
    pub fn label(&self) -> String {
        match self.name.trim() {
            "" => self.command.clone(),
            name => name.to_string(),
        }
    }

    /// The profile the app ships with: goose in ACP mode.
    pub fn goose() -> Self {
        Self {
            name: "goose".into(),
            command: "goose".into(),
            args: "acp".into(),
            env: String::new(),
        }
    }

    /// The pi-rust preset: `rpi --acp` (pi-rust's console alias, which sets
    /// its own config folder too). `PI_CODING_AGENT_DIR` is prefilled so the
    /// field also works when the command is the binary rather than the alias.
    pub fn rpi() -> Self {
        let env = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .map(|home| {
                format!(
                    "PI_CODING_AGENT_DIR={}",
                    home.join(".pi-rust/agent").display()
                )
            })
            .unwrap_or_default();
        Self {
            name: "rpi".into(),
            command: "rpi".into(),
            args: "--acp".into(),
            env,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub theme: String,
    pub ui_font_family: SharedString,
    /// Multiplies every text size of the interface; 1.0 is the size settings say.
    pub ui_scale: f32,
    pub agent_font_size: f32,
    /// How wide the transcript column and the message field get, in pixels;
    /// see [`chat_width_px`] for the range it is kept in.
    pub chat_width: f32,
    pub buffer_font_family: SharedString,
    pub buffer_font_size: f32,
    /// "classic", "everyday" or "agentic": what the agent extension adds to pi.
    pub pi_experience: String,
    /// Agentic pi keeps going until the goal is met.
    pub autopilot: bool,
    /// "full", "auto", "edits", "ask" or "plan": when pi asks before a tool runs.
    pub permission_mode: String,
    /// "provider/model" that judges tool calls in auto mode; empty: the session's model.
    pub auto_model: String,
    /// "pi" or "acp": which backend new chats use.
    pub agent_kind: String,
    /// The ACP services new chats may use, in the order the page lists them.
    pub acp_profiles: Vec<AcpProfile>,
    /// The label of the profile new chats use; empty picks the first one.
    pub acp_active: String,
    /// Working directory of an ACP session; "workspace" is the project's folder.
    pub acp_cwd: String,
    /// What ⌘E opens the project in: an editor id, `files` or `terminal`;
    /// empty is the first editor found.
    pub open_in: String,
    /// The newest upstream release the user reviewed; newer ones show a
    /// marker in the sidebar footer until they are reviewed too.
    pub upstream_reviewed: String,
    /// How much of pi's work the transcript shows.
    pub verbosity: String,
    /// "always", "background" or "off": when a desktop notification shows.
    pub notifications: String,
    /// Plugin settings: top-level `"<plugin id>.<key>"` values, checked
    /// against each plugin's declarations where they are used.
    pub plugin_values: serde_json::Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: THEME_SYSTEM.to_string(),
            ui_font_family: ".SystemUIFont".into(),
            ui_scale: DEFAULT_UI_SCALE,
            agent_font_size: 14.,
            chat_width: DEFAULT_CHAT_WIDTH,
            buffer_font_family: DEFAULT_BUFFER_FONT.into(),
            buffer_font_size: 12.,
            pi_experience: "classic".into(),
            autopilot: false,
            permission_mode: "full".into(),
            auto_model: String::new(),
            agent_kind: AGENT_PI.into(),
            acp_profiles: vec![AcpProfile::goose()],
            acp_active: "goose".into(),
            acp_cwd: "workspace".into(),
            open_in: String::new(),
            upstream_reviewed: String::new(),
            verbosity: "balanced".into(),
            notifications: "always".into(),
            plugin_values: serde_json::Map::new(),
        }
    }
}

impl Global for Settings {}

impl Settings {
    pub fn get(cx: &App) -> &Settings {
        cx.global::<Settings>()
    }

    /// The profile with this label, as a session key records it.
    pub fn acp_profile(&self, label: &str) -> Option<&AcpProfile> {
        self.acp_profiles
            .iter()
            .find(|profile| profile.label() == label)
    }

    /// The profile new chats use; the first one when `acp_active` names none.
    pub fn active_acp_profile(&self) -> Option<&AcpProfile> {
        self.acp_profile(&self.acp_active)
            .or_else(|| self.acp_profiles.first())
    }

    /// Unknown or invalid values fall back to defaults one by one, so a typo
    /// in one setting does not reset the others.
    fn from_json(value: &Value) -> Self {
        let defaults = Self::default();
        let text = |key: &str, fallback: SharedString| {
            value[key]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map_or(fallback, |text| SharedString::from(text.to_string()))
        };
        let size = |key: &str, fallback: f32| {
            value[key]
                .as_f64()
                .map(|size| (size as f32).clamp(8., 32.))
                .unwrap_or(fallback)
        };
        let profiles = acp_profiles(value, &defaults.acp_profiles);
        let active = acp_active(value, &profiles);
        Self {
            // Any name: custom themes are looked up when the theme is applied.
            theme: value["theme"]
                .as_str()
                .map(str::trim)
                .filter(|theme| !theme.is_empty())
                .map_or(defaults.theme, str::to_string),
            ui_font_family: text("ui_font_family", defaults.ui_font_family),
            ui_scale: value["ui_scale"]
                .as_f64()
                .map(|scale| (scale as f32).clamp(0.8, 1.5))
                .unwrap_or(defaults.ui_scale),
            agent_font_size: size("agent_font_size", defaults.agent_font_size),
            // Below the narrowest column and above ten screens are typos.
            chat_width: value["chat_width"]
                .as_f64()
                .map(|width| (width as f32).clamp(320., 10_000.))
                .unwrap_or(defaults.chat_width),
            buffer_font_family: text("buffer_font_family", defaults.buffer_font_family),
            buffer_font_size: size("buffer_font_size", defaults.buffer_font_size),
            pi_experience: choice(
                value,
                "pi_experience",
                &["classic", "everyday", "agentic"],
                defaults.pi_experience,
            ),
            autopilot: value["autopilot"].as_bool().unwrap_or(defaults.autopilot),
            permission_mode: choice(
                value,
                "permission_mode",
                &["full", "auto", "edits", "ask", "plan"],
                defaults.permission_mode,
            ),
            auto_model: value["auto_model"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_string(),
            agent_kind: choice(
                value,
                "agent_kind",
                &[AGENT_PI, AGENT_ACP],
                defaults.agent_kind,
            ),
            acp_profiles: profiles,
            acp_active: active,
            acp_cwd: text("acp_cwd", defaults.acp_cwd.clone().into()).to_string(),
            open_in: value["open_in"]
                .as_str()
                .map(str::trim)
                .unwrap_or_default()
                .to_string(),
            verbosity: choice(
                value,
                "verbosity",
                &["everything", "balanced", "essentials"],
                "balanced".to_string(),
            ),
            notifications: choice(
                value,
                "notifications",
                &["always", "background", "off"],
                defaults.notifications,
            ),
            upstream_reviewed: value["upstream_reviewed"]
                .as_str()
                .map(str::trim)
                .unwrap_or_default()
                .to_string(),
            plugin_values: value
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(key, _)| key.contains('.'))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        }
    }

    /// Line height for transcript text.
    pub fn agent_line_height(&self) -> f32 {
        (self.agent_text_size() * 1.5).round()
    }

    pub fn buffer_line_height(&self) -> f32 {
        (self.buffer_text_size() * 1.618).round()
    }

    /// Message text as it is drawn: `agent_font_size` scaled by `ui_scale`.
    pub fn agent_text_size(&self) -> f32 {
        self.agent_font_size * self.ui_scale
    }

    /// Code and tool output as they are drawn: `buffer_font_size` scaled.
    pub fn buffer_text_size(&self) -> f32 {
        self.buffer_font_size * self.ui_scale
    }

    /// A fixed text size of the interface, scaled by `ui_scale`.
    pub fn scaled(&self, pixels: f32) -> gpui::Pixels {
        gpui::px(pixels * self.ui_scale)
    }

    /// Whether a desktop notification shows now: the setting, and whether the
    /// window has the user's attention.
    pub fn should_notify(&self, window_active: bool) -> bool {
        match self.notifications.as_str() {
            "off" => false,
            "background" => !window_active,
            _ => true,
        }
    }
}

/// One of `allowed`, else `fallback`: an unknown value is a typo, not a choice.
fn choice(value: &Value, key: &str, allowed: &[&str], fallback: String) -> String {
    value[key]
        .as_str()
        .map(str::trim)
        .filter(|text| allowed.contains(text))
        .map_or(fallback, str::to_string)
}

/// The ACP profiles in the file, or the legacy single-profile keys for a file
/// written before profiles existed.
fn acp_profiles(value: &Value, defaults: &[AcpProfile]) -> Vec<AcpProfile> {
    if let Some(entries) = value.get("acp_profiles").and_then(Value::as_array) {
        return entries
            .iter()
            .filter(|entry| entry.is_object())
            .map(|entry| AcpProfile {
                name: entry["name"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string(),
                command: entry["command"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string(),
                args: entry["args"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string(),
                env: entry["env"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string(),
            })
            .collect();
    }
    let legacy = ["acp_name", "acp_command", "acp_args", "acp_env"]
        .iter()
        .any(|key| value.get(*key).is_some());
    if !legacy {
        return defaults.to_vec();
    }
    let fallback = defaults.first().cloned().unwrap_or_else(AcpProfile::goose);
    vec![AcpProfile {
        name: value["acp_name"]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map_or(fallback.name, str::to_string),
        command: value["acp_command"]
            .as_str()
            .map(str::trim)
            .map_or(fallback.command, str::to_string),
        args: value["acp_args"]
            .as_str()
            .map(str::trim)
            .map_or(fallback.args, str::to_string),
        env: value["acp_env"]
            .as_str()
            .map(str::trim)
            .map_or(fallback.env, str::to_string),
    }]
}

/// The active label, when it names a profile; otherwise the first profile.
fn acp_active(value: &Value, profiles: &[AcpProfile]) -> String {
    value["acp_active"]
        .as_str()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .filter(|label| profiles.iter().any(|profile| profile.label() == *label))
        .map(str::to_string)
        .or_else(|| profiles.first().map(AcpProfile::label))
        .unwrap_or_default()
}

/// The settings file and its watcher.
pub struct SettingsFile {
    pub path: PathBuf,
    /// Why the last saved version could not be read; the previous settings
    /// stay in effect meanwhile.
    pub error: Option<String>,
    modified: Option<SystemTime>,
    _watch: Task<()>,
}

impl Global for SettingsFile {}

/// Custom themes from the themes folder, read again when a file in it changes.
pub struct UserThemes {
    pub directory: PathBuf,
    pub themes: Vec<UserTheme>,
    /// Files that could not be read as themes.
    pub errors: Vec<String>,
    /// Why the theme in the settings is not shown (e.g. no such theme).
    pub theme_error: Option<String>,
    /// File names and modification times at the last read.
    stamp: Vec<(PathBuf, Option<SystemTime>)>,
}

impl Global for UserThemes {}

impl UserThemes {
    fn stamp(directory: &std::path::Path) -> Vec<(PathBuf, Option<SystemTime>)> {
        let mut stamp: Vec<_> = std::fs::read_dir(directory)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| {
                let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
                (entry.path(), modified)
            })
            .collect();
        stamp.sort();
        stamp
    }

    /// Reads the folder again if anything in it changed; true when it did.
    fn refresh(&mut self) -> bool {
        let stamp = Self::stamp(&self.directory);
        if stamp == self.stamp {
            return false;
        }
        self.stamp = stamp;
        (self.themes, self.errors) = user_theme::load_dir(&self.directory);
        self.themes.extend(user_theme::bundled());
        for error in &self.errors {
            eprintln!("pi-gpui: theme not loaded: {error}");
        }
        true
    }
}

pub fn themes_directory() -> PathBuf {
    crate::sessions::app_data_directory()
        .unwrap_or_default()
        .join("themes")
}

/// Writes a new theme file from the template; returns its path and name.
pub fn create_theme_file() -> Result<(PathBuf, String), String> {
    let directory = themes_directory();
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let path = (1..)
        .map(|number| {
            directory.join(if number == 1 {
                "my-theme.json".to_string()
            } else {
                format!("my-theme-{number}.json")
            })
        })
        .find(|path| !path.exists())
        .unwrap_or_default();
    let name = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .replace("my-theme", "My Theme")
        .replace('-', " ");
    let text = user_theme::TEMPLATE.replace("\"My Theme\"", &format!("\"{name}\""));
    std::fs::write(&path, text).map_err(|error| error.to_string())?;
    Ok((path, name))
}

pub fn path() -> PathBuf {
    crate::sessions::app_data_directory()
        .unwrap_or_default()
        .join("settings.json")
}

/// JetBrains Mono NL ships inside the app (SIL Open Font License 1.1, see
/// `assets/fonts/OFL.txt`), so the default code font works on every Mac.
fn load_bundled_fonts(cx: &mut App) {
    let fonts = vec![
        std::borrow::Cow::Borrowed(
            include_bytes!("../assets/fonts/JetBrainsMonoNL-Regular.ttf").as_slice(),
        ),
        std::borrow::Cow::Borrowed(
            include_bytes!("../assets/fonts/JetBrainsMonoNL-Bold.ttf").as_slice(),
        ),
        std::borrow::Cow::Borrowed(
            include_bytes!("../assets/fonts/JetBrainsMonoNL-Italic.ttf").as_slice(),
        ),
        std::borrow::Cow::Borrowed(
            include_bytes!("../assets/fonts/JetBrainsMonoNL-BoldItalic.ttf").as_slice(),
        ),
    ];
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        eprintln!("pi-gpui: could not load the bundled fonts: {error}");
    }
}

/// Loads (or creates) the settings file, applies it and starts watching it.
pub fn init(cx: &mut App) {
    load_bundled_fonts(cx);
    let path = path();
    if !path.exists() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(error) = std::fs::write(&path, DEFAULT_FILE) {
            eprintln!("pi-gpui: could not create {}: {error}", path.display());
        }
    }
    cx.set_global(Settings::default());
    let watch = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(POLL_INTERVAL).await;
            cx.update(reload_if_changed);
        }
    });
    cx.set_global(SettingsFile {
        path,
        error: None,
        modified: None,
        _watch: watch,
    });
    let mut themes = UserThemes {
        directory: themes_directory(),
        themes: Vec::new(),
        errors: Vec::new(),
        theme_error: None,
        // Not "nothing read yet": a missing folder also stamps as empty, and
        // the first read must happen anyway for the bundled themes.
        stamp: vec![(PathBuf::from("<unread>"), None)],
    };
    themes.refresh();
    cx.set_global(themes);
    reload_if_changed(cx);
    apply_theme(cx);
}

fn reload_if_changed(cx: &mut App) {
    // A changed theme file shows at once when it is the theme in use.
    if cx.global_mut::<UserThemes>().refresh() {
        apply_theme(cx);
    }
    let file = cx.global::<SettingsFile>();
    let modified = std::fs::metadata(&file.path)
        .and_then(|metadata| metadata.modified())
        .ok();
    if modified.is_some() && modified == file.modified {
        return;
    }
    let path = file.path.clone();
    let parsed = std::fs::read_to_string(&path)
        .map_err(|error| error.to_string())
        .and_then(|text| parse(&text));
    let file = cx.global_mut::<SettingsFile>();
    file.modified = modified;
    match parsed {
        Ok(mut settings) => {
            file.error = None;
            // A code font that is not installed would fall back to a
            // proportional font; use Menlo instead.
            let installed = cx
                .text_system()
                .all_font_names()
                .iter()
                .any(|name| *name == settings.buffer_font_family.as_ref());
            if !installed {
                eprintln!(
                    "pi-gpui: code font \"{}\" is not installed; using {FALLBACK_BUFFER_FONT}",
                    settings.buffer_font_family
                );
                settings.buffer_font_family = FALLBACK_BUFFER_FONT.into();
            }
            let theme_changed = Settings::get(cx).theme != settings.theme;
            if *Settings::get(cx) != settings {
                cx.set_global(settings);
                if theme_changed {
                    apply_theme(cx);
                }
            }
        }
        Err(error) => {
            eprintln!("pi-gpui: {}: {error}", path.display());
            file.error = Some(error);
        }
    }
    cx.refresh_windows();
}

/// Sets the theme global from the setting and the macOS appearance.
pub fn apply_theme(cx: &mut App) {
    apply_theme_for(cx.window_appearance(), cx);
}

/// Inside `observe_window_appearance` pass `window.appearance()`: asking the
/// platform again from that callback panics on X11 (its client is borrowed).
pub fn apply_theme_for(appearance: gpui::WindowAppearance, cx: &mut App) {
    let system_is_dark = matches!(
        appearance,
        gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
    );
    let name = Settings::get(cx).theme.clone();
    let mut theme_error = None;
    let theme = match name.as_str() {
        THEME_SYSTEM => Theme::ayu(system_is_dark),
        THEME_DARK => Theme::ayu(true),
        THEME_LIGHT => Theme::ayu(false),
        name => match cx
            .global::<UserThemes>()
            .themes
            .iter()
            .find(|theme| theme.name.eq_ignore_ascii_case(name))
        {
            Some(theme) => theme.theme(),
            None => {
                theme_error = Some(format!(
                    "No theme \"{name}\" in the themes folder; following the system appearance."
                ));
                Theme::ayu(system_is_dark)
            }
        },
    };
    cx.global_mut::<UserThemes>().theme_error = theme_error;
    platform::set_app_appearance(theme.is_dark());
    // The File tab's editor follows the app theme's light/dark side.
    gpui_kit::component::theme::Theme::change(
        if theme.is_dark() {
            gpui_kit::component::theme::ThemeMode::Dark
        } else {
            gpui_kit::component::theme::ThemeMode::Light
        },
        None,
        cx,
    );
    cx.set_global(theme);
    cx.refresh_windows();
}

/// The width the chat takes: the pixels it was given, but at least half the
/// room it has and never more than all of it. A panel opening beside the chat
/// leaves the pixels alone and moves the share.
pub fn chat_width_px(width: f32, room: f32) -> f32 {
    if width.is_nan() || room.is_nan() || room <= 0. {
        return DEFAULT_CHAT_WIDTH;
    }
    width.clamp(MIN_CHAT_WIDTH_SHARE * room, room)
}

/// That width as a share of the room, from [`MIN_CHAT_WIDTH_SHARE`] to 1.
pub fn chat_width_share(width: f32, room: f32) -> f32 {
    if room <= 0. {
        return 1.;
    }
    chat_width_px(width, room) / room
}

/// The shares the slider of the Settings page snaps to; the chat itself can be
/// any width between them.
pub const CHAT_WIDTH_STEPS: [f32; 3] = [MIN_CHAT_WIDTH_SHARE, 0.75, 1.];

/// The nearest preset: dragging the slider sets only presets.
pub fn snap_chat_share(share: f32) -> f32 {
    CHAT_WIDTH_STEPS
        .into_iter()
        .min_by(|a, b| (a - share).abs().total_cmp(&(b - share).abs()))
        .unwrap_or(share)
}

/// "75%": the width as the Settings page field shows it.
pub fn chat_width_label(share: f32) -> String {
    format!("{}%", (share * 100.).round() as u32)
}

/// A share typed into the Settings page field: "75", "75%" or "0.75".
pub fn parse_chat_share(text: &str) -> Option<f32> {
    let value: f32 = text.trim().trim_end_matches('%').trim().parse().ok()?;
    if !value.is_finite() || value <= 0. {
        return None;
    }
    // A whole number above 1 is a percentage, as the field shows them.
    let share = if value > 1. { value / 100. } else { value };
    Some(share.clamp(MIN_CHAT_WIDTH_SHARE, 1.))
}

/// Splits `acp_args` into arguments: whitespace separates them, and there is
/// no shell, so quotes and backslashes stay part of the argument.
pub fn split_args(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_string).collect()
}

/// Parses `acp_env`: one `KEY=VALUE` per line, blank lines skipped. The error
/// names the line so the settings page can point at it.
pub fn parse_env(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let number = index + 1;
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("line {number}: expected KEY=VALUE"));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("line {number}: KEY is empty"));
        }
        if key.contains(char::is_whitespace) {
            return Err(format!("line {number}: KEY must not contain spaces"));
        }
        pairs.push((key.to_string(), value.trim().to_string()));
    }
    Ok(pairs)
}

/// Writes one setting into the file, keeping the rest of it as it is, and
/// applies it right away.
pub fn set(cx: &mut App, key: &str, value: Value) {
    let path = cx.global::<SettingsFile>().path.clone();
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| DEFAULT_FILE.to_string());
    let updated = set_top_level_value(&text, key, &value);
    if let Err(error) = std::fs::write(&path, updated) {
        cx.global_mut::<SettingsFile>().error = Some(format!("could not save: {error}"));
        cx.refresh_windows();
        return;
    }
    reload_if_changed(cx);
}

fn parse(text: &str) -> Result<Settings, String> {
    let value: Value =
        serde_json::from_str(&strip_jsonc(text)).map_err(|error| error.to_string())?;
    if !value.is_object() {
        return Err("the file must contain one JSON object".to_string());
    }
    Ok(Settings::from_json(&value))
}

/// JSON with comments and trailing commas → plain JSON. Positions of the
/// remaining characters are kept (comments become spaces), so parse errors
/// point at the right line.
pub fn strip_jsonc(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    let mut in_string = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            out.push(byte);
            if byte == b'\\' && index + 1 < bytes.len() {
                out.push(bytes[index + 1]);
                index += 2;
                continue;
            }
            in_string = byte != b'"';
            index += 1;
            continue;
        }
        match (byte, bytes.get(index + 1)) {
            (b'"', _) => {
                in_string = true;
                out.push(byte);
                index += 1;
            }
            (b'/', Some(b'/')) => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    out.push(b' ');
                    index += 1;
                }
            }
            (b'/', Some(b'*')) => {
                out.extend_from_slice(b"  ");
                index += 2;
                while index < bytes.len()
                    && !(bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/'))
                {
                    out.push(if bytes[index] == b'\n' { b'\n' } else { b' ' });
                    index += 1;
                }
                out.extend_from_slice(b"  ");
                index += 2;
            }
            (b',', _) => {
                // A trailing comma: the next meaningful character closes.
                let mut next = index + 1;
                while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                    next += 1;
                }
                let closes = matches!(bytes.get(next), Some(b'}') | Some(b']'));
                out.push(if closes { b' ' } else { b',' });
                index += 1;
            }
            _ => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Replaces the value of a top-level `key` in a JSONC document, or adds the
/// key before the closing brace. Everything else stays byte for byte.
fn set_top_level_value(text: &str, key: &str, value: &Value) -> String {
    let rendered = value.to_string();
    if let Some(span) = top_level_value_span(text, key) {
        return format!("{}{rendered}{}", &text[..span.start], &text[span.end..]);
    }
    // Not present: insert before the last closing brace.
    let stripped = strip_jsonc(text);
    let Some(close) = stripped.rfind('}') else {
        return format!("{{\n  \"{key}\": {rendered}\n}}\n");
    };
    let before = stripped[..close].trim_end();
    let needs_comma = !before.ends_with('{') && !before.ends_with(',');
    let insert_at = before.len();
    format!(
        "{}{}\n  \"{key}\": {rendered},\n{}",
        &text[..insert_at],
        if needs_comma { "," } else { "" },
        &text[close..]
    )
}

/// Byte range of the value of a top-level key, found on the comment-free
/// copy (same positions as the original).
fn top_level_value_span(text: &str, key: &str) -> Option<std::ops::Range<usize>> {
    let stripped = strip_jsonc(text);
    let bytes = stripped.as_bytes();
    let mut depth = 0usize;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' => {
                let start = index + 1;
                let end = string_end(bytes, start)?;
                let is_key = depth == 1 && {
                    let mut after = end + 1;
                    while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                        after += 1;
                    }
                    bytes.get(after) == Some(&b':')
                };
                if is_key && &stripped[start..end] == key {
                    let mut value_start = end + 1;
                    while bytes[value_start] != b':' {
                        value_start += 1;
                    }
                    value_start += 1;
                    while value_start < bytes.len() && bytes[value_start].is_ascii_whitespace() {
                        value_start += 1;
                    }
                    return Some(value_start..value_end(bytes, value_start)?);
                }
                index = end;
            }
            _ => {}
        }
        index += 1;
    }
    None
}

fn string_end(bytes: &[u8], mut index: usize) -> Option<usize> {
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'"' => return Some(index),
            _ => index += 1,
        }
    }
    None
}

/// End of a JSON value starting at `start` (string, number, literal, or a
/// nested object or array).
fn value_end(bytes: &[u8], start: usize) -> Option<usize> {
    match bytes.get(start)? {
        b'"' => string_end(bytes, start + 1).map(|end| end + 1),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut index = start;
            while index < bytes.len() {
                match bytes[index] {
                    b'"' => index = string_end(bytes, index + 1)?,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(index + 1);
                        }
                    }
                    _ => {}
                }
                index += 1;
            }
            None
        }
        _ => {
            let mut index = start;
            while index < bytes.len()
                && !matches!(
                    bytes[index],
                    b',' | b'}' | b']' | b'\n' | b' ' | b'\t' | b'\r'
                )
            {
                index += 1;
            }
            Some(index)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn default_file_parses_to_defaults() {
        assert_eq!(parse(DEFAULT_FILE), Ok(Settings::default()));
    }

    #[test]
    fn nothing_is_reviewed_upstream_by_default() {
        assert_eq!(parse("{}").unwrap().upstream_reviewed, "");
    }

    #[test]
    fn invalid_values_fall_back_one_by_one() {
        let settings =
            parse(r#"{ "theme": 7, "agent_font_size": 16, "buffer_font_size": "big" }"#).unwrap();
        assert_eq!(settings.theme, THEME_SYSTEM);
        assert_eq!(settings.agent_font_size, 16.);
        assert_eq!(settings.buffer_font_size, 12.);
        assert!(parse("{ broken").is_err());
    }

    #[test]
    fn chat_width_is_pixels_inside_the_room() {
        let width = |text: &str| parse(text).unwrap().chat_width;
        assert_eq!(width("{}"), DEFAULT_CHAT_WIDTH);
        assert_eq!(width(r#"{ "chat_width": 900 }"#), 900.);
        assert_eq!(width(r#"{ "chat_width": 10 }"#), 320.);
        assert_eq!(width(r#"{ "chat_width": "wide" }"#), DEFAULT_CHAT_WIDTH);
        // Half the room at the least, never more than the room itself.
        assert_eq!(chat_width_px(900., 1200.), 900.);
        assert_eq!(chat_width_px(300., 1200.), 600.);
        assert_eq!(chat_width_px(1600., 1200.), 1200.);
        assert_eq!(chat_width_share(600., 1200.), 0.5);
        assert_eq!(chat_width_share(1200., 1200.), 1.);
    }

    #[test]
    fn the_slider_snaps_to_presets_and_the_field_takes_any_share() {
        assert_eq!(snap_chat_share(0.6), 0.5);
        assert_eq!(snap_chat_share(0.7), 0.75);
        assert_eq!(snap_chat_share(0.95), 1.);
        assert_eq!(parse_chat_share("75%"), Some(0.75));
        assert_eq!(parse_chat_share("75"), Some(0.75));
        assert_eq!(parse_chat_share("0.75"), Some(0.75));
        assert_eq!(parse_chat_share("10"), Some(MIN_CHAT_WIDTH_SHARE));
        assert_eq!(parse_chat_share("wide"), None);
        assert_eq!(chat_width_label(0.75), "75%");
    }

    #[test]
    fn ui_scale_multiplies_the_text_sizes() {
        let parse_scale = |text: &str| parse(text).unwrap().ui_scale;
        assert_eq!(parse_scale("{}"), DEFAULT_UI_SCALE);
        assert_eq!(parse_scale(r#"{ "ui_scale": 1.5 }"#), 1.5);
        // Out of range and not a number: the ends are kept, then the default.
        assert_eq!(parse_scale(r#"{ "ui_scale": 9 }"#), 1.5);
        assert_eq!(parse_scale(r#"{ "ui_scale": 0.1 }"#), 0.8);
        assert_eq!(parse_scale(r#"{ "ui_scale": "big" }"#), DEFAULT_UI_SCALE);
        let settings =
            parse(r#"{ "agent_font_size": 14, "buffer_font_size": 12, "ui_scale": 1.5 }"#).unwrap();
        assert_eq!(settings.agent_text_size(), 21.);
        assert_eq!(settings.buffer_text_size(), 18.);
    }

    #[test]
    fn notifications_follow_the_setting_and_the_focused_window() {
        let parse_mode = |text: &str| parse(text).unwrap().notifications;
        assert_eq!(parse_mode("{}"), "always");
        assert_eq!(parse_mode(r#"{ "notifications": "off" }"#), "off");
        // A typo is not a choice.
        assert_eq!(parse_mode(r#"{ "notifications": "silent" }"#), "always");
        let should = |mode: &str, active: bool| {
            parse(&format!(r#"{{ "notifications": "{mode}" }}"#))
                .unwrap()
                .should_notify(active)
        };
        assert!(!should("off", false) && !should("off", true));
        assert!(!should("background", true) && should("background", false));
        assert!(should("always", true) && should("always", false));
    }

    #[test]
    fn agent_settings_round_trip() {
        let written = set_top_level_value(DEFAULT_FILE, "permission_mode", &json!("plan"));
        assert!(written.contains("// When pi asks before a tool runs"));
        assert_eq!(parse(&written).unwrap().permission_mode, "plan");
        let written = set_top_level_value(&written, "autopilot", &json!(true));
        assert!(parse(&written).unwrap().autopilot);
        let written = set_top_level_value(&written, "pi_experience", &json!("agentic"));
        assert_eq!(parse(&written).unwrap().pi_experience, "agentic");
        let written = set_top_level_value(&written, "auto_model", &json!("anthropic/claude"));
        assert_eq!(parse(&written).unwrap().auto_model, "anthropic/claude");
        let written = set_top_level_value(&written, "verbosity", &json!("essentials"));
        assert_eq!(parse(&written).unwrap().verbosity, "essentials");
        // An unknown level falls back to the balanced one.
        let written = set_top_level_value(&written, "verbosity", &json!("verbose"));
        assert_eq!(parse(&written).unwrap().verbosity, "balanced");
    }

    #[test]
    fn unknown_agent_settings_fall_back_one_by_one() {
        let settings = parse(
            r#"{ "pi_experience": "expert", "permission_mode": "yolo", "auto_model": "  " }"#,
        )
        .unwrap();
        assert_eq!(settings.pi_experience, "classic");
        assert_eq!(settings.permission_mode, "full");
        assert_eq!(settings.auto_model, "");
    }

    #[test]
    fn acp_profiles_have_defaults_and_round_trip() {
        let defaults = parse("{}").unwrap();
        assert_eq!(defaults.agent_kind, AGENT_PI);
        assert_eq!(defaults.acp_profiles, vec![AcpProfile::goose()]);
        assert_eq!(defaults.acp_active, "goose");
        assert_eq!(defaults.acp_cwd, "workspace");

        let profiles = json!([
            {"name": "goose", "command": "goose", "args": "acp --verbose", "env": "KEY=VALUE\nOTHER=1"},
            {"name": "rpi", "command": "rpi", "args": "--acp", "env": ""}
        ]);
        let mut written = set_top_level_value(DEFAULT_FILE, "agent_kind", &json!(AGENT_ACP));
        written = set_top_level_value(&written, "acp_profiles", &profiles);
        written = set_top_level_value(&written, "acp_active", &json!("rpi"));
        // The comments around the keys stay, and the values come back.
        assert!(written.contains("Agent Client Protocol"));
        let settings = parse(&written).unwrap();
        assert_eq!(settings.agent_kind, AGENT_ACP);
        assert_eq!(settings.acp_profiles.len(), 2);
        assert_eq!(settings.acp_profiles[0].args, "acp --verbose");
        assert_eq!(settings.acp_profiles[0].env, "KEY=VALUE\nOTHER=1");
        assert_eq!(settings.acp_active, "rpi");

        // A file from before profiles existed becomes one profile.
        let legacy = parse(
            r#"{ "acp_name": "mine", "acp_command": "my-agent", "acp_args": "acp", "acp_env": "A=1" }"#,
        )
        .unwrap();
        assert_eq!(
            legacy.acp_profiles,
            vec![AcpProfile {
                name: "mine".into(),
                command: "my-agent".into(),
                args: "acp".into(),
                env: "A=1".into(),
            }]
        );
        assert_eq!(legacy.acp_active, "mine");

        // An unknown active label falls back to the first profile; an empty
        // list stays empty.
        let fallback =
            parse(r#"{ "acp_profiles": [{"name": "a", "command": "a"}], "acp_active": "gone" }"#)
                .unwrap();
        assert_eq!(fallback.acp_active, "a");
        let empty = parse(r#"{ "acp_profiles": [] }"#).unwrap();
        assert!(empty.acp_profiles.is_empty());
        assert_eq!(empty.acp_active, "");

        // A typo is not a choice, and an empty command is kept for validation.
        let settings = parse(
            r#"{ "agent_kind": "claude", "acp_profiles": [{"name": "x", "command": "  "}] }"#,
        )
        .unwrap();
        assert_eq!(settings.agent_kind, AGENT_PI);
        assert_eq!(settings.acp_profiles[0].command, "");
    }

    #[test]
    fn the_rpi_preset_prefills_its_config_folder() {
        let profile = AcpProfile::rpi();
        assert_eq!(profile.name, "rpi");
        assert_eq!(profile.command, "rpi");
        assert_eq!(profile.args, "--acp");
        if std::env::var_os("HOME").is_some() {
            assert!(profile.env.starts_with("PI_CODING_AGENT_DIR=/"));
            assert!(profile.env.ends_with("/.pi-rust/agent"));
        }
    }

    #[test]
    fn acp_args_split_on_whitespace_without_shell_quoting() {
        assert_eq!(split_args("acp"), ["acp"]);
        assert_eq!(
            split_args("  acp   --verbose\t--port 3000 "),
            ["acp", "--verbose", "--port", "3000"]
        );
        // No shell: quotes and backslashes are just characters.
        assert_eq!(
            split_args(r##"one "two three" 'x'"##),
            ["one", "\"two", "three\"", "'x'"]
        );
        // A backslash is not an escape either: the shell never sees it.
        assert_eq!(split_args(r"one\ two"), ["one\\", "two"]);
        assert!(split_args("   ").is_empty());
    }

    #[test]
    fn acp_env_takes_key_value_lines_and_names_a_bad_one() {
        assert_eq!(parse_env("").unwrap(), Vec::new());
        assert_eq!(
            parse_env("A=1\n\nB= two words \n").unwrap(),
            [
                ("A".to_string(), "1".to_string()),
                ("B".to_string(), "two words".to_string()),
            ]
        );
        // Only the first `=` separates: a token may contain more, and an
        // empty value is a value.
        assert_eq!(
            parse_env("TOKEN=a=b\nEMPTY=\n").unwrap(),
            [
                ("TOKEN".to_string(), "a=b".to_string()),
                ("EMPTY".to_string(), String::new()),
            ]
        );
        let error = parse_env("A=1\nBROKEN\nC=3").unwrap_err();
        assert!(error.contains("line 2"), "{error}");
        assert!(parse_env("A=1\n=2").unwrap_err().contains("line 2"));
        assert!(parse_env("A B=1").unwrap_err().contains("line 1"));
    }

    #[test]
    fn writing_an_agent_key_keeps_unknown_keys() {
        let text = "{\n  // keep me\n  \"future\": true,\n  \"agent_kind\": \"pi\"\n}\n";
        let updated = set_top_level_value(text, "agent_kind", &json!(AGENT_ACP));
        assert!(updated.contains("// keep me"));
        assert!(updated.contains("\"future\": true"));
        assert_eq!(parse(&updated).unwrap().agent_kind, AGENT_ACP);
    }

    #[test]
    fn setting_a_value_keeps_comments_and_other_keys() {
        let updated = set_top_level_value(DEFAULT_FILE, "theme", &json!("Ayu Light"));
        assert!(updated.contains(r#""theme": "Ayu Light""#));
        assert!(updated.contains("// \"system\" follows the system"));
        assert_eq!(parse(&updated).unwrap().theme, THEME_LIGHT);

        let sized = set_top_level_value(&updated, "agent_font_size", &json!(16));
        assert_eq!(parse(&sized).unwrap().agent_font_size, 16.);
        assert_eq!(sized.len(), updated.len());
    }

    #[test]
    fn missing_keys_are_added_and_nested_keys_ignored() {
        let text = "{\n  // note\n  \"nested\": { \"theme\": \"x\" }\n}\n";
        let updated = set_top_level_value(text, "theme", &json!("Ayu Dark"));
        let value: Value = serde_json::from_str(&strip_jsonc(&updated)).unwrap();
        assert_eq!(value["theme"], "Ayu Dark");
        assert_eq!(value["nested"]["theme"], "x");
        assert!(updated.contains("// note"));
    }
}
