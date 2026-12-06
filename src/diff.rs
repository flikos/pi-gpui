//! The Changes panel: `git diff` of the active session's project against
//! HEAD, untracked files included. Read-only; git is run directly with
//! separate arguments, never through a shell.

use std::collections::HashSet;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gpui::{
    Anchor, AnyElement, Context, ElementId, Entity, EventEmitter, Focusable as _, FontWeight,
    HighlightStyle, Hsla, StyledText, Task, Window, anchored, deferred, div, px,
};

use crate::sessions;
use crate::settings::Settings;
use crate::text_input::TextInput;
use crate::ui::prelude::*;
use crate::ui::{AnimationTicker, SyntaxColors};
use gpui_kit::component::scroll::ScrollableElement;

/// Lines drawn per file; the rest is summarized. Keeps a huge generated
/// file from building thousands of elements.
const MAX_LINES_PER_FILE: usize = 1_500;
/// Untracked files larger than this are listed without content.
const MAX_UNTRACKED_BYTES: u64 = 512 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
}

impl FileStatus {
    fn letter(self) -> &'static str {
        match self {
            FileStatus::Modified => "M",
            FileStatus::Added => "A",
            FileStatus::Deleted => "D",
            FileStatus::Renamed => "R",
            FileStatus::Untracked => "U",
        }
    }

    pub fn color(self) -> Color {
        match self {
            FileStatus::Modified | FileStatus::Renamed => Color::Warning,
            FileStatus::Added | FileStatus::Untracked => Color::Success,
            FileStatus::Deleted => Color::Error,
        }
    }

    fn description(self) -> &'static str {
        match self {
            FileStatus::Modified => "Modified",
            FileStatus::Added => "Added",
            FileStatus::Deleted => "Deleted",
            FileStatus::Renamed => "Renamed",
            FileStatus::Untracked => "Untracked",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Hunk,
    Context,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub binary: bool,
    pub additions: usize,
    pub deletions: usize,
    pub lines: Vec<DiffLine>,
}

/// A comment on one diff line, sent with the chat's next message.
#[derive(Clone, Debug, PartialEq)]
pub struct ReviewComment {
    pub path: String,
    /// The new file's line, or the old file's for a removed line.
    pub line: usize,
    pub removed: bool,
    pub quote: String,
    pub comment: String,
}

impl ReviewComment {
    pub fn location(&self) -> String {
        let removed = if self.removed { " (removed)" } else { "" };
        format!("{}:{}{removed}", self.path, self.line)
    }
}

/// The comments as a block ahead of the typed message.
pub fn with_review(comments: &[ReviewComment], message: &str) -> String {
    if comments.is_empty() {
        return message.to_string();
    }
    let mut text = String::from("Review comments on the diff:\n");
    for comment in comments {
        text.push_str(&format!(
            "\n{}\n> {}\n{}\n",
            comment.location(),
            comment.quote.trim_end(),
            comment.comment.trim()
        ));
    }
    if !message.is_empty() {
        text.push('\n');
        text.push_str(message);
    }
    text
}

/// Each line's number: the new file's, the old file's for removed lines,
/// none for hunk headers.
fn line_numbers(lines: &[DiffLine]) -> Vec<Option<usize>> {
    let (mut old, mut new) = (1, 1);
    lines
        .iter()
        .map(|line| {
            let (number, counter) = match line.kind {
                LineKind::Hunk => {
                    // "@@ -12,3 +14,5 @@ fn main"
                    let start = |sign: char| {
                        line.text
                            .split_whitespace()
                            .find_map(|part| part.strip_prefix(sign))
                            .and_then(|range| range.split(',').next()?.parse().ok())
                            .unwrap_or(1)
                    };
                    (old, new) = (start('-'), start('+'));
                    return None;
                }
                LineKind::Removed => (old, &mut old),
                LineKind::Added => (new, &mut new),
                LineKind::Context => {
                    old += 1;
                    (new, &mut new)
                }
            };
            *counter += 1;
            Some(number)
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct Changes {
    pub root: PathBuf,
    pub files: Vec<FileDiff>,
    pub branch: Branch,
}

/// The checked-out branch, and how far it is from its upstream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Branch {
    /// `None` on a detached HEAD.
    pub name: Option<String>,
    pub upstream: bool,
    pub ahead: usize,
    pub behind: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GitAction {
    /// Writes a commit message with pi into the message box.
    Generate,
    Commit,
    CommitPush,
    CommitPushPr,
    Push,
    PullRequest,
    Pull,
}

impl GitAction {
    fn commits(self) -> bool {
        matches!(self, Self::Commit | Self::CommitPush | Self::CommitPushPr)
    }

    fn pushes(self) -> bool {
        matches!(self, Self::CommitPush | Self::CommitPushPr | Self::Push)
    }

    fn opens_pull_request(self) -> bool {
        matches!(self, Self::CommitPushPr | Self::PullRequest)
    }
}

const COMMIT_PROMPT: &str = "Write a git commit message for the changes below. Use Conventional Commits: \
a `type(scope): subject` line in lowercase, imperative, at most 72 characters, then a blank line and \
a short body only if the change needs explaining. Reply with the message only.\n\n";
/// How much of the diff the model sees.
const COMMIT_DIFF_CHARS: usize = 12_000;

/// The prompt for a commit message: the diff against HEAD (staged or not)
/// and the names of new files, cut to `COMMIT_DIFF_CHARS`.
fn commit_prompt(root: &Path) -> Result<String, String> {
    let base = match git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]) {
        Ok(_) => "HEAD".to_string(),
        Err(_) => git(root, &["hash-object", "-t", "tree", "/dev/null"])
            .map_err(GitError::message)?
            .trim()
            .to_string(),
    };
    let mut changes = git(
        root,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--stat",
            "--patch",
            &base,
        ],
    )
    .map_err(GitError::message)?;
    let untracked =
        git(root, &["ls-files", "--others", "--exclude-standard"]).map_err(GitError::message)?;
    if !untracked.trim().is_empty() {
        changes.push_str("\nNew files:\n");
        changes.push_str(&untracked);
    }
    if changes.trim().is_empty() {
        return Err("There are no changes to describe.".to_string());
    }
    if let Some((cut, _)) = changes.char_indices().nth(COMMIT_DIFF_CHARS) {
        changes.truncate(cut);
        changes.push_str("\n[diff truncated]");
    }
    Ok(format!("{COMMIT_PROMPT}{changes}"))
}

