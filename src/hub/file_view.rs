//! The File tab: files of the project in a code editor with line numbers,
//! folding and scrollbars. Open files stack as folder tabs; a button hands
//! the active one to px0 in the Browser panel.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, Context, Entity, EventEmitter, IntoElement, Render, SharedString, Window, div, px,
};
use gpui_kit::component::input::{Editor, EditorState, TabSize};
use gpui_kit::component::tab::{Tab, TabBar};

use crate::ui::prelude::*;

/// One open file: its editor and the path shown on the tab.
struct OpenFile {
    path: PathBuf,
    /// The file name, shown on the tab.
    name: SharedString,
    editor: Entity<EditorState>,
}

/// What the panel asks of the app.
pub enum FileViewEvent {
    /// Show this file in px0's page.
    OpenInPx0(PathBuf),
}

/// The files open in the File tab, as folder tabs.
pub struct FileView {
    files: Vec<OpenFile>,
    active: usize,
    /// Shown as-is when the last file could not be read.
    error: Option<SharedString>,
}

impl FileView {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            files: Vec::new(),
            active: 0,
            error: None,
        }
    }

    pub fn open(
        &mut self,
        workspace: &Path,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        // Already open: just switch to its tab.
        if let Some(index) = self.files.iter().position(|file| file.path == path) {
            self.active = index;
            cx.notify();
            return;
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => {
                self.error = Some("Cannot read this file as text".into());
                cx.notify();
                return;
            }
        };
        let language = language_for(&path);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .folding(true)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .default_value(text)
        });
        editor.update(cx, |editor, cx| editor.set_readonly(true, cx));
        let name = path
            .strip_prefix(workspace)
            .unwrap_or(path.as_path())
            .to_string_lossy()
            .to_string()
            .into();
        self.files.push(OpenFile {
            path,
            name,
            editor,
        });
        self.active = self.files.len() - 1;
        cx.notify();
    }

    fn close(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.files.len() {
            return;
        }
        self.files.remove(index);
        if self.files.is_empty() {
            self.active = 0;
        } else if self.active >= self.files.len() {
            self.active = self.files.len() - 1;
        } else if index < self.active {
            self.active -= 1;
        }
        cx.notify();
    }
}

/// The editor's language name for a file, from its extension.
fn language_for(path: &Path) -> &'static str {
    match path
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .unwrap_or_default()
        .as_str()
    {
        "rs" => "rust",
        "py" => "python",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" => "typescript",
        "tsx" => "tsx",
        "jsx" => "jsx",
        "json" => "json",
        "md" | "markdown" => "markdown",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "sh" | "bash" | "zsh" => "bash",
        "css" => "css",
        "html" => "html",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "hpp" => "cpp",
        "swift" => "swift",
        "rb" => "ruby",
        "sql" => "sql",
        _ => "text",
    }
}

impl EventEmitter<FileViewEvent> for FileView {}

impl Render for FileView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.files.is_empty() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(
                    Label::new(self.error.clone().unwrap_or_else(|| "Pick a file in Files".into()))
                        .size(LabelSize::XSmall)
                        .color(Color::Placeholder),
                )
                .into_any_element();
        }

        let active = self.active.min(self.files.len() - 1);
        let tabs = TabBar::new("file-tabs")
            .folder()
            .selected_index(active)
            .on_click(cx.listener(|this, index: &usize, _, cx| {
                this.active = *index;
                cx.notify();
            }))
            .children(self.files.iter().enumerate().map(|(index, file)| {
                Tab::new()
                    .label(file.name.clone())
                    .suffix(
                        IconButton::new(("file-tab-close", index), IconName::Close)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text("Close"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close(index, cx);
                            })),
                    )
            }));

        let path = self.files[active].path.clone();
        let header = h_flex()
            .h(px(30.))
            .px(px(10.))
            .gap(px(8.))
            .child(
                Label::new(self.files[active].name.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(div().flex_1())
            .child(
                Button::new("file-edit", "Edit")
                    .style(ButtonStyle::Subtle)
                    .size(ButtonSize::Compact)
                    .icon(IconName::Pencil)
                    .tooltip(Tooltip::text("Open in px0"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(FileViewEvent::OpenInPx0(path.clone()));
                    })),
            );

        let body: AnyElement = div()
            .flex_1()
            .min_h(px(0.))
            .child(
                Editor::new(&self.files[active].editor)
                    .appearance(false)
                    .bordered(false)
                    .h_full(),
            )
            .into_any_element();

        v_flex()
            .size_full()
            .min_w(px(0.))
            .child(tabs)
            .child(header)
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_map_to_editor_languages() {
        assert_eq!(language_for(Path::new("src/main.rs")), "rust");
        assert_eq!(language_for(Path::new("Cargo.toml")), "toml");
        assert_eq!(language_for(Path::new("app.tsx")), "tsx");
        assert_eq!(language_for(Path::new("Makefile")), "text");
        assert_eq!(language_for(Path::new("notes.MD")), "markdown");
    }
}