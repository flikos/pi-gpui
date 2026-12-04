//! The File tab: one file of the project in a code editor with line numbers,
//! folding and scrollbars, and a button that hands it to an external editor.

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, Context, Entity, IntoElement, Render, SharedString, Window, div, px,
};
use gpui_kit::component::input::{Editor, EditorState, TabSize};

use crate::ui::prelude::*;

/// One file, as the File tab shows it.
pub struct FileView {
    path: Option<PathBuf>,
    /// The path inside the project, shown in the header.
    relative: SharedString,
    /// Shown as-is when the file cannot be read.
    error: Option<SharedString>,
    editor: Option<Entity<EditorState>>,
}

impl FileView {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            path: None,
            relative: SharedString::default(),
            error: None,
            editor: None,
        }
    }

    pub fn open(
        &mut self,
        workspace: &Path,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.relative = path
            .strip_prefix(workspace)
            .unwrap_or(path.as_path())
            .to_string_lossy()
            .to_string()
            .into();
        self.path = Some(path.clone());
        self.error = None;
        self.editor = None;
        match std::fs::read_to_string(&path) {
            Ok(text) => {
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
                self.editor = Some(editor);
            }
            Err(_) => self.error = Some("Cannot read this file as text".into()),
        }
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.path = None;
        self.relative = SharedString::default();
        self.editor = None;
        self.error = None;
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

impl Render for FileView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();

        let Some(path) = self.path.clone() else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(
                    Label::new("Pick a file in Files")
                        .size(LabelSize::XSmall)
                        .color(Color::Placeholder),
                )
                .into_any_element();
        };

        let header = h_flex()
            .h(px(34.))
            .px(px(10.))
            .gap(px(8.))
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                Label::new(self.relative.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(div().flex_1())
            .child(
                Button::new("file-edit", "Edit")
                    .style(ButtonStyle::Subtle)
                    .size(ButtonSize::Compact)
                    .icon(IconName::Pencil)
                    .tooltip(Tooltip::text("Open in the editor"))
                    .on_click(move |_, _, _| crate::hub::open_in_editor(&path)),
            )
            .child(
                IconButton::new("file-close", IconName::Close)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Close"))
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            );

        let body: AnyElement = if let Some(error) = self.error.clone() {
            div()
                .p(px(12.))
                .child(
                    Label::new(error)
                        .size(LabelSize::XSmall)
                        .color(Color::Placeholder),
                )
                .into_any_element()
        } else if let Some(editor) = &self.editor {
            div()
                .flex_1()
                .min_h(px(0.))
                .child(Editor::new(editor).appearance(false).bordered(false).h_full())
                .into_any_element()
        } else {
            div().into_any_element()
        };

        v_flex()
            .size_full()
            .min_w(px(0.))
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