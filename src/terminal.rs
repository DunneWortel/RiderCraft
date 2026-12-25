//! A terminal's screen: what a program writes to it, and what is typed there.
//! `alacritty_terminal` keeps the cells; drawing and keys are done here.

use std::{
    cell::Cell,
    io::Read as _,
    ops::Range,
    rc::Rc,
    sync::{Arc, Mutex},
    thread,
};

use alacritty_terminal::{
    Term,
    event::{Event as Heard, EventListener, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point as Place, Side},
    selection::{Selection, SelectionType},
    term::{Config, TermMode, cell::Flags, viewport_to_point},
    vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb},
};
use anyhow::Result;
use debugger::pty::{Pty, Size as Cells, Start};
use futures::{SinkExt as _, StreamExt as _, channel::{mpsc, oneshot}, executor::block_on};
use gpui_kit::component::{
    ActiveTheme as _,
    menu::{ContextMenuExt as _, PopupMenuItem},
    scroll::{Scrollbar, ScrollbarHandle},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::{debug::Client, look, settings::Settings};

/// Between the panel's edge and the first column.
const MARGIN: Pixels = px(8.);

/// Who gets what is typed.
pub enum Link {
    /// Nobody: the program ended, or there was none.
    Nobody,
    Program(Pty),
    /// A program that the debugger runs.
    Debugged(Client),
}

impl Link {
    fn write(&self, bytes: &[u8]) {
        match self {
            Link::Nobody => {}
            Link::Program(pty) => pty.write(bytes),
            Link::Debugged(client) => client.type_text(&String::from_utf8_lossy(bytes)),
        }
    }

    fn resize(&self, size: Cells) {
        match self {
            Link::Nobody => {}
            Link::Program(pty) => pty.resize(size),
            Link::Debugged(client) => client.resize(size),
        }
    }
}

/// What the workspace hears.
pub enum Event {
    Title,
    Ended(i32),
}

/// What the screen asks for while it reads.
#[derive(Clone, Default)]
struct Ears(Arc<Mutex<Vec<Heard>>>);

impl EventListener for Ears {
    fn send_event(&self, event: Heard) {
        self.0.lock().unwrap().push(event);
    }
}

struct Extent(Cells);

impl Dimensions for Extent {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.0.rows.into()
    }

    fn columns(&self) -> usize {
        self.0.columns.into()
    }
}

/// What the scrollbar works with.
#[derive(Clone, Default)]
struct Bar(Rc<BarState>);

#[derive(Default)]
struct BarState {
    viewport: Cell<Bounds<Pixels>>,
    offset: Cell<Pixels>,
    height: Cell<Pixels>,
    /// Where it was dragged to.
    wanted: Cell<Option<Pixels>>,
}

impl ScrollbarHandle for Bar {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.0.viewport.get()
    }

    fn offset(&self) -> Point<Pixels> {
        point(px(0.), self.0.offset.get())
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.0.offset.set(offset.y);
        self.0.wanted.set(Some(offset.y));
    }

    fn content_size(&self) -> Size<Pixels> {
        size(self.0.viewport.get().size.width, self.0.height.get())
    }
}

pub struct Terminal {
    pub focus: FocusHandle,
    link: Link,
    term: Term<Ears>,
    ears: Ears,
    parser: Processor,
    size: Cells,
    /// How large a cell is, and where the first one is.
    cell: Size<Pixels>,
    origin: Point<Pixels>,
    pub title: Option<String>,
    /// What an input method is composing.
    marked: String,
    selecting: bool,
    /// The part of a line that was scrolled but not shown.
    rest: f32,
    bar: Bar,
    _keys: Subscription,
    _read: Option<Task<()>>,
}

impl EventEmitter<Event> for Terminal {}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Link::Program(pty) = &self.link {
            let pty = pty.clone();
            thread::spawn(move || pty.end());
        }
    }
}

