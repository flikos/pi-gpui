//! The command palette (⌘K): one box over the app that finds actions, themes,
//! projects, sessions and this chat's permission modes, and falls back to
//! searching every session's messages when nothing else matches.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, Entity, Focusable, ScrollHandle, SharedString, Subscription, Task,
    Window, div, point, px,
};
use serde_json::json;

use super::{
    CloseChat, ClosePalette, HubView, NewChat, NewWorktreeChat, OpenPalette, OpenSettings,
    ReloadSessions, SearchSessions, SessionsState, TITLE_BAR_HEIGHT, ToggleDetails, ToggleLeftDock,
    ToggleRightDock, ToggleTerminal, sidebar_lists_acp,
};
use crate::chat::ChatView;
use crate::dock::PanelKind;
use crate::session_search::{self, Query};
use crate::sessions::SessionKey;
use crate::settings::{self, Settings};
use crate::text_input::TextInput;
use crate::ui::prelude::*;

pub(super) const PALETTE_CONTEXT: &str = "Palette";
const PALETTE_WIDTH: f32 = 600.;
/// Rows shown at once; the list scrolls past this.
const MAX_RESULTS: usize = 60;
/// Typing pauses this long before the message search starts.
const DEBOUNCE: Duration = Duration::from_millis(150);
/// Message hits listed below the rows that matched.
const MAX_MESSAGES: usize = 20;

pub(super) struct Palette {
    input: Entity<TextInput>,
    /// Row the arrows point at, an index into the rows.
    selected: usize,
    /// Keeps the selected row in view while the arrows move it.
    scroll: ScrollHandle,
    /// The text the message hits belong to; each text is searched once.
    searched: String,
    messages: Vec<MessageHit>,
    /// A message search is in flight.
    searching: bool,
    /// Set to stop the running search when the text changes.
    cancel: Arc<AtomicBool>,
    /// The newest search: replacing it drops an older one.
    task: Task<()>,
    _subscription: Subscription,
}

/// One message the fallback search found.
#[derive(Clone)]
struct MessageHit {
    workspace: PathBuf,
    file: PathBuf,
    title: SharedString,
    line: String,
    excerpt: SharedString,
}

/// One row of the list.
#[derive(Clone)]
struct Item {
    section: &'static str,
    icon: IconName,
    label: SharedString,
    detail: SharedString,
    keys: Option<&'static str>,
    target: Target,
}

#[derive(Clone)]
enum Target {
    NewChat,
    NewWorktreeChat,
    ToggleTerminal,
    ToggleLeftDock,
    ToggleRightDock,
    ShowFiles,
    ShowChanges,
    ShowOverview,
    ReloadSessions,
    Settings,
    SessionSearch,
    ToggleDetails,
    CloseChat,
    Theme(String),
    Project(PathBuf),
    Session { workspace: PathBuf, key: SessionKey },
    Permission(&'static str),
    Message(MessageHit),
}

/// Case-insensitive: every word of the query appears in the row's text.
fn matches(query: &str, haystack: &str) -> bool {
    let haystack = haystack.to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| haystack.contains(word))
}

/// The rows the query matches, those whose own name matches first: typing
/// "changes" means the panel, not a row that mentions changes on the way.
fn matching_rows(items: Vec<Item>, query: &str) -> Vec<Item> {
    if query.is_empty() {
        return items;
    }
    let mut rows: Vec<Item> = items
        .into_iter()
        .filter(|item| {
            matches(
                query,
                &format!("{} {} {}", item.label, item.detail, item.section),
            )
        })
        .collect();
    rows.sort_by_key(|item| !matches(query, &item.label));
    rows
}

