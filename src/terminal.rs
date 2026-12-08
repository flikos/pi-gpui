//! An integrated terminal, built like Zed's: `alacritty_terminal` parses the
//! VT stream and runs the PTY; we paint its grid as one shaped line per screen
//! row in the code font.
//!
//! Ported from `pyoid/crust` (MIT header above), minus its Windows shell
//! selection: this app runs on macOS and Linux.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color as AnsiColor, CursorShape, NamedColor, Rgb};
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{
    App, BorderStyle, Bounds, ClipboardItem, Context, EventEmitter, FocusHandle, Focusable,
    FontStyle, FontWeight, Hsla, KeyBinding, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent,
    MouseMoveEvent, Pixels, Point, Rgba, ScrollEvent, SharedString, Size, StrikethroughStyle, Task,
    TextRun, UnderlineStyle, Window, actions, canvas, div, fill, outline, point, px, size,
};

use crate::ui::ThemeColors;
use crate::ui::prelude::*;

actions!(terminal, [Copy, Paste]);

pub const KEY_CONTEXT: &str = "Terminal";
/// Output is drawn at most this often, however fast the shell writes.
const FRAME: Duration = Duration::from_millis(16);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-shift-c", Copy, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-shift-v", Paste, Some(KEY_CONTEXT)),
        KeyBinding::new(crate::keys::binding("cmd-v"), Paste, Some(KEY_CONTEXT)),
    ]);
    #[cfg(target_os = "macos")]
    cx.bind_keys([KeyBinding::new("cmd-c", Copy, Some(KEY_CONTEXT))]);
    // Ctrl+letter belongs to the shell (Ctrl+R history, Ctrl+W, …), not the
    // app's Ctrl shortcuts. Ctrl+J still toggles the drawer, Ctrl+K opens the
    // palette (as VS Code lets it through), Ctrl+V pastes.
    #[cfg(not(target_os = "macos"))]
    {
        const SHELL_KEYS: [&str; 23] = [
            "ctrl-a", "ctrl-b", "ctrl-c", "ctrl-d", "ctrl-e", "ctrl-f", "ctrl-g", "ctrl-h",
            "ctrl-i", "ctrl-l", "ctrl-m", "ctrl-n", "ctrl-o", "ctrl-p", "ctrl-q", "ctrl-r",
            "ctrl-s", "ctrl-t", "ctrl-u", "ctrl-w", "ctrl-x", "ctrl-y", "ctrl-z",
        ];
        cx.bind_keys(
            SHELL_KEYS.map(|keys| KeyBinding::new(keys, gpui::NoAction, Some(KEY_CONTEXT))),
        );
    }
}

pub enum TerminalEvent {
    /// The shell ended (`exit`); its tab can go.
    Exited,
    /// A selection appeared or went away: the drawer's "Add to chat" button
    /// follows it.
    SelectionChanged,
}

#[derive(Clone)]
struct Listener(UnboundedSender<TermEvent>);

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        self.0.unbounded_send(event).ok();
    }
}

/// Where the grid was last painted: its origin and the size of one cell.
#[derive(Clone, Copy)]
struct GridLayout {
    origin: Point<Pixels>,
    cell: Size<Pixels>,
}

pub struct TerminalView {
    term: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    /// Shell name for the tab, e.g. "pwsh".
    pub name: SharedString,
    focus_handle: FocusHandle,
    layout: Rc<Cell<Option<GridLayout>>>,
    window_size: Rc<Cell<WindowSize>>,
    /// Wheel movement not yet worth a whole line.
    scroll_remainder: f32,
    selecting: bool,
    /// Whether the last event we sent said there was a selection.
    had_selection: bool,
    _events: Task<()>,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The user's shell from `$SHELL`.
fn shell() -> (String, Vec<String>) {
    (
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()),
        Vec::new(),
    )
}