impl Focusable for Terminal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Terminal {
    pub fn new(link: Link, cx: &mut Context<Self>) -> Self {
        let (ears, size) = (Ears::default(), Cells::default());
        let this = cx.weak_entity();
        // Before the keys that mean something elsewhere in the window.
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            let taken = this.update(cx, |this, cx| {
                this.focus.is_focused(window) && this.press(&event.keystroke, false, cx)
            });
            if taken.unwrap_or(false) {
                cx.stop_propagation();
            }
        });
        Self {
            focus: cx.focus_handle(),
            link,
            term: Term::new(Config::default(), &Extent(size), ears.clone()),
            ears,
            parser: Processor::new(),
            size,
            cell: gpui_kit::size(px(8.), px(16.)),
            origin: Point::default(),
            title: None,
            marked: String::new(),
            selecting: false,
            rest: 0.,
            bar: Bar::default(),
            _keys: keys,
            _read: None,
        }
    }

    /// Starts a program and shows what it writes.
    pub fn start(start: &Start, cx: &mut App) -> Result<Entity<Self>> {
        let (pty, mut output) = Pty::start(start)?;
        // Few, so that a program that writes much has to wait for the screen.
        let (mut send, mut chunks) = mpsc::channel::<Vec<u8>>(4);
        let (ended, code) = oneshot::channel();
        thread::spawn(move || {
            let mut buffer = vec![0; 1 << 16];
            while let Ok(count @ 1..) = output.read(&mut buffer) {
                if block_on(send.send(buffer[..count].to_vec())).is_err() {
                    break;
                }
            }
            // The program must not hang on what nobody reads.
            let _ = std::io::copy(&mut output, &mut std::io::sink());
        });
        thread::spawn({
            let pty = pty.clone();
            move || ended.send(pty.wait())
        });
        Ok(cx.new(|cx| {
            let mut this = Self::new(Link::Program(pty), cx);
            this._read = Some(cx.spawn(async move |this, cx| {
                while let Some(bytes) = chunks.next().await {
                    if this.update(cx, |this, cx| this.feed(&bytes, cx)).is_err() {
                        return;
                    }
                }
                let code = code.await.unwrap_or(-1);
                this.update(cx, |this, cx| {
                    this.link = Link::Nobody;
                    cx.emit(Event::Ended(code));
                })
                .ok();
            }));
            this
        }))
    }

    pub fn live(&self) -> bool {
        !matches!(self.link, Link::Nobody)
    }

    /// Asks the program to end, as Ctrl+C does.
    pub fn interrupt(&self) {
        self.link.write(b"\x03");
    }

    /// Tells the program how large its screen is, which it could not hear yet.
    pub fn tell_size(&self) {
        self.link.resize(self.size);
    }

    /// The number of the program's process.
    pub fn process(&self) -> Option<u32> {
        match &self.link {
            Link::Program(pty) => Some(pty.id()),
            _ => None,
        }
    }

    /// Ends the program and what it started.
    pub fn end(&self) {
        if let Link::Program(pty) = &self.link {
            let pty = pty.clone();
            thread::spawn(move || pty.end());
        }
    }

    /// Ends what the program started, and leaves the program itself.
    pub fn end_inner(&self) {
        if let Link::Program(pty) = &self.link {
            let pty = pty.clone();
            thread::spawn(move || pty.end_inner());
        }
    }

    /// Notes that nobody listens any more, and why.
    pub fn finish(&mut self, note: &str, cx: &mut Context<Self>) {
        self.link = Link::Nobody;
        let line = if self.term.grid().cursor.point.column.0 > 0 { "\r\n" } else { "" };
        self.feed(format!("\x1b[0m{line}\r\n{note}\r\n\x1b[?25l").as_bytes(), cx);
    }

    /// Shows what the program wrote.
    pub fn feed(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.parser.advance(&mut self.term, bytes);
        let heard = std::mem::take(&mut *self.ears.0.lock().unwrap());
        for event in heard {
            match event {
                Heard::PtyWrite(text) => self.link.write(text.as_bytes()),
                Heard::Title(title) => {
                    self.title = Some(title);
                    cx.emit(Event::Title);
                }
                Heard::ResetTitle => {
                    self.title = None;
                    cx.emit(Event::Title);
                }
                Heard::ClipboardStore(_, text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
                Heard::ColorRequest(index, answer) => {
                    let color = Rgba::from(self.color(indexed(index)));
                    let part = |part: f32| (part * 255.).round() as u8;
                    let color = Rgb { r: part(color.r), g: part(color.g), b: part(color.b) };
                    self.link.write(answer(color).as_bytes());
                }
                Heard::TextAreaSizeRequest(answer) => {
                    let size = WindowSize {
                        num_lines: self.size.rows,
                        num_cols: self.size.columns,
                        cell_width: f32::from(self.cell.width) as u16,
                        cell_height: f32::from(self.cell.height) as u16,
                    };
                    self.link.write(answer(size).as_bytes());
                }
                _ => {}
            }
        }
        cx.notify();
    }

    /// The lines on the screen and before it, without the blanks at their ends.
    #[cfg(test)]
    pub fn text(&self) -> String {
        let grid = self.term.grid();
        let last = Place::new(grid.bottommost_line(), grid.last_column());
        let text = self.term.bounds_to_string(Place::new(grid.topmost_line(), Column(0)), last);
        text.lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim_end().to_string()
    }

    // Typing

    fn send(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.link.write(bytes);
        self.term.selection = None;
        self.term.scroll_display(Scroll::Bottom);
        cx.notify();
    }

    /// Whether a key is the terminal's. Those that debug and run are left to
    /// the window unless a program fills the screen, or they come back `last`.
    fn press(&mut self, key: &Keystroke, last: bool, cx: &mut Context<Self>) -> bool {
        let held = key.modifiers;
        let only = |control: bool, shift: bool| {
            held.control == control && held.shift == shift && !held.alt && !held.platform
        };
        let mac = cfg!(target_os = "macos") && held.platform && !held.control && !held.alt;
        let name = key.key.as_str();
        if ((only(true, true) || mac) && name == "c") || (only(true, false) && name == "insert") {
            return self.copy(cx) || !mac;
        }
        if only(true, false) && name == "c" && self.copy(cx) {
            self.term.selection = None;
            return true;
        }
        if ((only(true, true) || only(true, false) || mac) && name == "v")
            || (only(false, true) && name == "insert")
        {
            self.paste(cx);
            return true;
        }
        if only(false, true) && !self.fills() {
            let scroll = match name {
                "pageup" => Some(Scroll::PageUp),
                "pagedown" => Some(Scroll::PageDown),
                _ => None,
            };
            if let Some(scroll) = scroll {
                self.term.scroll_display(scroll);
                cx.notify();
                return true;
            }
        }
        if !self.live() {
            return false;
        }
        let functions = name.len() > 1 && name.starts_with('f') && name[1..].parse::<u8>().is_ok();
        let digits = held.alt && name.len() == 1 && name.as_bytes()[0].is_ascii_digit();
        if !last && (digits || (functions && !self.fills())) {
            return false;
        }
        let Some(bytes) = bytes(key, *self.term.mode()) else { return false };
        self.send(&bytes, cx);
        true
    }

    /// Whether the program has the whole screen, as an editor does.
    fn fills(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        let text = self.term.selection_to_string().filter(|text| !text.is_empty());
        let found = text.is_some();
        if let Some(text) = text {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            cx.notify();
        }
        found
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else { return };
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        let text = match self.term.mode().contains(TermMode::BRACKETED_PASTE) {
            // What is pasted must not be able to end the brackets.
            true => format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")),
            false => text,
        };
        self.send(text.as_bytes(), cx);
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.term.grid_mut().clear_history();
        match self.live() {
            // The shell draws its line again.
            true => self.send(b"\x0c", cx),
            false => self.feed(b"\x1b[2J\x1b[H", cx),
        }
    }

    // The mouse

    fn place(&self, at: Point<Pixels>) -> (Place, Side) {
        let column = ((at.x - self.origin.x) / self.cell.width).max(0.);
        let row = ((at.y - self.origin.y) / self.cell.height).max(0.) as usize;
        let side = if column.fract() < 0.5 { Side::Left } else { Side::Right };
        let last = usize::from(self.size.columns) - 1;
        let (column, side) = if column as usize > last { (last, Side::Right) } else { (column as usize, side) };
        let row = row.min(usize::from(self.size.rows) - 1);
        (viewport_to_point(self.term.grid().display_offset(), Place::new(row, Column(column))), side)
    }

    /// Tells the program about the mouse, if it asked for that.
    fn report(&mut self, button: u8, down: bool, at: Point<Pixels>, held: Modifiers) -> bool {
        let mode = *self.term.mode();
        if held.shift || !mode.intersects(TermMode::MOUSE_MODE) || !mode.contains(TermMode::SGR_MOUSE) {
            return false;
        }
        let (place, _) = self.place(at);
        let button = button + if held.alt { 8 } else { 0 } + if held.control { 16 } else { 0 };
        let end = if down { 'M' } else { 'm' };
        let row = place.line.0 + self.term.grid().display_offset() as i32 + 1;
        self.link.write(format!("\x1b[<{button};{};{row}{end}", place.column.0 + 1).as_bytes());
        true
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self.report(0, true, event.position, event.modifiers) {
            return;
        }
        let (place, side) = self.place(event.position);
        let kind = match event.click_count {
            1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };
        match &mut self.term.selection {
            Some(selection) if event.modifiers.shift => selection.update(place, side),
            selection => *selection = Some(Selection::new(kind, place, side)),
        }
        self.selecting = true;
        cx.notify();
    }

    fn mouse_moved(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !self.selecting {
            if event.dragging() && self.term.mode().intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                self.report(32, true, event.position, event.modifiers);
            }
            return;
        }
        let bottom = self.origin.y + self.cell.height * f32::from(self.size.rows);
        if event.position.y < self.origin.y {
            self.term.scroll_display(Scroll::Delta(1));
        } else if event.position.y > bottom {
            self.term.scroll_display(Scroll::Delta(-1));
        }
        let (place, side) = self.place(event.position);
        if let Some(selection) = &mut self.term.selection {
            selection.update(place, side);
        }
        cx.notify();
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.selecting) {
            self.report(0, false, event.position, event.modifiers);
        } else if self.term.selection.as_ref().is_some_and(Selection::is_empty) {
            self.term.selection = None;
            cx.notify();
        }
    }

    fn wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        self.rest += event.delta.pixel_delta(self.cell.height).y / self.cell.height;
        let lines = self.rest.trunc() as i32;
        self.rest -= lines as f32;
        if lines == 0 {
            return;
        }
        let times = lines.unsigned_abs() as usize;
        let up = lines > 0;
        if (0..times).all(|_| self.report(if up { 64 } else { 65 }, true, event.position, event.modifiers)) {
            return;
        }
        if self.fills() && self.term.mode().contains(TermMode::ALTERNATE_SCROLL) {
            self.link.write(if up { "\x1bOA" } else { "\x1bOB" }.repeat(times).as_bytes());
            return;
        }
        self.term.scroll_display(Scroll::Delta(lines));
        cx.notify();
    }

    // Drawing

    fn color(&self, color: Color) -> Hsla {
        let index = match color {
            Color::Spec(Rgb { r, g, b }) => return own(r, g, b),
            Color::Named(name) => name as usize,
            Color::Indexed(index) => index.into(),
        };
        if let Some(Rgb { r, g, b }) = self.term.colors()[index] {
            return own(r, g, b);
        }
        let step = |step: usize| if step == 0 { 0 } else { (55 + 40 * step) as u8 };
        match index {
            0..16 => look::ANSI[index].rgb().into(),
            16..232 => {
                let index = index - 16;
                own(step(index / 36), step(index / 6 % 6), step(index % 6))
            }
            232..256 => {
                let gray = (8 + 10 * (index - 232)) as u8;
                own(gray, gray, gray)
            }
            _ if index == NamedColor::Background as usize => look::PANEL.rgb().into(),
            _ if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&index) => {
                Hsla::from(look::ANSI[index - NamedColor::DimBlack as usize].rgb()).opacity(0.7)
            }
            _ => look::CONSOLE.rgb().into(),
        }
    }

    fn lay_out(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Picture {
        let theme = cx.theme();
        let (code_size, selected) = (px(Settings::of(cx).terminal_size), theme.selection);
        let base = Font {
            family: theme.mono_font_family.clone(),
            features: FontFeatures::disable_ligatures(),
            ..Default::default()
        };
        let text = window.text_system().clone();
        let width = text.advance(text.resolve_font(&base), code_size, '0').map_or(px(8.), |size| size.width);
        self.cell = size(width, px(look::code_line(cx)));
        self.origin = bounds.origin + point(MARGIN, px(4.));
        let fits = |space: Pixels, one: Pixels| ((space / one) as u16).clamp(2, 1000);
        let cells = Cells {
            columns: fits(bounds.size.width - MARGIN * 2.5, self.cell.width),
            rows: fits(bounds.size.height - px(4.), self.cell.height),
        };
        if cells != self.size {
            self.size = cells;
            self.term.resize(Extent(cells));
            self.link.resize(cells);
        }
        let grid = self.term.grid();
        let (before, rows) = (grid.history_size(), grid.screen_lines());
        if let Some(wanted) = self.bar.0.wanted.take() {
            let top = (-wanted / self.cell.height).round().max(0.) as usize;
            let change = before.saturating_sub(top) as i32 - grid.display_offset() as i32;
            self.term.scroll_display(Scroll::Delta(change));
        }
        let line_height = self.cell.height;
        let bar = &self.bar.0;
        bar.viewport.set(bounds);
        bar.height.set(line_height * (before + rows) as f32 + (bounds.size.height - line_height * rows as f32));
        bar.offset.set(-line_height * (before - self.term.grid().display_offset()) as f32);

        let content = self.term.renderable_content();
        let offset = content.display_offset as i32;
        let focused = self.focus.is_focused(window);
        let cursor = content.cursor;
        let shape = match cursor.shape {
            _ if !self.live() => CursorShape::Hidden,
            CursorShape::Hidden => CursorShape::Hidden,
            _ if !focused => CursorShape::HollowBlock,
            shape => shape,
        };
        let mut picture = Picture { line_height, ..Default::default() };
        let at = |row: i32, column: usize| {
            self.origin + point(self.cell.width * column as f32, line_height * row as f32)
        };
        // Neighbours that look the same are drawn as one.
        let mut run: Option<Run> = None;
        let finish = |run: Option<Run>, picture: &mut Picture| {
            let Some(run) = run else { return };
            let from = at(run.row, run.column);
            let width = self.cell.width * run.cells as f32;
            if let Some(color) = run.behind {
                picture.fills.push((Bounds::new(from, size(width, line_height)), color));
            }
            if run.text.trim().is_empty() && run.look.underline.is_none() && run.look.strikethrough.is_none() {
                return;
            }
            let look = TextRun { len: run.text.len(), ..run.look };
            let force = (!run.wide).then_some(self.cell.width);
            picture.lines.push((from, text.shape_line(run.text.into(), code_size, &[look], force)));
        };
        for cell in content.display_iter {
            let flags = cell.flags;
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let (row, column) = (cell.point.line.0 + offset, cell.point.column.0);
            let plain = cell.bg == Color::Named(NamedColor::Background);
            // Bold text has the bright one of the first eight, as everywhere.
            let front = match cell.fg {
                Color::Named(name) if flags.contains(Flags::BOLD) => Color::Named(name.to_bright()),
                color => color,
            };
            let mut front = self.color(front);
            let mut behind = (!plain).then(|| self.color(cell.bg));
            if flags.contains(Flags::INVERSE) {
                (front, behind) = (behind.unwrap_or(look::PANEL.rgb().into()), Some(front));
            }
            if flags.contains(Flags::DIM) {
                front = front.opacity(0.7);
            }
            if content.selection.is_some_and(|selection| selection.contains(cell.point)) {
                behind = Some(selected);
            }
            if shape == CursorShape::Block && cursor.point == cell.point {
                (front, behind) = (look::PANEL.rgb().into(), Some(look::CONSOLE.rgb().into()));
            }
            let look = TextRun {
                len: 0,
                font: Font {
                    weight: if flags.contains(Flags::BOLD) { FontWeight::BOLD } else { FontWeight::NORMAL },
                    style: if flags.contains(Flags::ITALIC) { FontStyle::Italic } else { FontStyle::Normal },
                    ..base.clone()
                },
                color: front,
                background_color: None,
                underline: flags.intersects(Flags::ALL_UNDERLINES).then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: cell.underline_color().map(|color| self.color(color)),
                    wavy: flags.contains(Flags::UNDERCURL),
                }),
                strikethrough: flags
                    .contains(Flags::STRIKEOUT)
                    .then(|| StrikethroughStyle { thickness: px(1.), color: None }),
            };
            let wide = flags.contains(Flags::WIDE_CHAR);
            let extra = cell.zerowidth().unwrap_or_default();
            let c = if flags.contains(Flags::HIDDEN) || cell.c == '\t' { ' ' } else { cell.c };
            // Only plain characters are sure to be one cell each.
            let single = wide || !extra.is_empty() || !c.is_ascii();
            let joins = run.as_ref().is_some_and(|run| {
                !single && !run.wide && run.row == row && run.behind == behind && run.look == look
            });
            if !joins {
                finish(run.take(), &mut picture);
                run = Some(Run { row, column, cells: 0, text: String::new(), look, behind, wide: single });
            }
            if let Some(run) = &mut run {
                run.text.push(c);
                run.text.extend(extra);
                run.cells += if wide { 2 } else { 1 };
            }
        }
        finish(run, &mut picture);
        let row = cursor.point.line.0 + offset;
        if (0..rows as i32).contains(&row) {
            let place = Bounds::new(at(row, cursor.point.column.0), self.cell);
            let color = look::CONSOLE.rgb().into();
            match shape {
                CursorShape::HollowBlock => picture.frame = Some((place, color)),
                CursorShape::Beam => {
                    picture.fills.push((Bounds::new(place.origin, size(px(2.), line_height)), color));
                }
                CursorShape::Underline => {
                    let from = place.origin + point(px(0.), line_height - px(2.));
                    picture.fills.push((Bounds::new(from, size(self.cell.width, px(2.))), color));
                }
                _ => {}
            }
            if !self.marked.is_empty() {
                let look = TextRun {
                    len: self.marked.len(),
                    font: base,
                    color: look::CONSOLE.rgb().into(),
                    background_color: None,
                    underline: Some(UnderlineStyle { thickness: px(1.), ..Default::default() }),
                    strikethrough: None,
                };
                let line = text.shape_line(self.marked.clone().into(), code_size, &[look], None);
                let behind = Bounds::new(place.origin, size(line.width, line_height));
                picture.marked = Some((behind, line));
            }
        }
        picture
    }
}