/// The model's answer without code fences or quotes around it.
fn clean_commit_message(answer: &str) -> String {
    let lines: Vec<&str> = answer
        .lines()
        .filter(|line| !line.trim_start().starts_with("```"))
        .collect();
    lines
        .join("\n")
        .trim()
        .trim_matches(|character| character == '"' || character == '`')
        .trim()
        .to_string()
}

fn generate_commit_message(root: &Path) -> Result<String, String> {
    let message = clean_commit_message(&crate::pi::ask(root, commit_prompt(root)?)?);
    if message.is_empty() {
        Err("pi gave no commit message".to_string())
    } else {
        Ok(message)
    }
}

/// Reads the `# branch.*` header of `git status --porcelain=v2 --branch`.
fn parse_branch(status: &str) -> Branch {
    let mut branch = Branch::default();
    for line in status.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            branch.name = (head != "(detached)").then(|| head.to_string());
        } else if line.starts_with("# branch.upstream ") {
            branch.upstream = true;
        } else if let Some(counts) = line.strip_prefix("# branch.ab ") {
            for count in counts.split_whitespace() {
                if let Some(ahead) = count.strip_prefix('+') {
                    branch.ahead = ahead.parse().unwrap_or(0);
                } else if let Some(behind) = count.strip_prefix('-') {
                    branch.behind = behind.parse().unwrap_or(0);
                }
            }
        }
    }
    branch
}

enum State {
    /// No session is open, so there is no project to look at.
    NoProject,
    Loading,
    NotARepository,
    Failed(String),
    Loaded(Changes),
}

pub struct DiffPanel {
    workspace: Option<PathBuf>,
    state: State,
    /// What goes into the commit; empty means pi writes it.
    commit_message: Entity<TextInput>,
    git_running: Option<GitAction>,
    git_result: Option<(String, Color)>,
    _git_task: Task<()>,
    /// The commit button's menu is open.
    actions_open: bool,
    /// The checkpoint taken before the latest prompt: what "Last turn" diffs against.
    last_turn: Option<String>,
    /// Show only what changed since that checkpoint.
    since_last_turn: bool,
    /// The line being commented on: file path and index in its lines.
    review_at: Option<(String, usize)>,
    review_input: Entity<TextInput>,
    /// A refresh is in flight while the previous result stays on screen.
    refreshing: bool,
    expanded: HashSet<String>,
    _task: Task<()>,
    animation: AnimationTicker,
}

impl EventEmitter<ReviewComment> for DiffPanel {}

/// A refresh finished: the Overview panel lists these changes too.
pub struct DiffRefreshed;

impl EventEmitter<DiffRefreshed> for DiffPanel {}

impl DiffPanel {
    pub fn files(&self) -> Option<&[FileDiff]> {
        match &self.state {
            State::Loaded(changes) => Some(&changes.files),
            _ => None,
        }
    }

