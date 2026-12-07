//! How much pi may do on its own, the pi experience, the Build | Plan switch,
//! and the goal and task list the pi-gpui-agent extension publishes above the
//! composer.

use super::*;
use crate::settings::Settings;

/// The `setStatus` keys the extension publishes the goal and the task list under.
pub(super) const TODOS_KEY: &str = "pi-gpui:todos";
pub(super) const GOAL_KEY: &str = "pi-gpui:goal";

/// (setting value, label, what it does, icon).
const MODES: [(&str, &str, &str, IconName); 5] = [
    (
        "ask",
        "Ask",
        "pi asks before it edits a file or runs a command",
        IconName::Message,
    ),
    (
        "edits",
        "Edits",
        "File edits run, commands ask first",
        IconName::Pencil,
    ),
    (
        "auto",
        "Auto",
        "A model approves safe steps and asks about risky ones",
        IconName::Sparkle,
    ),
    (
        "plan",
        "Plan",
        "pi reads and plans, and changes nothing",
        IconName::ListTree,
    ),
    (
        "full",
        "Full",
        "Everything runs without asking, like plain pi",
        IconName::Tool,
    ),
];

/// (setting value, label, what it adds, icon).
const EXPERIENCES: [(&str, &str, &str, IconName); 3] = [
    (
        "classic",
        "Classic",
        "pi as it ships: the smallest prompt, nothing added",
        IconName::Terminal,
    ),
    (
        "everyday",
        "Everyday",
        "Plan mode with a plan card, /goal and a live task list",
        IconName::ListTree,
    ),
    (
        "agentic",
        "Agentic",
        "Everyday plus subagents that work in parallel",
        IconName::Fork,
    ),
];

/// A task from the extension's `todo_write`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Task {
    pub content: String,
    pub status: String,
}

/// The task list as the extension publishes it: a JSON array of
/// `{"content", "status"}` objects. A broken list counts as no list.
pub(super) fn parse_tasks(text: &str) -> Vec<Task> {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|task| {
            Some(Task {
                content: task["content"].as_str()?.to_string(),
                status: task["status"].as_str().unwrap_or("pending").to_string(),
            })
        })
        .collect()
}

/// Plan mode comes with the everyday and agentic experiences.
fn available_modes(cx: &App) -> Vec<&'static (&'static str, &'static str, &'static str, IconName)> {
    let classic = Settings::get(cx).pi_experience == "classic";
    MODES
        .iter()
        .filter(|(value, ..)| !(classic && *value == "plan"))
        .collect()
}

/// The mode after `current`; the first one when `current` is not offered.
fn next_mode<'a>(current: &str, modes: &[&'a str]) -> &'a str {
    let index = modes.iter().position(|mode| *mode == current).unwrap_or(0);
    modes[(index + 1) % modes.len()]
}

impl ChatView {
    /// The modes this chat offers, by setting value and label; the command
    /// palette lists them.
    pub(crate) fn permission_modes(cx: &App) -> Vec<(&'static str, &'static str)> {
        available_modes(cx)
            .iter()
            .map(|(value, label, ..)| (*value, *label))
            .collect()
    }

    /// The mode this chat is in; the command palette marks it.
    pub(crate) fn permission_mode(&self) -> &str {
        &self.permission_mode
    }

    pub(super) fn cycle_permission(
        &mut self,
        _: &CyclePermission,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Permission modes are pi's own; an ACP agent manages permissions.
        if self.is_acp() {
            return;
        }
        let current = self.permission_mode.clone();
        let values: Vec<&str> = available_modes(cx)
            .iter()
            .map(|(value, ..)| *value)
            .collect();
        let next = next_mode(&current, &values).to_string();
        self.set_permission_mode(&next, cx);
    }

    /// This chat only: another chat keeps its own mode, and the setting stays
    /// the default for chats opened later.
    pub(crate) fn set_permission_mode(&mut self, mode: &str, cx: &mut Context<Self>) {
        let current = self.permission_mode.clone();
        if mode == "plan" && current != "plan" {
            self.mode_before_plan = current;
        }
        if self.permission_mode == mode {
            return;
        }
        self.permission_mode = mode.to_string();
        // The extension reads this file on every tool call: the running pi
        // picks the change up without a restart, and other chats keep theirs.
        super::write_modes(
            &self.permission_file,
            &self.permission_mode,
            &self.experience,
            self.autopilot,
        );
        cx.notify();
    }

