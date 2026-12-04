//! The File tab: one file of the project, highlighted for reading, with a
//! button that hands it to an external editor.

use std::ops::Range;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, Context, HighlightStyle, Hsla, IntoElement, Render, SharedString, StyledText,
    Window, div, px,
};

use crate::settings::Settings;
use crate::ui::prelude::*;

/// Rows past this are not built: a file this long is meant for an editor.
const MAX_LINES: usize = 5000;
/// The highlighter skips texts longer than this, so the rest goes plain.
const MAX_HIGHLIGHTED_BYTES: usize = 90_000;

/// One file, as the File tab shows it.
pub struct FileView {
    path: Option<PathBuf>,
    /// The path inside the project, shown in the header.
    relative: SharedString,
    /// Shown as-is when the file cannot be read.
    error: Option<SharedString>,
    lines: Vec<SharedString>,
    /// Colors per line, as ranges within that line's text.
    spans: Vec<Vec<(Range<usize>, Hsla)>>,
    hidden: usize,
}

impl FileView {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            path: None,
            relative: SharedString::default(),
            error: None,
            lines: Vec::new(),
            spans: Vec::new(),
            hidden: 0,
        }
    }

    pub fn open(&mut self, workspace: &Path, path: PathBuf, cx: &mut Context<Self>) {
        self.relative = path
            .strip_prefix(workspace)
            .unwrap_or(path.as_path())
            .to_string_lossy()
            .to_string()
            .into();
        self.path = Some(path.clone());
        self.error = None;
        self.lines.clear();
        self.spans.clear();
        self.hidden = 0;
        match std::fs::read_to_string(&path) {
            Ok(text) => self.load(&path, &text, cx),
            Err(_) => self.error = Some("Cannot read this file as text".into()),
        }
        cx.notify();
    }

    fn load(&mut self, path: &Path, text: &str, cx: &mut Context<Self>) {
        let all: Vec<&str> = text.split('\n').collect();
        self.hidden = all.len().saturating_sub(MAX_LINES);
        self.lines = all
            .into_iter()
            .take(MAX_LINES)
            .map(|line| line.replace('\t', "    ").into())
            .collect();
        let colors = cx.theme().colors.syntax;
        self.spans = highlight_lines(path, &self.lines, &colors);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.path = None;
        self.relative = SharedString::default();
        self.lines.clear();
        self.spans.clear();
        self.hidden = 0;
        cx.notify();
    }
}

/// Colors for each line, from one highlighting pass over the whole file so
/// strings and comments spanning lines keep their colors.
fn highlight_lines(
    path: &Path,
    lines: &[SharedString],
    colors: &crate::ui::SyntaxColors,
) -> Vec<Vec<(Range<usize>, Hsla)>> {
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_string())
        .unwrap_or_default();
    // Only the first stretch is highlighted; the rest stays readable but plain.
    let mut bytes = 0;
    let mut end = 0;
    for (index, line) in lines.iter().enumerate() {
        bytes += line.len() + 1;
        if bytes > MAX_HIGHLIGHTED_BYTES {
            break;
        }
        end = index + 1;
    }
    let joined = lines[..end].join("\n");
    let Some(spans) = crate::highlight::highlight(&joined, Some(&extension), colors) else {
        return vec![Vec::new(); lines.len()];
    };
    let mut result = vec![Vec::new(); lines.len()];
    let mut start = 0;
    let mut cursor = 0;
    for (index, line) in lines[..end].iter().enumerate() {
        let line_end = start + line.len();
        while cursor < spans.len() && spans[cursor].0.end <= start {
            cursor += 1;
        }
        let mut next = cursor;
        while next < spans.len() && spans[next].0.start < line_end {
            let (range, color) = &spans[next];
            let from = range.start.max(start) - start;
            let to = range.end.min(line_end) - start;
            if from < to {
                result[index].push((from..to, *color));
            }
            next += 1;
        }
        start = line_end + 1;
    }
    result
}

impl Render for FileView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors.clone();
        let settings = Settings::get(cx);
        let font = settings.buffer_font_family.clone();
        let size = settings.scaled(11.5);
        let row_height = settings.scaled(18.);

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
        } else {
            let numbers_width = px(match self.lines.len() {
                n if n >= 10_000 => 44.,
                n if n >= 1_000 => 38.,
                n if n >= 100 => 32.,
                _ => 26.,
            });
            let rows =
                self.lines
                    .iter()
                    .zip(&self.spans)
                    .enumerate()
                    .map(|(index, (line, spans))| {
                        h_flex()
                            .items_start()
                            .w_full()
                            .child(
                                div()
                                    .flex_none()
                                    .w(numbers_width)
                                    .pr(px(8.))
                                    .text_right()
                                    .text_color(colors.text_placeholder.opacity(0.7))
                                    .child(SharedString::from((index + 1).to_string())),
                            )
                            .child(
                                // Long lines wrap: the dock is narrow and there is
                                // no sideways scrolling here.
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .pr(px(16.))
                                    // Keeps empty lines one line tall.
                                    .child(if line.is_empty() {
                                        StyledText::new(" ")
                                    } else {
                                        StyledText::new(line.clone()).with_highlights(
                                            spans.iter().map(|(range, color)| {
                                                (
                                                    range.clone(),
                                                    HighlightStyle {
                                                        color: Some(*color),
                                                        ..HighlightStyle::default()
                                                    },
                                                )
                                            }),
                                        )
                                    }),
                            )
                    });

            v_flex()
                .id("file-body")
                .flex_1()
                .min_h(px(0.))
                .min_w(px(0.))
                .overflow_y_scroll()
                .px(px(4.))
                .py(px(4.))
                .font_family(font)
                .text_size(size)
                .line_height(row_height)
                .text_color(colors.text)
                .children(rows)
                .when(self.hidden > 0, |this| {
                    this.child(
                        div().px(px(28.)).py(px(6.)).child(
                            Label::new(format!("{} more lines not shown", self.hidden))
                                .size(LabelSize::XSmall)
                                .color(Color::Placeholder),
                        ),
                    )
                })
                .into_any_element()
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
    fn colors_stay_inside_their_line() {
        let lines: Vec<SharedString> = vec![
            "fn main() {".into(),
            "".into(),
            "    let name = \"пий\";".into(),
            "}".into(),
        ];
        let colors = crate::ui::Theme::ayu(true).colors.syntax;
        let spans = highlight_lines(Path::new("src/main.rs"), &lines, &colors);
        for (spans, line) in spans.iter().zip(&lines) {
            for (range, _) in spans {
                assert!(range.end <= line.len(), "{range:?} in {line:?}");
                assert!(line.is_char_boundary(range.start) && line.is_char_boundary(range.end));
            }
        }
        assert!(
            spans[0]
                .iter()
                .any(|(range, color)| { *color == colors.keyword && range.start == 0 })
        );
        assert!(spans[1].is_empty());
    }

    #[test]
    fn unknown_extensions_stay_plain() {
        let lines: Vec<SharedString> = vec!["whatever".into()];
        let colors = crate::ui::Theme::ayu(true).colors.syntax;
        let spans = highlight_lines(Path::new("Cargo.lock"), &lines, &colors);
        assert_eq!(spans.len(), 1);
        assert!(spans[0].is_empty());
    }
}