#[derive(Default)]
struct Picture {
    line_height: Pixels,
    fills: Vec<(Bounds<Pixels>, Hsla)>,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    frame: Option<(Bounds<Pixels>, Hsla)>,
    marked: Option<(Bounds<Pixels>, ShapedLine)>,
}

impl Picture {
    fn paint(self, window: &mut Window, cx: &mut App) {
        for (bounds, color) in self.fills {
            window.paint_quad(fill(bounds, color));
        }
        let write = |at, line: ShapedLine, window: &mut Window, cx: &mut App| {
            if let Err(error) = line.paint(at, self.line_height, TextAlign::Left, None, window, cx) {
                log::warn!("drawing text: {error:#}");
            }
        };
        for (at, line) in self.lines {
            write(at, line, window, cx);
        }
        if let Some((bounds, color)) = self.frame {
            window.paint_quad(outline(bounds, color, BorderStyle::Solid));
        }
        if let Some((bounds, line)) = self.marked {
            window.paint_quad(fill(bounds, look::PANEL.rgb()));
            write(bounds.origin, line, window, cx);
        }
    }
}

/// Cells next to each other that look the same.
struct Run {
    row: i32,
    column: usize,
    cells: usize,
    text: String,
    look: TextRun,
    behind: Option<Hsla>,
    /// Whether it is one character that may not be as wide as the others.
    wide: bool,
}