impl TerminalView {
    pub fn new(directory: &Path, cx: &mut App) -> Result<gpui::Entity<Self>, String> {
        let (program, args) = shell();
        let name = Path::new(&program)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.clone());
        let mut env: HashMap<String, String> = HashMap::from([
            ("TERM".into(), "xterm-256color".into()),
            ("COLORTERM".into(), "truecolor".into()),
        ]);
        // A Finder-launched app has launchd's bare PATH, so a shell started
        // from it could not find brew, bun or cargo before its rc files ran.
        if let Some(path) = crate::pi::standard_path().to_str() {
            env.insert("PATH".into(), path.to_string());
        }
        // An app opened from Finder inherits no locale, and a C locale makes
        // `ls` and friends print `?` instead of Cyrillic (or any non-ASCII).
        let has_locale = ["LANG", "LC_ALL", "LC_CTYPE"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
        if !has_locale {
            env.insert("LANG".into(), "en_US.UTF-8".into());
        }
        let options = tty::Options {
            shell: Some(tty::Shell::new(program, args)),
            working_directory: Some(directory.to_path_buf()),
            env,
            ..Default::default()
        };
        let window_size = WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 8,
            cell_height: 16,
        };
        let pty = tty::new(&options, window_size, 0).map_err(|error| error.to_string())?;
        let (events, mut receiver) = unbounded();
        let listener = Listener(events);
        let term = Arc::new(FairMutex::new(Term::new(
            Config::default(),
            &TermSize::new(80, 24),
            listener.clone(),
        )));
        let event_loop = EventLoop::new(term.clone(), listener, pty, false, false)
            .map_err(|error| error.to_string())?;
        let sender = event_loop.channel();
        event_loop.spawn();