    fn start_review(
        &mut self,
        path: String,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.review_at = Some((path, index));
        self.review_input.update(cx, |input, cx| input.clear(cx));
        window.focus(&self.review_input.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    /// Hands the comment to the chat, which sends it with the next message.
    fn submit_review(&mut self, cx: &mut Context<Self>) {
        let comment = self.review_input.read(cx).text().trim().to_string();
        let Some((path, index)) = self.review_at.take() else {
            return;
        };
        cx.notify();
        let Some(file) = self
            .files()
            .and_then(|files| files.iter().find(|file| file.path == path))
        else {
            return;
        };
        let (Some(line), Some(Some(number))) = (
            file.lines.get(index),
            line_numbers(&file.lines).get(index).copied(),
        ) else {
            return;
        };
        if !comment.is_empty() {
            cx.emit(ReviewComment {
                path,
                line: number,
                removed: line.kind == LineKind::Removed,
                quote: line.text.clone(),
                comment,
            });
        }
    }

    pub fn new(cx: &mut Context<Self>) -> Self {
        let commit_message = cx.new(|cx| TextInput::new("Commit message", cx));
        cx.observe(&commit_message, |_, _, cx| cx.notify()).detach();
        Self {
            workspace: None,
            state: State::NoProject,
            commit_message,
            git_running: None,
            git_result: None,
            _git_task: Task::ready(()),
            actions_open: false,
            last_turn: None,
            since_last_turn: false,
            review_at: None,
            review_input: cx.new(|cx| TextInput::single_line("Comment on this line…", cx)),
            refreshing: false,
            expanded: HashSet::new(),
            _task: Task::ready(()),
            animation: AnimationTicker::default(),
        }
    }

    /// Follows the active session's project. Returns true when it changed.
    pub fn set_workspace(&mut self, workspace: Option<PathBuf>, cx: &mut Context<Self>) -> bool {
        if self.workspace == workspace {
            return false;
        }
        self.workspace = workspace;
        self.expanded.clear();
        self.state = if self.workspace.is_some() {
            State::Loading
        } else {
            State::NoProject
        };
        self._task = Task::ready(());
        self.refreshing = false;
        cx.notify();
        true
    }

    pub fn workspace(&self) -> Option<&Path> {
        self.workspace.as_deref()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        let since = self
            .since_last_turn
            .then(|| self.last_turn.clone())
            .flatten();
        let load = cx.background_spawn(async move { load_changes(&workspace, since.as_deref()) });
        self._task = cx.spawn(async move |this, cx| {
            let result = load.await;
            this.update(cx, |this, cx| {
                this.refreshing = false;
                this.state = match result {
                    Ok(Some(changes)) => State::Loaded(changes),
                    Ok(None) => State::NotARepository,
                    Err(error) => {
                        eprintln!("pi-gpui: git diff failed: {error}");
                        State::Failed(error)
                    }
                };
                cx.emit(DiffRefreshed);
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    /// The checkpoint before the active chat's latest prompt, from the chat.
    pub fn set_last_turn(&mut self, checkpoint: Option<String>, cx: &mut Context<Self>) {
        if self.last_turn == checkpoint {
            return;
        }
        self.last_turn = checkpoint;
        if self.last_turn.is_none() {
            self.since_last_turn = false;
        }
        self.refresh(cx);
    }

    /// "3 files  +12 −4" for the panel header.
    pub fn summary(&self) -> Option<String> {
        let State::Loaded(changes) = &self.state else {
            return None;
        };
        if changes.files.is_empty() {
            return None;
        }
        let additions: usize = changes.files.iter().map(|file| file.additions).sum();
        let deletions: usize = changes.files.iter().map(|file| file.deletions).sum();
        let files = match changes.files.len() {
            1 => "1 file".to_string(),
            count => format!("{count} files"),
        };
        Some(format!("{files}  +{additions} −{deletions}"))
    }

    fn toggle_file(&mut self, path: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(path) {
            self.expanded.insert(path.to_string());
        }
        cx.notify();
    }

    fn render_message(&self, message: String) -> AnyElement {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .px(px(24.))
            .child(
                div().text_center().child(
                    Label::new(message)
                        .size(LabelSize::Small)
                        .color(Color::Placeholder),
                ),
            )
            .into_any_element()
    }

    fn render_file(&self, file: &FileDiff, root: &Path, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let expanded = self.expanded.contains(&file.path);
        let (directory, name) = match file.path.rsplit_once('/') {
            Some((directory, name)) => (format!("{directory}/"), name.to_string()),
            None => (String::new(), file.path.clone()),
        };
        let path = file.path.clone();
        let full_path = root.join(&file.path);
        let tooltip = match &file.old_path {
            Some(old_path) => format!("{} from {old_path}", file.status.description()),
            None => format!(
                "{}: {}",
                file.status.description(),
                sessions::display_path(&full_path)
            ),
        };

        let header = h_flex()
            .id(ElementId::Name(format!("diff-file:{}", file.path).into()))
            .h(px(28.))
            .px(px(8.))
            .gap(px(6.))
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|style| style.bg(colors.element_hover))
            .tooltip(Tooltip::text(tooltip))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_file(&path, cx)))
            .child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(IconSize::XSmall)
                .color(Color::Muted),
            )
            .child(
                div().flex_none().w(px(12.)).child(
                    Label::new(file.status.letter())
                        .size(LabelSize::XSmall)
                        .weight(FontWeight::MEDIUM)
                        .color(file.status.color()),
                ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(4.))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .child(Label::new(name).size(LabelSize::Small)),
                    )
                    .child(
                        div().min_w(px(0.)).child(
                            Label::new(directory)
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder)
                                .truncate(),
                        ),
                    ),
            )
            .when(file.additions > 0, |this| {
                this.child(
                    Label::new(format!("+{}", file.additions))
                        .size(LabelSize::XSmall)
                        .color(Color::Success),
                )
            })
            .when(file.deletions > 0, |this| {
                this.child(
                    Label::new(format!("−{}", file.deletions))
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                )
            });

        let body = expanded.then(|| self.render_file_lines(file, cx));
        v_flex().child(header).children(body).into_any_element()
    }

    fn render_file_lines(&self, file: &FileDiff, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let font = Settings::get(cx).buffer_font_family.clone();
        if file.binary {
            return div()
                .px(px(28.))
                .py(px(4.))
                .child(
                    Label::new("Binary file")
                        .size(LabelSize::XSmall)
                        .color(Color::Placeholder),
                )
                .into_any_element();
        }
        if file.lines.is_empty() {
            return div()
                .px(px(28.))
                .py(px(4.))
                .child(
                    Label::new("No text changes")
                        .size(LabelSize::XSmall)
                        .color(Color::Placeholder),
                )
                .into_any_element();
        }
        let hidden = file.lines.len().saturating_sub(MAX_LINES_PER_FILE);
        let shown = &file.lines[..file.lines.len().min(MAX_LINES_PER_FILE)];
        let texts: Vec<String> = shown
            .iter()
            .map(|line| line.text.replace('\t', "    "))
            .collect();
        let highlights = line_highlights(&file.path, shown, &texts, &colors.syntax);
        let numbers = line_numbers(shown);
        let reviewing = self
            .review_at
            .as_ref()
            .filter(|(path, _)| *path == file.path)
            .map(|(_, index)| *index);
        let lines = shown.iter().zip(texts).zip(highlights).enumerate().map(
            |(index, ((line, text), spans))| {
                let (sign, background, text_color) = match line.kind {
                    LineKind::Hunk => (
                        "",
                        Some(colors.info_background.opacity(0.5)),
                        colors.text_muted,
                    ),
                    LineKind::Context => (" ", None, colors.text_muted),
                    LineKind::Added => ("+", Some(colors.success.opacity(0.14)), colors.text),
                    LineKind::Removed => ("−", Some(colors.error.opacity(0.14)), colors.text),
                };
                let path = file.path.clone();
                let add_comment = numbers[index].is_some().then(|| {
                    div()
                        .id(("diff-comment", index))
                        .absolute()
                        .top(px(1.))
                        .left(px(1.))
                        .size(px(15.))
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .bg(colors.text_accent)
                        .text_color(colors.editor_background)
                        .opacity(0.)
                        .group_hover("diff-line", |style| style.opacity(1.))
                        .tooltip(Tooltip::text("Comment on this line"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_review(path.clone(), index, window, cx)
                        }))
                        .child(
                            gpui::svg()
                                .path(IconName::Plus.path())
                                .size(px(11.))
                                .text_color(colors.editor_background),
                        )
                });
                let row = h_flex()
                    .group("diff-line")
                    .items_start()
                    .when_some(background, |this, background| this.bg(background))
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .w(px(16.))
                            .text_center()
                            .text_color(colors.text_placeholder)
                            .child(sign)
                            .children(add_comment),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .pr(px(6.))
                            .text_color(text_color)
                            // Keeps empty lines one line tall.
                            .child(if text.is_empty() {
                                StyledText::new(" ")
                            } else {
                                StyledText::new(text).with_highlights(spans.into_iter().map(
                                    |(range, color)| {
                                        let style = HighlightStyle {
                                            color: Some(color),
                                            ..HighlightStyle::default()
                                        };
                                        (range, style)
                                    },
                                ))
                            }),
                    );
                let input = (reviewing == Some(index)).then(|| {
                    h_flex()
                        .key_context("DiffReview")
                        .m(px(4.))
                        .h(px(30.))
                        .px(px(8.))
                        .gap(px(8.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(colors.text_accent.opacity(0.6))
                        .bg(colors.elevated_surface_background)
                        .on_action(cx.listener(|this, _: &crate::chat::Submit, _, cx| {
                            this.submit_review(cx)
                        }))
                        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                            if event.keystroke.key == "escape" {
                                this.review_at = None;
                                cx.notify();
                                cx.stop_propagation();
                            }
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(self.review_input.clone()),
                        )
                        .child(
                            Label::new("Enter to add")
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder),
                        )
                });
                v_flex().child(row).children(input)
            },
        );
        v_flex()
            .mx(px(4.))
            .mb(px(6.))
            .py(px(2.))
            .rounded(px(4.))
            .overflow_hidden()
            .bg(colors.editor_background)
            .border_1()
            .border_color(colors.border_variant)
            .font_family(font)
            .text_size(crate::settings::Settings::get(cx).scaled(11.5))
            .line_height(crate::settings::Settings::get(cx).scaled(17.))
            .children(lines)
            .when(hidden > 0, |this| {
                this.child(
                    div().px(px(16.)).py(px(4.)).child(
                        Label::new(format!("{hidden} more lines not shown"))
                            .size(LabelSize::XSmall)
                            .color(Color::Placeholder),
                    ),
                )
            })
            .into_any_element()
    }
}