fn own(r: u8, g: u8, b: u8) -> Hsla {
    rgb(u32::from_be_bytes([0, r, g, b])).into()
}

fn indexed(index: usize) -> Color {
    match index {
        0..256 => Color::Indexed(index as u8),
        _ if index == NamedColor::Background as usize => Color::Named(NamedColor::Background),
        _ => Color::Named(NamedColor::Foreground),
    }
}

/// What a terminal sends for a key, unless the key is just text.
fn bytes(key: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let held = key.modifiers;
    if held.platform {
        return None;
    }
    let code = 1 + u8::from(held.shift) + 2 * u8::from(held.alt) + 4 * u8::from(held.control);
    let arrow = |end: char| match code {
        1 if mode.contains(TermMode::APP_CURSOR) => format!("\x1bO{end}"),
        1 => format!("\x1b[{end}"),
        _ => format!("\x1b[1;{code}{end}"),
    };
    let numbered = |number: u8| match code {
        1 => format!("\x1b[{number}~"),
        _ => format!("\x1b[{number};{code}~"),
    };
    let first = |end: char| if code == 1 { format!("\x1bO{end}") } else { format!("\x1b[1;{code}{end}") };
    let escape = if held.alt { "\x1b" } else { "" };
    let text = match key.key.as_str() {
        "enter" => format!("{escape}\r"),
        "tab" if held.control || held.alt => return None,
        "tab" if held.shift => "\x1b[Z".into(),
        "tab" => "\t".into(),
        "escape" => format!("{escape}\x1b"),
        "backspace" => format!("{escape}{}", if held.control { '\x08' } else { '\x7f' }),
        "up" => arrow('A'),
        "down" => arrow('B'),
        "right" => arrow('C'),
        "left" => arrow('D'),
        "home" => arrow('H'),
        "end" => arrow('F'),
        "insert" => numbered(2),
        "delete" => numbered(3),
        "pageup" => numbered(5),
        "pagedown" => numbered(6),
        "f1" => first('P'),
        "f2" => first('Q'),
        "f3" => first('R'),
        "f4" => first('S'),
        "f5" => numbered(15),
        "f6" => numbered(17),
        "f7" => numbered(18),
        "f8" => numbered(19),
        "f9" => numbered(20),
        "f10" => numbered(21),
        "f11" => numbered(23),
        "f12" => numbered(24),
        "space" if held.control => "\0".into(),
        // Both together are how some keyboards type more characters.
        _ if held.control && held.alt => return None,
        name if held.control && !held.shift && name.len() == 1 => {
            let byte = match name.as_bytes()[0] {
                letter @ b'a'..=b'z' => letter & 0x1f,
                b'[' => 0x1b,
                b'\\' => 0x1c,
                b']' => 0x1d,
                b'/' => 0x1f,
                _ => return None,
            };
            (byte as char).to_string()
        }
        // On a Mac this key types more characters too.
        name if held.alt && name.chars().count() == 1 && !cfg!(target_os = "macos") => {
            let name = if held.shift { name.to_uppercase() } else { name.to_string() };
            format!("\x1b{name}")
        }
        _ => return None,
    };
    Some(text.into_bytes())
}