        Ok(cx.new(|cx| Self {
            term,
            sender,
            name: name.into(),
            focus_handle: cx.focus_handle(),
            layout: Rc::new(Cell::new(None)),
            window_size: Rc::new(Cell::new(window_size)),
            scroll_remainder: 0.,
            selecting: false,
            had_selection: false,
            _events: cx.spawn(async move |this, cx| {
                while let Some(event) = receiver.next().await {
                    let mut batch = vec![event];
                    while let Ok(event) = receiver.try_recv() {
                        batch.push(event);
                    }
                    let alive = this
                        .update(cx, |this: &mut Self, cx| {
                            for event in batch {
                                this.on_term_event(event, cx);
                            }
                            cx.notify();
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                    // Coalesce: a busy shell repaints at most once per frame.
                    cx.background_executor().timer(FRAME).await;
                }
            }),
        }))
    }

    fn on_term_event(&mut self, event: TermEvent, cx: &mut Context<Self>) {
        match event {
            TermEvent::PtyWrite(text) => self.write(text.into_bytes()),
            TermEvent::ClipboardStore(_, text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text))
            }
            TermEvent::ClipboardLoad(_, format) => {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .unwrap_or_default();
                self.write(format(&text).into_bytes());
            }
            TermEvent::ColorRequest(index, format) => {
                let palette = Palette::from_theme(&cx.theme().colors);
                let colors = *self.term.lock().colors();
                let color = colors[index].unwrap_or_else(|| to_rgb(palette.index(index)));
                self.write(format(color).into_bytes());
            }
            TermEvent::TextAreaSizeRequest(format) => {
                self.write(format(self.window_size.get()).into_bytes())
            }
            TermEvent::ChildExit(_) | TermEvent::Exit => cx.emit(TerminalEvent::Exited),
            _ => {}
        }
    }

    fn write(&self, bytes: Vec<u8>) {
        self.sender.send(Msg::Input(bytes.into())).ok();
    }

    /// Typing or pasting jumps back to the prompt and drops the selection.
    fn input(&self, bytes: Vec<u8>) {
        let mut term = self.term.lock();
        term.scroll_display(Scroll::Bottom);
        term.selection = None;
        drop(term);
        self.write(bytes);
    }

    /// A command typed at the prompt and run, as if the user wrote it.
    pub fn run(&self, command: &str) {
        self.input(format!("{command}\r").into_bytes());
    }

    pub fn selection_text(&self) -> Option<String> {
        self.term
            .lock()
            .selection_to_string()
            .filter(|text| !text.trim().is_empty())
    }

    /// Tells the drawer when a selection appears or goes away, and only then:
    /// it re-renders its header to show or hide "Add to chat".
    fn sync_selection(&mut self, cx: &mut Context<Self>) {
        let has_selection = self.selection_text().is_some();
        if has_selection != self.had_selection {
            self.had_selection = has_selection;
            cx.emit(TerminalEvent::SelectionChanged);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.selection_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        self.input(paste_bytes(&text, bracketed));
        self.sync_selection(cx);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = &keystroke.modifiers;
        // Ctrl+C copies a selection, as in Windows Terminal; otherwise it interrupts.
        if keystroke.key == "c"
            && modifiers.control
            && !modifiers.shift
            && !modifiers.alt
            && let Some(text) = self.selection_text()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.term.lock().selection = None;
            self.sync_selection(cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
        if let Some(bytes) = key_bytes(keystroke, app_cursor) {
            self.input(bytes);
            self.sync_selection(cx);
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = self.layout.get() else {
            return;
        };
        let line_height = f32::from(layout.cell.height);
        self.scroll_remainder += f32::from(event.delta.pixel_delta(layout.cell.height).y);
        let lines = (self.scroll_remainder / line_height).trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_remainder -= lines as f32 * line_height;
        let mut term = self.term.lock();
        let mode = *term.mode();
        // Full-screen apps (less, vim) scroll themselves: send them arrows.
        if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            drop(term);
            let arrow = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
                (true, true) => "\x1bOA",
                (true, false) => "\x1b[A",
                (false, true) => "\x1bOB",
                (false, false) => "\x1b[B",
            };
            self.write(arrow.repeat(lines.unsigned_abs() as usize).into_bytes());
        } else {
            term.scroll_display(Scroll::Delta(lines));
        }
        cx.notify();
    }

    /// The grid cell under a window position, and which half of it.
    fn grid_point(&self, position: Point<Pixels>) -> Option<(GridPoint, Side)> {
        let layout = self.layout.get()?;
        let x = f32::from(position.x - layout.origin.x) / f32::from(layout.cell.width);
        let y = f32::from(position.y - layout.origin.y) / f32::from(layout.cell.height);
        let term = self.term.lock();
        let column = (x.max(0.) as usize).min(term.columns().saturating_sub(1));
        let row = (y.max(0.) as usize).min(term.screen_lines().saturating_sub(1));
        let line = Line(row as i32 - term.grid().display_offset() as i32);
        let side = if x.fract() < 0.5 {
            Side::Left
        } else {
            Side::Right
        };
        Some((GridPoint::new(line, Column(column)), side))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        let Some((point, side)) = self.grid_point(event.position) else {
            return;
        };
        let kind = match event.click_count {
            2 => SelectionType::Semantic,
            3.. => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        self.term.lock().selection = Some(Selection::new(kind, point, side));
        self.selecting = true;
        self.sync_selection(cx);
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selecting {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.selecting = false;
            return;
        }
        let Some((point, side)) = self.grid_point(event.position) else {
            return;
        };
        if let Some(selection) = self.term.lock().selection.as_mut() {
            selection.update(point, side);
        }
        cx.notify();
    }

    fn on_mouse_up(&mut self, cx: &mut Context<Self>) {
        self.selecting = false;
        let mut term = self.term.lock();
        if term
            .selection
            .as_ref()
            .is_some_and(|selection| selection.is_empty())
        {
            term.selection = None;
        }
        drop(term);
        self.sync_selection(cx);
        cx.notify();
    }

    /// Right-click copies a selection, or pastes when there is none.
    fn on_right_click(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection_text().is_some() {
            self.copy(&Copy, window, cx);
            self.term.lock().selection = None;
            self.sync_selection(cx);
            cx.notify();
        } else {
            self.paste(&Paste, window, cx);
        }
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        self.sender.send(Msg::Shutdown).ok();
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = crate::settings::Settings::get(cx);
        let font = gpui::font(settings.buffer_font_family.clone());
        let font_size = px(settings.buffer_font_size);
        let text_system = window.text_system();
        let cell_width = text_system
            .advance(text_system.resolve_font(&font), font_size, 'm')
            .map(|advance| advance.width)
            .unwrap_or(font_size * 0.6);
        let cell = size(cell_width, px((settings.buffer_font_size * 1.4).round()));
        let palette = Palette::from_theme(&cx.theme().colors);
        let focused = self.focus_handle.is_focused(window);
        let term = self.term.clone();
        let sender = self.sender.clone();
        let layout = self.layout.clone();
        let window_size = self.window_size.clone();

        let grid = canvas(
            move |bounds, _, _| {
                layout.set(Some(GridLayout {
                    origin: bounds.origin,
                    cell,
                }));
                let columns = (f32::from(bounds.size.width) / f32::from(cell.width))
                    .floor()
                    .max(2.) as u16;
                let lines = (f32::from(bounds.size.height) / f32::from(cell.height))
                    .floor()
                    .max(1.) as u16;
                let current = window_size.get();
                if (current.num_cols, current.num_lines) != (columns, lines) {
                    let new_size = WindowSize {
                        num_lines: lines,
                        num_cols: columns,
                        cell_width: f32::from(cell.width) as u16,
                        cell_height: f32::from(cell.height) as u16,
                    };
                    window_size.set(new_size);
                    term.lock()
                        .resize(TermSize::new(columns as usize, lines as usize));
                    sender.send(Msg::Resize(new_size)).ok();
                }
                term
            },
            move |bounds, term, window, cx| {
                let term = term.lock();
                paint_grid(
                    &term,
                    bounds.origin,
                    cell,
                    &font,
                    font_size,
                    &palette,
                    focused,
                    window,
                    cx,
                );
            },
        )
        .size_full();

        div()
            .id("terminal")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .cursor_text()
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.on_mouse_up(cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| this.on_right_click(window, cx)),
            )
            .child(grid)
    }
}

