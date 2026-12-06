//! Prompt stash: ⌘S puts the draft aside (`stash.json` in the app data
//! folder, shared by every chat) and the composer's stash button brings it back.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;

const MAX_ENTRIES: usize = 50;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct StashEntry {
    pub text: String,
    /// When it was stashed, Unix ms.
    pub at: i64,
}

fn stash_path() -> Option<PathBuf> {
    Some(crate::sessions::app_data_directory()?.join("stash.json"))
}

pub(super) fn load() -> Vec<StashEntry> {
    let Some(bytes) = stash_path().and_then(|path| std::fs::read(path).ok()) else {
        return Vec::new();
    };
    parse(&serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn parse(value: &Value) -> Vec<StashEntry> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            Some(StashEntry {
                text: entry["text"].as_str()?.to_string(),
                at: entry["at"].as_i64().unwrap_or(0),
            })
        })
        .take(MAX_ENTRIES)
        .collect()
}

fn save(entries: &[StashEntry]) -> Result<(), String> {
    let path = stash_path().ok_or("no app data folder")?;
    let value = Value::Array(
        entries
            .iter()
            .map(|entry| json!({ "text": entry.text, "at": entry.at }))
            .collect(),
    );
    crate::hub::write_atomically(&path, &value)
}

/// Newest first, without an older copy of the same text, at most 50.
fn push(entries: &mut Vec<StashEntry>, entry: StashEntry) {
    entries.retain(|existing| existing.text != entry.text);
    entries.insert(0, entry);
    entries.truncate(MAX_ENTRIES);
}

impl ChatView {
    /// ⌘S in the composer.
    pub(super) fn stash_draft(
        &mut self,
        _: &StashDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composer = self.composer.read(cx);
        if !composer.focus_handle(cx).is_focused(window) {
            cx.propagate();
            return;
        }
        let text = composer.submit_text();
        if text.trim().is_empty() {
            return;
        }
        let mut entries = load();
        push(&mut entries, StashEntry { text, at: now_ms() });
        if self.write_stash(entries, cx) {
            self.composer.update(cx, |composer, cx| composer.clear(cx));
        }
    }

    /// Saves the stash; on failure the draft stays and a notice says why.
    fn write_stash(&mut self, entries: Vec<StashEntry>, cx: &mut Context<Self>) -> bool {
        match save(&entries) {
            Ok(()) => {
                self.stash = entries;
                cx.notify();
                true
            }
            Err(error) => {
                let previous_len = self.transcript.rows.len();
                self.push_notice(Tone::Error, format!("Could not save the stash: {error}"));
                self.sync_list(previous_len, Vec::new());
                cx.notify();
                false
            }
        }
    }

    /// Where the shown entry `index` is in the file now; another chat may have changed it.
    fn locate(&self, entries: &[StashEntry], index: usize) -> Option<usize> {
        let shown = self.stash.get(index)?;
        entries.iter().position(|entry| entry == shown)
    }

    /// Puts a stashed draft back; a draft in the composer takes its place in the stash.
    fn restore_stashed(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mut entries = load();
        let Some(index) = self.locate(&entries, index) else {
            return;
        };
        let entry = entries.remove(index);
        let draft = self.composer.read(cx).submit_text();
        if !draft.trim().is_empty() {
            push(
                &mut entries,
                StashEntry {
                    text: draft,
                    at: now_ms(),
                },
            );
        }
        if self.write_stash(entries, cx) {
            self.stash_open = false;
            self.composer
                .update(cx, |composer, cx| composer.set_text(entry.text, cx));
            window.focus(&self.composer.read(cx).focus_handle(cx), cx);
        }
    }

    fn delete_stashed(&mut self, index: usize, cx: &mut Context<Self>) {
        let mut entries = load();
        if let Some(index) = self.locate(&entries, index) {
            entries.remove(index);
            self.write_stash(entries, cx);
        }
        if self.stash.is_empty() {
            self.stash_open = false;
        }
    }

    /// The stash button, shown while anything is stashed.
    pub(super) fn render_stash_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.stash.is_empty() {
            return None;
        }
        Some(
            IconButton::new("stash", IconName::Archive)
                .icon_size(IconSize::Medium)
                .toggle_state(self.stash_open)
                .tooltip(Tooltip::with_keys(
                    format!("Stashed drafts ({})", self.stash.len()),
                    "⌘S",
                ))
                .on_click(cx.listener(|this, _, _, cx| {
                    // Other chats may have stashed since.
                    this.stash = load();
                    this.stash_open = !this.stash_open && !this.stash.is_empty();
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// The stash list, over the composer. Rendered at the chat's root: inside
    /// the composer's row it would be drawn but get no clicks.
    pub(super) fn render_stash_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.stash_open {
            return None;
        }
        let colors = cx.theme().colors.clone();
        let menu = {
            let rows = self.stash.iter().enumerate().map(|(index, entry)| {
                h_flex()
                    .id(("stashed", index))
                    .group("stashed")
                    .h(px(34.))
                    .pl(px(10.))
                    .pr(px(4.))
                    .gap(px(8.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|style| style.bg(colors.element_hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.restore_stashed(index, window, cx)
                    }))
                    .child(
                        div().flex_1().min_w(px(0.)).child(
                            Label::new(entry.text.clone())
                                .size(LabelSize::Small)
                                .truncate(),
                        ),
                    )
                    .child(
                        Label::new(format_time(entry.at, false))
                            .size(LabelSize::XSmall)
                            .color(Color::Placeholder),
                    )
                    .child(
                        IconButton::new(("stashed-delete", index), IconName::Trash)
                            .size(ButtonSize::Compact)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Delete"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.delete_stashed(index, cx)
                            })),
                    )
            });
            v_flex()
                .id("stash-menu")
                .absolute()
                .left(px(16.))
                .bottom(px(92.))
                .w(px(420.))
                .p(px(6.))
                .rounded(px(12.))
                .bg(crate::ui::overlay_background(&colors))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.stash_open = false;
                    cx.notify();
                }))
                .child(
                    div().px(px(10.)).pt(px(4.)).pb(px(6.)).child(
                        Label::new("Stashed drafts")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                )
                .child(
                    div()
                        .id("stash-list")
                        .max_h(px(320.))
                        .overflow_y_scroll()
                        .children(rows),
                )
        };
        Some(menu.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_first_without_duplicates_and_capped() {
        let entry = |text: &str| StashEntry {
            text: text.into(),
            at: 0,
        };
        let mut entries = vec![entry("a"), entry("b")];
        push(&mut entries, entry("b"));
        assert_eq!(entries, [entry("b"), entry("a")]);
        for number in 0..60 {
            push(&mut entries, entry(&number.to_string()));
        }
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert_eq!(entries[0].text, "59");
        let saved = json!([{ "text": "x", "at": 5 }, { "nope": 1 }]);
        assert_eq!(
            parse(&saved),
            [StashEntry {
                text: "x".into(),
                at: 5
            }]
        );
    }
}
