//! Read-only text that can be selected with the mouse and copied: messages,
//! thoughts and tool output in the transcript. Plain GPUI text cannot be
//! selected, so this element shapes and paints its text itself.
//!
//! One selection spans blocks: it starts in the block where the drag began and
//! ends in the block under the pointer, highlighting the blocks in between
//! whole. Blocks are ordered by the numbers in their key (`{row}:md3.1`), which
//! is the order the transcript paints them in. The selection lives in a shared
//! [`TextSelection`] entity rather than in the element, so it survives the
//! virtualized list re-creating rows while scrolling.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    App, AvailableSpace, Bounds, Context, CursorStyle, DispatchPhase, ElementId, Entity,
    FocusHandle, FontStyle, FontWeight, GlobalElementId, Hitbox, HitboxBehavior, Hsla, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point,
    SharedString, StrikethroughStyle, Style, TextAlign, TextRun, UnderlineStyle, Window, fill,
    point, prelude::*, px, relative, size,
};

use crate::text_input::{TextLayout, paragraph_range_at, word_range_at};
use crate::ui::{ActiveTheme as _, Color, LabelSize};

/// Inline formatting for a byte range of a [`SelectableText`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpanStyle {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    /// Syntax highlighting color.
    pub color: Option<Hsla>,
    /// Opened on a plain click (one that selects nothing).
    pub link: Option<SharedString>,
}

/// One end of a selection: the block it is in, and a byte offset in the text.
#[derive(Clone)]
struct Endpoint {
    order: Vec<u64>,
    key: SharedString,
    offset: usize,
}

impl Endpoint {
    fn is_in(&self, key: &SharedString) -> bool {
        &self.key == key
    }
}

pub struct TextSelection {
    /// Where the drag started and where the pointer is now.
    anchor: Option<Endpoint>,
    head: Option<Endpoint>,
    dragging: bool,
    /// Receives keyboard focus on selection, so Copy reaches the owning view.
    copy_focus: FocusHandle,
    /// Relative file links resolve against this folder (the session's project).
    link_base: Option<PathBuf>,
    /// Find in chat: the query and the row of the current match. Blocks
    /// keyed `<row>:user` or `<row>:md…` highlight it.
    find: Option<(SharedString, Option<usize>)>,
    /// Text of every block painted in the last frame, in document order. Copy
    /// reads it: only painted blocks are known, and only they can be selected.
    blocks: Vec<(Vec<u64>, SharedString)>,
    /// Right-click menu: where it opened and the text to copy. The text is a
    /// snapshot, so the menu still works if the click clears the selection.
    menu: Option<(Point<Pixels>, SharedString)>,
}

impl TextSelection {
    pub fn new(copy_focus: FocusHandle) -> Self {
        Self {
            anchor: None,
            head: None,
            dragging: false,
            copy_focus,
            link_base: None,
            find: None,
            blocks: Vec::new(),
            menu: None,
        }
    }

    pub fn menu(&self) -> Option<(Point<Pixels>, SharedString)> {
        self.menu.clone()
    }

    pub fn has_menu(&self) -> bool {
        self.menu.is_some()
    }

    pub fn open_menu(
        &mut self,
        position: Point<Pixels>,
        text: SharedString,
        cx: &mut Context<Self>,
    ) {
        self.menu = Some((position, text));
        cx.notify();
    }

    pub fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    pub fn copy_focus_handle(&self) -> FocusHandle {
        self.copy_focus.clone()
    }

    pub fn set_find(
        &mut self,
        find: Option<(SharedString, Option<usize>)>,
        cx: &mut Context<Self>,
    ) {
        if self.find != find {
            self.find = find;
            cx.notify();
        }
    }

    pub fn with_link_base(mut self, base: PathBuf) -> Self {
        self.link_base = Some(base);
        self
    }

    pub fn selected_text(&self) -> Option<String> {
        let (Some(anchor), Some(head)) = (&self.anchor, &self.head) else {
            return None;
        };
        picked_text(&self.blocks, anchor, head)
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if self.anchor.take().is_some() {
            self.head = None;
            self.dragging = false;
            cx.notify();
        }
    }

    /// Records the text of a block painted this frame, for Copy.
    fn see(&mut self, order: Vec<u64>, text: SharedString) {
        match self.blocks.iter_mut().find(|(seen, _)| *seen == order) {
            Some(seen) => seen.1 = text,
            None => self.blocks.push((order, text)),
        }
        self.blocks.sort_by(|left, right| left.0.cmp(&right.0));
    }