/// One shaped piece of a row. A wide character (CJK, emoji) ends a piece, so
/// the next one starts exactly at its column again.
struct Segment {
    column: usize,
    text: String,
    runs: Vec<TextRun>,
}

#[allow(clippy::too_many_arguments)]
fn paint_grid(
    term: &Term<Listener>,
    origin: Point<Pixels>,
    cell: Size<Pixels>,
    font: &gpui::Font,
    font_size: Pixels,
    palette: &Palette,
    focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let content = term.renderable_content();
    let offset = content.display_offset as i32;
    let cursor = content.cursor;
    let show_cursor = cursor.shape != CursorShape::Hidden;
    let lines = term.screen_lines();
    let mut rows: Vec<Vec<Segment>> = (0..lines).map(|_| Vec::new()).collect();
    // Background spans: (row, first column, columns, color).
    let mut backgrounds: Vec<(usize, usize, usize, Hsla)> = Vec::new();

    for indexed in content.display_iter {
        let Some(row) = usize::try_from(indexed.point.line.0 + offset)
            .ok()
            .filter(|row| *row < lines)
        else {
            continue;
        };
        let column = indexed.point.column.0;
        let cell_flags = indexed.cell.flags;
        let segments = &mut rows[row];
        if cell_flags.contains(Flags::WIDE_CHAR_SPACER) {
            segments.push(Segment {
                column: column + 1,
                text: String::new(),
                runs: Vec::new(),
            });
            continue;
        }
        let mut foreground = palette.resolve(indexed.cell.fg, content.colors);
        let mut background = match indexed.cell.bg {
            AnsiColor::Named(NamedColor::Background)
                if content.colors[NamedColor::Background].is_none() =>
            {
                None
            }
            color => Some(palette.resolve(color, content.colors)),
        };
        if cell_flags.contains(Flags::INVERSE) {
            let back = background.unwrap_or(palette.background);
            background = Some(foreground);
            foreground = back;
        }
        if cell_flags.contains(Flags::DIM) {
            foreground = foreground.opacity(0.7);
        }
        if cell_flags.contains(Flags::HIDDEN) {
            foreground = background.unwrap_or(palette.background);
        }
        if content
            .selection
            .as_ref()
            .is_some_and(|selection| selection.contains(indexed.point))
        {
            background = Some(palette.selection);
        }
        if show_cursor
            && focused
            && cursor.point == indexed.point
            && cursor.shape == CursorShape::Block
        {
            foreground = palette.background;
            background = Some(palette.cursor);
        }
        if let Some(color) = background {
            let width = if cell_flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            match backgrounds.last_mut() {
                Some(span) if span.0 == row && span.1 + span.2 == column && span.3 == color => {
                    span.2 += width
                }
                _ => backgrounds.push((row, column, width, color)),
            }
        }

        let character = match indexed.cell.c {
            '\t' | '\0' => ' ',
            character => character,
        };
        let run = TextRun {
            len: character.len_utf8(),
            font: gpui::Font {
                weight: if cell_flags.contains(Flags::BOLD) {
                    FontWeight::BOLD
                } else {
                    FontWeight::NORMAL
                },
                style: if cell_flags.contains(Flags::ITALIC) {
                    FontStyle::Italic
                } else {
                    FontStyle::Normal
                },
                ..font.clone()
            },
            color: foreground,
            background_color: None,
            underline: cell_flags
                .intersects(Flags::ALL_UNDERLINES)
                .then_some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(foreground),
                    wavy: cell_flags.contains(Flags::UNDERCURL),
                }),
            strikethrough: cell_flags
                .contains(Flags::STRIKEOUT)
                .then_some(StrikethroughStyle {
                    thickness: px(1.),
                    color: Some(foreground),
                }),
        };
        if segments.is_empty() {
            segments.push(Segment {
                column,
                text: String::new(),
                runs: Vec::new(),
            });
        }
        let segment = segments.last_mut().expect("pushed above");
        segment.text.push(character);
        match segment.runs.last_mut() {
            Some(last)
                if last.color == run.color
                    && last.font == run.font
                    && last.underline == run.underline
                    && last.strikethrough == run.strikethrough =>
            {
                last.len += run.len
            }
            _ => segment.runs.push(run),
        }
    }

    let cell_origin = |row: usize, column: usize| {
        point(
            origin.x + cell.width * column as f32,
            origin.y + cell.height * row as f32,
        )
    };
    for (row, column, width, color) in backgrounds {
        window.paint_quad(fill(
            Bounds::new(
                cell_origin(row, column),
                size(cell.width * width as f32, cell.height),
            ),
            color,
        ));
    }
    if let Some(row) = usize::try_from(cursor.point.line.0 + offset)
        .ok()
        .filter(|row| *row < lines)
        && show_cursor
    {
        let at = cell_origin(row, cursor.point.column.0);
        let bounds = match cursor.shape {
            _ if !focused => Some((Bounds::new(at, cell), true)),
            CursorShape::Beam => Some((Bounds::new(at, size(px(2.), cell.height)), false)),
            CursorShape::Underline => Some((
                Bounds::new(
                    point(at.x, at.y + cell.height - px(2.)),
                    size(cell.width, px(2.)),
                ),
                false,
            )),
            CursorShape::HollowBlock => Some((Bounds::new(at, cell), true)),
            // The block is painted with the cell above.
            _ => None,
        };
        match bounds {
            Some((bounds, true)) => {
                window.paint_quad(outline(bounds, palette.cursor, BorderStyle::Solid))
            }
            Some((bounds, false)) => window.paint_quad(fill(bounds, palette.cursor)),
            None => {}
        }
    }
    for (row, segments) in rows.into_iter().enumerate() {
        for segment in segments {
            if segment.text.trim_end().is_empty()
                && segment.runs.iter().all(|run| run.underline.is_none())
            {
                continue;
            }
            let line = window.text_system().shape_line(
                segment.text.into(),
                font_size,
                &segment.runs,
                Some(cell.width),
            );
            line.paint(
                cell_origin(row, segment.column),
                cell.height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            )
            .ok();
        }
    }
}

