//! "Open in": the project in an editor found on this machine, in the file
//! manager or in the terminal drawer. The pick is remembered in the `open_in`
//! setting; ⌘E opens it again.

use std::sync::OnceLock;

use gpui::{
    AnyElement, ClickEvent, Context, Pixels, Point, Window, anchored, deferred, div, point, px,
};
use serde_json::json;

use super::{HubView, OpenInFavourite, TITLE_BAR_HEIGHT};
use crate::platform;
use crate::settings::{self, Settings};
use crate::ui::prelude::*;

const OPEN_IN_MENU_WIDTH: f32 = 220.;

/// One thing the project can be opened in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenIn {
    Editor {
        id: &'static str,
        name: &'static str,
    },
    Files,
    Terminal,
}

impl OpenIn {
    fn id(self) -> &'static str {
        match self {
            OpenIn::Editor { id, .. } => id,
            OpenIn::Files => "files",
            OpenIn::Terminal => "terminal",
        }
    }

    fn name(self) -> &'static str {
        match self {
            OpenIn::Editor { name, .. } => name,
            OpenIn::Files if cfg!(target_os = "macos") => "Finder",
            OpenIn::Files => "Files",
            OpenIn::Terminal => "Terminal",
        }
    }

    fn icon(self) -> IconName {
        match self {
            OpenIn::Editor { .. } => IconName::File,
            OpenIn::Files => IconName::FolderOpen,
            OpenIn::Terminal => IconName::Terminal,
        }
    }
}

/// The editors installed now, then the file manager and the terminal. Read
/// once: an editor installed while the app runs shows up after a restart.
fn choices() -> &'static [OpenIn] {
    static CHOICES: OnceLock<Vec<OpenIn>> = OnceLock::new();
    CHOICES.get_or_init(|| {
        let mut choices: Vec<OpenIn> = platform::installed_editors()
            .into_iter()
            .map(|(id, name)| OpenIn::Editor { id, name })
            .collect();
        choices.extend([OpenIn::Files, OpenIn::Terminal]);
        choices
    })
}

/// The remembered pick while it is still installed, else the first choice.
fn favourite<'a>(setting: &str, choices: &'a [OpenIn]) -> &'a OpenIn {
    choices
        .iter()
        .find(|choice| choice.id() == setting)
        .unwrap_or(&choices[0])
}

impl HubView {
    fn open_in(&mut self, choice: OpenIn, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self
            .active_chat
            .as_ref()
            .map(|chat| chat.read(cx).workspace().to_path_buf())
        else {
            return;
        };
        match choice {
            OpenIn::Editor { id, .. } => {
                if let Err(error) = platform::open_folder_in_editor(id, &workspace) {
                    self.notice = Some((error, Color::Warning));
                    cx.notify();
                }
            }
            OpenIn::Files => platform::reveal_in_file_manager(&workspace),
            OpenIn::Terminal => self.open_terminal_drawer(window, cx),
        }
    }

    pub(super) fn open_in_favourite(
        &mut self,
        _: &OpenInFavourite,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let choice = *favourite(&Settings::get(cx).open_in, choices());
        self.open_in(choice, window, cx);
    }

    /// The remembered pick, named; the click lists every choice.
    pub(super) fn render_open_in_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.active_chat.as_ref()?;
        let current = *favourite(&Settings::get(cx).open_in, choices());
        Some(
            Button::new("open-in", "Open project")
                .icon(IconName::FolderOpen)
                .tooltip(Tooltip::with_keys(
                    format!("Open this project's folder in {} (⌘E)", current.name()),
                    "⌘E",
                ))
                .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                    // Right under the title bar, at the click.
                    this.open_in_menu = Some(point(event.position().x, px(TITLE_BAR_HEIGHT)));
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    pub(super) fn render_open_in_menu(
        &self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let current = favourite(&Settings::get(cx).open_in, choices()).id();
        let items = choices().iter().enumerate().map(|(index, choice)| {
            let (id, icon, name) = (choice.id(), choice.icon(), choice.name());
            let picked = id == current;
            let choice = *choice;
            h_flex()
                .id(("open-in-choice", index))
                .h(px(28.))
                .px(px(8.))
                .gap(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|style| style.bg(colors.element_hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_in_menu = None;
                    settings::set(cx, "open_in", json!(id));
                    this.open_in(choice, window, cx);
                }))
                .child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
                .child(
                    div()
                        .flex_1()
                        .child(Label::new(name).size(LabelSize::Small)),
                )
                .when(picked, |this| {
                    this.child(
                        Icon::new(IconName::Check)
                            .size(IconSize::XSmall)
                            .color(Color::Accent),
                    )
                })
        });
        deferred(
            anchored().position(position).child(
                v_flex()
                    .id("open-in-menu")
                    .w(px(OPEN_IN_MENU_WIDTH))
                    .p(px(4.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.elevated_surface_background)
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.open_in_menu = None;
                        cx.notify();
                    }))
                    .child(
                        div().px(px(8.)).pt(px(4.)).pb(px(4.)).child(
                            Label::new("Open this project's folder in")
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        ),
                    )
                    .children(items)
                    .child(
                        div()
                            .px(px(8.))
                            .pt(px(6.))
                            .pb(px(4.))
                            .border_t_1()
                            .border_color(colors.border_variant)
                            .child(
                                Label::new("The pick is remembered; ⌘E opens it again")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Placeholder),
                            ),
                    ),
            ),
        )
        .with_priority(1)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_pick_and_falls_back_to_the_first_editor() {
        let choices = [
            OpenIn::Editor {
                id: "zed",
                name: "Zed",
            },
            OpenIn::Files,
            OpenIn::Terminal,
        ];
        assert_eq!(favourite("terminal", &choices).id(), "terminal");
        // Unset, or an editor that is no longer installed: the first choice.
        assert_eq!(favourite("", &choices).id(), "zed");
        assert_eq!(favourite("nova", &choices).id(), "zed");
    }

    #[test]
    fn the_file_manager_and_the_terminal_are_always_offered() {
        let ids: Vec<_> = choices().iter().map(|choice| choice.id()).collect();
        assert_eq!(&ids[ids.len() - 2..], ["files", "terminal"]);
    }
}