    fn begin(
        &mut self,
        order: Vec<u64>,
        key: SharedString,
        text: SharedString,
        offset: usize,
        clicks: usize,
    ) {
        let range = match clicks {
            2 => word_range_at(&text, offset),
            3.. => paragraph_range_at(&text, offset),
            _ => offset..offset,
        };
        self.anchor = Some(Endpoint {
            order: order.clone(),
            key: key.clone(),
            offset: range.start,
        });
        self.head = Some(Endpoint {
            order,
            key,
            offset: range.end,
        });
        self.dragging = clicks == 1;
    }

    /// Moves the far end of the selection into `key`, at `offset`; `true` when
    /// it moved.
    fn extend(&mut self, order: Vec<u64>, key: SharedString, offset: usize) -> bool {
        if !self.dragging {
            return false;
        }
        let Some(head) = &mut self.head else {
            return false;
        };
        if head.order == order && head.offset == offset && head.is_in(&key) {
            return false;
        }
        head.order = order;
        head.key = key;
        head.offset = offset;
        true
    }

    /// The part of the block at `order` the selection covers, if any.
    fn range_in(&self, order: &[u64], len: usize) -> Option<Range<usize>> {
        let (Some(anchor), Some(head)) = (&self.anchor, &self.head) else {
            return None;
        };
        range_for(order, len, anchor, head)
    }

    fn is_empty(&self) -> bool {
        match (&self.anchor, &self.head) {
            (Some(anchor), Some(head)) => {
                anchor.order == head.order && anchor.offset == head.offset
            }
            _ => true,
        }
    }
}

/// The numbers a block's key carries, in order: `7:md3.1` is `[7, 3, 1]`.
/// Blocks sort by them, which is the order the transcript paints them in.
fn key_order(key: &str) -> Vec<u64> {
    key.split(|character: char| !character.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().unwrap_or_default())
        .collect()
}

/// The part of one block that belongs to the selection between `anchor` and
/// `head`: the start block up to its end, the blocks in between whole, the end
/// block from its start.
fn range_for(
    order: &[u64],
    len: usize,
    anchor: &Endpoint,
    head: &Endpoint,
) -> Option<Range<usize>> {
    let (start, end) =
        if (anchor.order.as_slice(), anchor.offset) <= (head.order.as_slice(), head.offset) {
            (anchor, head)
        } else {
            (head, anchor)
        };
    let first = start.order.as_slice();
    let last = end.order.as_slice();
    match (order == first, order == last) {
        (true, true) => Some(start.offset.min(len)..end.offset.min(len)),
        (true, false) => Some(start.offset.min(len)..len),
        (false, true) => Some(0..end.offset.min(len)),
        (false, false) if first < order && order < last => Some(0..len),
        _ => None,
    }
}

/// The text under the selection, one block per line, as the painted blocks
/// hold it.
fn picked_text(
    blocks: &[(Vec<u64>, SharedString)],
    anchor: &Endpoint,
    head: &Endpoint,
) -> Option<String> {
    let mut picked = Vec::new();
    for (order, text) in blocks {
        let Some(range) = range_for(order, text.len(), anchor, head) else {
            continue;
        };
        if !range.is_empty() {
            picked.push(&text[range]);
        }
    }
    (!picked.is_empty()).then(|| picked.join("\n"))
}

pub struct SelectableText {
    key: SharedString,
    text: SharedString,
    selection: Entity<TextSelection>,
    color: Option<Color>,
    size: Option<LabelSize>,
    /// Font size and line height, overriding `size`.
    text_size: Option<(Pixels, Pixels)>,
    weight: Option<FontWeight>,
    italic: bool,
    monospace: bool,
    font_family: Option<SharedString>,
    /// Lay out on one line per hard line break and report the natural width.
    no_wrap: bool,
    /// Wrap only text whose shaped lines are wider than the element.
    wrap_when_wider: bool,
    spans: Rc<[(Range<usize>, SpanStyle)]>,
}