/// The 16 ANSI colors, derived from the theme so the terminal matches it.
#[derive(Clone)]
struct Palette {
    ansi: [Hsla; 16],
    foreground: Hsla,
    background: Hsla,
    cursor: Hsla,
    selection: Hsla,
}

impl Palette {
    fn from_theme(colors: &ThemeColors) -> Self {
        let dark = colors.editor_background.l < 0.5;
        let (black, white, bright_black, bright_white) = if dark {
            (
                colors.border_variant,
                colors.text_muted,
                colors.text_disabled,
                colors.text,
            )
        } else {
            (
                colors.text,
                colors.text_disabled,
                colors.text_muted,
                colors.border,
            )
        };
        let base = [
            black,
            colors.error,
            colors.success,
            colors.warning,
            colors.info,
            colors.syntax.function,
            colors.syntax.string,
            white,
        ];
        let brighten = |color: Hsla| {
            let mut color = color;
            color.l = if dark {
                (color.l + 0.08).min(0.95)
            } else {
                (color.l - 0.08).max(0.05)
            };
            color
        };
        let mut ansi = [Hsla::default(); 16];
        for (index, color) in base.into_iter().enumerate() {
            ansi[index] = color;
            ansi[index + 8] = brighten(color);
        }
        ansi[8] = bright_black;
        ansi[15] = bright_white;
        Self {
            ansi,
            foreground: colors.text,
            background: colors.editor_background,
            cursor: colors.text_accent,
            selection: colors.text_accent.opacity(0.3),
        }
    }