    /// Plan mode on, or back to the mode it was turned on from.
    pub(super) fn set_plan_mode(&mut self, on: bool, cx: &mut Context<Self>) {
        if on != (self.permission_mode == "plan") {
            let mode = if on {
                "plan".to_string()
            } else {
                self.mode_before_plan.clone()
            };
            self.set_permission_mode(&mode, cx);
        }
    }

    /// Opens or closes the permission menu; the click that closed it must not
    /// reopen it.
    fn toggle_permission_menu(&mut self, cx: &mut Context<Self>) {
        if self.permission_menu {
            self.close_chip_menus(cx);
            return;
        }
        if self
            .menus_closed_at
            .is_some_and(|closed| closed.elapsed() < PICKER_REOPEN_GUARD)
        {
            return;
        }
        self.experience_menu = false;
        self.permission_menu = true;
        cx.notify();
    }

    fn toggle_experience_menu(&mut self, cx: &mut Context<Self>) {
        if self.experience_menu {
            self.close_chip_menus(cx);
            return;
        }
        if self
            .menus_closed_at
            .is_some_and(|closed| closed.elapsed() < PICKER_REOPEN_GUARD)
        {
            return;
        }
        self.permission_menu = false;
        self.experience_menu = true;
        cx.notify();
    }

    pub(super) fn close_chip_menus(&mut self, cx: &mut Context<Self>) {
        if self.permission_menu || self.experience_menu {
            self.permission_menu = false;
            self.experience_menu = false;
            self.menus_closed_at = Some(Instant::now());
            cx.notify();
        }
    }

    /// When pi may act on its own; its menu lists the modes, Shift+Tab cycles.
    pub(super) fn render_permission_chip(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let current = self.permission_mode.clone();
        let (_, label, _, icon) = MODES
            .iter()
            .find(|(value, ..)| *value == current)
            .unwrap_or(&MODES[4]);
        let chip = h_flex()
            .id("permission-chip")
            .gap(px(4.))
            .h(px(22.))
            .px(px(6.))
            .rounded(px(5.))
            .cursor_pointer()
            .when(self.permission_menu, |this| {
                this.bg(colors.ghost_element_selected)
            })
            .hover(|style| style.bg(colors.ghost_element_hover))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(|this, _, _, cx| this.toggle_permission_menu(cx)))
            .tooltip(Tooltip::with_keys(
                format!("When pi may act on its own: {label}"),
                "Shift+Tab",
            ))
            .child(
                Icon::new(*icon)
                    .size(IconSize::XSmall)
                    .color(if current == "full" {
                        Color::Muted
                    } else {
                        Color::Accent
                    }),
            )
            .child(
                Label::new(*label)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );

