//! The title bar, its menus and the window controls.

use super::*;

impl HubView {
    pub(super) fn render_title_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let is_active = window.is_window_active();
        let text_color = if is_active {
            Color::Default
        } else {
            Color::Muted
        };

        let (breadcrumb, status) = match &self.active_chat {
            Some(chat) => {
                // Read before the listeners below take the context mutably.
                let (workspace, title, chat_status, branch, agent_label, session_meta) = {
                    let chat = chat.read(cx);
                    (
                        chat.workspace().to_path_buf(),
                        chat.title(),
                        chat.status(),
                        chat.branch().cloned(),
                        chat.agent_label().to_string(),
                        chat.session_meta_label(),
                    )
                };
                let workspace = workspace.as_path();
                let workspace_name = workspace
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| workspace.display().to_string());
                let breadcrumb = h_flex()
                    .id("title-breadcrumb")
                    .gap(px(6.))
                    .min_w(px(0.))
                    .tooltip(Tooltip::text(store::display_path(workspace)))
                    .child(
                        Icon::new(IconName::Folder)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        div().flex_none().child(
                            Label::new(workspace_name)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                    .when_some(branch, |this, branch| {
                        this.child(
                            div()
                                .flex_none()
                                .on_children_prepainted({
                                    let left = self.branch_chip_left.clone();
                                    move |bounds, _, _| {
                                        if let Some(bound) = bounds.first() {
                                            left.set(f32::from(bound.origin.x));
                                        }
                                    }
                                })
                                .child(
                                    h_flex()
                                        .id("title-branch")
                                        .flex_none()
                                        .gap(px(4.))
                                        .px(px(3.))
                                        .rounded(px(4.))
                                        .cursor_pointer()
                                        .hover(|style| style.bg(colors.element_hover))
                                        .tooltip(Tooltip::text("Switch branch"))
                                        .child(
                                            Icon::new(IconName::Fork)
                                                .size(IconSize::XSmall)
                                                .color(Color::Muted),
                                        )
                                        .child(
                                            Label::new(branch)
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let filter = cx.new(|cx| {
                                                TextInput::single_line("Filter branches", cx)
                                            });
                                            this._branch_filter_subscription =
                                                Some(cx.observe(&filter, |this, _, cx| {
                                                    if let Some(menu) = &mut this.branch_menu {
                                                        menu.selected = 0;
                                                        menu.error = None;
                                                    }
                                                    cx.notify();
                                                }));
                                            let focus = filter.read(cx).focus_handle(cx);
                                            this.branch_menu = Some(BranchMenu {
                                                position: point(
                                                    px(this.branch_chip_left.get()),
                                                    px(TITLE_BAR_HEIGHT),
                                                ),
                                                filter,
                                                error: None,
                                                selected: 0,
                                                list_scroll: ScrollHandle::new(),
                                            });
                                            window.focus(&focus, cx);
                                            cx.notify();
                                        })),
                                ),
                        )
                    })
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size(IconSize::XSmall)
                            .color(Color::Placeholder),
                    )
                    // Takes the rest of the bar and truncates: it never reaches
                    // the buttons on the right.
                    .child(
                        div().flex_1().min_w(px(0.)).child(
                            Label::new(title)
                                .size(LabelSize::Small)
                                .weight(FontWeight::MEDIUM)
                                .color(text_color)
                                .truncate(),
                        ),
                    )
                    // The agent this chat talks to: `pi` or the ACP name.
                    .child(
                        div()
                            .flex_none()
                            .px(px(5.))
                            .rounded(px(4.))
                            .bg(colors.text.opacity(0.06))
                            .child(
                                Label::new(agent_label)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                    // The session's provider and model, when the agent reports them.
                    .when_some(session_meta, |this, meta| {
                        this.child(
                            div()
                                .flex_none()
                                .px(px(5.))
                                .rounded(px(4.))
                                .bg(colors.text.opacity(0.06))
                                .child(
                                    Label::new(meta).size(LabelSize::XSmall).color(Color::Muted),
                                ),
                        )
                    })
                    .into_any_element();
                let status = match chat_status {
                    ChatStatus::Busy => h_flex()
                        .gap(px(6.))
                        .child(Spinner::new().size(IconSize::XSmall).color(Color::Accent))
                        .child(LoadingLabel::new("Working").size(LabelSize::Small)),
                    ChatStatus::Ready => h_flex()
                        .gap(px(6.))
                        .child(Indicator::dot(Color::Success))
                        .child(
                            Label::new("Ready")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    ChatStatus::Stopped => h_flex()
                        .gap(px(6.))
                        .child(Indicator::dot(Color::Error))
                        .child(
                            Label::new("Stopped")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                };
                (breadcrumb, Some(status))
            }
            None => (
                Label::new("Pi GPUI")
                    .size(LabelSize::Small)
                    .color(Color::Placeholder)
                    .into_any_element(),
                None,
            ),
        };
        let page_title = if self.settings_page.is_some() {
            Some("Settings")
        } else if self.search_open {
            Some("Search")
        } else {
            None
        };
        let (breadcrumb, status) = if let Some(title) = page_title {
            (
                Label::new(title)
                    .size(LabelSize::Small)
                    .weight(FontWeight::MEDIUM)
                    .color(text_color)
                    .into_any_element(),
                None,
            )
        } else {
            (breadcrumb, status)
        };

        let plugin_statuses: Vec<AnyElement> = self
            .plugins
            .read(cx)
            .statuses()
            .iter()
            .map(|status| {
                let indicator = if status.busy {
                    Spinner::new()
                        .size(IconSize::XSmall)
                        .color(status.color)
                        .into_any_element()
                } else {
                    Indicator::dot(status.color).into_any_element()
                };
                let label = if status.busy {
                    LoadingLabel::new(status.text.clone())
                        .size(LabelSize::Small)
                        .color(status.color)
                        .into_any_element()
                } else {
                    Label::new(status.text.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .into_any_element()
                };
                h_flex()
                    .flex_none()
                    .gap(px(6.))
                    .child(indicator)
                    .child(label)
                    .into_any_element()
            })
            .collect();

        let corners = crate::window_frame::content_corners(window);
        h_flex()
            .id("title-bar")
            .flex_none()
            .w_full()
            .h(px(TITLE_BAR_HEIGHT))
            .rounded_tl(corners.top_left)
            .rounded_tr(corners.top_right)
            .bg(if is_active {
                colors.title_bar_background
            } else {
                colors.title_bar_inactive_background
            })
            .border_b_1()
            .border_color(colors.border_variant)
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, _| {
                    this.title_bar_drag_pending = event.click_count == 1;
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.title_bar_drag_pending = false),
            )
            .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, window, _| {
                if std::mem::take(&mut this.title_bar_drag_pending) {
                    platform::start_window_drag(window);
                }
            }))
            // Double-click follows the user's macOS setting (zoom or minimize);
            // on Linux it maximizes, and a right click opens the window menu.
            .on_click(|event, window, _| {
                if event.click_count() >= 2 {
                    if cfg!(target_os = "macos") {
                        window.titlebar_double_click();
                    } else {
                        window.zoom_window();
                    }
                }
            })
            .when(!cfg!(target_os = "macos"), |this| {
                this.on_mouse_down(MouseButton::Right, |event, window, _| {
                    window.show_window_menu(event.position)
                })
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    // The breadcrumb starts right after the traffic lights,
                    // which are hidden in full screen (and absent on Linux).
                    .pl(px(
                        if window.is_fullscreen() || !cfg!(target_os = "macos") {
                            12.
                        } else {
                            TRAFFIC_LIGHT_PADDING
                        },
                    ))
                    .pr(px(10.))
                    .gap(px(12.))
                    .children(self.render_dock_toggle(DockSide::Left, cx))
                    .child(div().flex_1().min_w(px(0.)).flex().child(breadcrumb))
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(12.))
                            .children(self.render_open_in_button(cx))
                            .children(plugin_statuses)
                            .children(status)
                            .children(self.render_update_chip(cx))
                            .when(
                                !self.workspaces.iter().all(|entry| entry.chats.is_empty()),
                                |this| {
                                    this.child(
                                        IconButton::new("reload-sessions", IconName::Refresh)
                                            .loading(self.reloading_sessions)
                                            .tooltip(Tooltip::with_keys(
                                                "Reload all open sessions",
                                                "⌘⇧R",
                                            ))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.reload_sessions(&ReloadSessions, window, cx)
                                            })),
                                    )
                                },
                            )
                            .when_some(self.active_chat.clone(), |this, chat| {
                                this.child(
                                    IconButton::new("session-tree", IconName::ListTree)
                                        .tooltip(Tooltip::with_keys("Session tree", "⌘⇧T"))
                                        .on_click(move |_, window, cx| {
                                            chat.update(cx, |chat, cx| chat.toggle_tree(window, cx))
                                        }),
                                )
                            })
                            .child({
                                let expanded = cx.global::<DetailsExpanded>().expanded;
                                IconButton::new(
                                    "toggle-details",
                                    if expanded {
                                        IconName::Eye
                                    } else {
                                        IconName::EyeOff
                                    },
                                )
                                .tooltip(Tooltip::with_keys(
                                    if expanded {
                                        "Collapse step details"
                                    } else {
                                        "Expand step details"
                                    },
                                    "⌘⇧E",
                                ))
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.toggle_details(&ToggleDetails, window, cx)
                                    },
                                ))
                            })
                            .child(
                                IconButton::new("open-settings", IconName::Settings)
                                    .toggle_state(self.settings_page.is_some())
                                    .tooltip(Tooltip::with_keys("Settings", "⌘,"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if this.settings_page.is_some() {
                                            this.close_settings(cx);
                                        } else {
                                            this.open_settings(&OpenSettings, window, cx);
                                        }
                                    })),
                            )
                            .children(self.render_dock_toggle(DockSide::Right, cx))
                            .when(!cfg!(target_os = "macos"), |this| {
                                this.child(
                                    IconButton::new("app-menu", IconName::Ellipsis)
                                        .toggle_state(self.app_menu.is_some())
                                        .tooltip(Tooltip::text("Settings and more"))
                                        .on_click(cx.listener(
                                            |this, event: &ClickEvent, _, cx| {
                                                // Below the button, right edges roughly aligned.
                                                let click = event.position();
                                                this.app_menu = Some(point(
                                                    click.x + px(14.),
                                                    click.y + px(18.),
                                                ));
                                                cx.notify();
                                            },
                                        )),
                                )
                            })
                            .children(render_window_controls(window)),
                    ),
            )
    }

    /// Title bar button for a dock, hidden while the dock holds no panels.
    pub(super) fn render_dock_toggle(
        &self,
        side: DockSide,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dock = self.docks.dock(side);
        if dock.panels.is_empty() {
            return None;
        }
        let (id, icon, title, keys) = match side {
            DockSide::Left => ("toggle-left-dock", IconName::PanelLeft, "Left panel", "⌘B"),
            DockSide::Right => (
                "toggle-right-dock",
                IconName::PanelRight,
                "Right panel",
                "⌘R",
            ),
        };
        Some(
            IconButton::new(id, icon)
                .toggle_state(dock.open)
                .tooltip(Tooltip::with_keys(title, keys))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let open = !this.docks.dock(side).open;
                    this.set_dock_open(side, open, cx);
                }))
                .into_any_element(),
        )
    }

    /// Zed-style: quiet while downloading, a button once the update is ready;
    /// while this build only watches upstream, a quiet marker.
    pub(super) fn render_update_chip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match AutoUpdater::global(cx).read(cx).status().clone() {
            UpdateStatus::Downloading(version) => Some(
                h_flex()
                    .flex_none()
                    .gap(px(6.))
                    .child(Spinner::new().size(IconSize::XSmall).color(Color::Muted))
                    .child(
                        Label::new(format!("Downloading {version}"))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .into_any_element(),
            ),
            UpdateStatus::Ready(version) => Some(
                Button::new("restart-to-update", "Restart to update")
                    .icon(IconName::Refresh)
                    .style(ButtonStyle::Tinted(TintColor::Accent))
                    .tooltip(Tooltip::text(format!("Pi GPUI {version} is downloaded")))
                    .on_click(cx.listener(|this, _, window, cx| this.restart_to_update(window, cx)))
                    .into_any_element(),
            ),
            UpdateStatus::Upstream { version, url } => {
                let chip = self
                    .update_chip(
                        "upstream-release",
                        format!("upstream {version}"),
                        false,
                        UpdatePopover::Upstream,
                        cx,
                    )
                    .tooltip(Tooltip::text(format!("Upstream {version}: {url}")));
                Some(self.with_update_popover(chip, UpdatePopover::Upstream, cx))
            }
            _ => None,
        }
    }

    pub(super) fn render_placeholder(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let no_workspaces = self.workspaces.is_empty();
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .child(
                Icon::new(if no_workspaces {
                    IconName::Folder
                } else {
                    IconName::Message
                })
                .size(IconSize::Large)
                .color(Color::Placeholder),
            )
            .child(
                Label::new(if no_workspaces {
                    "Add a project folder to get started"
                } else {
                    "Pick a session on the left or start a new one"
                })
                .color(Color::Muted),
            )
            .child(if no_workspaces {
                h_flex()
                    .gap(px(8.))
                    .child(
                        Button::new("placeholder-add-workspace", "Add project")
                            .icon(IconName::Plus)
                            .style(ButtonStyle::Filled)
                            .size(ButtonSize::Medium)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.prompt_add_workspace(&AddWorkspace, window, cx)
                            })),
                    )
                    .child(KeyHint::new("⌘O"))
            } else {
                h_flex()
                    .gap(px(6.))
                    .child(
                        Label::new("New session")
                            .size(LabelSize::Small)
                            .color(Color::Placeholder),
                    )
                    .child(KeyHint::new("⌘N"))
            })
    }
}