impl SelectableText {
    /// `key` identifies the block across frames (e.g. `"12:text"`).
    pub fn new(
        key: impl Into<SharedString>,
        text: impl Into<SharedString>,
        selection: &Entity<TextSelection>,
    ) -> Self {
        Self {
            key: key.into(),
            text: text.into(),
            selection: selection.clone(),
            color: None,
            size: None,
            text_size: None,
            weight: None,
            italic: false,
            monospace: false,
            font_family: None,
            no_wrap: false,
            wrap_when_wider: false,
            spans: Rc::from([]),
        }
    }

    pub fn font_family(mut self, family: impl Into<SharedString>) -> Self {
        self.font_family = Some(family.into());
        self
    }

    pub fn no_wrap(mut self) -> Self {
        self.no_wrap = true;
        self
    }

    /// For an element sized to its text (a table cell): gpui wraps by adding
    /// up single characters, which can come out a little wider than the
    /// shaped line and would wrap text that fits exactly.
    pub fn wrap_when_wider(mut self) -> Self {
        self.wrap_when_wider = true;
        self
    }

    /// Sorted, non-overlapping styled ranges.
    pub fn spans(mut self, spans: Vec<(Range<usize>, SpanStyle)>) -> Self {
        self.spans = spans.into();
        self
    }

    pub fn text_size(mut self, font_size: Pixels, line_height: Pixels) -> Self {
        self.text_size = Some((font_size, line_height));
        self
    }

    pub fn weight(mut self, weight: FontWeight) -> Self {
        self.weight = Some(weight);
        self
    }

    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    pub fn size(mut self, size: LabelSize) -> Self {
        self.size = Some(size);
        self
    }

    pub fn italic(mut self) -> Self {
        self.italic = true;
        self
    }

    pub fn monospace(mut self) -> Self {
        self.monospace = true;
        self
    }

    /// Runs, font size and line height derived from the inherited text style.
    fn text_params(&self, window: &Window, cx: &App) -> (Vec<TextRun>, Pixels, Pixels) {
        let mut style = window.text_style();
        let code_font = crate::settings::Settings::get(cx)
            .buffer_font_family
            .clone();
        if self.monospace {
            style.font_family = code_font.clone();
        }
        if let Some(family) = &self.font_family {
            style.font_family = family.clone();
        }
        if self.italic {
            style.font_style = FontStyle::Italic;
        }
        if let Some(weight) = self.weight {
            style.font_weight = weight;
        }
        let (font_size, line_height) = match (self.text_size, self.size) {
            (Some(text_size), _) => text_size,
            (None, Some(size)) => (size.pixels(cx), size.line_height(cx)),
            (None, None) => (
                style.font_size.to_pixels(window.rem_size()),
                window.line_height(),
            ),
        };
        let base = TextRun {
            len: 0,
            font: style.font(),
            color: self.color.map_or(style.color, |color| color.text(cx)),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let colors = &cx.theme().colors;
        let mut runs = Vec::with_capacity(self.spans.len() * 2 + 1);
        let mut position = 0;
        let len = self.text.len();
        for (range, span) in self.spans.iter() {
            let range = range.start.clamp(position, len)..range.end.clamp(position, len);
            if range.start > position {
                runs.push(TextRun {
                    len: range.start - position,
                    ..base.clone()
                });
            }
            if range.is_empty() {
                continue;
            }
            let mut run = TextRun {
                len: range.len(),
                ..base.clone()
            };
            // Inline styles follow Zed's agent markdown style.
            if let Some(color) = span.color {
                run.color = color;
            }
            if span.bold {
                run.font.weight = FontWeight::BOLD;
                run.color = colors.text;
            }
            if span.italic {
                run.font.style = FontStyle::Italic;
            }
            if span.code {
                run.font.family = code_font.clone();
                run.background_color = Some(colors.text.opacity(0.08));
            }
            if span.strike {
                run.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.),
                    color: Some(run.color),
                });
            }
            if span.link.is_some() {
                run.color = colors.text_accent;
                run.background_color = Some(colors.text.opacity(0.025));
                run.underline = Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(colors.text_accent.opacity(0.5)),
                    wavy: false,
                });
            }
            runs.push(run);
            position = range.end;
        }
        if position < len || runs.is_empty() {
            runs.push(TextRun {
                len: len - position,
                ..base
            });
        }
        (runs, font_size, line_height)
    }

    /// Width of the text on one line per hard line break, with its styles.
    pub fn natural_width(&self, window: &mut Window, cx: &App) -> Pixels {
        let (runs, font_size, line_height) = self.text_params(window, cx);
        window
            .text_system()
            .shape_text(self.text.clone(), font_size, &runs, None, None)
            .map(|lines| {
                lines
                    .iter()
                    .map(|line| line.size(line_height).width)
                    .fold(px(0.), Pixels::max)
            })
            .unwrap_or_default()
    }

    fn shape(&self, width: Option<Pixels>, window: &mut Window, cx: &App) -> Option<TextLayout> {
        let (runs, font_size, line_height) = self.text_params(window, cx);
        let lines = shape_lines(
            &self.text,
            font_size,
            &runs,
            width,
            self.wrap_when_wider,
            window,
        );
        Some(TextLayout::new(lines?, line_height))
    }
}

