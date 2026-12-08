//! Projects and the chats opened in them.

use super::*;

impl HubView {
    pub(super) fn entry_mut(&mut self, workspace: &Path) -> Option<&mut WorkspaceEntry> {
        self.workspaces
            .iter_mut()
            .find(|entry| entry.path == workspace)
    }

    /// Handles a `pi-gpui://open` link (see `open_url.rs`): adds the project
    /// and opens the session, or a new one when the link names none.
    pub fn open_url(&mut self, url: &str, cx: &mut Context<Self>) {
        let request = crate::open_url::parse(url);
        let Some(workspace) = request
            .as_ref()
            .and_then(|request| PathBuf::from(&request.workspace).canonicalize().ok())
            .filter(|path| path.is_dir())
        else {
            self.notice = Some((
                format!("Cannot open {url}: no such project folder."),
                Color::Warning,
            ));
            cx.notify();
            return;
        };
        let session = request
            .and_then(|request| request.session)
            .map(PathBuf::from)
            .filter(|path| path.is_file());
        self.add_workspace(workspace.clone(), cx);
        self.save(cx);
        if matches!(self.installation, InstallationState::Checking) {
            self.pending_open = Some((workspace, session.map(SessionKey::Pi)));
            cx.notify();
            return;
        }
        match session {
            Some(session) => self.open_session(&workspace, SessionKey::Pi(session), cx),
            None => self.start_chat(&workspace, None, cx),
        }
    }

    pub(super) fn add_workspace(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let path = path.canonicalize().unwrap_or(path);
        if let Some(entry) = self.entry_mut(&path) {
            entry.expanded = true;
        } else {
            self.workspaces
                .push(WorkspaceEntry::new(path.clone(), true));
        }
        self.load_sessions(&path, cx);
    }