impl HubView {
    /// ⌘K opens the palette, and closes it again while it is open.
    pub(super) fn toggle_palette(
        &mut self,
        _: &OpenPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette.is_some() {
            self.close_palette(&ClosePalette, window, cx);
            return;
        }
        let input =
            cx.new(|cx| TextInput::single_line("Search actions, themes, projects, sessions…", cx));
        let subscription = cx.observe(&input, |this, _, cx| {
            if let Some(palette) = &mut this.palette {
                palette.selected = 0;
                palette.scroll.set_offset(point(px(0.), px(0.)));
            }
            this.search_palette_messages(cx);
            cx.notify();
        });
        let focus = input.read(cx).focus_handle(cx);
        self.palette = Some(Palette {
            input,
            selected: 0,
            scroll: ScrollHandle::new(),
            searched: String::new(),
            messages: Vec::new(),
            searching: false,
            cancel: Arc::new(AtomicBool::new(false)),
            task: Task::ready(()),
            _subscription: subscription,
        });
        // Sessions pi knows: the palette lists the projects the sidebar has
        // not read yet too.
        for path in self
            .workspaces
            .iter()
            .filter(|entry| entry.sessions_state == SessionsState::NotLoaded)
            .map(|entry| entry.path.clone())
            .collect::<Vec<_>>()
        {
            self.load_sessions(&path, cx);
        }
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn close_palette(
        &mut self,
        _: &ClosePalette,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_palette(cx);
    }

    /// Closes the palette and hands the keyboard back to the chat.
    fn leave_palette(&mut self, cx: &mut Context<Self>) {
        if self.dismiss_palette() {
            // You were typing: the composer is where you continue.
            self.focus_active_chat = true;
            cx.notify();
        }
    }

    /// Takes the palette away and stops its search; focus stays where it is.
    fn dismiss_palette(&mut self) -> bool {
        let Some(palette) = self.palette.take() else {
            return false;
        };
        palette.cancel.store(true, Ordering::Relaxed);
        true
    }

    /// Moves the highlighted row, wrapping, and keeps it in view.
    fn move_palette_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rows = self.palette_rows(cx);
        if rows.is_empty() {
            return;
        }
        let sections: Vec<&'static str> = rows.iter().map(|item| item.section).collect();
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        let count = sections.len() as isize;
        palette.selected = (palette.selected as isize + delta).rem_euclid(count) as usize;
        palette
            .scroll
            .scroll_to_item(child_index(&sections, palette.selected));
        cx.notify();
    }