/// Shapes `text` wrapped at `width`. With `wrap_when_wider`, text whose
/// shaped lines fit the width stays unwrapped.
fn shape_lines(
    text: &SharedString,
    font_size: Pixels,
    runs: &[TextRun],
    width: Option<Pixels>,
    wrap_when_wider: bool,
    window: &mut Window,
) -> Option<Vec<gpui::WrappedLine>> {
    let text_system = window.text_system();
    if wrap_when_wider && let Some(width) = width {
        let unwrapped = text_system
            .shape_text(text.clone(), font_size, runs, None, None)
            .ok()?;
        if unwrapped
            .iter()
            .all(|line| line.unwrapped_layout.width <= width + px(0.5))
        {
            return Some(unwrapped.into_vec());
        }
    }
    text_system
        .shape_text(text.clone(), font_size, runs, width, None)
        .ok()
        .map(|lines| lines.into_vec())
}

pub struct PrepaintState {
    layout: Option<Rc<TextLayout>>,
    hitbox: Hitbox,
    selections: Vec<PaintQuad>,
}

impl Element for SelectableText {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let (runs, font_size, line_height) = self.text_params(window, cx);
        let text = self.text.clone();
        let no_wrap = self.no_wrap;
        let wrap_when_wider = self.wrap_when_wider;
        let mut style = Style::default();
        if no_wrap {
            // Natural width; a scrolling parent shows what does not fit.
            style.flex_shrink = 0.;
        } else {
            style.size.width = relative(1.).into();
        }
        let layout_id =
            window.request_measured_layout(style, move |known, available, window, _cx| {
                let width = if no_wrap {
                    None
                } else {
                    known.width.or(match available.width {
                        AvailableSpace::Definite(width) => Some(width),
                        _ => None,
                    })
                };
                let lines = shape_lines(&text, font_size, &runs, width, wrap_when_wider, window)
                    .unwrap_or_default();
                let height = lines
                    .iter()
                    .map(|line| line.size(line_height).height)
                    .fold(px(0.), |total, height| total + height)
                    .max(line_height);
                let width = width.unwrap_or_else(|| {
                    lines
                        .iter()
                        .map(|line| line.size(line_height).width)
                        .fold(px(0.), Pixels::max)
                });
                size(width, height)
            });
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let wrap_width = (!self.no_wrap).then_some(bounds.size.width);
        let layout = self.shape(wrap_width, window, cx).map(Rc::new);
        // Painted blocks are the ones a selection can cover and Copy can read.
        let order = key_order(&self.key);
        let text = self.text.clone();
        self.selection
            .update(cx, |state, _| state.see(order.clone(), text));
        let mut selections = Vec::new();
        if let Some(layout) = &layout {
            let state = self.selection.read(cx);
            if let Some((query, current)) = &state.find
                && let Some(row) = find_row(&self.key)
            {
                let accent = cx.theme().colors.text_accent;
                let color = accent.opacity(if *current == Some(row) { 0.45 } else { 0.2 });
                for start in find_offsets(&self.text, query) {
                    let range = start..start + query.len();
                    selections.extend(range_quads(layout, bounds, &self.text, range, color));
                }
            }
            if let Some(range) = state.range_in(&order, self.text.len()) {
                let color = cx.theme().colors.info.opacity(0.3);
                selections.extend(range_quads(layout, bounds, &self.text, range, color));
            }
        }
        PrepaintState {
            layout,
            hitbox,
            selections,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_cursor_style(CursorStyle::IBeam, &prepaint.hitbox);
        let Some(layout) = prepaint.layout.clone() else {
            return;
        };
        for (line, top) in layout.lines.iter().zip(&layout.line_tops) {
            if !self.spans.is_empty() {
                line.paint_background(
                    bounds.origin + point(px(0.), *top),
                    layout.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                )
                .ok();
            }
            if let Err(error) = line.paint(
                bounds.origin + point(px(0.), *top),
                layout.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            ) {
                eprintln!("pi-gpui: failed to paint text: {error}");
            }
        }

        // Over the text, so code backgrounds do not hide it.
        for selection in prepaint.selections.drain(..) {
            window.paint_quad(selection);
        }

        let origin = bounds.origin;
        let hitbox = prepaint.hitbox.clone();
        let selection = self.selection.clone();
        let key = self.key.clone();
        let text = self.text.clone();
        let order = key_order(&self.key);
        window.on_mouse_event({
            let (layout, hitbox) = (layout.clone(), hitbox.clone());
            let selection = selection.clone();
            let key = key.clone();
            let order = order.clone();
            move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                    return;
                }
                if hitbox.is_hovered(window) {
                    let offset = layout.offset_for_position(event.position - origin);
                    let focus = selection.update(cx, |selection, cx| {
                        selection.begin(
                            order.clone(),
                            key.clone(),
                            text.clone(),
                            offset,
                            event.click_count,
                        );
                        cx.notify();
                        selection.copy_focus.clone()
                    });
                    window.focus(&focus, cx);
                } else {
                    // A click elsewhere ends the selection this block holds.
                    selection.update(cx, |selection, cx| {
                        let owns = |end: &Option<Endpoint>| {
                            end.as_ref().is_some_and(|end| end.is_in(&key))
                        };
                        if owns(&selection.anchor) || owns(&selection.head) {
                            selection.clear(cx);
                        }
                    });
                }
            }
        });
        window.on_mouse_event({
            let layout = layout.clone();
            let selection = selection.clone();
            let key = key.clone();
            let order = order.clone();
            let hitbox = hitbox.clone();
            move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let head_here = {
                    let selection = selection.read(cx);
                    selection.dragging
                        && selection.head.as_ref().is_some_and(|head| head.is_in(&key))
                };
                // The block under the pointer takes the far end of the
                // selection; the block that holds it keeps following the
                // pointer past its own edges.
                if !head_here && !hitbox.is_hovered(window) {
                    return;
                }
                let offset = layout.offset_for_position(event.position - origin);
                selection.update(cx, |selection, cx| {
                    if selection.extend(order.clone(), key.clone(), offset) {
                        cx.notify();
                    }
                });
            }
        });
        window.on_mouse_event({
            let hitbox = hitbox.clone();
            let selection = selection.clone();
            move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Right
                    || !hitbox.is_hovered(window)
                {
                    return;
                }
                let Some(text) = selection.read(cx).selected_text() else {
                    return;
                };
                let focus = selection.read(cx).copy_focus_handle();
                window.focus(&focus, cx);
                selection.update(cx, |selection, cx| {
                    selection.open_menu(event.position, text.into(), cx)
                });
                cx.stop_propagation();
            }
        });
        let links: Vec<(Range<usize>, SharedString)> = self
            .spans
            .iter()
            .filter_map(|(range, span)| Some((range.clone(), span.link.clone()?)))
            .collect();
        let hitbox = prepaint.hitbox.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let clicked = selection.update(cx, |selection, _| {
                let owns = |end: &Option<Endpoint>| end.as_ref().is_some_and(|end| end.is_in(&key));
                let owned = owns(&selection.anchor) || owns(&selection.head);
                let clicked = owned && selection.dragging && selection.is_empty();
                if owned {
                    selection.dragging = false;
                }
                clicked
            });
            // A click that selected nothing follows a link under the pointer.
            if clicked && !links.is_empty() && hitbox.is_hovered(window) {
                let offset = layout.offset_for_position(event.position - origin);
                if let Some((_, url)) = links.iter().find(|(range, _)| range.contains(&offset)) {
                    let base = selection.read(cx).link_base.clone();
                    open_link(url, base.as_deref(), cx);
                }
            }
        });
    }
}