impl DiffPanel {
    fn run_git_action(&mut self, action: GitAction, cx: &mut Context<Self>) {
        let State::Loaded(changes) = &self.state else {
            return;
        };
        if self.git_running.is_some() {
            return;
        }
        let root = changes.root.clone();
        let upstream = changes.branch.upstream;
        let message = self.commit_message.read(cx).text().trim().to_string();
        self.git_running = Some(action);
        self.git_result = None;
        self.actions_open = false;
        let work = cx.background_spawn(async move {
            if action == GitAction::Generate {
                return generate_commit_message(&root);
            }
            let mut done = Vec::new();
            // Each step says what already happened when a later one fails.
            let failed = |done: &[&str], error: String| match done.last() {
                Some(_) => format!("{}, then: {error}", done.join(", ")),
                None => error,
            };
            if action.commits() {
                // An empty message box: pi writes the message.
                let message = if message.is_empty() {
                    generate_commit_message(&root)?
                } else {
                    message
                };
                git(&root, &["add", "--all"])
                    .and_then(|_| git(&root, &["commit", "--quiet", "-m", &message]))
                    .map_err(GitError::message)?;
                done.push("Committed");
            }
            if action.pushes() {
                let pushed = if upstream {
                    git(&root, &["push", "--quiet"])
                } else {
                    git(&root, &["push", "--quiet", "--set-upstream", "origin", "HEAD"])
                };
                pushed.map_err(|error| failed(&done, error.message()))?;
                done.push(if upstream { "pushed" } else { "published the branch" });
            }
            if action.opens_pull_request() {
                // gh fills the title and body from the commits and opens the browser to finish.
                gh(&root, &["pr", "create", "--fill", "--web"]).map_err(|error| {
                    failed(
                        &done,
                        if error.contains("could not run gh") {
                            "Install the GitHub CLI (gh) and run `gh auth login` to open pull requests."
                                .to_string()
                        } else {
                            error
                        },
                    )
                })?;
                done.push("opened the pull request form in your browser");
            }
            if action == GitAction::Pull {
                git(&root, &["pull", "--ff-only", "--quiet"]).map_err(GitError::message)?;
                done.push("Pulled");
            }
            let summary = done.join(", ");
            let mut letters = summary.chars();
            Ok(match letters.next() {
                Some(first) => format!("{}{}.", first.to_uppercase(), letters.as_str()),
                None => String::new(),
            })
        });
        self._git_task = cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| {
                this.git_running = None;
                this.git_result = match result {
                    Ok(message) if action == GitAction::Generate => {
                        this.commit_message
                            .update(cx, |input, cx| input.set_text(message, cx));
                        None
                    }
                    Ok(done) => {
                        if action.commits() {
                            this.commit_message.update(cx, |input, cx| input.clear(cx));
                        }
                        Some((done, Color::Success))
                    }
                    Err(error) => Some((error, Color::Error)),
                };
                this.refreshing = false;
                this.refresh(cx);
            })
            .ok();
        });
        cx.notify();
    }

    /// Branch, ahead/behind, the commit box and the commit, push and pull
    /// buttons.
    fn render_git_bar(&self, changes: &Changes, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors.clone();
        let branch = &changes.branch;
        let has_changes = !changes.files.is_empty();
        let running = self.git_running;
        let can_push =
            branch.name.is_some() && (branch.ahead > 0 || (!branch.upstream && !has_changes));
        let sync = match (branch.ahead, branch.behind) {
            (0, 0) => None,
            (ahead, 0) => Some(format!("↑{ahead}")),
            (0, behind) => Some(format!("↓{behind}")),
            (ahead, behind) => Some(format!("↑{ahead} ↓{behind}")),
        };
        let commit_menu = if branch.name.is_some() {
            vec![
                (GitAction::CommitPush, "Commit & push"),
                (GitAction::CommitPushPr, "Commit, push & create PR"),
            ]
        } else {
            Vec::new()
        };
        v_flex()
            .flex_none()
            .gap(px(8.))
            .p(px(10.))
            .border_t_1()
            .border_color(colors.border_variant)
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(
                        div().flex_1().min_w(px(0.)).child(
                            Label::new(
                                branch
                                    .name
                                    .clone()
                                    .unwrap_or_else(|| "Detached HEAD".to_string()),
                            )
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                        ),
                    )
                    .children(sync.map(|sync| {
                        Label::new(sync).size(LabelSize::XSmall).color(Color::Muted)
                    }))
                    .when(branch.upstream && branch.behind > 0, |this| {
                        this.child(
                            Button::new("git-pull", "Pull")
                                .icon(IconName::ArrowDown)
                                .loading(running == Some(GitAction::Pull))
                                .disabled(running.is_some_and(|action| action != GitAction::Pull))
                                .tooltip(Tooltip::text("Pull the new commits (fast-forward only)"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git_action(GitAction::Pull, cx)
                                })),
                        )
                    })
                    .when(can_push, |this| {
                        this.child(
                            Button::new("git-push", "Push")
                                .icon(IconName::ArrowUp)
                                .loading(running == Some(GitAction::Push))
                                .tooltip(Tooltip::text(if branch.upstream {
                                    "Push your commits"
                                } else {
                                    "Publish this branch to origin"
                                }))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_git_action(GitAction::Push, cx)
                                })),
                        )
                    })
                    .when(
                        branch.upstream && !has_changes && branch.ahead == 0 && branch.behind == 0,
                        |this| {
                            this.child(
                                IconButton::new("git-pr", IconName::GitPullRequest)
                                    .size(ButtonSize::Compact)
                                    .icon_size(IconSize::XSmall)
                                    .loading(running == Some(GitAction::PullRequest))
                                    .tooltip(Tooltip::text("Create a pull request"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.run_git_action(GitAction::PullRequest, cx)
                                    })),
                            )
                        },
                    ),
            )
            .when(has_changes, |this| {
                let committing = running.is_some_and(GitAction::commits);
                let busy = running.is_some();
                let menu = self.actions_open.then(|| {
                    let items = commit_menu.iter().map(|(action, label)| {
                        let action = *action;
                        h_flex()
                            .id(*label)
                            .h(px(30.))
                            .px(px(8.))
                            .gap(px(8.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|style| style.bg(colors.element_hover))
                            .child(
                                Icon::new(if action.opens_pull_request() {
                                    IconName::GitPullRequest
                                } else {
                                    IconName::ArrowUp
                                })
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                            )
                            .child(Label::new(*label).size(LabelSize::Small))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.run_git_action(action, cx)
                            }))
                    });
                    v_flex()
                        .id("git-actions-menu")
                        .w(px(220.))
                        .p(px(6.))
                        .gap(px(2.))
                        .rounded(px(12.))
                        .bg(crate::ui::overlay_background(&colors))
                        .shadow_lg()
                        .occlude()
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.actions_open = false;
                            cx.notify();
                        }))
                        .children(items)
                });
                this.child(
                    h_flex()
                        .items_start()
                        .gap(px(6.))
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w(px(0.))
                                .min_h(px(32.))
                                .items_start()
                                .pr(px(4.))
                                .rounded(px(6.))
                                .bg(colors.element_background)
                                .text_size(px(12.5))
                                .key_context("CommitMessage")
                                .on_action(cx.listener(|this, _: &crate::chat::Submit, _, cx| {
                                    this.run_git_action(GitAction::Commit, cx)
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .py(px(2.))
                                        .child(self.commit_message.clone()),
                                )
                                .child(div().pt(px(4.)).child(
                                    IconButton::new("git-generate", IconName::Sparkle)
                                        .size(ButtonSize::Compact)
                                        .icon_size(IconSize::XSmall)
                                        .loading(running == Some(GitAction::Generate))
                                        .disabled(busy && running != Some(GitAction::Generate))
                                        .tooltip(Tooltip::text("Write the message with pi"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.run_git_action(GitAction::Generate, cx)
                                        })),
                                )),
                        )
                        // A split button, as in T3 Code: commit, or open the push and PR choices.
                        .child(
                            h_flex()
                                .flex_none()
                                .gap(px(1.))
                                .child(
                                    Button::new("git-commit", "Commit")
                                        .style(ButtonStyle::Tinted(TintColor::Accent))
                                        .loading(committing)
                                        .disabled(busy && !committing)
                                        .tooltip(Tooltip::text(
                                            "Stage every change and commit. With no message, pi writes one.",
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.run_git_action(GitAction::Commit, cx)
                                        })),
                                )
                                .when(!commit_menu.is_empty(), |this| {
                                    this.child(
                                        div()
                                            .relative()
                                            .child(
                                                IconButton::new("git-actions", IconName::ChevronDown)
                                                    .style(ButtonStyle::Tinted(TintColor::Accent))
                                                    .icon_size(IconSize::XSmall)
                                                    .disabled(busy)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.actions_open = !this.actions_open;
                                                        cx.notify();
                                                    })),
                                            )
                                            .when_some(menu, |this, menu| {
                                                this.child(
                                                    div().absolute().top_0().right_0().child(
                                                        deferred(
                                                            anchored()
                                                                .anchor(Anchor::BottomRight)
                                                                .snap_to_window_with_margin(px(8.))
                                                                .child(div().pb(px(6.)).child(menu)),
                                                        )
                                                        .with_priority(1),
                                                    ),
                                                )
                                            }),
                                    )
                                }),
                        ),
                )
            })
            .children(self.git_result.as_ref().map(|(message, color)| {
                Label::new(message.clone())
                    .size(LabelSize::XSmall)
                    .color(*color)
            }))
            .into_any_element()
    }
}

