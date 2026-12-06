//! Find in chat (⌘F): a small bar over the transcript that steps through
//! messages containing the query and highlights it in their text.

use super::*;

pub(super) const FIND_CONTEXT: &str = "ChatFind";

pub(super) struct FindBar {
    input: Entity<TextInput>,
    query: SharedString,
    /// Position in the matching rows.
    current: usize,
    focus: bool,
    /// The last scan: query, row count, last row's text length, matching rows.
    /// shortcut: misses an edit to an older row that keeps the row count, add a rows revision if that happens.
    cache: std::cell::RefCell<Option<FindCache>>,
    _subscription: Subscription,
}

type FindCache = (SharedString, usize, usize, Vec<usize>);

fn row_text(row: &Row) -> Option<&str> {
    match row {
        Row::User { text, .. } => Some(text.as_ref()),
        Row::Assistant { text, .. } => Some(text.as_str()),
        _ => None,
    }
}

impl ChatView {
    /// Rows of user and assistant messages that contain the query. Scans
    /// again only when the query or the rows change (a new row, streaming).
    fn find_rows(&self, cx: &App) -> Vec<usize> {
        let Some(find) = &self.find else {
            return Vec::new();
        };
        let query = find.input.read(cx).text();
        if query.is_empty() {
            return Vec::new();
        }
        let last_len = self
            .transcript
            .rows
            .last()
            .and_then(row_text)
            .map_or(0, str::len);
        let mut cache = find.cache.borrow_mut();
        if let Some((cached, count, len, rows)) = cache.as_ref()
            && *cached == query
            && *count == self.transcript.rows.len()
            && *len == last_len
        {
            return rows.clone();
        }
        let rows: Vec<usize> = self
            .transcript
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row_text(row)
                    .is_some_and(|text| !crate::selectable::find_offsets(text, &query).is_empty())
            })
            .map(|(index, _)| index)
            .collect();
        *cache = Some((query, self.transcript.rows.len(), last_len, rows.clone()));
        rows
    }

    pub fn open_find(&mut self, _: &FindInChat, _: &mut Window, cx: &mut Context<Self>) {
        match &mut self.find {
            Some(find) => find.focus = true,
            None => {
                let input = cx.new(|cx| TextInput::single_line("Find in chat", cx));
                let subscription = cx.observe(&input, |this, input, cx| {
                    let query = input.read(cx).text();
                    // The observer also fires on caret moves.
                    if let Some(find) = &mut this.find
                        && find.query != query
                    {
                        find.query = query;
                        find.current = 0;
                        this.show_find_match(cx);
                    }
                });
                self.find = Some(FindBar {
                    input,
                    query: SharedString::default(),
                    current: 0,
                    focus: true,
                    cache: Default::default(),
                    _subscription: subscription,
                });
            }
        }
        cx.notify();
    }

    pub(super) fn close_find(
        &mut self,
        _: &FindClose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.find = None;
        self.selection
            .update(cx, |selection, cx| selection.set_find(None, cx));
        window.focus(&self.composer.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    fn step_find(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.find_rows(cx).len();
        if let Some(find) = &mut self.find
            && count > 0
        {
            find.current = (find.current as isize + delta).rem_euclid(count as isize) as usize;
        }
        self.show_find_match(cx);
    }

    /// Highlights the query and scrolls to the current match.
    fn show_find_match(&mut self, cx: &mut Context<Self>) {
        let rows = self.find_rows(cx);
        let Some(find) = &self.find else {
            return;
        };
        let query = find.input.read(cx).text();
        let row = rows
            .get(find.current.min(rows.len().saturating_sub(1)))
            .copied();
        let highlight = (!query.is_empty()).then(|| (query.clone(), row));
        self.selection
            .update(cx, |selection, cx| selection.set_find(highlight, cx));
        if let Some(row) = row {
            let text = match &self.transcript.rows[row] {
                Row::User { text, .. } => text.as_ref(),
                Row::Assistant { text, .. } => text.as_str(),
                _ => "",
            };
            let first = crate::selectable::find_offsets(text, &query)
                .first()
                .copied()
                .unwrap_or(0);
            self.list_state.scroll_to(gpui::ListOffset {
                item_ix: row,
                offset_in_item: px(0.),
            });
            self.reveal_within = Some((row, first as f32 / text.len().max(1) as f32));
        }
        cx.notify();
    }

    pub(super) fn render_find_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let count = self.find_rows(cx).len();
        let find = self.find.as_mut()?;
        if std::mem::take(&mut find.focus) {
            window.focus(&find.input.read(cx).focus_handle(cx), cx);
        }
        let colors = cx.theme().colors.clone();
        let has_query = !find.input.read(cx).text().is_empty();
        let label = match (has_query, count) {
            (false, _) => String::new(),
            (true, 0) => "No results".to_string(),
            (true, count) => format!("{} of {count}", find.current.min(count - 1) + 1),
        };
        Some(
            h_flex()
                .key_context(FIND_CONTEXT)
                .absolute()
                .top(px(12.))
                .right(px(16.))
                .w(px(320.))
                .h(px(36.))
                .pl(px(10.))
                .pr(px(4.))
                .gap(px(4.))
                .rounded(px(8.))
                .border_1()
                .border_color(colors.border_variant)
                .bg(crate::ui::overlay_background(&colors))
                .shadow_lg()
                .occlude()
                .on_action(cx.listener(|this, _: &Submit, _, cx| this.step_find(1, cx)))
                .on_action(
                    cx.listener(|this, _: &text_input::Newline, _, cx| this.step_find(-1, cx)),
                )
                .on_action(cx.listener(Self::close_find))
                .child(
                    Icon::new(IconName::Search)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .child(div().flex_1().min_w(px(0.)).child(find.input.clone()))
                .child(Label::new(label).size(LabelSize::XSmall).color(
                    if has_query && count == 0 {
                        Color::Error
                    } else {
                        Color::Muted
                    },
                ))
                .child(
                    IconButton::new("find-previous", IconName::ArrowUp)
                        .size(ButtonSize::Compact)
                        .icon_size(IconSize::XSmall)
                        .disabled(count == 0)
                        .tooltip(Tooltip::with_keys("Previous match", "⇧Enter"))
                        .on_click(cx.listener(|this, _, _, cx| this.step_find(-1, cx))),
                )
                .child(
                    IconButton::new("find-next", IconName::ChevronDown)
                        .size(ButtonSize::Compact)
                        .icon_size(IconSize::XSmall)
                        .disabled(count == 0)
                        .tooltip(Tooltip::with_keys("Next match", "Enter"))
                        .on_click(cx.listener(|this, _, _, cx| this.step_find(1, cx))),
                )
                .child(
                    IconButton::new("find-close", IconName::Close)
                        .size(ButtonSize::Compact)
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::with_keys("Close", "Esc"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_find(&FindClose, window, cx)
                        })),
                )
                .into_any_element(),
        )
    }
}