    /// Color `index` in xterm's 256-color table, plus the named extras.
    fn index(&self, index: usize) -> Hsla {
        match index {
            0..16 => self.ansi[index],
            16..232 => {
                let cube = index - 16;
                let level = |value: usize| if value == 0 { 0 } else { 55 + 40 * value as u8 };
                to_hsla(Rgb {
                    r: level(cube / 36),
                    g: level(cube / 6 % 6),
                    b: level(cube % 6),
                })
            }
            232..=255 => {
                let gray = 8 + 10 * (index - 232) as u8;
                to_hsla(Rgb {
                    r: gray,
                    g: gray,
                    b: gray,
                })
            }
            257 => self.background,
            258 => self.cursor,
            // Dim black…white.
            259..=266 => self.ansi[index - 259].opacity(0.7),
            268 => self.foreground.opacity(0.7),
            _ => self.foreground,
        }
    }

    /// A cell color; colors a program redefined (OSC 4) win.
    fn resolve(&self, color: AnsiColor, overrides: &Colors) -> Hsla {
        let index = match color {
            AnsiColor::Spec(rgb) => return to_hsla(rgb),
            AnsiColor::Indexed(index) => index as usize,
            AnsiColor::Named(named) => named as usize,
        };
        overrides[index]
            .map(to_hsla)
            .unwrap_or_else(|| self.index(index))
    }
}

fn to_hsla(rgb: Rgb) -> Hsla {
    Rgba {
        r: rgb.r as f32 / 255.,
        g: rgb.g as f32 / 255.,
        b: rgb.b as f32 / 255.,
        a: 1.,
    }
    .into()
}

fn to_rgb(color: Hsla) -> Rgb {
    let rgba = color.to_rgb();
    let channel = |value: f32| (value * 255.).round() as u8;
    Rgb {
        r: channel(rgba.r),
        g: channel(rgba.g),
        b: channel(rgba.b),
    }
}

/// Clipboard text as the shell expects it: CR line ends, and wrapped in
/// bracketed-paste markers when the program asked for them.
fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        // A pasted end marker must not end the paste early.
        format!("\x1b[200~{}\x1b[201~", text.replace("\x1b[201~", "")).into_bytes()
    } else {
        text.into_bytes()
    }
}

