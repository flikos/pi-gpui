//! Sessions: the sidebar rows, renaming, closing and deleting.

use super::*;

impl HubView {
    /// ⌘⇧R: every open session gets a fresh pi, so updated pi, extensions,
    /// skills and settings take effect without reopening each one.
    pub(super) fn reload_sessions(
        &mut self,
        _: &ReloadSessions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chats = self.open_chats();
        if chats.is_empty() || self.reloading_sessions {
            return;
        }
        let running = chats
            .iter()
            .filter(|chat| chat.read(cx).is_running())
            .count();
        if running == 0 {
            self.restart_sessions(cx);
            return;
        }
        let question = match running {
            1 => "pi is working in a session. Reload anyway?".to_string(),
            count => format!("pi is working in {count} sessions. Reload anyway?"),
        };
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &question,
            Some("Running work stops; the sessions themselves are saved."),
            &["Reload", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await.ok() == Some(0) {
                this.update(cx, |this, cx| this.restart_sessions(cx)).ok();
            }
        })
        .detach();
    }

    /// Checks pi again (it may have been updated), then restarts each open
    /// session with it.
    pub(super) fn restart_sessions(&mut self, cx: &mut Context<Self>) {
        self.reloading_sessions = true;
        let check = cx.background_spawn(async { pi::check_installation() });
        self._reload_task = cx.spawn(async move |this, cx| {
            let result = check.await;
            this.update(cx, |this, cx| {
                this.reloading_sessions = false;
                match result {
                    Ok(installation) => {
                        eprintln!(
                            "pi-gpui: reloading open sessions with pi {}",
                            installation.version
                        );
                        this.installation = InstallationState::Ready(installation.clone());
                        let chats = this.open_chats();
                        for chat in &chats {
                            chat.update(cx, |chat, cx| chat.restart(installation.clone(), cx));
                        }
                        this.notice = Some((
                            match chats.len() {
                                1 => "Reloaded 1 session.".to_string(),
                                count => format!("Reloaded {count} sessions."),
                            },
                            Color::Default,
                        ));
                        this.check_pi_updates(cx);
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

    /// Projects and their sessions, in whichever dock holds them.
    pub(super) fn render_sessions_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut workspaces = Vec::with_capacity(self.workspaces.len());
        for (index, entry) in self.workspaces.iter().enumerate() {
            workspaces.push(self.render_workspace(index, entry, cx));
        }
        v_flex()
            .size_full()
            .child(
                div()
                    .id("sidebar-scroll")
                    .when(
                        matches!(self.installation, InstallationState::Failed(_)),
                        |this| this.opacity(0.55),
                    )
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scrollbar()
                    .px(px(6.))
                    .pb(px(10.))
                    .children(workspaces),
            )
            .child(self.render_installation_status(cx))
            .into_any_element()
    }

    /// Session rows of a workspace in sidebar order: open chats that are not
    /// in the listing yet (new sessions), then the listing.
    pub(super) fn session_rows(&self, entry: &WorkspaceEntry, cx: &App) -> Vec<SessionRow> {
        let acp = sidebar_lists_acp(Settings::get(cx));
        // One shape for either store; only the source and keys differ.
        struct Listed {
            key: SessionKey,
            title: String,
            age: Option<String>,
            detail: Option<SharedString>,
        }
        let listed: Vec<Listed> = if acp {
            entry
                .acp_sessions
                .iter()
                .map(|session| Listed {
                    key: session.key(),
                    title: session.display_title(),
                    age: session.updated_at.map(store::relative_age),
                    detail: session.meta_label().map(SharedString::from),
                })
                .collect()
        } else {
            entry
                .sessions
                .iter()
                .map(|session| Listed {
                    key: SessionKey::pi(session.path.clone()),
                    title: session.title.clone(),
                    age: Some(store::relative_age(session.modified)),
                    detail: None,
                })
                .collect()
        };
        let mut rows = Vec::new();
        for chat in &entry.chats {
            let view = chat.view.read(cx);
            let key = view.session_key();
            let is_listed = key
                .as_ref()
                .is_some_and(|key| listed.iter().any(|session| &session.key == key));
            if !is_listed {
                rows.push(SessionRow {
                    id: ElementId::from(("open-chat", chat.view.entity_id())),
                    title: view.title(),
                    open_chat: Some(chat.view.clone()),
                    workspace: entry.path.clone(),
                    key,
                    age: None,
                    detail: None,
                    hidden: false,
                });
            }
        }
        for summary in &listed {
            let open = entry
                .chats
                .iter()
                .find(|chat| chat.view.read(cx).session_key().as_ref() == Some(&summary.key))
                .map(|chat| chat.view.clone());
            let title = open
                .as_ref()
                .map_or_else(|| summary.title.clone(), |view| view.read(cx).title());
            let is_active = open.is_some() && open == self.active_chat;
            rows.push(SessionRow {
                id: ElementId::Name(summary.key.stable_id().into()),
                title,
                open_chat: open,
                workspace: entry.path.clone(),
                key: Some(summary.key.clone()),
                age: summary.age.clone(),
                detail: summary.detail.clone(),
                // The session being worked on stays visible even if hidden.
                hidden: summary
                    .key
                    .pi_file()
                    .is_some_and(|file| self.hidden_sessions.contains(file))
                    && !is_active,
            });
        }
        rows
    }

    pub(super) fn is_pinned(&self, row: &SessionRow) -> bool {
        row.pi_file()
            .is_some_and(|file| self.pinned_sessions.contains(file))
    }

    /// ⌘1…⌘9: switches to the n-th open session tab.
    pub(super) fn select_session(
        &mut self,
        action: &SelectSession,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((_, view)) = self
            .tab_chats()
            .into_iter()
            .nth(action.index.saturating_sub(1))
        {
            self.activate(view, cx);
        }
    }

    pub(super) fn render_session_row(&self, row: SessionRow, cx: &mut Context<Self>) -> AnyElement {
        let is_active = row
            .open_chat
            .as_ref()
            .is_some_and(|view| self.active_chat.as_ref() == Some(view));
        let is_running = row
            .open_chat
            .as_ref()
            .is_some_and(|view| view.read(cx).is_running());
        let is_busy = row.pi_file().is_some_and(|file| {
            self.opening_session.as_deref() == Some(file) || self.renaming_sessions.contains(file)
        });

        // One small mark per row, in the same 12px slot: pi working, pi waiting
        // on an answer, a run that finished while the user was elsewhere.
        let chat_id = row.open_chat.as_ref().map(|view| view.entity_id());
        let marker = if is_busy {
            Spinner::new()
                .size(IconSize::XSmall)
                .color(Color::Muted)
                .into_any_element()
        } else if chat_id.is_some_and(|id| self.needs_input.contains(&id)) {
            Indicator::dot(Color::Accent).into_any_element()
        } else if is_running {
            Spinner::new()
                .size(IconSize::XSmall)
                .color(Color::Accent)
                .into_any_element()
        } else if chat_id.is_some_and(|id| self.unread.contains(&id)) {
            Indicator::dot(Color::Success).into_any_element()
        } else if row.open_chat.is_some() {
            Indicator::dot(Color::Muted).into_any_element()
        } else {
            div().into_any_element()
        };

        let renaming = self
            .renaming
            .as_ref()
            .filter(|renaming| renaming.matches(&row))
            .map(|renaming| renaming.input.clone());

        let on_click = {
            let workspace = row.workspace.clone();
            let open_chat = row.open_chat.clone();
            let key = row.key.clone();
            cx.listener(
                move |this, _: &ClickEvent, _, cx| match (&open_chat, &key) {
                    (Some(view), _) => this.activate(view.clone(), cx),
                    (None, Some(key)) => this.open_session(&workspace, key.clone(), cx),
                    (None, None) => {}
                },
            )
        };

        let title: AnyElement =
            match renaming {
                Some(input) => div()
                    .flex_1()
                    .key_context(RENAME_CONTEXT)
                    .on_action(
                        cx.listener(|this, _: &crate::chat::Submit, _, cx| this.commit_rename(cx)),
                    )
                    .on_action(cx.listener(|this, _: &CancelRename, window, cx| {
                        this.cancel_rename(window, cx)
                    }))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| this.commit_rename(cx)))
                    .child(input)
                    .into_any_element(),
                None => Label::new(row.title.clone())
                    .size(LabelSize::Small)
                    .color(if is_active {
                        Color::Default
                    } else if row.hidden {
                        Color::Placeholder
                    } else {
                        Color::Muted
                    })
                    .truncate()
                    .into_any_element(),
            };

        let menu_button = IconButton::new(
            ElementId::Name(format!("session-menu:{}", row.id).into()),
            IconName::Ellipsis,
        )
        .size(ButtonSize::Compact)
        .icon_size(IconSize::XSmall)
        .tooltip(Tooltip::text("More"))
        .on_click(cx.listener({
            let row = row.clone();
            move |this, _, window, cx| {
                this.session_menu = Some(SessionMenu {
                    row: row.clone(),
                    position: window.mouse_position(),
                });
                cx.notify();
            }
        }));
        let hide_button = row.pi_file().map(Path::to_path_buf).map(|file| {
            let hidden = self.hidden_sessions.contains(&file);
            IconButton::new(
                ElementId::Name(format!("session-hide:{}", row.id).into()),
                if hidden {
                    IconName::Eye
                } else {
                    IconName::EyeOff
                },
            )
            .size(ButtonSize::Compact)
            .icon_size(IconSize::XSmall)
            .tooltip(Tooltip::text(if hidden { "Show" } else { "Hide" }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_hidden(file.clone(), cx);
            }))
        });
        let close_button = row.open_chat.clone().map(|view| {
            IconButton::new(
                ElementId::Name(format!("session-close:{}", row.id).into()),
                IconName::Close,
            )
            .size(ButtonSize::Compact)
            .icon_size(IconSize::XSmall)
            .tooltip(Tooltip::with_optional_keys(
                "Close session",
                is_active.then(|| "⌘W".into()),
            ))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.confirm_close(view.clone(), window, cx);
            }))
        });
        // ⌘ held: one click moves the session to the Trash, no question asked.
        let quick_delete =
            (self.command_held && row.pi_file().is_some() && !is_running).then(|| {
                let row = row.clone();
                IconButton::new(
                    ElementId::Name(format!("session-delete:{}", row.id).into()),
                    IconName::Trash,
                )
                .size(ButtonSize::Compact)
                .icon_size(IconSize::XSmall)
                .icon_color(Color::Error)
                .tooltip(Tooltip::text("Move to Trash"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.delete_session(row.clone(), cx);
                }))
            });
        let hover_buttons = match quick_delete {
            Some(delete) => h_flex().child(delete),
            None => h_flex()
                .gap(px(2.))
                .children(hide_button)
                .child(menu_button)
                .children(close_button),
        };

        let item = ListItem::new(row.id.clone())
            .indent_level(1)
            .toggle_state(is_active)
            .start_slot(div().w(px(12.)).flex().justify_center().child(marker))
            .child(title)
            .on_click(on_click)
            .when_some(row.detail.clone(), |item, detail| {
                item.tooltip(Tooltip::text(detail))
            });
        item.when_some(row.age.clone(), |item, age| {
            item.end_slot(
                Label::new(age)
                    .size(LabelSize::XSmall)
                    .color(Color::Placeholder),
            )
        })
        .end_hover_slot(hover_buttons)
        .into_any_element()
    }

    pub(super) fn render_session_menu(
        &self,
        menu: &SessionMenu,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let row = menu.row.clone();
        let running = row
            .open_chat
            .as_ref()
            .is_some_and(|view| view.read(cx).is_running());
        let hidden = row
            .pi_file()
            .is_some_and(|file| self.hidden_sessions.contains(file));
        let pinned = self.is_pinned(&row);
        let pi_file = row.pi_file().map(Path::to_path_buf);
        // The agent owns an ACP session's title.
        let can_rename = pi_file.is_some()
            || row
                .open_chat
                .as_ref()
                .is_some_and(|view| !view.read(cx).is_acp());
        let item =
            |id: &'static str, icon: IconName, label: &'static str, color: Color, enabled: bool| {
                h_flex()
                    .id(id)
                    .h(px(28.))
                    .px(px(8.))
                    .gap(px(8.))
                    .rounded(px(5.))
                    .when(enabled, |this| {
                        this.cursor_pointer()
                            .hover(|style| style.bg(colors.element_hover))
                    })
                    .when(!enabled, |this| this.opacity(0.45))
                    .child(Icon::new(icon).size(IconSize::XSmall).color(color))
                    .child(Label::new(label).size(LabelSize::Small).color(color))
            };

        let rename = item(
            "menu-rename",
            IconName::Pencil,
            "Rename",
            Color::Default,
            can_rename,
        )
        .on_click(cx.listener({
            let row = row.clone();
            move |this, _, window, cx| {
                this.session_menu = None;
                this.start_rename(row.clone(), window, cx);
            }
        }));
        let has_file = pi_file.is_some();
        let pin = item(
            "menu-pin",
            IconName::Pin,
            if pinned { "Unpin" } else { "Pin" },
            Color::Default,
            has_file,
        )
        .on_click(cx.listener({
            let file = pi_file.clone();
            move |this, _, _, cx| {
                this.session_menu = None;
                if let Some(file) = &file {
                    this.toggle_pinned(file.clone(), cx);
                }
            }
        }));
        let hide = item(
            "menu-hide",
            if hidden {
                IconName::Eye
            } else {
                IconName::EyeOff
            },
            if hidden {
                "Show session"
            } else {
                "Hide session"
            },
            Color::Default,
            has_file,
        )
        .on_click(cx.listener({
            let file = pi_file.clone();
            move |this, _, _, cx| {
                this.session_menu = None;
                if let Some(file) = &file {
                    this.toggle_hidden(file.clone(), cx);
                }
            }
        }));
        let close = row.open_chat.clone().map(|view| {
            item(
                "menu-close",
                IconName::Close,
                "Close session",
                Color::Default,
                true,
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.session_menu = None;
                this.confirm_close(view.clone(), window, cx);
            }))
        });
        let delete = item(
            "menu-delete",
            IconName::Trash,
            "Delete…",
            Color::Error,
            has_file && !running,
        )
        .on_click(cx.listener({
            let row = row.clone();
            move |this, _, window, cx| {
                this.session_menu = None;
                this.confirm_delete(row.clone(), running, window, cx);
            }
        }));

        deferred(
            anchored().position(menu.position).child(
                v_flex()
                    .id("session-menu")
                    .w(px(190.))
                    .p(px(4.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.elevated_surface_background)
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.session_menu = None;
                        cx.notify();
                    }))
                    .child(rename)
                    .child(pin)
                    .child(hide)
                    .children(close)
                    .child(div().my(px(4.)).h(px(1.)).bg(colors.border_variant))
                    .child(delete),
            ),
        )
        .with_priority(1)
        .into_any_element()
    }

    pub(super) fn start_rename(
        &mut self,
        row: SessionRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| {
            let mut input = TextInput::single_line("Session name", cx);
            input.set_text(row.title.clone(), cx);
            input
        });
        window.focus(&input.read(cx).focus_handle(cx), cx);
        input.update(cx, |input, cx| input.select_all_text(cx));
        self.renaming = Some(Renaming { row, input });
        cx.notify();
    }

    pub(super) fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            self.focus_active_chat = true;
            window.refresh();
            cx.notify();
        }
    }

    /// Applies the name through pi: the open chat's process, or a short-lived
    /// pi process for a session that is not open.
    pub(super) fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else {
            return;
        };
        self.focus_active_chat = true;
        cx.notify();
        let name = renaming.input.read(cx).text().trim().to_string();
        let row = renaming.row;
        if name.is_empty() || name == row.title {
            return;
        }
        if let Some(view) = &row.open_chat {
            view.update(cx, |chat, _| chat.rename(&name));
            return;
        }
        let Some(file) = row.pi_file().map(Path::to_path_buf) else {
            return;
        };
        let InstallationState::Ready(installation) = &self.installation else {
            self.notice = Some((
                "pi is not ready yet; try again in a moment.".to_string(),
                Color::Warning,
            ));
            return;
        };
        let installation = installation.clone();
        self.renaming_sessions.insert(file.clone());
        let workspace = row.workspace.clone();
        let task = cx.background_spawn({
            let file = file.clone();
            let workspace = workspace.clone();
            async move {
                if let Some(holder) = store::foreign_lease_holder(&file) {
                    return Err(format!(
                        "This session is open in {holder}. Rename it there or close it first."
                    ));
                }
                pi::rename_session(installation, workspace, file, name).await
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.renaming_sessions.remove(&file);
                if let Err(error) = result {
                    this.notice = Some((
                        format!("Could not rename the session: {error}"),
                        Color::Warning,
                    ));
                }
                this.load_sessions(&workspace, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn toggle_hidden(&mut self, file: PathBuf, cx: &mut Context<Self>) {
        if !self.hidden_sessions.remove(&file) {
            self.hidden_sessions.insert(file);
        }
        self.save(cx);
        cx.notify();
    }

    /// Pinning keeps the session above its project's rows, also across restarts.
    pub(super) fn toggle_pinned(&mut self, file: PathBuf, cx: &mut Context<Self>) {
        if !self.pinned_sessions.remove(&file) {
            self.pinned_sessions.insert(file);
        }
        self.save(cx);
        cx.notify();
    }

    /// ⌘W: closes the session on screen.
    pub(super) fn close_active_chat(
        &mut self,
        _: &CloseChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.active_chat.clone() {
            self.confirm_close(view, window, cx);
        }
    }

    /// Closes every open session, asking first while pi is working in any.
    pub(super) fn confirm_close_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chats = self.open_chats();
        let running = chats
            .iter()
            .filter(|chat| chat.read(cx).is_running())
            .count();
        if running == 0 {
            for chat in &chats {
                self.close_chat(chat, cx);
            }
            return;
        }
        let question = match running {
            1 => "pi is working in a session. Close all anyway?".to_string(),
            count => format!("pi is working in {count} sessions. Close all anyway?"),
        };
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &question,
            Some("Closing stops the runs. The sessions themselves are kept."),
            &["Close All", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            this.update(cx, |this, cx| {
                for chat in &chats {
                    this.close_chat(chat, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Closes an open session, asking first while pi is working in it.
    pub(super) fn confirm_close(
        &mut self,
        view: Entity<ChatView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !view.read(cx).is_running() {
            self.close_chat(&view, cx);
            return;
        }
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &format!("Close \"{}\"?", store::one_line(&view.read(cx).title(), 60)),
            Some("pi is still working in this session. Closing it stops the run. The session itself is kept."),
            &["Close", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            this.update(cx, |this, cx| this.close_chat(&view, cx)).ok();
        })
        .detach();
    }

    /// Stops the session's pi (dropping the chat closes its stdin) and keeps
    /// the session file, so it can be opened again from the sidebar.
    pub(super) fn close_chat(&mut self, view: &Entity<ChatView>, cx: &mut Context<Self>) {
        let Some(index) = self
            .workspaces
            .iter()
            .position(|entry| entry.chats.iter().any(|chat| &chat.view == view))
        else {
            return;
        };
        let entry = &mut self.workspaces[index];
        let position = entry.chats.iter().position(|chat| &chat.view == view);
        entry.chats.retain(|chat| &chat.view != view);
        let workspace = entry.path.clone();
        if self.active_chat.as_ref() == Some(view) {
            // The neighbour in the same project takes its place, if any.
            let next = position.and_then(|position| {
                let chats = &self.workspaces[index].chats;
                chats
                    .get(position)
                    .or_else(|| chats.last())
                    .map(|chat| chat.view.clone())
            });
            match next {
                Some(next) => self.activate(next, cx),
                None => {
                    self.active_chat = None;
                    self.focus_active_chat = true;
                }
            }
        }
        // Closing the last chat in a worktree pi-gpui made settles the folder.
        if crate::worktree::is_managed(&workspace) && self.workspaces[index].chats.is_empty() {
            self.settle_worktree(workspace, cx);
        } else {
            // A session started here may have just been written; list it.
            self.load_sessions(&workspace, cx);
        }
        cx.notify();
    }

    /// A worktree chat was the last one in its folder: a clean worktree goes
    /// away with it, one with changes stays and says so. Its branch stays.
    pub(super) fn settle_worktree(&mut self, workspace: PathBuf, cx: &mut Context<Self>) {
        let folder = workspace.clone();
        let name = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let settling = cx.background_spawn(async move {
            if crate::worktree::is_dirty(&folder) {
                return Ok(false);
            }
            crate::worktree::remove(&folder, false).map(|_| true)
        });
        cx.spawn(async move |this, cx| {
            let settled = settling.await;
            this.update(cx, |this, cx| {
                match settled {
                    Ok(true) => {
                        this.remove_workspace(&workspace, cx);
                        this.notice = Some((
                            "Removed the worktree: it had no changes. Its branch stays."
                                .to_string(),
                            Color::Default,
                        ));
                    }
                    Ok(false) => {
                        this.notice = Some((
                            format!(
                                "Kept the worktree \"{name}\": it has changes. Its branch stays."
                            ),
                            Color::Warning,
                        ));
                    }
                    Err(error) => {
                        this.notice = Some((
                            format!("Could not remove the worktree: {error}"),
                            Color::Error,
                        ));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn confirm_delete(
        &mut self,
        row: SessionRow,
        running: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if running || row.pi_file().is_none() {
            return;
        }
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &format!("Delete \"{}\"?", store::one_line(&row.title, 60)),
            Some("The session file moves to the Trash, so it can still be restored from there."),
            &["Delete", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            this.update(cx, |this, cx| this.delete_session(row, cx))
                .ok();
        })
        .detach();
    }

    pub(super) fn delete_session(&mut self, row: SessionRow, cx: &mut Context<Self>) {
        let Some(file) = row.pi_file().map(Path::to_path_buf) else {
            return;
        };
        if let Some(holder) = store::foreign_lease_holder(&file) {
            self.notice = Some((
                format!("This session is open in {holder}. Close it there first."),
                Color::Warning,
            ));
            cx.notify();
            return;
        }
        // Close our pi process for it first (dropping the chat closes stdin).
        if let Some(view) = &row.open_chat {
            if self.active_chat.as_ref() == Some(view) {
                self.active_chat = None;
            }
            if let Some(entry) = self.entry_mut(&row.workspace) {
                entry.chats.retain(|chat| &chat.view != view);
            }
        }
        match platform::move_to_trash(&file) {
            Ok(()) => {
                self.hidden_sessions.remove(&file);
                self.pinned_sessions.remove(&file);
                self.save(cx);
            }
            Err(error) => {
                self.notice = Some((
                    format!("Could not delete the session: {error}"),
                    Color::Warning,
                ));
            }
        }
        self.load_sessions(&row.workspace, cx);
        cx.notify();
    }
}
