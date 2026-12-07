//! The terminal drawer below the chat (⌘J), like T3 Code's: one tab per shell,
//! kept per project while the app runs, so switching between chats of the same
//! project keeps the same terminals.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, Context, Entity, EntityId, Focusable, MouseButton, Subscription, Window, div, px,
};

use super::{
    AddTerminalSelection, HubView, NewTerminal, TERMINAL_HEADER_HEIGHT, TERMINAL_MAX_SHARE,
    TERMINAL_MIN_HEIGHT, ToggleTerminal,
};
use crate::plugins::PluginEvent;
use crate::terminal::{TerminalEvent, TerminalView};
use crate::ui::prelude::*;

/// The shells open in one project, and the one on screen.
#[derive(Default)]
pub(super) struct TerminalTabs {
    tabs: Vec<(Entity<TerminalView>, Subscription)>,
    active: usize,
}

impl TerminalTabs {
    pub(super) fn active(&self) -> Option<&Entity<TerminalView>> {
        self.tabs.get(self.active).map(|(view, _)| view)
    }
}

impl HubView {
    pub(super) fn terminal_workspace(&self, cx: &Context<Self>) -> Option<PathBuf> {
        Some(
            self.active_chat
                .as_ref()?
                .read(cx)
                .workspace()
                .to_path_buf(),
        )
    }

    pub(super) fn active_terminal(&self, cx: &Context<Self>) -> Option<Entity<TerminalView>> {
        let tabs = self.terminals.get(&self.terminal_workspace(cx)?)?;
        tabs.active().cloned()
    }

    pub(super) fn toggle_terminal(
        &mut self,
        _: &ToggleTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.terminal_open {
            self.terminal_open = false;
            self.focus_active_chat = true;
            cx.notify();
        } else {
            self.open_terminal_drawer(window, cx);
        }
    }