/// One quad per line of `range`, so a wrapped match is highlighted whole.
fn range_quads(
    layout: &TextLayout,
    bounds: Bounds<Pixels>,
    text: &str,
    range: Range<usize>,
    color: Hsla,
) -> Vec<PaintQuad> {
    let mut quads = Vec::new();
    if range.is_empty() || !text.is_char_boundary(range.start) {
        return quads;
    }
    let mut start = layout.position_for_offset(range.start);
    // At a soft wrap the start offset reports the previous row's end.
    let first_char = text[range.start..].chars().next().map_or(1, char::len_utf8);
    let after_first = layout.position_for_offset((range.start + first_char).min(range.end));
    if after_first.y > start.y {
        start = point(px(0.), after_first.y);
    }
    let end = layout.position_for_offset(range.end);
    let line_height = layout.line_height;
    let mut row_top = start.y;
    while row_top <= end.y {
        let left = if row_top == start.y { start.x } else { px(0.) };
        let right = if row_top == end.y {
            end.x
        } else {
            bounds.size.width
        };
        if right > left {
            quads.push(fill(
                Bounds::from_corners(
                    bounds.origin + point(left, row_top),
                    bounds.origin + point(right, row_top + line_height),
                ),
                color,
            ));
        }
        row_top += line_height;
    }
    quads
}