/// The bytes a key sends to the shell (xterm conventions), or `None` for
/// keys the terminal leaves to the app.
fn key_bytes(keystroke: &Keystroke, app_cursor: bool) -> Option<Vec<u8>> {
    let modifiers = &keystroke.modifiers;
    if modifiers.platform {
        return None;
    }
    // xterm's modifier parameter: 1 + Shift 1 + Alt 2 + Ctrl 4.
    let code = 1 + modifiers.shift as u8 + 2 * modifiers.alt as u8 + 4 * modifiers.control as u8;
    let cursor = |end: char| match (code, app_cursor) {
        (1, true) => format!("\x1bO{end}"),
        (1, false) => format!("\x1b[{end}"),
        _ => format!("\x1b[1;{code}{end}"),
    };
    let tilde = |number: u8| match code {
        1 => format!("\x1b[{number}~"),
        _ => format!("\x1b[{number};{code}~"),
    };
    let alt = |text: &str| {
        if modifiers.alt {
            format!("\x1b{text}")
        } else {
            text.to_string()
        }
    };
    let text = match keystroke.key.as_str() {
        "up" => cursor('A'),
        "down" => cursor('B'),
        "right" => cursor('C'),
        "left" => cursor('D'),
        "home" => cursor('H'),
        "end" => cursor('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "enter" => alt("\r"),
        "escape" => "\x1b".into(),
        "tab" if modifiers.shift => "\x1b[Z".into(),
        "tab" => "\t".into(),
        "backspace" if modifiers.control => "\x08".into(),
        "backspace" => alt("\x7f"),
        "space" if modifiers.control => "\0".into(),
        key if modifiers.control && !modifiers.alt => {
            let mut characters = key.chars();
            let (Some(character), None) = (characters.next(), characters.next()) else {
                return None;
            };
            let byte = match character.to_ascii_lowercase() {
                letter @ 'a'..='z' => letter as u8 - b'a' + 1,
                '@' | '2' => 0,
                '[' | '3' => 0x1b,
                '\\' | '4' => 0x1c,
                ']' | '5' => 0x1d,
                '^' | '6' => 0x1e,
                '_' | '-' | '7' => 0x1f,
                '8' | '?' => 0x7f,
                _ => return None,
            };
            return Some(vec![byte]);
        }
        key => match &keystroke.key_char {
            // Ctrl+Alt is AltGr on Windows: send the character it typed.
            Some(text) if modifiers.control => text.clone(),
            Some(text) => alt(text),
            None if key == "space" => alt(" "),
            None if key.chars().count() == 1 && !modifiers.control => alt(&if modifiers.shift {
                key.to_uppercase()
            } else {
                key.to_string()
            }),
            None => return None,
        },
    };
    Some(text.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(keys: &str) -> Option<Vec<u8>> {
        key_bytes(
            &Keystroke::parse_with_os(keys, gpui::OperatingSystem::Mac).unwrap(),
            false,
        )
    }

    #[test]
    fn keys_map_to_xterm_sequences() {
        assert_eq!(bytes("enter").unwrap(), b"\r");
        assert_eq!(bytes("backspace").unwrap(), b"\x7f");
        assert_eq!(bytes("ctrl-backspace").unwrap(), b"\x08");
        assert_eq!(bytes("tab").unwrap(), b"\t");
        assert_eq!(bytes("shift-tab").unwrap(), b"\x1b[Z");
        assert_eq!(bytes("escape").unwrap(), b"\x1b");
        assert_eq!(bytes("up").unwrap(), b"\x1b[A");
        assert_eq!(
            key_bytes(&Keystroke::parse("up").unwrap(), true).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(bytes("ctrl-left").unwrap(), b"\x1b[1;5D");
        assert_eq!(bytes("home").unwrap(), b"\x1b[H");
        assert_eq!(bytes("end").unwrap(), b"\x1b[F");
        assert_eq!(bytes("pageup").unwrap(), b"\x1b[5~");
        assert_eq!(bytes("pagedown").unwrap(), b"\x1b[6~");
        assert_eq!(bytes("delete").unwrap(), b"\x1b[3~");
        assert_eq!(bytes("ctrl-c").unwrap(), [3]);
        assert_eq!(bytes("ctrl-a").unwrap(), [1]);
        assert_eq!(bytes("ctrl-[").unwrap(), [0x1b]);
        assert_eq!(bytes("alt-b").unwrap(), b"\x1bb");
        assert_eq!(bytes("a").unwrap(), b"a");
        assert_eq!(bytes("shift-a").unwrap(), b"A");
        assert_eq!(bytes("space").unwrap(), b" ");
        assert_eq!(bytes("cmd-a"), None);
        assert_eq!(bytes("ctrl-f5"), None);
    }

    #[test]
    fn typed_characters_win_over_key_names() {
        let mut keystroke = Keystroke::parse("shift-2").unwrap();
        keystroke.key_char = Some("@".into());
        assert_eq!(key_bytes(&keystroke, false).unwrap(), b"@");
        // AltGr+Q on a German layout.
        let mut keystroke = Keystroke::parse("ctrl-alt-q").unwrap();
        keystroke.key_char = Some("@".into());
        assert_eq!(key_bytes(&keystroke, false).unwrap(), b"@");
    }

    #[test]
    fn pastes_use_carriage_returns_and_brackets() {
        assert_eq!(paste_bytes("a\r\nb\nc", false), b"a\rb\rc");
        assert_eq!(paste_bytes("x\x1b[201~y", true), b"\x1b[200~xy\x1b[201~");
    }
}