impl Render for DiffPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let loading = matches!(self.state, State::Loading);
        self.animation.set_active(loading || self.refreshing, cx);
        let colors = cx.theme().colors.clone();
        let content = match &self.state {
            State::NoProject => {
                self.render_message("Open a session to see its project's changes.".into())
            }
            State::Loading => h_flex()
                .flex_1()
                .justify_center()
                .gap(px(8.))
                .child(Spinner::new().size(IconSize::Small).color(Color::Muted))
                .child(LoadingLabel::new("Reading git diff…").size(LabelSize::Small))
                .into_any_element(),
            State::NotARepository => {
                self.render_message("This project is not a git repository.".into())
            }
            State::Failed(error) => self.render_message(format!("git diff failed: {error}")),
            State::Loaded(changes) if changes.files.is_empty() => {
                self.render_message("No changes against HEAD.".into())
            }
            State::Loaded(changes) => {
                let root = changes.root.clone();
                let files: Vec<AnyElement> = changes
                    .files
                    .iter()
                    .map(|file| self.render_file(file, &root, cx))
                    .collect();
                div()
                    .id("diff-files")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scrollbar()
                    .px(px(6.))
                    .pb(px(10.))
                    .children(files)
                    .into_any_element()
            }
        };
        let toolbar = self.workspace.is_some().then(|| {
            h_flex()
                .flex_none()
                .h(px(30.))
                .pl(px(12.))
                .pr(px(6.))
                .gap(px(6.))
                .border_b_1()
                .border_color(colors.border_variant)
                .child(
                    div().flex_1().min_w(px(0.)).child(
                        Label::new(
                            self.summary()
                                .unwrap_or_else(|| "Working tree against HEAD".to_string()),
                        )
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                    ),
                )
                .when_some(self.last_turn.clone(), |this, _| {
                    let on = self.since_last_turn;
                    this.child(
                        Button::new("last-turn", "Last turn")
                            .icon(IconName::Diff)
                            .when(on, |this| {
                                this.style(ButtonStyle::Tinted(TintColor::Accent))
                            })
                            .size(ButtonSize::Compact)
                            .tooltip(Tooltip::text(
                                "Show only what changed since your last message",
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.since_last_turn = !this.since_last_turn;
                                this.refresh(cx);
                            })),
                    )
                })
                .child(
                    IconButton::new("refresh-diff", IconName::Refresh)
                        .size(ButtonSize::Compact)
                        .icon_size(IconSize::XSmall)
                        .loading(self.refreshing)
                        .tooltip(Tooltip::text("Refresh"))
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )
        });
        let git_bar = match &self.state {
            State::Loaded(changes) => Some(self.render_git_bar(changes, cx)),
            _ => None,
        };
        v_flex()
            .size_full()
            .children(toolbar)
            .child(content)
            .children(git_bar)
    }
}