impl EntityInputHandler for Terminal {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.marked.is_empty()).then(|| 0..self.marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked.clear();
        if self.live() {
            self.send(text.replace('\n', "\r").as_bytes(), cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = text.into();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let Place { line: Line(line), column } = self.term.grid().cursor.point;
        let from = point(self.cell.width * column.0 as f32, self.cell.height * line as f32);
        Some(Bounds::new(self.origin + from, self.cell))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for Terminal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, menu) = (cx.entity(), cx.weak_entity());
        let picture = canvas(
            {
                let this = this.clone();
                move |bounds, window, cx| this.update(cx, |this, cx| this.lay_out(bounds, window, cx))
            },
            {
                let this = this.clone();
                move |bounds, picture: Picture, window, cx| {
                    let focus = this.read(cx).focus.clone();
                    window.handle_input(&focus, ElementInputHandler::new(bounds, this.clone()), cx);
                    // The mouse may leave while it selects.
                    let moved = this.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase.bubble() && (moved.read(cx).selecting || bounds.contains(&event.position)) {
                            moved.update(cx, |this, cx| this.mouse_moved(event, cx));
                        }
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                        let inside = bounds.contains(&event.position);
                        if phase.bubble()
                            && event.button == MouseButton::Left
                            && (this.read(cx).selecting || inside)
                        {
                            this.update(cx, |this, cx| this.mouse_up(event, cx));
                        }
                    });
                    window.with_content_mask(Some(ContentMask { bounds, ..Default::default() }), |window| {
                        picture.paint(window, cx);
                    });
                }
            },
        );
        let selected = self.term.selection_to_string().is_some_and(|text| !text.is_empty());
        let live = self.live();
        div()
            .id("terminal")
            .debug_selector(|| "terminal".into())
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .key_context("Terminal")
            .track_focus(&self.focus)
            .cursor_text()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.press(&event.keystroke, true, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_scroll(cx.listener(|this, event, _, cx| this.wheel(event, cx)))
            .child(picture.size_full())
            .child(div().absolute().inset_0().child(Scrollbar::vertical(&self.bar)))
            .context_menu(move |items, _, _| {
                let act = |name: &'static str, act: fn(&mut Self, &mut Context<Self>)| {
                    let this = menu.clone();
                    PopupMenuItem::new(name).on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| act(this, cx)).ok();
                    })
                };
                items
                    .item(act("Copy", |this, cx| _ = this.copy(cx)).disabled(!selected))
                    .item(act("Paste", Self::paste).disabled(!live))
                    .separator()
                    .item(act("Clear", Self::clear))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Keystroke, TermMode, bytes};

    fn sent(key: &'static str, mode: TermMode) -> Option<String> {
        let key = Keystroke::parse(key).unwrap();
        bytes(&key, mode).map(|bytes| String::from_utf8(bytes).unwrap())
    }

    #[test]
    fn keys_are_sent_as_terminals_do() {
        let plain = |key| sent(key, TermMode::NONE);
        for (key, bytes) in [
            ("enter", "\r"),
            ("ctrl-c", "\x03"),
            ("ctrl-[", "\x1b"),
            ("ctrl-space", "\0"),
            ("shift-tab", "\x1b[Z"),
            ("up", "\x1b[A"),
            ("ctrl-right", "\x1b[1;5C"),
            ("delete", "\x1b[3~"),
            ("shift-f5", "\x1b[15;2~"),
            ("backspace", "\x7f"),
        ] {
            assert_eq!(plain(key).as_deref(), Some(bytes), "{key}");
        }
        assert_eq!(sent("up", TermMode::APP_CURSOR).as_deref(), Some("\x1bOA"));
        // Text, and what other keys stand for elsewhere.
        for key in ["a", "shift-a", "ctrl-alt-q", "ctrl-shift-t", "ctrl-tab"] {
            assert_eq!(plain(key), None, "{key}");
        }
    }
}