        let menu = self.permission_menu.then(|| {
            let mut list = v_flex()
                .id("permission-menu")
                .w(px(400.))
                .p(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(colors.border)
                .bg(crate::ui::overlay_background(&colors))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_chip_menus(cx)))
                .child(
                    div().px(px(10.)).pt(px(4.)).pb(px(6.)).child(
                        Label::new("When pi may act on its own")
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
                );
            for (value, label, detail, icon) in available_modes(cx) {
                let selected = *value == current;
                let value = *value;
                list = list.child(
                    h_flex()
                        .id(value)
                        .items_start()
                        .px(px(10.))
                        .py(px(8.))
                        .gap(px(10.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(selected, |this| this.bg(colors.ghost_element_selected))
                        .hover(|style| style.bg(colors.ghost_element_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.permission_menu = false;
                            this.set_permission_mode(value, cx);
                        }))
                        .child(
                            div()
                                .pt(px(2.))
                                .child(Icon::new(*icon).size(IconSize::Small)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .gap(px(2.))
                                .child(Label::new(*label))
                                .child(
                                    Label::new(*detail)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                ),
                        )
                        .when(selected, |this| {
                            this.child(Icon::new(IconName::Check).size(IconSize::Small))
                        }),
                );
            }
            list
        });

        div()
            .relative()
            .flex()
            .child(chip)
            .when_some(menu, |this, menu| {
                // Opens upwards from the chip, whatever room the window has.
                this.child(
                    div().absolute().top_0().left_0().child(
                        deferred(
                            anchored()
                                .anchor(Anchor::BottomLeft)
                                .snap_to_window_with_margin(px(8.))
                                .child(div().pb(px(6.)).child(menu)),
                        )
                        .with_priority(1),
                    ),
                )
            })
            .into_any_element()
    }

    /// The pi experience as a chip; its menu switches it for the next message.
    pub(super) fn render_experience_chip(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let current = self.experience.clone();
        let (_, label, _, icon) = EXPERIENCES
            .iter()
            .find(|(value, ..)| *value == current)
            .unwrap_or(&EXPERIENCES[0]);
        let chip = h_flex()
            .id("experience-chip")
            .gap(px(4.))
            .h(px(22.))
            .px(px(6.))
            .rounded(px(5.))
            .cursor_pointer()
            .when(self.experience_menu, |this| {
                this.bg(colors.ghost_element_selected)
            })
            .hover(|style| style.bg(colors.ghost_element_hover))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(|this, _, _, cx| this.toggle_experience_menu(cx)))
            .tooltip(Tooltip::text(format!("Pi experience: {label}")))
            .child(Icon::new(*icon).size(IconSize::XSmall).color(Color::Muted))
            .child(
                Label::new(*label)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );

        let menu = self.experience_menu.then(|| {
            let mut list = v_flex()
                .id("experience-menu")
                .w(px(360.))
                .p(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(colors.border)
                .bg(crate::ui::overlay_background(&colors))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_chip_menus(cx)))
                .child(
                    div().px(px(10.)).pt(px(4.)).pb(px(6.)).child(
                        Label::new("Pi experience, from your next message")
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
                );
            for (value, label, detail, icon) in &EXPERIENCES {
                let selected = *value == current;
                let value = *value;
                list = list.child(
                    h_flex()
                        .id(value)
                        .items_start()
                        .px(px(10.))
                        .py(px(8.))
                        .gap(px(10.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(selected, |this| this.bg(colors.ghost_element_selected))
                        .hover(|style| style.bg(colors.ghost_element_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.experience_menu = false;
                            // Plan mode does not exist in classic pi.
                            if value == "classic" {
                                this.set_plan_mode(false, cx);
                            }
                            this.experience = value.to_string();
                            super::write_modes(
                                &this.permission_file,
                                &this.permission_mode,
                                &this.experience,
                                this.autopilot,
                            );
                            cx.notify();
                        }))
                        .child(div().pt(px(2.)).child(
                            Icon::new(*icon).size(IconSize::Small).color(if selected {
                                Color::Accent
                            } else {
                                Color::Default
                            }),
                        ))
                        .child(
                            v_flex()
                                .flex_1()
                                .gap(px(2.))
                                .child(Label::new(*label))
                                .child(
                                    Label::new(*detail)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                ),
                        )
                        .when(selected, |this| {
                            this.child(Icon::new(IconName::Check).size(IconSize::Small))
                        }),
                );
            }
            if current == "agentic" {
                let on = self.autopilot;
                list = list.child(
                    h_flex()
                        .id("autopilot")
                        .px(px(10.))
                        .py(px(8.))
                        .gap(px(10.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|style| style.bg(colors.ghost_element_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.autopilot = !on;
                            super::write_modes(
                                &this.permission_file,
                                &this.permission_mode,
                                &this.experience,
                                this.autopilot,
                            );
                            cx.notify();
                        }))
                        .child(
                            Icon::new(IconName::Sparkle)
                                .size(IconSize::Small)
                                .color(if on { Color::Accent } else { Color::Muted }),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .gap(px(2.))
                                .child(Label::new("Autopilot"))
                                .child(
                                    Label::new("With a /goal set, pi keeps going until it is met")
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                ),
                        )
                        .child(
                            Label::new(if on { "On" } else { "Off" })
                                .size(LabelSize::XSmall)
                                .color(if on { Color::Accent } else { Color::Muted }),
                        ),
                );
            }
            list
        });

        div()
            .relative()
            .flex()
            .child(chip)
            .when_some(menu, |this, menu| {
                this.child(
                    div().absolute().top_0().left_0().child(
                        deferred(
                            anchored()
                                .anchor(Anchor::BottomLeft)
                                .snap_to_window_with_margin(px(8.))
                                .child(div().pb(px(6.)).child(menu)),
                        )
                        .with_priority(1),
                    ),
                )
            })
            .into_any_element()
    }

    /// Build | Plan, a segmented switch for plan mode; not in classic pi.
    pub(super) fn render_mode_switch(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.experience == "classic" {
            return None;
        }
        let plan = self.permission_mode == "plan";
        let colors = cx.theme().colors.clone();
        let segments = [
            (
                "mode-build",
                "Build",
                IconName::Tool,
                false,
                "Build: pi makes the changes",
            ),
            (
                "mode-plan",
                "Plan",
                IconName::ListTree,
                true,
                "Plan: pi reads and plans, and changes nothing",
            ),
        ];
        Some(
            h_flex()
                .p(px(1.))
                .gap(px(2.))
                .rounded(px(5.))
                .bg(colors.text.opacity(0.06))
                .children(segments.into_iter().map(|(id, label, icon, on, tooltip)| {
                    let selected = on == plan;
                    h_flex()
                        .id(id)
                        .h(px(20.))
                        .px(px(6.))
                        .gap(px(4.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .when(selected, |this| this.bg(colors.ghost_element_selected))
                        .when(!selected, |this| {
                            this.hover(|style| style.bg(colors.ghost_element_hover))
                        })
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .on_click(cx.listener(move |this, _, _, cx| this.set_plan_mode(on, cx)))
                        .tooltip(Tooltip::with_keys(tooltip, "Shift+Tab"))
                        .child(
                            Icon::new(icon)
                                .size(IconSize::XSmall)
                                .color(if selected && on {
                                    Color::Accent
                                } else if selected {
                                    Color::Default
                                } else {
                                    Color::Muted
                                }),
                        )
                        .child(
                            Label::new(label)
                                .size(LabelSize::XSmall)
                                .color(if selected {
                                    Color::Default
                                } else {
                                    Color::Muted
                                }),
                        )
                }))
                .into_any_element(),
        )
    }

    /// The goal and task list, pinned above the composer while there are any.
    pub(super) fn render_pinned(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.tasks.is_empty() && self.goal.is_empty() {
            return None;
        }
        let colors = cx.theme().colors.clone();
        let done = self
            .tasks
            .iter()
            .filter(|task| task.status == "completed")
            .count();
        let all_done = !self.tasks.is_empty() && done == self.tasks.len();
        let has_tasks = !self.tasks.is_empty();
        let autopilot = self.autopilot && self.experience == "agentic";
        // Without a goal, the strip leads with the step pi is on.
        let step = self
            .tasks
            .iter()
            .find(|task| task.status == "in_progress")
            .map(|task| task.content.clone());
        let strip =
            h_flex()
                .id("pinned-strip")
                .w_full()
                .h(px(30.))
                .pl(px(10.))
                .pr(px(4.))
                .gap(px(6.))
                .when(has_tasks, |this| {
                    this.cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tasks_open = !this.tasks_open;
                            cx.notify();
                        }))
                })
                .when(!self.goal.is_empty(), |this| {
                    this.child(
                        Icon::new(IconName::Sparkle)
                            .size(IconSize::XSmall)
                            .color(Color::Accent),
                    )
                    .child(
                        Label::new("Goal")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        div().flex_1().min_w(px(0.)).child(
                            Label::new(self.goal.clone())
                                .size(LabelSize::Small)
                                .truncate(),
                        ),
                    )
                    .when(autopilot, |this| {
                        this.child(
                            div()
                                .px(px(6.))
                                .rounded(px(6.))
                                .bg(colors.text_accent.opacity(0.16))
                                .child(
                                    Label::new("Autopilot")
                                        .size(LabelSize::XSmall)
                                        .color(Color::Accent),
                                ),
                        )
                    })
                    .child(
                        IconButton::new("clear-goal", IconName::Close)
                            .size(ButtonSize::Compact)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Clear goal"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.clear_goal(cx)
                            })),
                    )
                })
                .when(has_tasks, |this| {
                    this.when(self.goal.is_empty(), |this| {
                        this.child(div().flex_1().min_w(px(0.)).children(step.map(|step| {
                            Label::new(step)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate()
                        })))
                    })
                    .child(Icon::new(IconName::ListTree).size(IconSize::XSmall).color(
                        if all_done {
                            Color::Success
                        } else {
                            Color::Muted
                        },
                    ))
                    .child(
                        Label::new(format!("{done}/{}", self.tasks.len()))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        div()
                            .size(px(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(if self.tasks_open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                            ),
                    )
                });
        let mut card = v_flex()
            .w_full()
            .rounded(px(8.))
            .border_1()
            .border_color(colors.border_variant)
            .bg(colors.elevated_surface_background)
            .child(strip);
        if self.tasks_open && has_tasks {
            card = card.child(div().h(px(1.)).bg(colors.border_variant));
            let rows = self.tasks.iter().map(|task| {
                let current = task.status == "in_progress";
                let icon = match task.status.as_str() {
                    "completed" => Icon::new(IconName::Check)
                        .size(IconSize::XSmall)
                        .color(Color::Success)
                        .into_any_element(),
                    "in_progress" => Spinner::new()
                        .size(IconSize::XSmall)
                        .color(Color::Accent)
                        .into_any_element(),
                    _ => Icon::new(IconName::Dash)
                        .size(IconSize::XSmall)
                        .color(Color::Placeholder)
                        .into_any_element(),
                };
                h_flex()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(4.))
                    .when(current, |this| this.bg(colors.text_accent.opacity(0.08)))
                    .child(icon)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(LabelSize::Small.pixels(cx))
                            .line_height(LabelSize::Small.line_height(cx))
                            .text_color(if current {
                                colors.text
                            } else {
                                colors.text_muted
                            })
                            .when(current, |this| this.font_weight(FontWeight::MEDIUM))
                            .when(task.status == "completed", |this| {
                                this.line_through()
                                    .text_color(colors.text_muted.opacity(0.7))
                            })
                            .child(task.content.clone()),
                    )
            });
            card = card.child(v_flex().px(px(4.)).py(px(4.)).gap(px(1.)).children(rows));
        }
        Some(card.into_any_element())
    }

    /// `/goal clear` through pi, so the extension forgets the goal too.
    fn clear_goal(&mut self, cx: &mut Context<Self>) {
        let mut command = json!({ "type": "prompt", "message": "/goal clear" });
        if self.transcript.running {
            command["streamingBehavior"] = json!("steer");
        }
        if self.send(command).is_ok() {
            self.goal.clear();
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_parse_and_skip_bad_items() {
        let tasks = parse_tasks(
            r#"[{"content":"Read","status":"completed"},{"status":"pending"},{"content":"Write"}]"#,
        );
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[1].content, "Write");
        assert_eq!(tasks[1].status, "pending");
        assert!(parse_tasks("").is_empty());
        assert!(parse_tasks("[1, 2]").is_empty());
    }

    #[test]
    fn modes_cycle_in_order_and_wrap() {
        let all: Vec<&str> = MODES.iter().map(|(value, ..)| *value).collect();
        assert_eq!(next_mode("full", &all), "ask");
        assert_eq!(next_mode("ask", &all), "edits");
        assert_eq!(next_mode("plan", &all), "full");
        // Classic pi offers no plan mode: cycling after auto goes to full.
        let classic: Vec<&str> = MODES
            .iter()
            .map(|(value, ..)| *value)
            .filter(|value| *value != "plan")
            .collect();
        assert_eq!(classic, ["ask", "edits", "auto", "full"]);
        assert_eq!(next_mode("auto", &classic), "full");
        // A mode that is no longer offered starts the cycle over.
        assert_eq!(next_mode("plan", &classic), "edits");
    }
}