    pub(super) fn prompt_add_workspace(
        &mut self,
        _: &AddWorkspace,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // On macOS our own picker reuses one panel; gpui's builds a new one each
        // time and blocks the main thread while doing it.
        #[cfg(target_os = "macos")]
        let picker = platform::pick_folders("Add");
        #[cfg(not(target_os = "macos"))]
        let picker = {
            let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: false,
                directories: true,
                multiple: true,
                prompt: Some("Add".into()),
            });
            async move {
                match paths.await {
                    Ok(Ok(paths)) => Ok(paths),
                    Ok(Err(error)) => Err(error.to_string()),
                    Err(_) => Ok(None),
                }
            }
        };
        self._prompt_task = cx.spawn(async move |this, cx| {
            let selection = picker.await;
            this.update(cx, |this, cx| {
                match selection {
                    Ok(Some(paths)) => {
                        for path in paths {
                            this.add_workspace(path, cx);
                        }
                        this.save(cx);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        this.notice = Some((
                            format!("Could not open the folder picker: {error}"),
                            Color::Warning,
                        ));
                    }
                }
                cx.notify();
            })
            .ok();
        });
    }

    pub(super) fn remove_workspace(&mut self, workspace: &Path, cx: &mut Context<Self>) {
        let Some(index) = self
            .workspaces
            .iter()
            .position(|entry| entry.path == workspace)
        else {
            return;
        };
        if self.workspaces[index].has_running_chat(cx) {
            self.notice = Some((
                format!(
                    "Work is still running in \"{}\". Stop it before removing the project.",
                    self.workspaces[index].name
                ),
                Color::Warning,
            ));
            cx.notify();
            return;
        }
        // Dropping the chats closes their pi processes. Session files stay untouched.
        let removed = self.workspaces.remove(index);
        for chat in &removed.chats {
            let handle = chat.view.read(cx).handle().to_string();
            self.plugins
                .update(cx, |registry, cx| registry.session_closed(&handle, cx));
        }
        if let Some(active) = &self.active_chat
            && removed.chats.iter().any(|chat| chat.view == *active)
        {
            self.active_chat = None;
        }
        self.save(cx);
        cx.notify();
    }

    /// Moves a project to `target`'s place in the sidebar, like Zed does for
    /// dragged worktrees.
    pub(super) fn move_workspace(
        &mut self,
        workspace: &Path,
        target: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = self
            .workspaces
            .iter()
            .position(|entry| entry.path == workspace)
        else {
            return;
        };
        let target = target.min(self.workspaces.len() - 1);
        if from == target {
            return;
        }
        let entry = self.workspaces.remove(from);
        self.workspaces.insert(target, entry);
        self.save(cx);
        cx.notify();
    }

    pub(super) fn toggle_workspace(&mut self, workspace: &Path, cx: &mut Context<Self>) {
        let Some(entry) = self.entry_mut(workspace) else {
            return;
        };
        entry.expanded = !entry.expanded;
        // A failed ACP list retries when the project is unfolded again.
        let needs_load = entry.expanded
            && (entry.sessions_state == SessionsState::NotLoaded
                || (entry.acp_error.is_some() && !entry.refreshing));
        if needs_load {
            self.load_sessions(workspace, cx);
        }
        self.save(cx);
        cx.notify();
    }

    pub(super) fn load_sessions(&mut self, workspace: &Path, cx: &mut Context<Self>) {
        if sidebar_lists_acp(Settings::get(cx)) {
            self.load_acp_sessions(workspace, cx);
            return;
        }
        self.load_pi_sessions(workspace, cx);
    }

    /// The pi listing: the session files under the project's directories.
    fn load_pi_sessions(&mut self, workspace: &Path, cx: &mut Context<Self>) {
        let path = workspace.to_path_buf();
        let listing = cx.background_spawn({
            let path = path.clone();
            async move { store::list_sessions(&path, SESSIONS_PER_WORKSPACE) }
        });
        let task = cx.spawn(async move |this, cx| {
            let summaries = listing.await;
            this.update(cx, |this, cx| {
                if let Some(entry) = this.entry_mut(&path) {
                    entry.sessions = summaries;
                    entry.sessions_state = SessionsState::Loaded;
                    entry.refreshing = false;
                    cx.notify();
                }
            })
            .ok();
        });
        if let Some(entry) = self.entry_mut(workspace) {
            if entry.sessions_state == SessionsState::NotLoaded || entry.sessions.is_empty() {
                entry.sessions_state = SessionsState::Loading;
            }
            entry.refreshing = true;
            // Replacing the task cancels an older, possibly stale listing.
            entry._load_task = task;
        }
    }

    /// The ACP listing: a short-lived agent child runs `session/list` off the
    /// UI thread. Failures are shown in the sidebar, never as a broken list.
    fn load_acp_sessions(&mut self, workspace: &Path, cx: &mut Context<Self>) {
        let path = workspace.to_path_buf();
        let settings = Settings::get(cx).clone();
        let mut profiles = Vec::new();
        let mut errors = Vec::new();
        for profile in &settings.acp_profiles {
            let agent = profile.label();
            match acp::client::ConnectionProfile::from_profile(profile, Some(path.clone())) {
                Ok(connection) => profiles.push((agent, connection)),
                Err(error) => errors.push(format!("{agent}: {error}")),
            }
        }
        if profiles.is_empty() {
            let error = if errors.is_empty() {
                "No ACP profiles are configured: add one in Settings, Agent.".to_string()
            } else {
                errors.join("; ")
            };
            if let Some(entry) = self.entry_mut(&path) {
                entry.acp_sessions.clear();
                entry.acp_error = Some(error);
                entry.sessions_state = SessionsState::Loaded;
                entry.refreshing = false;
            }
            cx.notify();
            return;
        }
        let listing = cx.background_spawn({
            async move {
                let mut sessions = Vec::new();
                for (agent, profile) in profiles {
                    match acp::sessions::list_sessions(&profile, &agent, SESSIONS_PER_WORKSPACE) {
                        Ok(mut listed) => sessions.append(&mut listed),
                        Err(error) => {
                            errors.push(format!("Could not list {agent} sessions: {error}"))
                        }
                    }
                }
                sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
                sessions.truncate(SESSIONS_PER_WORKSPACE);
                (sessions, errors)
            }
        });
        let task = cx.spawn(async move |this, cx| {
            let result = listing.await;
            this.update(cx, |this, cx| {
                if let Some(entry) = this.entry_mut(&path) {
                    let (sessions, errors) = result;
                    eprintln!(
                        "pi-gpui: listed {} ACP session(s) in {}",
                        sessions.len(),
                        path.display()
                    );
                    for error in &errors {
                        eprintln!("pi-gpui: {error}");
                    }
                    entry.acp_sessions = sessions;
                    entry.acp_error = (!errors.is_empty()).then(|| errors.join("; "));
                    entry.sessions_state = SessionsState::Loaded;
                    entry.refreshing = false;
                    cx.notify();
                }
            })
            .ok();
        });
        if let Some(entry) = self.entry_mut(workspace) {
            if entry.sessions_state == SessionsState::NotLoaded || entry.acp_sessions.is_empty() {
                entry.sessions_state = SessionsState::Loading;
            }
            entry.refreshing = true;
            // Replacing the task cancels an older, possibly stale listing.
            entry._load_task = task;
        }
    }

    pub(super) fn new_chat(&mut self, _: &NewChat, _: &mut Window, cx: &mut Context<Self>) {
        let workspace = self
            .active_chat
            .as_ref()
            .map(|chat| chat.read(cx).workspace().to_path_buf())
            .or_else(|| self.workspaces.first().map(|entry| entry.path.clone()));
        match workspace {
            Some(workspace) => self.start_chat(&workspace, None, cx),
            None => {
                self.notice = Some(("Add a project first.".to_string(), Color::Warning));
                cx.notify();
            }
        }
    }

    /// ⌘⇧N: a chat in its own worktree, on a new branch, so its changes stay
    /// apart from the project's checkout. Made in the background.
    pub(super) fn new_worktree_chat(
        &mut self,
        _: &NewWorktreeChat,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self
            .active_chat
            .as_ref()
            .map(|chat| chat.read(cx).workspace().to_path_buf())
            .or_else(|| self.workspaces.first().map(|entry| entry.path.clone()));
        let Some(workspace) = workspace else {
            self.notice = Some(("Add a project first.".to_string(), Color::Warning));
            cx.notify();
            return;
        };
        // The chat's title is its first prompt: it names the branch.
        let prompt = self
            .active_chat
            .as_ref()
            .map(|chat| chat.read(cx).title())
            .unwrap_or_default();
        self.notice = Some(("Preparing a worktree…".to_string(), Color::Muted));
        cx.notify();
        let creating = cx.background_spawn({
            let workspace = workspace.clone();
            async move { crate::worktree::create(&workspace, &prompt) }
        });
        cx.spawn(async move |this, cx| {
            let created = creating.await;
            this.update(cx, |this, cx| match created {
                Ok(folder) => {
                    // add_workspace keeps the canonical path; start there too.
                    let folder = folder.canonicalize().unwrap_or(folder);
                    this.notice = None;
                    this.add_workspace(folder.clone(), cx);
                    this.save(cx);
                    this.start_chat(&folder, None, cx);
                }
                Err(error) => {
                    this.notice = Some((
                        format!("Could not create the worktree: {error}"),
                        Color::Error,
                    ));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Activates an already open chat for `session`, otherwise opens it with
    /// the backend that owns it: pi (after the lease check) or the ACP agent.
    pub(super) fn open_session(
        &mut self,
        workspace: &Path,
        session: SessionKey,
        cx: &mut Context<Self>,
    ) {
        let existing = self.entry_mut(workspace).and_then(|entry| {
            entry
                .chats
                .iter()
                .find(|chat| chat.view.read(cx).session_key().as_ref() == Some(&session))
                .map(|chat| chat.view.clone())
        });
        if let Some(view) = existing {
            self.activate(view, cx);
            return;
        }

        let file = match session {
            SessionKey::Pi(file) => file,
            other => {
                // The agent owns the session; loading it is the chat's job.
                self.start_chat_with(workspace, Some(other), true, cx);
                return;
            }
        };

        self.opening_session = Some(file.clone());
        cx.notify();
        let workspace = workspace.to_path_buf();
        let lease_file = file.clone();
        let lease = cx.background_spawn(async move { store::foreign_lease_holder(&lease_file) });
        let session = file;
        self._open_task = cx.spawn(async move |this, cx| {
            let holder = lease.await;
            this.update(cx, |this, cx| {
                this.opening_session = None;
                match holder {
                Some(holder) => {
                    this.notice = Some((format!(
                        "This session is open in {holder}. Close it there first: pi does not protect a session file from two writers."
                    ), Color::Warning));
                    cx.notify();
                }
                None => {
                    this.start_chat(&workspace, Some(SessionKey::Pi(session)), cx);
                }
                }
            })
            .ok();
        });
    }

    pub(super) fn start_chat(
        &mut self,
        workspace: &Path,
        session: Option<SessionKey>,
        cx: &mut Context<Self>,
    ) {
        self.start_chat_with(workspace, session, true, cx);
    }

    /// Starts the backend for a session; `activate` shows it in the main area.
    pub(super) fn start_chat_with(
        &mut self,
        workspace: &Path,
        session: Option<SessionKey>,
        activate: bool,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ChatView>> {
        let installation = match &self.installation {
            InstallationState::Ready(installation) => installation.clone(),
            // An ACP chat never runs pi, so a missing pi cannot block it.
            _ if crate::agent::BackendProfile::choose(Settings::get(cx), session.as_ref())
                .is_acp() =>
            {
                let settings = Settings::get(cx);
                let label = crate::agent::BackendProfile::choose(settings, session.as_ref())
                    .label()
                    .to_string();
                let executable = settings
                    .acp_profile(&label)
                    .or_else(|| settings.active_acp_profile())
                    .map(|profile| PathBuf::from(&profile.command))
                    .unwrap_or_default();
                pi::Installation {
                    executable,
                    version: pi::MIN_PI,
                }
            }
            InstallationState::Checking => {
                self.notice = Some((
                    "pi is still being checked, try again in a moment.".to_string(),
                    Color::Warning,
                ));
                cx.notify();
                return None;
            }
            InstallationState::Failed(_) => {
                self.notice = Some((
                    "pi is not ready: see the steps in the main area.".to_string(),
                    Color::Warning,
                ));
                cx.notify();
                return None;
            }
        };
        let workspace_path = workspace.to_path_buf();
        let plugins = self.plugins.clone();
        let reveal = self
            .pending_reveal
            .take_if(|(file, _)| {
                session.as_ref().and_then(SessionKey::pi_file) == Some(file.as_path())
            })
            .map(|(_, line)| line);
        let view = cx.new(|cx| ChatView::new(workspace_path, session, installation, plugins, cx));
        if let Some(line) = reveal {
            view.update(cx, |view, cx| view.reveal_line(line, cx));
        }
        let subscription = cx.subscribe(&view, Self::on_chat_event);
        let entry = self.entry_mut(workspace)?;
        entry.expanded = true;
        entry.chats.push(OpenChat {
            view: view.clone(),
            _subscription: subscription,
        });
        self.report_session_state(&view, cx);
        if activate {
            self.activate(view.clone(), cx);
        } else {
            cx.notify();
        }
        Some(view)
    }

    pub(super) fn render_workspace(
        &self,
        index: usize,
        entry: &WorkspaceEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = entry.path.clone();
        // Keyed by path, not position, so hover and tooltip state follow a
        // project when it is dragged to another place.
        let workspace_id =
            |kind: &str| ElementId::Name(format!("{kind}:{}", entry.path.display()).into());
        let running = entry.has_running_chat(cx);
        let status: Option<AnyElement> = if entry.refreshing {
            Some(Spinner::new().size(IconSize::XSmall).into_any_element())
        } else if running {
            Some(Indicator::dot(Color::Accent).into_any_element())
        } else {
            None
        };
        let (chevron, folder) = if entry.expanded {
            (IconName::ChevronDown, IconName::FolderOpen)
        } else {
            (IconName::ChevronRight, IconName::Folder)
        };

        let row_actions = h_flex()
            .gap(px(2.))
            .child(
                IconButton::new(("new-chat", index), IconName::Plus)
                    .size(ButtonSize::Compact)
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::with_keys("New session", "⌘N"))
                    .on_click(cx.listener({
                        let path = path.clone();
                        move |this, _, _, cx| this.start_chat(&path, None, cx)
                    })),
            )
            .child(
                IconButton::new(("remove-workspace", index), IconName::Close)
                    .size(ButtonSize::Compact)
                    .icon_size(IconSize::XSmall)
                    .disabled(running)
                    .tooltip(Tooltip::text(if running {
                        "Work is running: stop it first"
                    } else {
                        "Remove from list"
                    }))
                    .on_click(cx.listener({
                        let path = path.clone();
                        move |this, _, _, cx| this.remove_workspace(&path, cx)
                    })),
            );

        let header = ListItem::new(workspace_id("workspace"))
            .start_slot(
                h_flex()
                    .gap(px(4.))
                    .child(
                        Icon::new(chevron)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(Icon::new(folder).size(IconSize::Small).color(Color::Muted)),
            )
            .child(
                Label::new(entry.name.clone())
                    .size(LabelSize::Small)
                    .weight(FontWeight::MEDIUM)
                    .truncate(),
            )
            .when_some(status, |this, status| this.end_slot(status))
            .end_hover_slot(row_actions)
            .tooltip(Tooltip::text(path.display().to_string()))
            .on_click(cx.listener({
                let path = path.clone();
                move |this, _, _, cx| this.toggle_workspace(&path, cx)
            }));

        let mut rows = Vec::new();
        if entry.expanded {
            let all = self.session_rows(entry, cx);
            let hidden_count = all.iter().filter(|row| row.hidden).count();
            let show_hidden = self.show_hidden.contains(&entry.path);
            // Pinned sessions of this project, in a small group above its rows.
            let (pinned, rest): (Vec<SessionRow>, Vec<SessionRow>) = all
                .into_iter()
                .filter(|row| show_hidden || !row.hidden)
                .partition(|row| self.is_pinned(row));
            let empty = pinned.is_empty() && rest.is_empty();
            if !pinned.is_empty() {
                rows.push(
                    div()
                        .id(("pinned-group", index))
                        .h(px(24.))
                        .pl(px(26.))
                        .gap(px(4.))
                        .flex()
                        .items_center()
                        .child(
                            Icon::new(IconName::Pin)
                                .size(IconSize::XSmall)
                                .color(Color::Placeholder),
                        )
                        .child(
                            Label::new("Pinned")
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder),
                        )
                        .into_any_element(),
                );
                for row in pinned {
                    rows.push(self.render_session_row(row, cx));
                }
            }
            for row in rest {
                rows.push(self.render_session_row(row, cx));
            }
            if hidden_count > 0 {
                let label = if show_hidden {
                    "Hide hidden sessions".to_string()
                } else if hidden_count == 1 {
                    "1 hidden session".to_string()
                } else {
                    format!("{hidden_count} hidden sessions")
                };
                rows.push(
                    ListItem::new(("show-hidden", index))
                        .indent_level(1)
                        .start_slot(
                            div().w(px(12.)).flex().justify_center().child(
                                Icon::new(if show_hidden {
                                    IconName::Eye
                                } else {
                                    IconName::EyeOff
                                })
                                .size(IconSize::XSmall)
                                .color(Color::Placeholder),
                            ),
                        )
                        .child(
                            Label::new(label)
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder),
                        )
                        .on_click(cx.listener({
                            let path = path.clone();
                            move |this, _, _, cx| {
                                if !this.show_hidden.remove(&path) {
                                    this.show_hidden.insert(path.clone());
                                }
                                cx.notify();
                            }
                        }))
                        .into_any_element(),
                );
            }
            let acp_error = (sidebar_lists_acp(Settings::get(cx)))
                .then_some(entry.acp_error.as_ref())
                .flatten();
            if empty && acp_error.is_none() {
                let placeholder = match entry.sessions_state {
                    SessionsState::Loaded => h_flex().child(
                        Label::new("No sessions yet")
                            .size(LabelSize::Small)
                            .color(Color::Placeholder),
                    ),
                    SessionsState::Loading | SessionsState::NotLoaded => h_flex()
                        .gap(px(6.))
                        .child(Spinner::new().size(IconSize::XSmall))
                        .child(LoadingLabel::new("Loading sessions…").size(LabelSize::Small)),
                };
                rows.push(
                    div()
                        .id(("sessions-placeholder", index))
                        .h(px(26.))
                        .pl(px(26.))
                        .flex()
                        .items_center()
                        .child(placeholder)
                        .into_any_element(),
                );
            }
            if let Some(error) = acp_error {
                rows.push(
                    div()
                        .id(("sessions-error", index))
                        .h(px(26.))
                        .pl(px(26.))
                        .pr(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .tooltip(Tooltip::text(error.clone()))
                        .child(
                            Icon::new(IconName::Warning)
                                .size(IconSize::XSmall)
                                .color(Color::Warning),
                        )
                        .child(
                            Label::new(store::one_line(error, 34))
                                .size(LabelSize::XSmall)
                                .color(Color::Warning)
                                .truncate(),
                        )
                        .into_any_element(),
                );
            }
        }

        let dragged = DraggedWorkspace {
            path: path.clone(),
            name: entry.name.clone(),
            index,
        };
        let header = div()
            .id(workspace_id("workspace-drag"))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .child(header);

        let drop_target = cx.theme().colors.text_accent.opacity(0.12);
        v_flex()
            .id(workspace_id("workspace-block"))
            .mb(px(2.))
            .rounded(px(5.))
            .drag_over::<DraggedWorkspace>(move |style, dragged, _, _| {
                if dragged.index == index {
                    style
                } else {
                    style.bg(drop_target)
                }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedWorkspace, _, cx| {
                this.move_workspace(&dragged.path, index, cx);
            }))
            .child(header)
            .children(rows)
            .into_any_element()
    }
}