/// `Ok(None)` when the folder is not inside a git work tree.
fn load_changes(workspace: &Path, since: Option<&str>) -> Result<Option<Changes>, String> {
    let root = match git(workspace, &["rev-parse", "--show-toplevel"]) {
        Ok(output) => PathBuf::from(output.trim_end_matches(['\n', '\r'])),
        Err(GitError::Failed(_)) => return Ok(None),
        Err(GitError::Spawn(error)) => return Err(error),
    };
    // A checkpoint names the project as it was before a prompt: everything
    // after it, untracked files included, is what that turn changed.
    if let Some(since) = since {
        let mut files = parse_diff(&crate::checkpoint::diff_since(&root, since)?);
        files.sort_by(|left, right| left.path.cmp(&right.path));
        let status =
            git(&root, &["status", "--porcelain=v2", "--branch"]).map_err(GitError::message)?;
        return Ok(Some(Changes {
            root,
            files,
            branch: parse_branch(&status),
        }));
    }
    // A fresh repository has no HEAD yet: compare with the empty tree.
    let base = match git(&root, &["rev-parse", "--verify", "--quiet", "HEAD"]) {
        Ok(_) => "HEAD".to_string(),
        Err(_) => git(&root, &["hash-object", "-t", "tree", "/dev/null"])
            .map_err(GitError::message)?
            .trim()
            .to_string(),
    };
    let diff = git(
        &root,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--find-renames",
            &base,
        ],
    )
    .map_err(GitError::message)?;
    let mut files = parse_diff(&diff);
    let untracked = git(&root, &["ls-files", "--others", "--exclude-standard", "-z"])
        .map_err(GitError::message)?;
    for path in untracked.split('\0').filter(|path| !path.is_empty()) {
        files.push(untracked_file(&root, path));
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    let status =
        git(&root, &["status", "--porcelain=v2", "--branch"]).map_err(GitError::message)?;
    Ok(Some(Changes {
        root,
        files,
        branch: parse_branch(&status),
    }))
}

pub(crate) enum GitError {
    Spawn(String),
    Failed(String),
}

impl GitError {
    pub(crate) fn message(self) -> String {
        match self {
            GitError::Spawn(message) | GitError::Failed(message) => message,
        }
    }
}

/// The branch `workspace` is on, or the short commit when HEAD is detached.
/// None outside a repository: the title bar then shows no branch.
pub fn branch(workspace: &Path) -> Option<String> {
    // Works before the first commit too, unlike `rev-parse --abbrev-ref`, which
    // says "HEAD" until then.
    if let Ok(name) = git(workspace, &["symbolic-ref", "--short", "-q", "HEAD"]) {
        let name = name.trim();
        if !name.is_empty() {
            return Some(name.to_owned());
        }
    }
    let commit = git(workspace, &["rev-parse", "--short", "HEAD"]).ok()?;
    let commit = commit.trim();
    (!commit.is_empty()).then(|| commit.to_owned())
}

/// Local branches of the repository `workspace` is in, in git's own order.
/// Empty outside one.
pub fn branches(workspace: &Path) -> Vec<String> {
    let Ok(output) = git(
        workspace,
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "--sort=refname",
            "refs/heads",
        ],
    ) else {
        return Vec::new();
    };
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Switches `workspace` to `branch`. The error is git's own reason: for a
/// dirty tree it says which files would be overwritten.
pub fn checkout(workspace: &Path, branch: &str) -> Result<(), String> {
    git(workspace, &["checkout", branch])
        .map(|_| ())
        .map_err(GitError::message)
}