    /// Shows the drawer with the project's terminal, starting one if needed.
    pub(super) fn open_terminal_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.terminal_workspace(cx) else {
            return;
        };
        self.terminal_open = true;
        match self.active_terminal(cx) {
            Some(terminal) => {
                window.focus(&terminal.focus_handle(cx), cx);
                self.focus_active_chat = false;
            }
            None => self.add_terminal(&workspace, window, cx),
        }
        cx.notify();
    }

    pub(super) fn new_terminal(
        &mut self,
        _: &NewTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.terminal_workspace(cx) else {
            return;
        };
        self.terminal_open = true;
        self.add_terminal(&workspace, window, cx);
    }

    pub(super) fn add_terminal(
        &mut self,
        workspace: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match TerminalView::new(workspace, cx) {
            Ok(view) => {
                let path = workspace.to_path_buf();
                let subscription = cx.subscribe_in(
                    &view,
                    window,
                    move |this, view, event: &TerminalEvent, window, cx| {
                        match event {
                            TerminalEvent::Exited => {
                                this.close_terminal(&path, view.entity_id(), window, cx);
                            }
                            // The header shows "Add to chat" only with a selection.
                            TerminalEvent::SelectionChanged => cx.notify(),
                        }
                    },
                );
                let tabs = self.terminals.entry(workspace.to_path_buf()).or_default();
                tabs.tabs.push((view.clone(), subscription));
                tabs.active = tabs.tabs.len() - 1;
                window.focus(&view.focus_handle(cx), cx);
                self.focus_active_chat = false;
            }
            Err(error) => {
                self.terminal_open = false;
                self.notice = Some((
                    format!("Could not start a terminal: {error}"),
                    Color::Warning,
                ));
            }
        }
        cx.notify();
    }

    /// A shell ended or its chip was closed: show the next tab, or go back to
    /// the chat when none is left.
    fn close_terminal(
        &mut self,
        workspace: &Path,
        id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tabs) = self.terminals.get_mut(workspace) else {
            return;
        };
        tabs.tabs.retain(|(view, _)| view.entity_id() != id);
        tabs.active = tabs.active.min(tabs.tabs.len().saturating_sub(1));
        let empty = tabs.tabs.is_empty();
        let next = tabs.active().cloned();
        if empty {
            self.terminals.remove(workspace);
        }
        if self.terminal_open && self.terminal_workspace(cx).as_deref() == Some(workspace) {
            match next {
                Some(terminal) => window.focus(&terminal.focus_handle(cx), cx),
                None => {
                    self.terminal_open = false;
                    self.focus_active_chat = true;
                }
            }
        }
        cx.notify();
    }

    /// "Add to chat": the terminal selection goes into the composer as a code
    /// block.
    pub(super) fn add_terminal_selection(
        &mut self,
        _: &AddTerminalSelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(text) = self
            .active_terminal(cx)
            .and_then(|terminal| terminal.read(cx).selection_text())
        else {
            return;
        };
        let Some(chat) = self.active_chat.clone() else {
            return;
        };
        let after_text = !chat.read(cx).composer_text(cx).trim().is_empty();
        let edit = PluginEvent::ComposerInsert {
            text: fenced(&text, after_text),
            replace_last: false,
            space_before: false,
        };
        chat.update(cx, |chat, cx| chat.apply_plugin_edit(&edit, cx));
        self.focus_active_chat = true;
        cx.notify();
    }

    pub(super) fn render_terminal_drawer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.terminal_open {
            return None;
        }
        let workspace = self.terminal_workspace(cx)?;
        let Some(tabs) = self.terminals.get(&workspace) else {
            // Switched to a chat of another project: give it a terminal too.
            cx.defer_in(window, |this, window, cx| {
                if this.terminal_open {
                    this.open_terminal_drawer(window, cx);
                }
            });
            return None;
        };
        let colors = cx.theme().colors.clone();
        let active = tabs.active().cloned()?;
        let has_selection = active.read(cx).selection_text().is_some();
        let several = tabs.tabs.len() > 1;
        // shortcut: chips don't scroll, so a project with a dozen shells clips
        // them; upgrade when someone keeps that many open.
        let chips =
            tabs.tabs.iter().enumerate().map(|(index, (view, _))| {
                let is_active = index == tabs.active;
                let id = view.entity_id();
                let name = view.read(cx).name.clone();
                let label = if several {
                    format!("{name} {}", index + 1)
                } else {
                    name.to_string()
                };
                let close_workspace = workspace.clone();
                h_flex()
                    .id(("terminal-tab", index))
                    .flex_none()
                    .max_w(px(200.))
                    .h(px(24.))
                    .pl(px(8.))
                    .pr(px(2.))
                    .gap(px(6.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(is_active, |this| this.bg(colors.ghost_element_selected))
                    .when(!is_active, |this| {
                        this.hover(|style| style.bg(colors.ghost_element_hover))
                    })
                    .on_click(cx.listener({
                        let view = view.clone();
                        let workspace = workspace.clone();
                        move |this, _, window, cx| {
                            if let Some(tabs) = this.terminals.get_mut(&workspace) {
                                tabs.active = index;
                            }
                            window.focus(&view.focus_handle(cx), cx);
                            cx.notify();
                        }
                    }))
                    .child(Label::new(label).size(LabelSize::Small).truncate().color(
                        if is_active {
                            Color::Default
                        } else {
                            Color::Muted
                        },
                    ))
                    .child(
                        IconButton::new(("terminal-close", index), IconName::Close)
                            .size(ButtonSize::Compact)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Close terminal"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_terminal(&close_workspace, id, window, cx);
                            })),
                    )
                    .into_any_element()
            });
        let header = h_flex()
            .flex_none()
            .h(px(TERMINAL_HEADER_HEIGHT))
            .px(px(8.))
            .gap(px(4.))
            .children(chips.collect::<Vec<_>>())
            .child(
                IconButton::new("terminal-new", IconName::Plus)
                    .size(ButtonSize::Compact)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::with_optional_keys(
                        "New terminal",
                        Some("⌃⇧`".into()),
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.new_terminal(&NewTerminal, window, cx)
                    })),
            )
            .child(div().flex_1())
            .when(has_selection, |this| {
                this.child(
                    Button::new("terminal-add-to-chat", "Add to chat")
                        .icon(IconName::Plus)
                        .style(ButtonStyle::Subtle)
                        .size(ButtonSize::Compact)
                        .tooltip(Tooltip::with_optional_keys(
                            "Add the selection to the message as a code block",
                            Some(crate::keys::label("cmd-shift-a").into()),
                        ))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_terminal_selection(&AddTerminalSelection, window, cx)
                        })),
                )
            })
            .child(
                IconButton::new("terminal-hide", IconName::ChevronDown)
                    .size(ButtonSize::Compact)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::with_optional_keys(
                        "Hide terminal",
                        Some(crate::keys::label("cmd-j").into()),
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_terminal(&ToggleTerminal, window, cx)
                    })),
            );
        // Leave the chat some room however tall the drawer was dragged.
        let max_height = (f32::from(window.viewport_size().height) * TERMINAL_MAX_SHARE)
            .max(TERMINAL_MIN_HEIGHT);
        let height = self
            .terminal_height
            .max(TERMINAL_MIN_HEIGHT)
            .min(max_height);
        Some(
            v_flex()
                .id("terminal-drawer")
                .relative()
                .flex_none()
                .h(px(height))
                .border_t_1()
                .border_color(colors.border_variant)
                .bg(colors.editor_background)
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .pl(px(12.))
                        .pr(px(4.))
                        .pb(px(6.))
                        .child(active),
                )
                .child(
                    div()
                        .id("terminal-resize")
                        .absolute()
                        .top(px(-3.))
                        .left_0()
                        .right_0()
                        .h(px(6.))
                        .cursor(gpui::CursorStyle::ResizeUpDown)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.resizing_terminal = true;
                                cx.stop_propagation();
                            }),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// A terminal excerpt as a fenced block, on its own lines; a longer fence when
/// the text itself holds one.
fn fenced(text: &str, after_text: bool) -> String {
    let text = text.trim_end();
    let fence = if text.contains("```") { "````" } else { "```" };
    let before = if after_text { "\n" } else { "" };
    format!("{before}{fence}\n{text}\n{fence}\n")
}

#[cfg(test)]
mod tests {
    use super::fenced;

    #[test]
    fn selections_become_code_blocks() {
        assert_eq!(fenced("git status\n\n", false), "```\ngit status\n```\n");
        assert_eq!(fenced("ls", true), "\n```\nls\n```\n");
        assert_eq!(fenced("a ``` b", false), "````\na ``` b\n````\n");
    }
}
