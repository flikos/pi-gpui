//! The stage marks: a compact column of grey ticks beside the transcript,
//! one per question of yours, opening the list of questions on hover.

use super::*;

/// How long the list stays after the pointer leaves, so crossing the gap
/// between the ticks and the list does not close it.
const STAGE_CLOSE_DELAY: Duration = Duration::from_millis(250);

/// One question marked in the column.
struct Stage {
    /// The row it starts at.
    row: usize,
    /// The question as one line, for the list.
    title: SharedString,
}

impl ChatView {
    /// The stage column, or `None` while nothing was asked yet.
    pub(super) fn render_stages(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let stages = self.stages();
        if stages.is_empty() {
            return None;
        }
        let colors = cx.theme().colors.clone();
        // Few steps read comfortably; many stay a compact block. Each row is
        // one contiguous click target, so the gaps between bars still respond.
        let step = match stages.len() {
            0..=10 => px(16.),
            11..=24 => px(7.),
            _ => px(4.),
        };
        let mut marks = v_flex().items_end();
        for stage in &stages {
            let row = stage.row;
            marks = marks.child(
                div()
                    .id(ElementId::Name(format!("stage-mark:{row}").into()))
                    .w(px(16.))
                    .h(step)
                    .flex()
                    .items_center()
                    .justify_end()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.goto_stage(row, cx)))
                    .child(
                        div()
                            .w(px(14.))
                            .h(px(2.))
                            .rounded(px(1.))
                            .bg(colors.text_muted.opacity(0.7)),
                    ),
            );
        }

        let list = self.stages_open.then(|| {
            let mut rows = v_flex().p(px(6.));
            for stage in &stages {
                let row = stage.row;
                rows = rows.child(
                    div()
                        .id(ElementId::Name(format!("stage-row:{row}").into()))
                        .w_full()
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|style| style.bg(colors.ghost_element_hover))
                        .on_click(cx.listener(move |this, _, _, cx| this.goto_stage(row, cx)))
                        .child(
                            Label::new(stage.title.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                );
            }
            v_flex()
                .id("stage-card")
                // A handler of its own keeps clicks from reaching the transcript
                // under the list; the wheel is stopped at the column below.
                .on_click(|_, _, _| {})
                .w(px(360.))
                .rounded(px(10.))
                .border_1()
                .border_color(colors.border_variant)
                .bg(colors.elevated_surface_background)
                .shadow_lg()
                .child(
                    div().px(px(10.)).pt(px(7.)).pb(px(3.)).child(
                        Label::new("Your messages")
                            .size(LabelSize::XSmall)
                            .color(Color::Placeholder),
                    ),
                )
                .child(
                    div()
                        .id("stage-list")
                        .max_h(px(360.))
                        .overflow_y_scroll()
                        .track_scroll(&self.stages_scroll)
                        .child(rows),
                )
                .into_any_element()
        });

        Some(
            div()
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .right(px(20.))
                .flex()
                .items_center()
                .child(
                    // One hover target for the ticks and the list, so moving
                    // between them keeps the list open; the wheel over it is
                    // stopped here, never passed on to the transcript behind.
                    h_flex()
                        .id("stages")
                        .items_center()
                        .gap(px(6.))
                        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                            this.keep_stages_open(*hovered, cx)
                        }))
                        .on_scroll(cx.listener(|this, _, _, cx| {
                            if this.stages_open {
                                cx.stop_propagation();
                            }
                        }))
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            if this.stages_open {
                                this.stages_open = false;
                                this.stages_close = None;
                                cx.notify();
                            }
                        }))
                        .when_some(list, |this, list| this.child(list))
                        .child(marks),
                )
                .into_any_element(),
        )
    }

    /// Hovering the ticks or the list opens it; leaving both closes it after
    /// a moment, so the pointer can cross the gap between them.
    fn keep_stages_open(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if hovered {
            self.stages_close = None;
            if !self.stages_open {
                self.stages_open = true;
                cx.notify();
            }
            return;
        }
        if !self.stages_open || self.stages_close.is_some() {
            return;
        }
        self.stages_close = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STAGE_CLOSE_DELAY).await;
            this.update(cx, |this, cx| {
                this.stages_close = None;
                if this.stages_open {
                    this.stages_open = false;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Your questions in order, as the column marks them.
    fn stages(&self) -> Vec<Stage> {
        self.transcript
            .rows
            .iter()
            .enumerate()
            .filter_map(|(row, value)| match value {
                Row::User { text, .. } => Some(Stage {
                    row,
                    title: sessions::one_line(&attachments::display_text(text), 72).into(),
                }),
                _ => None,
            })
            .collect()
    }

    fn goto_stage(&mut self, row: usize, cx: &mut Context<Self>) {
        self.list_state.scroll_to(gpui::ListOffset {
            item_ix: row,
            offset_in_item: px(0.),
        });
        cx.notify();
    }
}