/// Minimize, maximize and close, when the app draws its own frame (Linux
/// without server-side decorations). The window manager draws them otherwise.
fn render_window_controls(window: &Window) -> Option<AnyElement> {
    if !matches!(
        window.window_decorations(),
        gpui::Decorations::Client { .. }
    ) {
        return None;
    }
    let controls = window.window_controls();
    let maximized = window.is_maximized();
    Some(
        h_flex()
            .flex_none()
            .gap(px(4.))
            .ml(px(4.))
            .when(controls.minimize, |this| {
                this.child(
                    IconButton::new("window-minimize", IconName::Dash)
                        .tooltip(Tooltip::text("Minimize"))
                        .on_click(|_, window, _| window.minimize_window()),
                )
            })
            .when(controls.maximize, |this| {
                this.child(
                    IconButton::new(
                        "window-maximize",
                        if maximized {
                            IconName::Restore
                        } else {
                            IconName::Maximize
                        },
                    )
                    .tooltip(Tooltip::text(if maximized {
                        "Restore"
                    } else {
                        "Maximize"
                    }))
                    .on_click(|_, window, _| window.zoom_window()),
                )
            })
            .child(
                IconButton::new("window-close", IconName::Close)
                    .tooltip(Tooltip::text("Close"))
                    .on_click(|_, window, _| window.remove_window()),
            )
            .into_any_element(),
    )
}