/// The chat row of a message block (`12:user`, `12:md:0.1`), for find.
fn find_row(key: &str) -> Option<usize> {
    let (row, part) = key.split_once(':')?;
    (part == "user" || part.starts_with("md"))
        .then(|| row.parse().ok())
        .flatten()
}

/// Byte offsets where `query` occurs, ignoring ASCII case.
// shortcut: non-ASCII letters match case-sensitively, keeps byte offsets intact; fold Unicode if users ask.
pub fn find_offsets(text: &str, query: &str) -> Vec<usize> {
    if query.is_empty() {
        return Vec::new();
    }
    let (text, query) = (text.as_bytes(), query.as_bytes());
    let mut offsets = Vec::new();
    let mut index = 0;
    while index + query.len() <= text.len() {
        if text[index..index + query.len()].eq_ignore_ascii_case(query) {
            offsets.push(index);
            index += query.len();
        } else {
            index += 1;
        }
    }
    offsets
}

/// Opens a link from an answer. Web and mail links go to the browser. Anything
/// else is a file: `file://` URLs, absolute paths, `~/...` and paths relative
/// to the project, optionally with a `#anchor` or a `:line` suffix. macOS
/// cannot open a bare path as a URL (error -50), so files open with the
/// system's default app.
pub fn open_link(link: &str, base: Option<&Path>, cx: &App) {
    let link = link.trim();
    let scheme = link
        .split_once(':')
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    match scheme.as_deref() {
        Some("http" | "https" | "mailto") => return cx.open_url(link),
        Some("file") => {}
        // Other schemes (`vscode:`, `zed:`...) but not Windows-like `C:` or `src/a.rs:12`.
        Some(scheme)
            if scheme.len() > 1
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
                && !link.contains(' ')
                && link[scheme.len() + 1..].starts_with("//") =>
        {
            return cx.open_url(link);
        }
        _ => {}
    }
    match resolve_file_link(link, base) {
        Some(path) => cx.open_with_system(&path),
        None => eprintln!("pi-gpui: link target not found: {link}"),
    }
}

fn resolve_file_link(link: &str, base: Option<&Path>) -> Option<PathBuf> {
    let raw = link.strip_prefix("file://").unwrap_or(link);
    let raw = raw.split('#').next().unwrap_or(raw);
    let decoded = percent_decode(raw);
    let mut candidates = vec![decoded.clone()];
    // `src/main.rs:12` or `src/main.rs:12:5`.
    let mut trimmed = decoded.as_str();
    for _ in 0..2 {
        match trimmed.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) => {
                trimmed = head;
                candidates.push(trimmed.to_string());
            }
            _ => break,
        }
    }
    candidates.into_iter().find_map(|candidate| {
        let path = if let Some(rest) = candidate.strip_prefix("~/") {
            crate::sessions::home_directory()?.join(rest)
        } else if Path::new(&candidate).is_absolute() {
            PathBuf::from(&candidate)
        } else {
            base?.join(&candidate)
        };
        path.exists().then_some(path)
    })
}

/// `%20` and friends; invalid sequences stay as they are.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(byte) = text
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

#[cfg(test)]
mod link_tests {
    use super::*;

