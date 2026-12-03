//! The terminal drawer below the chat (⌘J), like T3 Code's: one shell per
//! project, kept while the app runs, so switching between chats of the same
//! project keeps the terminal.

use std::path::{Path, PathBuf};

use gpui::{AnyElement, Context, Focusable, MouseButton, Window, div, px};

use super::{
    HubView, TERMINAL_HEADER_HEIGHT, TERMINAL_MAX_SHARE, TERMINAL_MIN_HEIGHT, ToggleTerminal,
};
use crate::terminal::{TerminalEvent, TerminalView};
use crate::ui::prelude::*;

impl HubView {
    fn terminal_workspace(&self, cx: &Context<Self>) -> Option<PathBuf> {
        Some(self.active_chat.as_ref()?.read(cx).workspace().to_path_buf())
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
        match self.terminals.get(&workspace) {
            Some(terminal) => {
                window.focus(&terminal.focus_handle(cx));
                self.focus_active_chat = false;
            }
            None => self.add_terminal(&workspace, window, cx),
        }
        cx.notify();
    }

    fn add_terminal(&mut self, workspace: &Path, window: &mut Window, cx: &mut Context<Self>) {
        match TerminalView::new(workspace, cx) {
            Ok(view) => {
                let path = workspace.to_path_buf();
                cx.subscribe_in(&view, window, move |this, _, event: &TerminalEvent, _window, cx| {
                    if matches!(event, TerminalEvent::Exited) {
                        this.close_terminal(&path, cx);
                    }
                })
                .detach();
                self.terminals.insert(workspace.to_path_buf(), view.clone());
                window.focus(&view.focus_handle(cx));
                self.focus_active_chat = false;
            }
            Err(error) => {
                self.terminal_open = false;
                self.notice = Some((format!("Could not start a terminal: {error}"), Color::Warning));
            }
        }
        cx.notify();
    }

    /// The shell ended: go back to the chat.
    fn close_terminal(&mut self, workspace: &Path, cx: &mut Context<Self>) {
        self.terminals.remove(workspace);
        if self.terminal_open && self.terminal_workspace(cx).as_deref() == Some(workspace) {
            self.terminal_open = false;
            self.focus_active_chat = true;
        }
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
        let Some(terminal) = self.terminals.get(&workspace).cloned() else {
            // Switched to a chat of another project: give it a terminal too.
            cx.defer_in(window, |this, window, cx| {
                if this.terminal_open {
                    this.open_terminal_drawer(window, cx);
                }
            });
            return None;
        };
        let colors = cx.theme().colors.clone();
        let name = terminal.read(cx).name.clone();
        // Leave the chat some room however tall the drawer was dragged.
        let max_height =
            (f32::from(window.viewport_size().height) * TERMINAL_MAX_SHARE).max(TERMINAL_MIN_HEIGHT);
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
                .child(
                    h_flex()
                        .flex_none()
                        .h(px(TERMINAL_HEADER_HEIGHT))
                        .px(px(8.))
                        .gap(px(4.))
                        .child(
                            Label::new(name)
                                .size(LabelSize::Small)
                                .truncate()
                                .color(Color::Muted),
                        )
                        .child(div().flex_1())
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
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .pl(px(12.))
                        .pr(px(4.))
                        .pb(px(6.))
                        .child(terminal),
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