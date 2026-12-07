//! Keyboard and pointer actions outside the composer: the tree, forks, rows.

use super::*;
use crate::pi;

impl ChatView {
    /// Opens or closes the session tree (also from the title bar).
    pub fn toggle_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.capabilities.tree {
            return;
        }
        if self.tree.is_some() {
            self.close_tree(window, cx);
        } else {
            self.open_tree(window, cx);
        }
    }

    pub(super) fn toggle_tree_action(
        &mut self,
        _: &ToggleTree,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_tree(window, cx);
    }

    pub(super) fn open_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.capabilities.tree
            || !matches!(self.connection, Connection::Ready(_))
            || self.tree.is_some()
        {
            return;
        }
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.tree = Some(TreeView {
            lines: None,
            selected: 0,
            scroll: ScrollHandle::new(),
            scroll_to_selected: false,
            focus,
        });
        self.send_all([json!({ "type": "get_entries" })]);
        cx.notify();
    }

    pub(super) fn close_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree.take().is_some() {
            window.focus(&self.composer.read(cx).focus_handle(cx), cx);
            cx.notify();
        }
    }

    pub(super) fn tree_close(
        &mut self,
        _: &TreeClose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_tree(window, cx);
    }

    pub(super) fn select_tree_line(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(view) = &mut self.tree
            && let Some(lines) = &view.lines
            && index < lines.len()
        {
            view.selected = index;
            view.scroll_to_selected = true;
            cx.notify();
        }
    }

    pub(super) fn tree_target(
        &self,
        step: impl Fn(&[tree::TreeLine], usize) -> Option<usize>,
    ) -> Option<usize> {
        let view = self.tree.as_ref()?;
        step(view.lines.as_deref()?, view.selected)
    }

    pub(super) fn tree_up(&mut self, _: &TreeUp, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tree_target(|_, selected| selected.checked_sub(1)) {
            self.select_tree_line(index, cx);
        }
    }

    pub(super) fn tree_down(&mut self, _: &TreeDown, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tree_target(|_, selected| Some(selected + 1)) {
            self.select_tree_line(index, cx);
        }
    }

    pub(super) fn tree_first(&mut self, _: &TreeFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.select_tree_line(0, cx);
    }

    pub(super) fn tree_last(&mut self, _: &TreeLast, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tree_target(|lines, _| lines.len().checked_sub(1)) {
            self.select_tree_line(index, cx);
        }
    }

    pub(super) fn tree_previous_branch(
        &mut self,
        _: &TreePreviousBranch,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) =
            self.tree_target(|lines, selected| Some(tree::branch_start(lines, selected)))
        {
            self.select_tree_line(index, cx);
        }
    }

    pub(super) fn tree_next_branch(
        &mut self,
        _: &TreeNextBranch,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.tree_target(tree::next_branch) {
            self.select_tree_line(index, cx);
        }
    }

    pub(super) fn selected_tree_line(&self) -> Option<tree::TreeLine> {
        let view = self.tree.as_ref()?;
        view.lines.as_ref()?.get(view.selected).cloned()
    }

    pub(super) fn tree_go(&mut self, _: &TreeGo, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate_to_selected(false, window, cx);
    }

    pub(super) fn tree_go_with_summary(
        &mut self,
        _: &TreeGoWithSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_to_selected(true, window, cx);
    }

    /// Moves the session to the selected entry, as pi's `/tree` does: on a
    /// user message the session continues from before it and the message
    /// returns to the composer; on anything else it continues after it.
    pub(super) fn navigate_to_selected(
        &mut self,
        summarize: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(line) = self.selected_tree_line() else {
            return;
        };
        let previous_len = self.transcript.rows.len();
        self.navigate_to(&line, summarize);
        self.sync_list(previous_len, Vec::new());
        self.close_tree(window, cx);
    }

    /// Sends the move to `line`; the caller syncs the list for the notices.
    pub(super) fn navigate_to(&mut self, line: &tree::TreeLine, summarize: bool) {
        // Already there. A user message still moves: to before it.
        if line.current && line.kind != tree::NodeKind::User {
            return;
        }
        if !self.can_fork() {
            self.push_notice(
                Tone::Info,
                "Wait until pi is idle, then move in the tree.".to_string(),
            );
        } else if pi::bridge_extension().is_none() {
            self.push_notice(
                Tone::Error,
                "Moving in the tree needs the app's pi extension, which could not be written to the app data folder.".to_string(),
            );
        } else {
            let mut message = format!("/{} {}", pi::NAVIGATE_COMMAND, line.id);
            if summarize {
                message.push_str(" summarize");
            }
            match self.send(json!({ "type": "prompt", "message": message })) {
                Ok(id) => {
                    let text = (line.kind == tree::NodeKind::User).then(|| line.text.clone());
                    self.navigating = Some((id, text));
                }
                Err(error) => self.push_notice(Tone::Error, error),
            }
        }
    }

    /// What the "go back here" button of `row` moves to: your messages and
    /// pi's answers with text, the entries the tree shows. The last answer
    /// is where the session already is.
    pub(super) fn jump_kind(&self, row: usize) -> Option<tree::NodeKind> {
        match self.transcript.rows.get(row)? {
            Row::User { .. } => Some(tree::NodeKind::User),
            Row::Assistant { text, .. } if !text.trim().is_empty() => self.transcript.rows
                [row + 1..]
                .iter()
                .any(|later| {
                    matches!(
                        later,
                        Row::User { .. } | Row::Assistant { .. } | Row::Tool { .. }
                    )
                })
                .then_some(tree::NodeKind::Assistant),
            _ => None,
        }
    }

    /// Moves the session to the message in `row`, as picking it in the tree
    /// does: a user message returns to the composer and the session
    /// continues from before it; after an answer it continues from there.
    /// The branch that is left stays in the tree.
    pub(super) fn jump_to_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(kind) = self.jump_kind(row) else {
            return;
        };
        if !self.can_fork() {
            return;
        }
        let same_kind = |row: &Row| match (kind, row) {
            (tree::NodeKind::User, Row::User { .. }) => true,
            (tree::NodeKind::Assistant, Row::Assistant { text, .. }) => !text.trim().is_empty(),
            _ => false,
        };
        let text = match &self.transcript.rows[row] {
            Row::User { text, .. } => text.to_string(),
            Row::Assistant { text, .. } => text.clone(),
            _ => return,
        };
        self.jumping = Some(Jumping {
            kind,
            from_end: self.transcript.rows[row + 1..]
                .iter()
                .filter(|row| same_kind(row))
                .count(),
            text,
        });
        if let Err(error) = self.send(json!({ "type": "get_entries" })) {
            self.jumping = None;
            let previous_len = self.transcript.rows.len();
            self.push_notice(Tone::Error, error);
            self.sync_list(previous_len, Vec::new());
        }
        cx.notify();
    }

    /// Forks a new session from the selected user message.
    pub(super) fn tree_fork(&mut self, _: &TreeFork, window: &mut Window, cx: &mut Context<Self>) {
        let Some(line) = self.selected_tree_line() else {
            return;
        };
        if line.kind != tree::NodeKind::User || !self.can_fork() {
            return;
        }
        self.forking = Some(Forking::Switching { edit: true });
        if let Err(error) = self.send(json!({ "type": "fork", "entryId": line.id })) {
            self.forking = None;
            let previous_len = self.transcript.rows.len();
            self.push_notice(Tone::Error, error);
            self.sync_list(previous_len, Vec::new());
        }
        self.close_tree(window, cx);
    }

    /// Forks are possible only while pi is idle and the transcript is final.
    pub(super) fn can_fork(&self) -> bool {
        self.capabilities.fork
            && matches!(self.connection, Connection::Ready(_))
            && !self.is_running()
            && !self.loading_history
            && self.forking.is_none()
            && self.jumping.is_none()
            && !self.transcript.compacting
            && self.navigating.is_none()
    }

    /// Starts a fork at `row`: from a user message, the new session ends just
    /// before it and the message returns to the composer, like pi's `/fork`.
    /// From any other item, the new session keeps everything up to the end of
    /// that item's turn.
    pub(super) fn fork_from_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if !self.can_fork() {
            return;
        }
        let user_rows: Vec<usize> = self
            .transcript
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, Row::User { .. }))
            .map(|(index, _)| index)
            .collect();
        let (target, edit) = if matches!(self.transcript.rows.get(row), Some(Row::User { .. })) {
            (Some(row), true)
        } else {
            (user_rows.iter().copied().find(|index| *index > row), false)
        };
        let command = match target {
            Some(target) => {
                let Some(Row::User { text, .. }) = self.transcript.rows.get(target) else {
                    return;
                };
                let position = user_rows.iter().position(|index| *index == target);
                self.forking = Some(Forking::Resolving {
                    from_end: user_rows.len() - 1 - position.unwrap_or_default(),
                    text: text.to_string(),
                    edit,
                });
                json!({ "type": "get_fork_messages" })
            }
            // The last turn: the fork is a copy of the whole branch.
            None => {
                self.forking = Some(Forking::Switching { edit: false });
                json!({ "type": "clone" })
            }
        };
        if let Err(error) = self.send(command) {
            self.forking = None;
            let previous_len = self.transcript.rows.len();
            self.push_notice(Tone::Error, error);
            self.sync_list(previous_len, Vec::new());
        }
        cx.notify();
    }

    /// Maps the chosen user row to pi's entry id and sends `fork`. Rows are
    /// matched from the end (history before a compaction is not in the
    /// transcript) and checked by text.
    pub(super) fn continue_fork(&mut self, data: &Value) {
        let Some(Forking::Resolving {
            from_end,
            text,
            edit,
        }) = self.forking.take()
        else {
            return;
        };
        let messages: Vec<(&str, &str)> = data["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|message| {
                Some((
                    message["entryId"].as_str()?,
                    message["text"].as_str().unwrap_or_default(),
                ))
            })
            .collect();
        let same = |candidate: &str| candidate.trim() == text.trim();
        let expected = messages
            .len()
            .checked_sub(from_end + 1)
            .and_then(|index| messages.get(index))
            .filter(|(_, candidate)| same(candidate));
        let entry = expected
            .or_else(|| messages.iter().rev().find(|(_, candidate)| same(candidate)))
            .map(|(entry, _)| entry.to_string());
        let Some(entry) = entry else {
            self.push_notice(
                Tone::Error,
                "Could not fork: pi does not list this message as a fork point.".to_string(),
            );
            return;
        };
        self.forking = Some(Forking::Switching { edit });
        if let Err(error) = self.send(json!({ "type": "fork", "entryId": entry })) {
            self.forking = None;
            self.push_notice(Tone::Error, error);
        }
    }

    /// pi now runs the new session: reload its transcript and state.
    pub(super) fn finish_fork(&mut self, data: &Value, cx: &mut Context<Self>) {
        let Some(Forking::Switching { edit }) = self.forking.take() else {
            return;
        };
        if data["cancelled"].as_bool() == Some(true) {
            self.push_notice(
                Tone::Warning,
                "An extension cancelled the fork.".to_string(),
            );
            return;
        }
        let text = data["text"].as_str().unwrap_or_default().to_string();
        self.composer.update(cx, |composer, cx| {
            if edit && !text.is_empty() {
                composer.set_text(text, cx);
            } else {
                composer.clear(cx);
            }
        });
        let side_question = self.side_question.take();
        if let Some(question) = &side_question {
            // Named before the reload, so its get_state already reports the name.
            let name = format!("btw: {}", sessions::one_line(question, 40));
            self.rename(&name);
            self.session_name = Some(name);
        }
        self.reload_transcript(cx);
        if let Some(question) = side_question {
            self.send_prompt(&question, false, cx);
        }
    }

    /// Turns this freshly opened copy of a session into a side chat: pi clones
    /// the session (the original file is left alone), then `question` is asked
    /// in the clone.
    pub fn start_side_chat(&mut self, question: String, cx: &mut Context<Self>) {
        self.forking = Some(Forking::Switching { edit: false });
        self.side_question = Some(question);
        if let Err(error) = self.send(json!({ "type": "clone" })) {
            self.forking = None;
            self.side_question = None;
            self.push_notice(Tone::Error, error);
        }
        cx.notify();
    }

    pub(super) fn toggle_thought(&mut self, row: usize, thought: usize, cx: &mut Context<Self>) {
        let default = details_expanded(cx);
        if let Some(Row::Assistant {
            thought_overrides, ..
        }) = self.transcript.rows.get_mut(row)
        {
            let open = thought_overrides.get(&thought).copied().unwrap_or(default);
            thought_overrides.insert(thought, !open);
            self.list_state.splice(row..row + 1, 1);
            cx.notify();
        }
    }

    pub(super) fn toggle_tool(&mut self, row: usize, cx: &mut Context<Self>) {
        let default = details_expanded(cx);
        if let Some(Row::Tool { expanded, .. }) = self.transcript.rows.get_mut(row) {
            *expanded = Some(!expanded.unwrap_or(default));
            self.list_state.splice(row..row + 1, 1);
            cx.notify();
        }
    }

    pub(super) fn copy_selection(
        &mut self,
        _: &CopySelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(text) = self.selection.read(cx).selected_text() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
    }
}