    #[test]
    fn file_links_resolve_like_paths() {
        let root = std::env::temp_dir().join(format!("pi-gpui-links-{}", std::process::id()));
        std::fs::create_dir_all(root.join("docs")).expect("dir");
        let file = root.join("docs/my cv.pdf");
        std::fs::write(&file, b"x").expect("file");

        assert_eq!(
            resolve_file_link("docs/my cv.pdf", Some(&root)),
            Some(file.clone())
        );
        assert_eq!(
            resolve_file_link("docs/my%20cv.pdf", Some(&root)),
            Some(file.clone())
        );
        let absolute = format!("file://{}", file.display()).replace(' ', "%20");
        assert_eq!(resolve_file_link(&absolute, None), Some(file.clone()));
        assert_eq!(
            resolve_file_link(&format!("{}:12", file.display()), None),
            Some(file.clone())
        );
        assert_eq!(
            resolve_file_link("docs/my cv.pdf#page=2", Some(&root)),
            Some(file)
        );
        assert_eq!(resolve_file_link("docs/missing.pdf", Some(&root)), None);

        std::fs::remove_dir_all(&root).ok();
    }
    #[test]
    fn find_ignores_ascii_case_and_targets_messages() {
        assert_eq!(find_offsets("Café cafe CAFE", "cafe"), [6, 11]);
        assert_eq!(find_offsets("aaaa", "aa"), [0, 2]);
        assert!(find_offsets("abc", "").is_empty());
    }
}
#[cfg(test)]
mod selection_tests {
    use super::*;

    fn end(order: &[u64], offset: usize) -> Endpoint {
        Endpoint {
            order: order.to_vec(),
            key: SharedString::from(format!("{order:?}")),
            offset,
        }
    }

    fn block(order: &[u64], text: &str) -> (Vec<u64>, SharedString) {
        (order.to_vec(), SharedString::from(text))
    }

    #[test]
    fn keys_order_by_the_numbers_they_carry() {
        assert_eq!(key_order("7:md3.1"), [7, 3, 1]);
        assert_eq!(key_order("7:user"), [7]);
        assert_eq!(key_order("dlg:plain"), Vec::<u64>::new());
        // Row 10 comes after row 9, and `md10` after `md2`, unlike as text.
        assert!(key_order("9:md2") < key_order("9:md10"));
        assert!(key_order("9:md2") < key_order("10:md0"));
    }

    #[test]
    fn a_selection_covers_the_blocks_between_its_ends() {
        let anchor = end(&[1, 0], 4);
        let head = end(&[1, 2], 3);
        // The start block runs to its end, the middle one is whole, the end
        // block starts at zero; blocks outside the range stay unselected.
        assert_eq!(range_for(&[1, 0], 10, &anchor, &head), Some(4..10));
        assert_eq!(range_for(&[1, 1], 7, &anchor, &head), Some(0..7));
        assert_eq!(range_for(&[1, 2], 10, &anchor, &head), Some(0..3));
        assert_eq!(range_for(&[1, 3], 10, &anchor, &head), None);
        assert_eq!(range_for(&[0, 0], 10, &anchor, &head), None);
    }

    #[test]
    fn a_drag_upwards_selects_the_same_blocks() {
        let anchor = end(&[1, 2], 3);
        let head = end(&[1, 0], 4);
        assert_eq!(range_for(&[1, 0], 10, &anchor, &head), Some(4..10));
        assert_eq!(range_for(&[1, 2], 10, &anchor, &head), Some(0..3));
    }

    #[test]
    fn one_block_keeps_both_ends() {
        let anchor = end(&[1, 0], 2);
        let head = end(&[1, 0], 5);
        assert_eq!(range_for(&[1, 0], 10, &anchor, &head), Some(2..5));
        assert_eq!(range_for(&[1, 0], 3, &anchor, &head), Some(2..3));
    }

    #[test]
    fn copy_joins_the_blocks_one_per_line() {
        let blocks = [
            block(&[1, 0], "first paragraph"),
            block(&[1, 1], "second"),
            block(&[1, 2], "third"),
            block(&[1, 3], "not selected"),
        ];
        let anchor = end(&[1, 0], 6);
        let head = end(&[1, 2], 5);
        assert_eq!(
            picked_text(&blocks, &anchor, &head).as_deref(),
            Some("paragraph\nsecond\nthird")
        );
    }

    #[test]
    fn a_click_selects_nothing_and_copies_nothing() {
        let blocks = [block(&[1, 0], "text")];
        let anchor = end(&[1, 0], 2);
        let head = end(&[1, 0], 2);
        assert_eq!(picked_text(&blocks, &anchor, &head), None);
    }
}
