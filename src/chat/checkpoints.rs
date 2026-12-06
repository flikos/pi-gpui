//! Checkpoints in the chat: a snapshot of the project before every prompt,
//! and "Restore files to here" on user messages (see `crate::checkpoint`).

use crate::checkpoint;

use super::*;

impl ChatView {
    /// The checkpoint ref of a user row, whether or not it exists.
    fn checkpoint_ref(&self, row: usize) -> Option<String> {
        let Some(Row::User { text, .. }) = self.transcript.rows.get(row) else {
            return None;
        };
        let occurrence = self.transcript.rows[..row]
            .iter()
            .filter(|earlier| matches!(earlier, Row::User { text: other, .. } if other == text))
            .count();
        let prefix = checkpoint::session_prefix(self.session_file.as_deref()?);
        Some(prefix + &checkpoint::message_key(text, occurrence))
    }

    /// The saved checkpoint of a user row.
    pub(super) fn saved_checkpoint(&self, row: usize) -> Option<String> {
        self.checkpoint_ref(row)
            .filter(|refname| self.checkpoints.contains(refname))
    }

    /// The checkpoint taken before the latest prompt, for the Changes panel.
    pub fn latest_checkpoint(&self) -> Option<String> {
        let last = self
            .transcript
            .rows
            .iter()
            .rposition(|row| matches!(row, Row::User { .. }))?;
        self.saved_checkpoint(last)
    }

    pub(super) fn load_checkpoints(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.session_file.clone() else {
            return;
        };
        let workspace = self.workspace.clone();
        let list = cx.background_spawn(async move {
            checkpoint::list(&workspace, &checkpoint::session_prefix(&file))
        });
        cx.spawn(async move |this, cx| {
            let found = list.await;
            this.update(cx, |this, cx| {
                this.checkpoints.extend(found);
                cx.emit(ChatEvent::Changed);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Snapshots the files for the user row just sent, in the background.
    pub(super) fn take_checkpoint(&mut self, row: usize, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let snapshot = cx.background_spawn(async move { checkpoint::snapshot(&workspace) });
        cx.spawn(async move |this, cx| {
            let commit = match snapshot.await {
                Ok(Some(commit)) => commit,
                Ok(None) => return,
                Err(error) => return eprintln!("crust: checkpoint failed: {error}"),
            };
            // Named now: a new session learns its file shortly after the first prompt.
            let Ok(Some((workspace, refname))) = this.update(cx, |this, _| {
                Some((this.workspace.clone(), this.checkpoint_ref(row)?))
            }) else {
                return;
            };
            let saved = cx
                .background_spawn(async move {
                    checkpoint::save(&workspace, &refname, &commit).map(|()| refname)
                })
                .await;
            match saved {
                Ok(refname) => {
                    this.update(cx, |this, cx| {
                        this.checkpoints.insert(refname);
                        cx.emit(ChatEvent::Changed);
                        cx.notify();
                    })
                    .ok();
                }
                Err(error) => eprintln!("crust: checkpoint failed: {error}"),
            }
        })
        .detach();
    }

    /// Counts what would change, then asks before restoring.
    pub(super) fn confirm_restore(
        &mut self,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.saved_checkpoint(row) else {
            return;
        };
        if self.is_running() {
            self.add_notice(
                Tone::Warning,
                "Stop pi before restoring files; it may be writing them.".into(),
                cx,
            );
            return;
        }
        let workspace = self.workspace.clone();
        let plan = cx.background_spawn({
            let target = target.clone();
            async move { checkpoint::plan(&workspace, &target).map(|plan| plan.len()) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let count = plan.await;
            let answer = this.update_in(cx, |this, window, cx| {
                let count = match count {
                    Ok(0) => {
                        this.add_notice(Tone::Info, "The files already match this message.".into(), cx);
                        return None;
                    }
                    Ok(count) => count,
                    Err(error) => {
                        this.add_notice(Tone::Error, format!("Could not read the checkpoint: {error}"), cx);
                        return None;
                    }
                };
                let files = if count == 1 { "1 file".to_string() } else { format!("{count} files") };
                let answers = vec!["Restore", "Cancel"];
                let fork_answer: Option<usize> = None;
                Some((
                    window.prompt(
                        gpui::PromptLevel::Warning,
                        "Restore files to before this message?",
                        Some(&format!(
                            "{files} will change back. Files created since then are deleted; ignored files stay. You can undo this."
                        )),
                        &answers,
                        cx,
                    ),
                    fork_answer,
                ))
            });
            let Ok(Some((answer, fork_answer))) = answer else {
                return;
            };
            let Ok(choice) = answer.await else {
                return;
            };
            let fork = Some(choice) == fork_answer;
            if choice == 0 || fork {
                this.update(cx, |this, cx| this.restore_to(row, &target, fork, cx)).ok();
            }
        })
        .detach();
    }

    fn restore_to(&mut self, row: usize, target: &str, fork: bool, cx: &mut Context<Self>) {
        // The transcript may have reloaded while the dialog was open: never restore another message's files.
        let (Some(target), Some(file)) = (
            self.saved_checkpoint(row).filter(|now| now == target),
            self.session_file.clone(),
        ) else {
            self.add_notice(
                Tone::Warning,
                "The chat changed meanwhile; nothing was restored.".into(),
                cx,
            );
            return;
        };
        if self.is_running() {
            self.add_notice(
                Tone::Warning,
                "Stop pi before restoring files; it may be writing them.".into(),
                cx,
            );
            return;
        }
        self.run_restore(target, file, false, cx);
        if fork {
            self.fork_from_row(row, cx);
        }
    }

    pub(super) fn undo_restore(&mut self, cx: &mut Context<Self>) {
        let (Some((_, before)), Some(file)) = (self.restore_undo.take(), self.session_file.clone())
        else {
            return;
        };
        self.run_restore(before, file, true, cx);
    }

    fn run_restore(
        &mut self,
        target: String,
        session_file: PathBuf,
        undoing: bool,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let undo_ref = checkpoint::session_prefix(&session_file) + "undo";
        let restore =
            cx.background_spawn(async move { checkpoint::restore(&workspace, &target, &undo_ref) });
        cx.spawn(async move |this, cx| {
            let result = restore.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok((count, before)) => {
                        let files = if count == 1 {
                            "1 file".to_string()
                        } else {
                            format!("{count} files")
                        };
                        if undoing {
                            this.add_notice(
                                Tone::Info,
                                format!("Undid the restore ({files})."),
                                cx,
                            );
                        } else {
                            this.add_notice(
                                Tone::Info,
                                format!("Restored {files} to before that message."),
                                cx,
                            );
                            this.restore_undo = Some((this.transcript.rows.len() - 1, before));
                        }
                    }
                    Err(error) => this.add_notice(
                        Tone::Error,
                        format!("Could not restore the files: {error}"),
                        cx,
                    ),
                }
                cx.emit(ChatEvent::FilesChanged);
            })
            .ok();
        })
        .detach();
    }

    fn add_notice(&mut self, tone: Tone, text: String, cx: &mut Context<Self>) {
        let previous_len = self.transcript.rows.len();
        self.push_notice(tone, text);
        self.sync_list(previous_len, Vec::new());
        cx.notify();
    }
}
