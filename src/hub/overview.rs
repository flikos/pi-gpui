//! The Overview panel: the active session's project at a glance, as foldable
//! sections. Ported from pyoid/crust's `src/hub/overview.rs` without the
//! context, limits and task sections, which this app has no data for.

use std::path::Path;

use gpui::{AnyElement, Context, ElementId, FontWeight, div, px};

use super::{HubView, PanelKind};
use crate::ui::prelude::*;
use gpui_kit::component::scroll::ScrollableElement;

impl HubView {
    pub(super) fn render_overview(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let Some(chat) = self.active_chat.clone() else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .px(px(24.))
                .child(
                    Label::new("Open a session to see its project here.")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element();
        };
        // Read before the listeners below take the context mutably.
        let (workspace, branch) = {
            let chat = chat.read(cx);
            (chat.workspace().to_path_buf(), chat.branch().cloned())
        };
        let files: Vec<(String, usize, usize)> = self
            .diff_panel
            .read(cx)
            .files()
            .map(|files| {
                files
                    .iter()
                    .map(|file| (file.path.clone(), file.additions, file.deletions))
                    .collect()
            })
            .unwrap_or_default();
        let scripts = self.active_scripts(cx).to_vec();

        let path = crate::sessions::display_path(&workspace);
        let name = workspace
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        let workspace_body = v_flex()
            .gap(px(8.))
            .child(
                div()
                    .id("overview-path")
                    .min_w(px(0.))
                    .tooltip(Tooltip::text(path.clone()))
                    .child(
                        Label::new(path)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    ),
            )
            .when_some(branch, |this, branch| {
                this.child(
                    h_flex()
                        .gap(px(4.))
                        .child(
                            Icon::new(IconName::Fork)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new(branch)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                )
            })
            .into_any_element();

        let added: usize = files.iter().map(|(_, added, _)| added).sum();
        let removed: usize = files.iter().map(|(_, _, removed)| removed).sum();
        let changes_value = (!files.is_empty()).then(|| {
            h_flex()
                .gap(px(6.))
                .child(
                    Label::new(format!("+{added}"))
                        .size(LabelSize::Small)
                        .color(Color::Success),
                )
                .child(
                    Label::new(format!("−{removed}"))
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
                .into_any_element()
        });
        let changes_body =
            if files.is_empty() {
                None
            } else {
                Some(
                    v_flex()
                        .gap(px(2.))
                        .children(files.into_iter().enumerate().map(
                            |(row, (file, added, removed))| {
                                let name = Path::new(&file)
                                    .file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| file.clone());
                                h_flex()
                                    .id(("overview-change", row))
                                    .h(px(28.))
                                    .px(px(8.))
                                    .mx(px(-8.))
                                    .gap(px(8.))
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(colors.ghost_element_hover))
                                    .tooltip(Tooltip::text(file))
                                    // The Changes panel has the diff itself.
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_panel(PanelKind::Diff, cx)
                                    }))
                                    .child(
                                        Icon::new(IconName::Diff)
                                            .size(IconSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                    .child(
                                        div().flex_1().min_w(px(0.)).child(
                                            Label::new(name).size(LabelSize::Small).truncate(),
                                        ),
                                    )
                                    .when(added > 0, |this| {
                                        this.child(
                                            Label::new(format!("+{added}"))
                                                .size(LabelSize::XSmall)
                                                .color(Color::Success),
                                        )
                                    })
                                    .when(removed > 0, |this| {
                                        this.child(
                                            Label::new(format!("−{removed}"))
                                                .size(LabelSize::XSmall)
                                                .color(Color::Error),
                                        )
                                    })
                            },
                        ))
                        .into_any_element(),
                )
            };

        let scripts_body =
            if scripts.is_empty() {
                None
            } else {
                Some(
                    v_flex()
                        .gap(px(2.))
                        .children(scripts.into_iter().enumerate().map(|(row, script)| {
                            let command = script.command.clone();
                            h_flex()
                                .id(("overview-script", row))
                                .h(px(28.))
                                .px(px(8.))
                                .mx(px(-8.))
                                .gap(px(8.))
                                .rounded(px(5.))
                                .hover(|style| style.bg(colors.ghost_element_hover))
                                .tooltip(Tooltip::text(command.clone()))
                                .child(div().flex_1().min_w(px(0.)).child(
                                    Label::new(script.name).size(LabelSize::Small).truncate(),
                                ))
                                .child(
                                    Button::new(("overview-run", row), "▶ Run")
                                        .size(ButtonSize::Compact)
                                        .style(ButtonStyle::Outlined)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.run_script(&command, window, cx)
                                        })),
                                )
                        }))
                        .into_any_element(),
                )
            };

        v_flex()
            .id("overview")
            .size_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .w_full()
                    .py(px(4.))
                    .child(
                        self.render_overview_section(
                            "workspace",
                            "Workspace",
                            Some(
                                Label::new(name)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .into_any_element(),
                            ),
                            Some(workspace_body),
                            cx,
                        ),
                    )
                    .child(div().mx(px(16.)).h(px(1.)).bg(colors.border_variant))
                    .child(self.render_overview_section(
                        "changes",
                        "Changes",
                        changes_value,
                        changes_body,
                        cx,
                    ))
                    .child(div().mx(px(16.)).h(px(1.)).bg(colors.border_variant))
                    .child(self.render_overview_section(
                        "scripts",
                        "Scripts",
                        None,
                        scripts_body,
                        cx,
                    )),
            )
            .into_any_element()
    }

    /// A title row that folds its body away; a section with nothing to show
    /// stays a plain title.
    fn render_overview_section(
        &self,
        key: &'static str,
        title: &'static str,
        value: Option<AnyElement>,
        body: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let folded = self.overview_folded.contains(key);
        let has_body = body.is_some();
        v_flex()
            .child(
                h_flex()
                    .id(ElementId::Name(format!("overview-{key}").into()))
                    .h(px(40.))
                    .px(px(16.))
                    .gap(px(6.))
                    .when(has_body, |this| {
                        this.cursor_pointer()
                            .hover(|style| style.bg(colors.ghost_element_hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.overview_folded.remove(key) {
                                    this.overview_folded.insert(key);
                                }
                                cx.notify();
                            }))
                    })
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .when(has_body, |this| {
                        this.child(
                            Icon::new(if folded {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                        )
                    })
                    .child(div().flex_1())
                    .children(value),
            )
            .when_some(body.filter(|_| !folded), |this, body| {
                this.child(div().px(px(16.)).pb(px(16.)).child(body))
            })
            .into_any_element()
    }
}