/// Creates `branch` in `workspace` and switches to it. The name goes through
/// git's own rules first, so the error reads the way git writes it.
pub fn create_branch(workspace: &Path, branch: &str) -> Result<(), String> {
    let name = branch.trim();
    if name.is_empty() {
        return Err("a branch needs a name".into());
    }
    git(workspace, &["check-ref-format", "--branch", name]).map_err(GitError::message)?;
    git(workspace, &["switch", "-c", name])
        .map(|_| ())
        .map_err(GitError::message)
}

pub(crate) fn git(directory: &Path, arguments: &[&str]) -> Result<String, GitError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| GitError::Spawn(format!("could not run git: {error}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(GitError::Failed(if stderr.is_empty() {
            format!("git exited with {}", output.status)
        } else {
            stderr
        }));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The GitHub CLI, with git's working folder; its stderr is the message.
fn gh(directory: &Path, arguments: &[&str]) -> Result<String, String> {
    let output = Command::new("gh")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("could not run gh: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("gh exited with {}", output.status)
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn untracked_file(root: &Path, path: &str) -> FileDiff {
    let mut file = FileDiff {
        path: path.to_string(),
        old_path: None,
        status: FileStatus::Untracked,
        binary: false,
        additions: 0,
        deletions: 0,
        lines: Vec::new(),
    };
    let full_path = root.join(path);
    let too_big =
        fs::metadata(&full_path).is_ok_and(|metadata| metadata.len() > MAX_UNTRACKED_BYTES);
    match fs::read(&full_path) {
        Ok(bytes) if !too_big && !bytes.contains(&0) => {
            let text = String::from_utf8_lossy(&bytes);
            file.lines = text
                .lines()
                .map(|line| DiffLine {
                    kind: LineKind::Added,
                    text: line.to_string(),
                })
                .collect();
            file.additions = file.lines.len();
        }
        _ => file.binary = true,
    }
    file
}

/// Parses `git diff` output (unified format, no color).
pub fn parse_diff(output: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut in_hunk = false;
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            in_hunk = false;
            let path = rest
                .split_once(" b/")
                .map(|(_, path)| path)
                .unwrap_or(rest)
                .to_string();
            files.push(FileDiff {
                path,
                old_path: None,
                status: FileStatus::Modified,
                binary: false,
                additions: 0,
                deletions: 0,
                lines: Vec::new(),
            });
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if line.starts_with("@@") {
            in_hunk = true;
            file.lines.push(DiffLine {
                kind: LineKind::Hunk,
                text: line.to_string(),
            });
            continue;
        }
        if !in_hunk {
            if line.starts_with("new file mode") {
                file.status = FileStatus::Added;
            } else if line.starts_with("deleted file mode") {
                file.status = FileStatus::Deleted;
            } else if let Some(from) = line.strip_prefix("rename from ") {
                file.status = FileStatus::Renamed;
                file.old_path = Some(from.to_string());
            } else if let Some(to) = line.strip_prefix("rename to ") {
                file.path = to.to_string();
            } else if line.starts_with("Binary files ") {
                file.binary = true;
            } else if let Some(path) = line.strip_prefix("+++ b/") {
                file.path = path.to_string();
            }
            continue;
        }
        let (kind, text) = match line.as_bytes().first() {
            Some(b'+') => (LineKind::Added, &line[1..]),
            Some(b'-') => (LineKind::Removed, &line[1..]),
            Some(b' ') => (LineKind::Context, &line[1..]),
            // "\ No newline at end of file" and anything unexpected.
            _ => continue,
        };
        match kind {
            LineKind::Added => file.additions += 1,
            LineKind::Removed => file.deletions += 1,
            _ => {}
        }
        file.lines.push(DiffLine {
            kind,
            text: text.to_string(),
        });
    }
    files
}

/// Syntax colors for each diff line, as ranges within the line's text. The
/// new side (context and added lines) and the old side (context and removed
/// lines) are highlighted as two continuous texts, so strings and comments
/// that span lines keep their colors. Hunk headers stay plain.
fn line_highlights(
    path: &str,
    lines: &[DiffLine],
    texts: &[String],
    colors: &SyntaxColors,
) -> Vec<Vec<(Range<usize>, Hsla)>> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let language = name
        .rsplit_once('.')
        .map_or(name, |(_, extension)| extension);
    let mut new_side = String::new();
    let mut old_side = String::new();
    // For each line: which side it is read from, and where it starts there.
    let mut places = Vec::with_capacity(lines.len());
    for (line, text) in lines.iter().zip(texts) {
        let place = match line.kind {
            LineKind::Hunk => None,
            LineKind::Context => {
                old_side.push_str(text);
                old_side.push('\n');
                Some((true, push_line(&mut new_side, text)))
            }
            LineKind::Added => Some((true, push_line(&mut new_side, text))),
            LineKind::Removed => Some((false, push_line(&mut old_side, text))),
        };
        places.push(place);
    }
    let new_spans = crate::highlight::highlight(&new_side, Some(language), colors);
    let old_spans = crate::highlight::highlight(&old_side, Some(language), colors);
    places
        .into_iter()
        .zip(texts)
        .map(|(place, text)| {
            let Some((new, start)) = place else {
                return Vec::new();
            };
            let Some(spans) = (if new { &new_spans } else { &old_spans }) else {
                return Vec::new();
            };
            let end = start + text.len();
            let first = spans.partition_point(|(range, _)| range.end <= start);
            spans[first..]
                .iter()
                .take_while(|(range, _)| range.start < end)
                .map(|(range, color)| {
                    (
                        range.start.max(start) - start..range.end.min(end) - start,
                        *color,
                    )
                })
                .filter(|(range, _)| !range.is_empty())
                .collect()
        })
        .collect()
}

