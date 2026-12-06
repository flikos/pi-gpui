//! `@` file mentions in the composer, as in pi's terminal UI: typing `@`
//! opens a menu of project files and inserts `@path`.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};

use super::*;

const MAX_RESULTS: usize = 50;
/// Bound for the folder walk outside git.
const MAX_WALKED_FILES: usize = 20_000;
const SKIPPED_FOLDERS: [&str; 3] = [".git", "node_modules", "target"];

/// Project files per workspace, so a new chat shows them at once.
static CACHE: LazyLock<Mutex<HashMap<PathBuf, Arc<Vec<String>>>>> = LazyLock::new(Default::default);

/// The `@query` the caret is in: the `@` starts a word and the query has no spaces.
pub(super) fn typed_query(text: &str, cursor: usize) -> Option<(usize, &str)> {
    let before = text.get(..cursor)?;
    let at = before.rfind('@')?;
    let query = &before[at + 1..];
    let starts_word = before[..at]
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace);
    (starts_word && !query.contains(char::is_whitespace)).then_some((at, query))
}

/// Subsequence match, case-insensitive. Higher is better: runs of letters,
/// matches at word starts and in the file name count extra.
/// `query` is already lowercase.
fn score(path: &str, query: &str) -> Option<i32> {
    // Most paths miss: reject them without allocating (runs per keystroke over every file).
    let mut lowered = path
        .chars()
        .map(|character| character.to_lowercase().next().unwrap_or(character));
    if !query
        .chars()
        .all(|wanted| lowered.any(|character| character == wanted))
    {
        return None;
    }
    let path_lower = path.to_lowercase();
    let name_start = path_lower.rfind('/').map_or(0, |slash| slash + 1);
    let mut characters = path_lower.char_indices().peekable();
    let mut total = 0;
    let mut previous: Option<usize> = None;
    for wanted in query.chars() {
        let (index, _) = characters.find(|(_, character)| *character == wanted)?;
        total += 1;
        if previous.is_some_and(|previous| path_lower[previous..index].chars().count() == 1) {
            total += 5;
        }
        let before = path_lower[..index].chars().next_back();
        if before.is_none_or(|character| "/\\_-. ".contains(character)) {
            total += 8;
        }
        if index >= name_start {
            total += 2;
        }
        previous = Some(index);
    }
    if path_lower[name_start..].contains(query) {
        total += 20;
    }
    Some(total)
}

/// Indices of the best matches, best first; shorter paths win ties.
pub(super) fn matching(files: &[String], query: &str) -> Vec<usize> {
    if query.is_empty() {
        return (0..files.len().min(MAX_RESULTS)).collect();
    }
    let query = query.to_lowercase();
    let mut ranked: Vec<(i32, usize)> = files
        .iter()
        .enumerate()
        .filter_map(|(index, path)| Some((score(path, &query)?, index)))
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(files[a.1].len().cmp(&files[b.1].len()))
            .then(a.1.cmp(&b.1))
    });
    ranked
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, index)| index)
        .collect()
}

/// What goes into the message: `@path`, quoted when it has spaces (pi's TUI does the same).
pub(super) fn mention(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}\" ")
    } else {
        format!("@{path} ")
    }
}

/// Tracked and untracked (not ignored) files from git, or a bounded walk.
fn list_files(root: &Path) -> Vec<String> {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args(["ls-files", "--cached", "--others", "--exclude-standard"])
        .stdin(Stdio::null())
        .output();
    if let Ok(output) = output
        && output.status.success()
    {
        let mut files: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        files.sort();
        files.dedup();
        return files;
    }
    let mut files = Vec::new();
    let mut folders = vec![(root.to_path_buf(), String::new())];
    while let Some((folder, prefix)) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let relative = format!("{prefix}{name}");
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => {
                    if !SKIPPED_FOLDERS.contains(&name.as_str()) {
                        folders.push((entry.path(), format!("{relative}/")));
                    }
                }
                Ok(_) => files.push(relative),
                Err(_) => {}
            }
            if files.len() >= MAX_WALKED_FILES {
                files.sort();
                return files;
            }
        }
    }
    files.sort();
    files
}

impl ChatView {
    /// Matching files while an `@query` is being typed, with the `@` offset.
    pub(super) fn mention_matches(&self, cx: &App) -> Option<(usize, Vec<usize>)> {
        if self.tree.is_some() || self.model_picker.is_some() {
            return None;
        }
        let composer = self.composer.read(cx);
        let text = composer.text();
        if self.mention_dismissed.as_ref() == Some(&text) {
            return None;
        }
        let (at, query) = typed_query(&text, composer.cursor())?;
        let files = self.mention_files.as_deref().map_or(&[][..], Vec::as_slice);
        Some((at, matching(files, query)))
    }

