//! The ⌘/ overlay: every shortcut this app has, grouped by area.

use gpui::{AnyElement, Context, KeyDownEvent, Window, anchored, deferred, div, point, px};

use super::HubView;
use crate::ui::prelude::*;

/// (area, keys, what it does). Keys are written the macOS way: `KeyHint`
/// runs them through `crate::keys::label`, so Linux shows Ctrl names.
const SHORTCUTS: &[(&str, &str, &str)] = &[
    ("Chat", "↩", "Send, or queue while pi works"),
    ("Chat", "⌘⏎", "Steer the running turn"),
    ("Chat", "⇧↩", "New line"),
    ("Chat", "Esc", "Stop the run, or close a menu"),
    ("Chat", "⌘F", "Find in the chat"),
    ("Chat", "⌘S", "Stash the draft"),
    ("Chat", "@", "Mention a project file"),
    ("Chat", "↑ ↓", "Earlier prompts"),
    ("Chat", "⇧Tab", "Next permission mode"),
    ("Chat", "⌘⇧M", "Pick a model"),
    ("Chat", "⌘⇧C", "Compact the context"),
    ("Terminal", "⌘J", "Show or hide the terminal"),
    ("Terminal", "⌃⇧`", "New terminal"),
    (
        "Terminal",
        "⌘⇧A",
        "Add the terminal selection to the message",
    ),
    ("Sessions", "⌘N", "New session"),
    ("Sessions", "⌘W", "Close the session"),
    ("Sessions", "⌘1 … ⌘9", "Go to that session tab"),
    ("Sessions", "⌘⇧R", "Reload the open sessions"),
    ("Sessions", "⌘⇧T", "Session tree"),
    ("Panels", "⌘B", "Show or hide the sidebar"),
    ("Panels", "⌘R", "Show or hide the right panel"),
    ("Panels", "⌘⇧E", "Expand or collapse step details"),
    ("Workspace", "⌘⇧N", "New chat in a worktree"),
    ("Workspace", "⌘O", "Add a project folder"),
    ("Workspace", "⌘E", "Open the project in your favourite app"),
    ("Workspace", "⌘,", "Settings"),
    ("Workspace", "⌘/", "This list of shortcuts"),
    ("Search", "⌘⇧F", "Search messages in every session"),
    ("Search", "Esc", "Close the search"),
];

const WIDTH: f32 = 560.;

impl HubView {
    /// Takes the focus, so Esc reaches the overlay before the chat's Esc.
    pub(super) fn toggle_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcuts_open = !self.shortcuts_open;
        if self.shortcuts_open {
            window.focus(&self.focus_handle, cx);
        } else {
            self.focus_active_chat = true;
        }
        cx.notify();
    }

    /// Esc closes the overlay; every other key keeps going where it went.
    pub(super) fn on_shortcuts_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shortcuts_open && event.keystroke.key == "escape" {
            self.toggle_shortcuts(window, cx);
        }
    }

    pub(super) fn render_shortcuts(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.shortcuts_open {
            return None;
        }
        let colors = cx.theme().colors.clone();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut shown = "";
        for (area, keys, what) in SHORTCUTS {
            if *area != shown {
                rows.push(
                    div()
                        .px(px(10.))
                        .pt(px(if shown.is_empty() { 6. } else { 14. }))
                        .pb(px(2.))
                        .child(Label::new(*area).size(LabelSize::Small).color(Color::Muted))
                        .into_any_element(),
                );
                shown = area;
            }
            rows.push(
                h_flex()
                    .h(px(30.))
                    .px(px(10.))
                    .gap(px(10.))
                    .child(div().flex_1().min_w(px(0.)).child(Label::new(*what)))
                    .child(KeyHint::new(*keys))
                    .into_any_element(),
            );
        }
        let hint = |keys: &'static str, text: &'static str| {
            h_flex()
                .gap(px(4.))
                .child(KeyHint::new(keys))
                .child(
                    Label::new(text)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
        };
        let viewport = window.viewport_size();
        let width = px(WIDTH).min(viewport.width - px(32.));
        let left = (viewport.width - width) / 2.;
        Some(
            deferred(
                anchored().position(point(left, px(64.))).child(
                    v_flex()
                        .id("shortcuts")
                        .w(width)
                        .max_h(viewport.height * 0.8)
                        .rounded(px(12.))
                        .bg(crate::ui::overlay_background(&colors))
                        .shadow_lg()
                        .occlude()
                        .on_mouse_down_out(
                            cx.listener(|this, _, window, cx| this.toggle_shortcuts(window, cx)),
                        )
                        .child(
                            h_flex()
                                .h(px(44.))
                                .px(px(14.))
                                .gap(px(8.))
                                .border_b_1()
                                .border_color(colors.border_variant)
                                .child(div().flex_1().child(Label::new("Keyboard shortcuts")))
                                .child(KeyHint::new("Esc")),
                        )
                        .child(
                            div()
                                .id("shortcuts-list")
                                .flex_1()
                                .min_h(px(0.))
                                .overflow_y_scroll()
                                .p(px(4.))
                                .children(rows),
                        )
                        .child(
                            h_flex()
                                .gap(px(12.))
                                .px(px(12.))
                                .py(px(6.))
                                .border_t_1()
                                .border_color(colors.border_variant)
                                .child(hint("Esc", "Close"))
                                .child(hint("⌘/", "Toggle")),
                        ),
                ),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::SHORTCUTS;

    #[test]
    fn every_row_names_an_area_keys_and_what_they_do() {
        for (area, keys, what) in SHORTCUTS {
            assert!(!area.is_empty() && !keys.is_empty() && !what.is_empty());
        }
    }

    /// Rows render under the heading of the previous row, so an area that
    /// comes back later would appear under the wrong heading.
    #[test]
    fn each_area_is_one_block() {
        let mut seen: Vec<&str> = Vec::new();
        for (area, _, _) in SHORTCUTS {
            if seen.last() != Some(area) {
                assert!(!seen.contains(area), "{area} is split in two blocks");
                seen.push(area);
            }
        }
    }
}