/// Appends `text` as a line and returns where it starts.
fn push_line(side: &mut String, text: &str) -> usize {
    let start = side.len();
    side.push_str(text);
    side.push('\n');
    start
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_each_side_of_a_rust_diff() {
        let lines = vec![
            DiffLine {
                kind: LineKind::Hunk,
                text: "@@ -1,2 +1,2 @@".into(),
            },
            DiffLine {
                kind: LineKind::Context,
                text: "fn main() {".into(),
            },
            DiffLine {
                kind: LineKind::Removed,
                text: "    let a = 1;".into(),
            },
            DiffLine {
                kind: LineKind::Added,
                text: "    let b = \"two\";".into(),
            },
        ];
        let texts: Vec<String> = lines.iter().map(|line| line.text.clone()).collect();
        let colors = crate::ui::Theme::ayu(true).colors.syntax;
        let spans = line_highlights("src/main.rs", &lines, &texts, &colors);
        assert!(spans[0].is_empty(), "hunk headers stay plain");
        for (spans, text) in spans.iter().zip(&texts).skip(1) {
            assert!(!spans.is_empty(), "no colors in {text:?}");
            for (range, _) in spans {
                assert!(range.end <= text.len());
            }
        }
        let keyword = |index: usize, word: &str| {
            let start = texts[index].find(word).unwrap();
            spans[index].iter().any(|(range, _)| range.contains(&start))
        };
        assert!(keyword(1, "fn"));
        assert!(keyword(2, "let"));
        assert!(keyword(3, "\"two\""));
    }

    #[test]
    fn parses_modified_added_deleted_and_renamed_files() {
        let output = "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,3 +1,3 @@ fn main() {
 keep
-old
+new
\\ No newline at end of file
diff --git a/new.txt b/new.txt
new file mode 100644
index 0000000..3333333
--- /dev/null
+++ b/new.txt
@@ -0,0 +1 @@
+hello
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git a/a b.txt b/c d.txt
similarity index 100%
rename from a b.txt
rename to c d.txt
diff --git a/logo.png b/logo.png
index 4444444..5555555 100644
Binary files a/logo.png and b/logo.png differ
";
        let files = parse_diff(output);
        assert_eq!(files.len(), 5);
        assert_eq!(files[0].path, "src/main.rs");
        assert_eq!(files[0].status, FileStatus::Modified);
        assert_eq!((files[0].additions, files[0].deletions), (1, 1));
        assert_eq!(files[0].lines.len(), 4);
        assert_eq!(files[0].lines[0].kind, LineKind::Hunk);
        assert_eq!(files[1].status, FileStatus::Added);
        assert_eq!(files[1].additions, 1);
        assert_eq!(files[2].status, FileStatus::Deleted);
        assert_eq!(files[2].path, "gone.txt");
        assert_eq!(files[3].status, FileStatus::Renamed);
        assert_eq!(files[3].path, "c d.txt");
        assert_eq!(files[3].old_path.as_deref(), Some("a b.txt"));
        assert!(files[4].binary);
    }

    #[test]
    fn reads_the_branch_and_nothing_outside_a_repository() {
        let directory = std::env::temp_dir().join(format!("pi-gpui-branch-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        assert_eq!(branch(&directory), None, "a plain folder has no branch");
        Command::new("git")
            .arg("init")
            .arg("--quiet")
            .arg(&directory)
            .status()
            .unwrap();
        let name = branch(&directory).unwrap();
        assert!(!name.is_empty() && name != "HEAD", "got {name:?}");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn lists_the_local_branches_and_the_one_in_use() {
        let directory =
            std::env::temp_dir().join(format!("pi-gpui-branches-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let git = |arguments: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&directory)
                .args(["-c", "user.name=test", "-c", "user.email=test@test"])
                .args(arguments)
                .output()
                .unwrap();
            assert!(output.status.success(), "{arguments:?} failed");
        };
        git(&["init", "--quiet"]);
        git(&["commit", "--quiet", "--allow-empty", "-m", "init"]);
        git(&["branch", "feature"]);
        let names = branches(&directory);
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names.contains(&"feature".to_string()), "{names:?}");
        let current = branch(&directory).unwrap();
        assert!(names.contains(&current), "{current:?} is not listed");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn creates_a_branch_and_refuses_a_name_git_rejects() {
        let directory = std::env::temp_dir().join(format!("pi-gpui-create-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let git = |arguments: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&directory)
                .args(["-c", "user.name=test", "-c", "user.email=test@test"])
                .args(arguments)
                .output()
                .unwrap();
            assert!(output.status.success(), "{arguments:?} failed");
        };
        git(&["init", "--quiet"]);
        git(&["commit", "--quiet", "--allow-empty", "-m", "init"]);

        assert!(create_branch(&directory, "  ").is_err(), "an empty name");
        assert!(
            create_branch(&directory, "two words").is_err(),
            "a bad name"
        );
        create_branch(&directory, "feature/new").unwrap();
        assert_eq!(branch(&directory).as_deref(), Some("feature/new"));
        assert!(branches(&directory).contains(&"feature/new".to_string()));
        std::fs::remove_dir_all(&directory).unwrap();
    }
    #[test]
    fn numbers_lines_from_hunks_and_formats_review() {
        let line = |kind, text: &str| DiffLine {
            kind,
            text: text.into(),
        };
        let lines = [
            line(LineKind::Hunk, "@@ -10,3 +20,3 @@ fn main() {"),
            line(LineKind::Context, "a"),
            line(LineKind::Removed, "b"),
            line(LineKind::Added, "c"),
            line(LineKind::Context, "d"),
        ];
        assert_eq!(
            line_numbers(&lines),
            [None, Some(20), Some(11), Some(21), Some(22)]
        );
        // Untracked files have no hunk header.
        assert_eq!(
            line_numbers(&[line(LineKind::Added, "x"), line(LineKind::Added, "y")]),
            [Some(1), Some(2)]
        );

        let comment = ReviewComment {
            path: "src/a.rs".into(),
            line: 11,
            removed: true,
            quote: "let b = 1;  ".into(),
            comment: " Why remove this? ".into(),
        };
        assert_eq!(with_review(&[], "hi"), "hi");
        assert_eq!(
            with_review(&[comment], "Fix it"),
            "Review comments on the diff:\n\nsrc/a.rs:11 (removed)\n> let b = 1;\nWhy remove this?\n\nFix it"
        );
    }
}
