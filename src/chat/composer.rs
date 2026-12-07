//! The composer: sending a prompt, slash commands, and compaction.

use super::*;

impl ChatView {
    pub(super) fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        self.submit_with(false, window, cx);
    }

    /// Sends the composer. While pi works the message waits in the queue
    /// unless `steer`, which hands it to the running turn.
    pub(super) fn submit_with(&mut self, steer: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            let text = self.composer.read(cx).submit_text();
            if self.submit_to_dialog(&text, cx) {
                return;
            }
        }
        if let Some(file) = self
            .mention_matches(cx)
            .and_then(|(_, files)| files.get(self.mention_highlight).copied())
        {
            self.accept_mention(file, cx);
            return;
        }
        if let Some(&index) = self.slash_matches(cx).get(self.slash_highlight) {
            self.accept_slash(index, true, window, cx);
            return;
        }
        // Chips for pasted files and images become their paths here.
        let text = self.composer.read(cx).submit_text();
        let message = text.trim();
        if (message.is_empty() && self.review_comments.is_empty())
            || !matches!(self.connection, Connection::Ready(_))
        {
            return;
        }
        if self.transcript.compacting || self.navigating.is_some() {
            return;
        }
        if let Some((name, arguments)) =
            slash::parse(message).filter(|_| self.review_comments.is_empty())
        {
            let (name, arguments) = (name.to_string(), arguments.to_string());
            if self.run_builtin(&name, &arguments, window, cx) {
                self.composer.update(cx, |composer, cx| composer.clear(cx));
                cx.notify();
                return;
            }
        }

        let message = crate::diff::with_review(&self.review_comments, message);
        if self.is_running() && !steer {
            self.queued.push(message);
            self.review_comments.clear();
            self.composer.update(cx, |composer, cx| composer.clear(cx));
            cx.notify();
            return;
        }
        if self.send_prompt(&message, steer, cx) {
            self.review_comments.clear();
            self.composer.update(cx, |composer, cx| composer.clear(cx));
        }
        cx.notify();
    }

    /// Hands one message to pi; false when the write failed (the notice says why).
    pub(super) fn send_prompt(
        &mut self,
        message: &str,
        steer: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut command = json!({ "type": "prompt", "message": message });
        if steer {
            command["streamingBehavior"] = json!("steer");
        }
        let previous_len = self.transcript.rows.len();
        match self.send(command) {
            Ok(_) => {
                self.transcript.rows.push(Row::User {
                    at: Some(now_ms()),
                    text: SharedString::from(message.to_string()),
                    steering: steer,
                    images: attachments::image_paths_in(message)
                        .into_iter()
                        .map(Picture::File)
                        .collect(),
                });
                self.transcript.pending_prompt = true;
                // Sending is an explicit "show me the latest": re-enter follow mode.
                self.list_state.reset(self.transcript.rows.len());
                self.take_checkpoint(self.transcript.rows.len() - 1, cx);
                cx.emit(ChatEvent::Changed);
                true
            }
            Err(error) => {
                self.push_notice(Tone::Error, error);
                self.sync_list(previous_len, Vec::new());
                false
            }
        }
    }

    pub(super) fn cancel_run(
        &mut self,
        _: &CancelRun,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A permission request is the agent's question: reject it first.
        if self.permission.is_some() {
            self.cancel_permission(cx);
            return;
        }
        // Esc first dismisses the question pi waits on, then stops the run.
        if self.dialog.is_some() {
            self.cancel_dialog(cx);
            return;
        }
        self.request_abort(cx);
    }

    pub(super) fn request_abort(&mut self, cx: &mut Context<Self>) {
        if !self.transcript.running && !self.transcript.compacting {
            return;
        }
        if let Err(error) = self.send(json!({ "type": "abort" })) {
            let previous_len = self.transcript.rows.len();
            self.push_notice(Tone::Error, error);
            self.sync_list(previous_len, Vec::new());
            cx.notify();
        }
    }

    /// Matching commands while a `/name` is being typed in the composer.
    pub(super) fn slash_matches(&self, cx: &App) -> Vec<usize> {
        if self.tree.is_some() || self.model_picker.is_some() {
            return Vec::new();
        }
        let text = self.composer.read(cx).text();
        if self.slash_dismissed.as_ref() == Some(&text) {
            return Vec::new();
        }
        slash::typed_query(&text)
            .map(|query| slash::matching(&self.slash_commands, query))
            .unwrap_or_default()
    }

    pub(super) fn move_slash_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.slash_matches(cx).len();
        if count == 0 {
            cx.propagate();
            return;
        }
        self.slash_highlight =
            (self.slash_highlight as isize + delta).rem_euclid(count as isize) as usize;
        self.slash_scroll.scroll_to_item(self.slash_highlight);
        cx.notify();
    }

    pub(super) fn move_mention_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self
            .mention_matches(cx)
            .map_or(0, |(_, matches)| matches.len());
        if count == 0 {
            return;
        }
        self.mention_highlight =
            (self.mention_highlight as isize + delta).rem_euclid(count as isize) as usize;
        self.mention_scroll.scroll_to_item(self.mention_highlight);
        cx.notify();
    }

    pub(super) fn slash_up(&mut self, _: &SlashUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.slash_matches(cx).is_empty() {
            cx.propagate();
            return;
        }
        self.move_slash_highlight(-1, cx);
    }

    pub(super) fn slash_down(&mut self, _: &SlashDown, _: &mut Window, cx: &mut Context<Self>) {
        if self.slash_matches(cx).is_empty() {
            cx.propagate();
            return;
        }
        self.move_slash_highlight(1, cx);
    }

    pub(super) fn slash_complete(
        &mut self,
        _: &SlashComplete,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.slash_matches(cx).get(self.slash_highlight) {
            Some(&index) => self.accept_slash(index, false, window, cx),
            None => cx.propagate(),
        }
    }

    pub(super) fn slash_dismiss(
        &mut self,
        _: &SlashDismiss,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.slash_matches(cx).is_empty() {
            cx.propagate();
            return;
        }
        self.slash_dismissed = Some(self.composer.read(cx).text());
        self.composer
            .update(cx, |composer, _| composer.set_vertical_passthrough(false));
        cx.notify();
    }

    pub(super) fn mention_up(
        &mut self,
        _: &text_input::Up,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mention_matches(cx).is_none() {
            cx.propagate();
            return;
        }
        self.move_mention_highlight(-1, cx);
    }

    pub(super) fn mention_down(
        &mut self,
        _: &text_input::Down,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mention_matches(cx).is_none() {
            cx.propagate();
            return;
        }
        self.move_mention_highlight(1, cx);
    }

    /// Enter on a menu entry runs app commands whose arguments are optional;
    /// Tab, and every other command, completes the name so arguments can follow.
    pub(super) fn accept_slash(
        &mut self,
        index: usize,
        run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(command) = self.slash_commands.get(index).cloned() else {
            return;
        };
        let runs_now = run
            && command.source == slash::Source::App
            && command
                .arguments
                .is_none_or(|arguments| arguments.starts_with('['));
        if runs_now {
            self.composer.update(cx, |composer, cx| composer.clear(cx));
            self.run_builtin(&command.name, "", window, cx);
        } else {
            let text = format!("/{} ", command.name);
            self.composer
                .update(cx, |composer, cx| composer.set_text(text, cx));
        }
        cx.notify();
    }

    /// Runs one of the app's commands. `false` when `name` is not one of
    /// them: the text then goes to pi, which knows its own commands.
    pub(super) fn run_builtin(
        &mut self,
        name: &str,
        arguments: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // pi-only commands stay out of reach on an ACP agent: without a
        // built-in they go to the agent as a prompt, as its own commands do.
        if slash::pi_only(name) && !self.capabilities.pi_commands {
            return false;
        }
        let previous_len = self.transcript.rows.len();
        match name {
            "compact" => self.start_compaction(arguments),
            "tree" | "fork" => self.open_tree(window, cx),
            "btw" if arguments.trim().is_empty() => {
                self.push_notice(Tone::Info, "Usage: /btw <question>".to_string())
            }
            "btw" if self.session_file.is_none() => self.push_notice(
                Tone::Info,
                "Send a message first: /btw copies this session, and a new one has nothing to copy yet."
                    .to_string(),
            ),
            "btw" => cx.emit(ChatEvent::SideChat(arguments.to_string())),
            "clone" => {
                if self.can_fork() {
                    self.forking = Some(Forking::Switching { edit: false });
                    if let Err(error) = self.send(json!({ "type": "clone" })) {
                        self.forking = None;
                        self.push_notice(Tone::Error, error);
                    }
                } else {
                    self.push_notice(Tone::Info, "Wait until pi is idle, then clone.".to_string());
                }
            }
            "model" => self.toggle_model_picker(&ToggleModelPicker, window, cx),
            "login" => cx.emit(ChatEvent::Login {
                provider: Some(arguments.to_string())
                    .filter(|provider| !provider.trim().is_empty()),
            }),
            "logout" => cx.emit(ChatEvent::Login { provider: None }),
            "new" => cx.emit(ChatEvent::NewSession),
            "name" if arguments.is_empty() => {
                self.push_notice(Tone::Info, "Usage: /name <new session name>".to_string())
            }
            "name" => self.send_all([json!({ "type": "set_session_name", "name": arguments })]),
            "session" => {
                self.stats_notice = true;
                self.send_all([json!({ "type": "get_session_stats" })]);
            }
            "copy" => self.send_all([json!({ "type": "get_last_assistant_text" })]),
            "export" => self.send_all([json!({ "type": "export_html" })]),
            _ => return false,
        }
        self.sync_list(previous_len, Vec::new());
        true
    }

    /// ⌘⇧C and the composer button: `/compact` without instructions.
    pub(super) fn compact(&mut self, _: &Compact, _: &mut Window, cx: &mut Context<Self>) {
        if !self.can_compact() {
            return;
        }
        let previous_len = self.transcript.rows.len();
        self.start_compaction("");
        self.sync_list(previous_len, Vec::new());
        cx.notify();
    }

    pub(super) fn can_compact(&self) -> bool {
        self.capabilities.compact
            && matches!(self.connection, Connection::Ready(_))
            && !self.transcript.compacting
            && !self.is_running()
            && !self.loading_history
            && !self.transcript.rows.is_empty()
    }

    pub(super) fn start_compaction(&mut self, instructions: &str) {
        if !self.capabilities.compact || self.transcript.compacting {
            return;
        }
        if self.is_running() || self.loading_history {
            self.push_notice(
                Tone::Info,
                "Wait until pi finishes, then compact.".to_string(),
            );
            return;
        }
        let mut command = json!({ "type": "compact" });
        if !instructions.is_empty() {
            command["customInstructions"] = json!(instructions);
        }
        match self.send(command) {
            Ok(_) => {
                self.transcript.compacting = true;
                self.transcript.start_compaction();
            }
            Err(error) => self.push_notice(Tone::Error, error),
        }
    }

    /// Completes the running compaction row from a `compaction_end` result
    /// or the `compact` response, whichever comes first.
    pub(super) fn finish_summary(
        &mut self,
        new_state: SummaryState,
        result: &Value,
    ) -> Option<usize> {
        let index = self.transcript.finish_summary(new_state, result)?;
        self.list_state.splice(index..index + 1, 1);
        Some(index)
    }

    pub(super) fn toggle_summary(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(Row::Summary { expanded, .. }) = self.transcript.rows.get_mut(row) {
            *expanded = !*expanded;
            self.list_state.splice(row..row + 1, 1);
            cx.notify();
        }
    }
}