    /// Shows the cached list and refreshes it in the background.
    pub(super) fn load_mention_files(&mut self, cx: &mut Context<Self>) {
        let root = self.workspace.clone();
        if let Some(files) = CACHE
            .lock()
            .ok()
            .and_then(|cache| cache.get(&root).cloned())
        {
            self.mention_files = Some(files);
        }
        let load = cx.background_spawn({
            let root = root.clone();
            async move { list_files(&root) }
        });
        self._mention_task = cx.spawn(async move |this, cx| {
            let files = Arc::new(load.await);
            if let Ok(mut cache) = CACHE.lock() {
                cache.insert(root, files.clone());
            }
            this.update(cx, |this, cx| {
                this.mention_files = Some(files);
                cx.notify();
            })
            .ok();
        });
    }

    /// Replaces the `@query` with the chosen file.
    pub(super) fn accept_mention(&mut self, file: usize, cx: &mut Context<Self>) {
        let Some((at, _)) = self.mention_matches(cx) else {
            return;
        };
        let Some(path) = self
            .mention_files
            .as_ref()
            .and_then(|files| files.get(file))
        else {
            return;
        };
        let text = mention(path);
        self.composer.update(cx, |composer, cx| {
            let cursor = composer.cursor();
            composer.replace_range(at..cursor, &text, cx)
        });
        cx.notify();
    }

    pub(super) fn render_mention_menu(
        &self,
        matches: &[usize],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let highlighted = self.mention_highlight.min(matches.len().saturating_sub(1));
        let files = self.mention_files.clone().unwrap_or_default();
        let rows = matches.iter().enumerate().map(|(position, &index)| {
            let path = files[index].as_str();
            let (folder, name) = match path.rsplit_once('/') {
                Some((folder, name)) => (folder, name),
                None => ("", path),
            };
            h_flex()
                .id(("mention", index))
                .h(px(32.))
                .px(px(10.))
                .gap(px(8.))
                .rounded(px(6.))
                .cursor_pointer()
                .when(position == highlighted, |this| {
                    this.bg(colors.element_active)
                })
                .hover(|style| style.bg(colors.element_hover))
                .on_click(cx.listener(move |this, _, _, cx| this.accept_mention(index, cx)))
                .child(
                    Icon::new(IconName::File)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .child(
                    Label::new(name.to_string())
                        .size(LabelSize::Small)
                        .weight(FontWeight::MEDIUM),
                )
                .child(
                    div().flex_1().min_w(px(0.)).child(
                        Label::new(folder.to_string())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    ),
                )
        });
        let empty = matches.is_empty().then(|| {
            div().px(px(10.)).py(px(6.)).child(
                Label::new(if self.mention_files.is_none() {
                    "Loading files…"
                } else {
                    "No matching files"
                })
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
        });

        v_flex()
            .absolute()
            .left_0()
            .right_0()
            .bottom_full()
            .mb(px(8.))
            .occlude()
            .rounded(px(12.))
            .bg(crate::ui::overlay_background(&colors))
            .shadow_lg()
            .overflow_hidden()
            .child(
                div()
                    .id("mention-files")
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .track_scroll(&self.mention_scroll)
                    .p(px(6.))
                    .children(rows)
                    .children(empty),
            )
            .child(
                h_flex()
                    .gap(px(12.))
                    .px(px(12.))
                    .py(px(6.))
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .child(super::overlays::hint("↑↓", "Select"))
                    .child(super::overlays::hint("Enter", "Insert"))
                    .child(super::overlays::hint("Esc", "Close")),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_starts_at_a_word_start() {
        assert_eq!(typed_query("see @src/ma", 11), Some((4, "src/ma")));
        assert_eq!(typed_query("@", 1), Some((0, "")));
        assert_eq!(typed_query("mail me@home", 12), None);
        assert_eq!(typed_query("@src done", 9), None);
        assert_eq!(typed_query("@src done", 4), Some((0, "src")));
    }

    #[test]
    fn file_names_and_word_starts_rank_first() {
        let files: Vec<String> = [
            "src/chat.rs",
            "docs/sl_ash.md",
            "src/chat/slash.rs",
            "README.md",
        ]
        .map(String::from)
        .to_vec();
        let names = |query| -> Vec<&str> {
            matching(&files, query)
                .into_iter()
                .map(|index| files[index].as_str())
                .collect()
        };
        assert_eq!(names("slash")[0], "src/chat/slash.rs");
        assert_eq!(names("SCR"), ["src/chat.rs", "src/chat/slash.rs"]);
        assert!(names("xyz").is_empty());
        assert_eq!(names("").len(), 4);
        assert_eq!(mention("a b.txt"), "@\"a b.txt\" ");
        assert_eq!(mention("src/a.rs"), "@src/a.rs ");
    }
}