    /// Enter: the highlighted row, or the first one the filter lets through.
    fn run_selected_palette_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.palette_rows(cx);
        let Some(palette) = &self.palette else {
            return;
        };
        let index = palette.selected.min(rows.len().saturating_sub(1));
        let Some(item) = rows.into_iter().nth(index) else {
            return;
        };
        self.run_palette_item(item.target, window, cx);
    }

    fn run_palette_item(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dismiss_palette() {
            return;
        }
        // The row may move focus itself (a session, Settings, search); the hub
        // keeps the shortcuts alive until it does.
        window.focus(&self.focus_handle, cx);
        match target {
            Target::NewChat => self.new_chat(&NewChat, window, cx),
            Target::NewWorktreeChat => self.new_worktree_chat(&NewWorktreeChat, window, cx),
            Target::ToggleTerminal => self.toggle_terminal(&ToggleTerminal, window, cx),
            Target::ToggleLeftDock => self.toggle_left_dock(&ToggleLeftDock, window, cx),
            Target::ToggleRightDock => self.toggle_right_dock(&ToggleRightDock, window, cx),
            Target::ShowFiles => self.show_panel(PanelKind::Files, cx),
            Target::ShowChanges => self.show_panel(PanelKind::Diff, cx),
            Target::ShowOverview => self.show_panel(PanelKind::Overview, cx),
            Target::ReloadSessions => self.reload_sessions(&ReloadSessions, window, cx),
            Target::Settings => self.open_settings(&OpenSettings, window, cx),
            Target::SessionSearch => self.open_session_search(&SearchSessions, window, cx),
            Target::ToggleDetails => self.toggle_details(&ToggleDetails, window, cx),
            Target::CloseChat => self.close_active_chat(&CloseChat, window, cx),
            Target::Theme(name) => settings::set(cx, "theme", json!(name)),
            // Opening a project unfolds it in the sidebar, where its sessions are.
            Target::Project(path) => {
                if self.entry_mut(&path).is_some_and(|entry| !entry.expanded) {
                    self.toggle_workspace(&path, cx);
                }
            }
            Target::Session { workspace, key } => self.open_session(&workspace, key, cx),
            Target::Permission(mode) => {
                if let Some(chat) = &self.active_chat {
                    chat.update(cx, |chat, cx| chat.set_permission_mode(mode, cx));
                }
            }
            Target::Message(hit) => self.open_message_hit(hit, cx),
        }
        cx.notify();
    }

    /// Opens the session of a message, scrolled to its line. An open chat is
    /// shown as it is.
    fn open_message_hit(&mut self, hit: MessageHit, cx: &mut Context<Self>) {
        let open = self
            .open_chats()
            .into_iter()
            .find(|chat| chat.read(cx).session_file() == Some(hit.file.as_path()));
        if let Some(view) = open {
            let line = hit.line.clone();
            view.update(cx, |view, cx| view.reveal_line(line, cx));
            self.activate(view, cx);
            return;
        }
        self.pending_reveal = Some((hit.file.clone(), hit.line));
        self.open_session(&hit.workspace, SessionKey::Pi(hit.file), cx);
    }

    /// Every row: what the query matches above, then the messages the search
    /// found for it.
    fn palette_rows(&self, cx: &App) -> Vec<Item> {
        let Some(palette) = &self.palette else {
            return Vec::new();
        };
        let query = palette.input.read(cx).text().trim().to_string();
        let mut rows: Vec<Item> = self.palette_items(&query, cx);
        rows.extend(palette.messages.iter().cloned().map(|hit| Item {
            section: "Messages",
            icon: IconName::Message,
            label: hit.excerpt.clone(),
            detail: hit.title.clone(),
            keys: None,
            target: Target::Message(hit),
        }));
        rows
    }

    /// Actions, themes, this chat's permission modes, then the projects and
    /// sessions; messages are searched for separately, as a fallback.
    fn palette_items(&self, query: &str, cx: &App) -> Vec<Item> {
        let mut items = palette_actions(self.active_chat.is_some());
        items.extend(palette_themes(cx));
        items.extend(self.palette_permissions(cx));
        // Last, so a long list of sessions is what `MAX_RESULTS` cuts short.
        items.extend(self.palette_navigation(cx));
        items = matching_rows(items, query);
        items.truncate(MAX_RESULTS);
        items
    }

    /// The sidebar's projects, then the sessions the selected agent knows,
    /// newest first.
    fn palette_navigation(&self, cx: &App) -> Vec<Item> {
        let mut items: Vec<Item> = self
            .workspaces
            .iter()
            .map(|entry| Item {
                section: "Projects",
                icon: IconName::Folder,
                label: entry.name.clone(),
                detail: entry.path.display().to_string().into(),
                keys: None,
                target: Target::Project(entry.path.clone()),
            })
            .collect();
        let acp = sidebar_lists_acp(Settings::get(cx));
        let mut sessions: Vec<(PathBuf, SessionKey, String, std::time::SystemTime)> = self
            .workspaces
            .iter()
            .flat_map(|entry| {
                if acp {
                    entry
                        .acp_sessions
                        .iter()
                        .map(|session| {
                            (
                                entry.path.clone(),
                                session.key(),
                                session.display_title(),
                                session.updated_at.unwrap_or(std::time::UNIX_EPOCH),
                            )
                        })
                        .collect::<Vec<_>>()
                } else {
                    entry
                        .sessions
                        .iter()
                        .map(|session| {
                            (
                                entry.path.clone(),
                                SessionKey::pi(session.path.clone()),
                                session.title.clone(),
                                session.modified,
                            )
                        })
                        .collect()
                }
            })
            .collect();
        sessions.sort_by_key(|(.., modified)| std::cmp::Reverse(*modified));
        items.extend(sessions.into_iter().map(|(workspace, key, title, _)| Item {
            section: "Sessions",
            icon: IconName::Message,
            label: title.into(),
            detail: workspace.display().to_string().into(),
            keys: None,
            target: Target::Session { workspace, key },
        }));
        items
    }

    /// The permission modes of the open chat; another chat keeps its own.
    fn palette_permissions(&self, cx: &App) -> Vec<Item> {
        let Some(chat) = &self.active_chat else {
            return Vec::new();
        };
        if chat.read(cx).is_acp() {
            return Vec::new();
        }
        let current = chat.read(cx).permission_mode().to_string();
        ChatView::permission_modes(cx)
            .into_iter()
            .map(|(value, label)| Item {
                section: "Permissions",
                icon: IconName::Tool,
                label: label.into(),
                detail: if value == current {
                    "This chat's mode".into()
                } else {
                    "Change this chat's mode".into()
                },
                keys: None,
                target: Target::Permission(value),
            })
            .collect()
    }

    /// The message search runs only when nothing else matches the text: it
    /// reads every session file.
    fn search_palette_messages(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self
            .palette
            .as_ref()
            .map(|palette| palette.input.read(cx).text().trim().to_string())
        else {
            return;
        };
        let wanted = !text.is_empty() && self.palette_items(&text, cx).is_empty();
        let palette = self.palette.as_mut().expect("checked above");
        if palette.searched == text {
            return;
        }
        palette.searched = text.clone();
        palette.cancel.store(true, Ordering::Relaxed);
        palette.messages.clear();
        palette.task = Task::ready(());
        palette.searching = wanted;
        if !wanted {
            return;
        }
        let query = Query {
            text,
            case_sensitive: false,
            whole_word: false,
            regex: false,
        };
        let Ok(Some(regex)) = query.compile() else {
            palette.searching = false;
            return;
        };
        let workspaces: Vec<PathBuf> = self
            .workspaces
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        let cancel = Arc::new(AtomicBool::new(false));
        palette.cancel = cancel.clone();
        palette.task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let found = cx
                .background_spawn({
                    let cancel = cancel.clone();
                    async move { session_search::search(&workspaces, &regex, &cancel) }
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(palette) = &mut this.palette else {
                    return;
                };
                if !Arc::ptr_eq(&palette.cancel, &cancel) {
                    return;
                }
                palette.messages = found
                    .sessions
                    .into_iter()
                    .flat_map(|session| {
                        session.hits.into_iter().map(move |hit| MessageHit {
                            workspace: session.workspace.clone(),
                            file: session.path.clone(),
                            title: session.title.clone().into(),
                            line: hit.line,
                            excerpt: hit.excerpt.into(),
                        })
                    })
                    .take(MAX_MESSAGES)
                    .collect();
                palette.searching = false;
                cx.notify();
            })
            .ok();
        });
    }

    pub(super) fn render_palette(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let palette = self.palette.as_ref()?;
        let colors = cx.theme().colors.clone();
        let rows = self.palette_rows(cx);
        let selected = palette.selected.min(rows.len().saturating_sub(1));
        let scroll = palette.scroll.clone();
        let empty_message = match (rows.is_empty(), palette.searching) {
            (false, _) => None,
            (true, true) => Some("Searching messages…"),
            (true, false) => Some("Nothing matches"),
        };

        let mut list: Vec<AnyElement> = Vec::new();
        let mut last_section = "";
        for (index, item) in rows.into_iter().enumerate() {
            if item.section != last_section {
                last_section = item.section;
                list.push(
                    div()
                        .px(px(10.))
                        .pt(px(if index == 0 { 4. } else { 10. }))
                        .pb(px(4.))
                        .child(
                            Label::new(item.section)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .into_any_element(),
                );
            }
            let highlighted = index == selected;
            let target = item.target.clone();
            list.push(
                h_flex()
                    .id(("palette-row", index))
                    .h(px(30.))
                    .px(px(10.))
                    .gap(px(8.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(highlighted, |this| {
                        this.bg(colors.ghost_element_selected)
                            .border_l_2()
                            .border_color(colors.text_accent)
                    })
                    .when(!highlighted, |this| {
                        this.hover(|style| style.bg(colors.element_hover))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_palette_item(target.clone(), window, cx)
                    }))
                    .child(
                        Icon::new(item.icon)
                            .size(IconSize::XSmall)
                            .color(if highlighted {
                                Color::Default
                            } else {
                                Color::Muted
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(300.))
                            .child(Label::new(item.label).size(LabelSize::Small).truncate()),
                    )
                    .child(
                        div().flex_1().min_w(px(0.)).child(
                            Label::new(item.detail)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                    )
                    .children(item.keys.map(KeyHint::new))
                    .into_any_element(),
            );
        }
        if let Some(message) = empty_message {
            list.push(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .child(
                        Label::new(message)
                            .size(LabelSize::Small)
                            .color(Color::Placeholder),
                    )
                    .into_any_element(),
            );
        }

        let viewport = window.viewport_size();
        let width = px(PALETTE_WIDTH).min(viewport.width - px(32.));
        Some(
            div()
                .absolute()
                .top(px(TITLE_BAR_HEIGHT + 8.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    v_flex()
                        .id("palette")
                        .key_context(PALETTE_CONTEXT)
                        .w(width)
                        .max_h(viewport.height * 0.7)
                        .rounded(px(12.))
                        .border_1()
                        .border_color(colors.border)
                        .bg(crate::ui::overlay_background(&colors))
                        .shadow_lg()
                        .occlude()
                        .on_action(cx.listener(Self::close_palette))
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| this.leave_palette(cx)))
                        .on_action(cx.listener(|this, _: &crate::chat::Submit, window, cx| {
                            this.run_selected_palette_row(window, cx)
                        }))
                        // The one-line field leaves the arrows to its parent, but a
                        // capture listener alone did not reach the palette: take
                        // the key on the way down from the field.
                        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                            let delta = match event.keystroke.key.as_str() {
                                "up" => -1,
                                "down" => 1,
                                _ => return,
                            };
                            this.move_palette_selection(delta, cx);
                            cx.stop_propagation();
                        }))
                        .child(
                            h_flex()
                                .h(px(46.))
                                .px(px(12.))
                                .gap(px(8.))
                                .border_b_1()
                                .border_color(colors.border_variant)
                                .child(
                                    Icon::new(IconName::Search)
                                        .size(IconSize::Small)
                                        .color(Color::Muted),
                                )
                                .child(div().flex_1().min_w(px(0.)).child(palette.input.clone()))
                                .child(KeyHint::new("Esc")),
                        )
                        .child(
                            div()
                                .id("palette-list")
                                .flex_1()
                                .min_h(px(0.))
                                .overflow_y_scroll()
                                .track_scroll(&scroll)
                                .p(px(6.))
                                .children(list),
                        )
                        .child(
                            div()
                                .px(px(12.))
                                .py(px(6.))
                                .border_t_1()
                                .border_color(colors.border_variant)
                                .child(
                                    Label::new(crate::keys::in_text(
                                        "↑↓ move · ↵ run · Esc or ⌘K closes",
                                    ))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Placeholder),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// The actions, with the shortcuts they are bound to.
fn palette_actions(has_chat: bool) -> Vec<Item> {
    let action = |icon, label: &str, detail: &str, keys, target| Item {
        section: "Actions",
        icon,
        label: label.to_string().into(),
        detail: detail.to_string().into(),
        keys,
        target,
    };
    let mut items = vec![
        action(
            IconName::Plus,
            "New chat",
            "Start a session in this project",
            Some("⌘N"),
            Target::NewChat,
        ),
        action(
            IconName::Fork,
            "New chat in a worktree",
            "A branch of its own, so its changes stay apart",
            Some("⌘⇧N"),
            Target::NewWorktreeChat,
        ),
        action(
            IconName::Terminal,
            "Toggle terminal",
            "The terminal below the chat",
            Some("⌘J"),
            Target::ToggleTerminal,
        ),
        action(
            IconName::PanelLeft,
            "Toggle left panel",
            "Projects and sessions",
            Some("⌘B"),
            Target::ToggleLeftDock,
        ),
        action(
            IconName::PanelRight,
            "Toggle right panel",
            "The right-hand panel",
            Some("⌘R"),
            Target::ToggleRightDock,
        ),
        action(
            IconName::Folder,
            "Show files",
            "The project's files",
            None,
            Target::ShowFiles,
        ),
        action(
            IconName::Diff,
            "Show changes",
            "What changed since the last message",
            None,
            Target::ShowChanges,
        ),
        action(
            IconName::Info,
            "Show overview",
            "Changes and the project's scripts",
            None,
            Target::ShowOverview,
        ),
        action(
            IconName::Refresh,
            "Reload sessions",
            "Restart their pi processes",
            Some("⌘⇧R"),
            Target::ReloadSessions,
        ),
        action(
            IconName::Tool,
            "Settings",
            "Theme, fonts, permissions, plugins",
            Some("⌘,"),
            Target::Settings,
        ),
        action(
            IconName::Search,
            "Search sessions",
            "Every message, full text",
            Some("⌘⇧F"),
            Target::SessionSearch,
        ),
        action(
            IconName::Eye,
            "Expand or collapse step details",
            "Thinking and tool output",
            Some("⌘⇧E"),
            Target::ToggleDetails,
        ),
    ];
    if has_chat {
        items.push(action(
            IconName::Close,
            "Close chat",
            "Close the chat that is open",
            Some("⌘W"),
            Target::CloseChat,
        ));
    }
    items
}

/// Every theme Settings offers: the three Ayu choices and the theme files.
fn palette_themes(cx: &App) -> Vec<Item> {
    let current = Settings::get(cx).theme.clone();
    let mut names: Vec<(String, SharedString)> = vec![
        (settings::THEME_SYSTEM.into(), "Device default".into()),
        (settings::THEME_LIGHT.into(), settings::THEME_LIGHT.into()),
        (settings::THEME_DARK.into(), settings::THEME_DARK.into()),
    ];
    let mut seen: Vec<String> = names
        .iter()
        .map(|(value, _)| value.to_lowercase())
        .collect();
    for theme in &cx.global::<settings::UserThemes>().themes {
        if seen.contains(&theme.name.to_lowercase()) {
            continue;
        }
        seen.push(theme.name.to_lowercase());
        names.push((theme.name.to_string(), theme.name.clone()));
    }
    names
        .into_iter()
        .map(|(value, label)| Item {
            section: "Themes",
            icon: IconName::Sparkle,
            label,
            detail: if current.eq_ignore_ascii_case(&value) {
                "Current theme".into()
            } else {
                "Theme".into()
            },
            keys: None,
            target: Target::Theme(value),
        })
        .collect()
}

/// Where row `index` sits among the scroll area's children: rows plus a
/// heading before each new section.
fn child_index(sections: &[&str], index: usize) -> usize {
    let mut headings = 0;
    let mut last = "";
    for section in sections.iter().take(index + 1) {
        if *section != last {
            headings += 1;
            last = section;
        }
    }
    index + headings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtering_ignores_case_and_the_order_of_the_words() {
        assert!(matches("new chat", "New chat start a session"));
        assert!(matches("CHAT new", "New chat start a session"));
        assert!(matches("themes ayu", "Ayu Dark Themes"));
        assert!(!matches("ayu light", "Ayu Dark Themes"));
        assert!(!matches("terminal", "New chat start a session"));
    }

    fn row(label: &'static str, detail: &'static str) -> Item {
        Item {
            section: "Actions",
            icon: IconName::Plus,
            label: label.into(),
            detail: detail.into(),
            keys: None,
            target: Target::NewChat,
        }
    }

    #[test]
    fn a_row_named_after_the_query_comes_first() {
        let rows = vec![
            row("New chat in a worktree", "so its changes stay apart"),
            row("Show changes", "since the last message"),
            row("Settings", "theme, fonts"),
        ];
        let labels: Vec<SharedString> = matching_rows(rows, "changes")
            .into_iter()
            .map(|item| item.label)
            .collect();
        assert_eq!(labels, ["Show changes", "New chat in a worktree"]);
    }

    #[test]
    fn headings_shift_the_scrolled_to_row() {
        let sections = ["Actions", "Actions", "Themes", "Themes"];
        assert_eq!(child_index(&sections, 0), 1);
        assert_eq!(child_index(&sections, 1), 2);
        assert_eq!(child_index(&sections, 2), 4);
        assert_eq!(child_index(&sections, 3), 5);
    }
}
