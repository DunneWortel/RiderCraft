//! What surrounds the code in an editor, as in Rider: marks and buttons in the
//! gutter, guides, how often a member is used, and where the problems are.

use std::{cell::{Cell, RefCell}, collections::{BTreeMap, HashSet}, ops::Range, path::Path, rc::Rc, sync::Arc};

use gpui_kit::base::input::InlayHintChip;
use gpui_kit::component::{
    ActiveTheme as _, h_flex,
    input::{
        EditorState, GutterColumn, GutterStyle, InputEdit, InputHitArea, RangeDecoration, RangeDecorationStyle,
        RangeDecorationCollection, Rope, RopeExt as _, Spacer, SpacerProvider, TextDecoration, ToggleCodeActions,
        TextDecorationCollection,
    },
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;

use super::{Document, Task, Workspace, analysis, bookmarks, breakpoints, code::Place, frame, testing};
use crate::{coverage::State, csharp::Buffer, dotnet::Severity, git::Blame, icons, indent::Indent, look::{self, Shade}, settings::Settings, testing::{Outcome, Written}};

/// What the smallest editor leaves free beside its numbers, which Rider does not.
pub(super) const INSET: f32 = 4.;
/// From the numbers to the code there is a place for icons, one for the arrows
/// for folding, which has a width of its own, and a gap. The place is a strip
/// that nothing draws in, and it is wider than asked for.
const GAP: f32 = 9.;
const PLACE: f32 = 18.;
const STRIP_EXTRA: f32 = 4.;
const NUMBERS: f32 = 12.;
/// Where things stand in the gutter: the middle of a breakpoint, and from the
/// code back the middle of an icon and the line at its end.
const BREAKPOINT: f32 = 14.;
pub(super) const ICON: f32 = 33.;
const EDGE: f32 = 3.;

/// The line that tells how often a member is used.
const USAGES: f32 = 14.;
const USAGES_TEXT: f32 = 10.5;
/// Counting takes a search each.
const MAX_COUNTED: usize = 200;
/// The counts of problems stand above the scrollbar.
const TALLY: f32 = 26.;
/// How wide the marks are that say what was covered.
const COVER: f32 = 4.;
/// How many empty rows can be seen below the last.
const BEYOND: usize = 6;

/// What the server says about a file's members, until it is asked again.
#[derive(Default)]
pub(super) struct Page {
    found: RefCell<Found>,
    /// The rows with code that was measured.
    covered: RefCell<Vec<(usize, State)>>,
    /// The rows where something starts that can be run by itself, as a request does.
    runs: RefCell<Vec<usize>>,
    /// Colours from `ink`.
    inks: RefCell<Option<TextDecorationCollection>>,
    pub tests: RefCell<Vec<Written>>,
    /// Who last changed each row, when that is shown.
    pub blame: RefCell<Option<Vec<(usize, Arc<Blame>)>>>,
    /// How deep a step of the code is.
    pub indent: Cell<Indent>,
}

#[derive(Default, PartialEq)]
pub(super) struct Found {
    /// By row: how often the member there is used, and the column of its name in bytes.
    used: BTreeMap<usize, (usize, usize)>,
    /// Where the program starts.
    entry: Option<usize>,
    /// The rows of types and members, those outside first.
    members: Vec<(Range<usize>, icons::Glyph, String)>,
}

impl SpacerProvider for Page {
    fn spacers(&self, lines: Range<usize>, cx: &App) -> Vec<Spacer> {
        if !Settings::of(cx).usages {
            return Vec::new();
        }
        self.found.borrow().used.range(lines).map(|(row, _)| Spacer::above(*row, 1)).collect()
    }
}

impl Page {
    pub fn cover(&self, rows: Vec<(usize, State)>) {
        *self.covered.borrow_mut() = rows;
    }

    pub fn covered(&self) -> Vec<(usize, State)> {
        self.covered.borrow().clone()
    }

    pub fn set_runs(&self, rows: Vec<usize>) {
        *self.runs.borrow_mut() = rows;
    }

    #[cfg(test)]
    pub fn runs(&self) -> Vec<usize> {
        self.runs.borrow().clone()
    }

    /// Colours parts of the text, in place of those that were coloured before.
    pub fn paint(&self, editor: &Entity<EditorState>, inks: Vec<TextDecoration>, cx: &mut App) {
        let mut kept = self.inks.borrow_mut();
        let new = || editor.update(cx, |editor, cx| editor.create_decorations_collection(Vec::new(), cx));
        kept.get_or_insert_with(new).set(inks, cx);
    }

    /// Keeps what is known with its lines.
    pub fn follow(&self, edit: &InputEdit, text: &Rope) {
        let mut found = self.found.borrow_mut();
        let old = std::mem::take(&mut *found);
        let moved = |row| breakpoints::moved(row, edit, text);
        self.covered.borrow_mut().retain_mut(|(row, _)| moved(*row).map(|new| *row = new).is_some());
        self.runs.borrow_mut().retain_mut(|row| moved(*row).map(|new| *row = new).is_some());
        if let Some(blame) = &mut *self.blame.borrow_mut() {
            blame.retain_mut(|(row, _)| moved(*row).map(|new| *row = new).is_some());
        }
        found.used = old.used.into_iter().filter_map(|(row, used)| Some((moved(row)?, used))).collect();
        found.entry = old.entry.and_then(moved);
        let ends = |rows: Range<usize>| Some(moved(rows.start)?..moved(rows.end - 1)? + 1);
        let members = old.members.into_iter();
        self.tests.borrow_mut().retain_mut(|test| match (moved(test.row), ends(test.rows.clone())) {
            (Some(row), Some(rows)) => {
                (test.row, test.rows) = (row, rows);
                true
            }
            _ => false,
        });
        found.members = members.filter_map(|(rows, icon, name)| Some((ends(rows)?, icon, name))).collect();
    }

    /// Which of the `locals` in a file change.
    pub fn changing(&self, text: &Rope, locals: Vec<Range<usize>>) -> Vec<Range<usize>> {
        let found = self.found.borrow();
        changing(&text.to_string(), locals, |offset| {
            let row = text.offset_to_position(offset).line as usize;
            found.members.iter().rposition(|(rows, ..)| rows.contains(&row)).unwrap_or(usize::MAX)
        })
    }

    /// What `row` is in, from the outside to the inside.
    pub fn around(&self, row: usize) -> Vec<(icons::Glyph, String)> {
        let found = self.found.borrow();
        let around = found.members.iter().filter(|(rows, ..)| rows.contains(&row));
        around.map(|(_, icon, name)| (*icon, name.clone())).collect()
    }

    /// Whether that changed anything.
    pub fn set(&self, found: Found) -> bool {
        let new = *self.found.borrow() != found;
        self.found.replace(found);
        new
    }
}

/// The members in the server's outline: what each is, and where its name starts.
fn members(symbols: &Value, add: &mut impl FnMut(&Value, lsp_types::Position)) {
    for symbol in symbols.as_array().into_iter().flatten() {
        if let Ok(at) = serde_json::from_value(symbol["selectionRange"]["start"].clone()) {
            add(symbol, at);
        }
        members(&symbol["children"], add);
    }
}

/// Counts how often what is declared in `text` is used.
pub(super) async fn count(buffer: &Buffer, text: &Rope) -> anyhow::Result<Found> {
    let outline = buffer.members(text).await?;
    let (mut found, mut places) = (Found::default(), Vec::new());
    members(&outline, &mut |symbol, at| {
        let range = serde_json::from_value::<lsp_types::Range>(symbol["range"].clone());
        let icon = match symbol["kind"].as_u64() {
            Some(5 | 6 | 9..=12 | 23) => Some(crate::kinds::symbol(&symbol["kind"])),
            _ => None,
        };
        if let (Ok(range), Some(icon)) = (range, icon) {
            let name = symbol["name"].as_str().unwrap_or_default();
            let name = name.split(['(', '<']).next().unwrap_or(name).to_string();
            found.members.push((range.start.line as usize..range.end.line as usize + 1, icon, name));
        }
        let kind = lsp_types::SymbolKind::METHOD;
        let name = symbol["name"].as_str().unwrap_or_default();
        if symbol["kind"] == serde_json::json!(kind) && name.split('(').next() == Some("Main") {
            found.entry = Some(at.line as usize);
        // Fields and what enums hold are not worth a line.
        } else if !matches!(symbol["kind"].as_u64(), Some(3 | 8 | 13 | 14 | 22)) {
            places.push(at);
        }
    });
    for at in places.into_iter().take(MAX_COUNTED) {
        let row = at.line as usize;
        let offset = text.position_to_offset(&crate::csharp::from_utf16(text, at));
        let count = buffer.usages(text, offset).await?.len();
        if count > 0 {
            found.used.entry(row).or_insert((count, offset - text.line_start_offset(row)));
        }
    }
    Ok(found)
}

/// Which of the `locals` in a file get another value after their first, taking
/// those with one name in one member for one variable. This goes by the code
/// around them, as the server doesn't tell.
fn changing(code: &str, locals: Vec<Range<usize>>, member: impl Fn(usize) -> usize) -> Vec<Range<usize>> {
    let changed: HashSet<_> = locals
        .iter()
        .filter(|at| is_changed(code[..at.start].trim_end(), code[at.end..].trim_start()))
        .map(|at| (member(at.start), &code[at.start..at.end]))
        .collect();
    let same = |at: &Range<usize>| changed.contains(&(member(at.start), &code[at.start..at.end]));
    locals.iter().filter(|at| same(at)).cloned().collect()
}

/// Whether the variable between two parts of the code gets another value there.
fn is_changed(before: &str, after: &str) -> bool {
    let word = before.rsplit(|c: char| !c.is_alphanumeric() && c != '_').next().unwrap_or_default();
    if after.starts_with("++") || after.starts_with("--") || before.ends_with("++") || before.ends_with("--") {
        return true;
    }
    if word == "ref" {
        return !after.starts_with("=");
    }
    let sign = ["<<", ">>>", ">>", "??", "+", "-", "*", "/", "%", "&", "|", "^"];
    if sign.iter().any(|sign| after.strip_prefix(sign).is_some_and(|rest| rest.starts_with('='))) {
        return true;
    }
    // After a type this is its first value, and after a comma perhaps.
    let first = !word.is_empty() || before.ends_with(['>', ']', '?', ',', '.']) && !before.ends_with("=>");
    after.starts_with('=') && !after.starts_with("==") && !after.starts_with("=>") && !first
}

/// Fills behind statements that the debugger stops at, and bold text where it did.
pub(super) struct Stops {
    fills: RangeDecorationCollection,
    bold: TextDecorationCollection,
    reassigned: TextDecorationCollection,
    same: RangeDecorationCollection,
}

impl Stops {
    /// Colors where a name is used, and whether it gets a value there.
    pub fn mark(&self, places: &[(Range<usize>, bool)], cx: &mut App) {
        let place = |(range, written): &(Range<usize>, bool)| {
            let color = if *written { look::SAME_WRITTEN } else { look::SAME };
            RangeDecoration::new(range.clone()).with_color(color.rgb().into()).with_style(RangeDecorationStyle::Fill)
        };
        self.same.set(places.iter().map(place).collect(), cx);
    }

    /// Underlines variables that change.
    pub fn underline(&self, places: Vec<Range<usize>>, cx: &mut App) {
        let line = UnderlineStyle { thickness: px(1.), color: None, wavy: false };
        let style = HighlightStyle { underline: Some(line), ..Default::default() };
        self.reassigned.set(places.into_iter().map(|range| TextDecoration::new(range, style)).collect(), cx);
    }
}

pub(super) fn gutter_style(cx: &App) -> GutterStyle {
    let settings = Settings::of(cx);
    let style = GutterStyle::default()
        .with_gap(px(GAP))
        .with_line_number_font_size(px(NUMBERS * settings.code_size / look::CODE_SIZE))
        .with_active_line_number_color(look::ACTIVE_NUMBER.rgb().into());
    if settings.line_numbers {
        return style;
    }
    // Their place stays, for breakpoints.
    style.with_line_number_color(transparent_black()).with_active_line_number_color(transparent_black())
}

/// Sets an editor up to look like Rider's.
pub(super) fn dress(editor: &mut EditorState, page: &Rc<Page>, window: &mut Window, cx: &mut Context<EditorState>) {
    editor.set_editor_paddings(Edges::default());
    editor.set_indent_guides(false, window, cx);
    editor.set_gutter_order([GutterColumn::FoldIcons, GutterColumn::Decorations, GutterColumn::LineNumbers], cx);
    editor.set_gutter_decorations_width(px(PLACE - STRIP_EXTRA), cx);
    editor.create_gutter_decorations_collection(Vec::new(), cx);
    editor.set_scrollbar_insets(Edges { top: px(TALLY - 1.), left: px(23.), right: px(22.), ..Edges::default() });
    behave(editor, window, cx);
    editor.set_spacer_height(Some(px(USAGES)), cx);
    editor.set_spacer_provider(Some(page.clone()), cx);
    tint(editor, cx);
}

/// Has it do what the settings say.
pub(super) fn behave(editor: &mut EditorState, window: &mut Window, cx: &mut Context<EditorState>) {
    let settings = Settings::of(cx);
    let (beyond, close, whitespace) = (settings.beyond, settings.auto_close, settings.whitespace);
    editor.set_scroll_beyond_last_line(Some(if beyond { BEYOND } else { 0 }), window, cx);
    editor.set_auto_close(close, window, cx);
    editor.set_show_whitespaces(whitespace, window, cx);
}

/// What of it has colors of its own.
pub(super) fn tint(editor: &mut EditorState, cx: &mut Context<EditorState>) {
    editor.set_unnecessary_color(Some(look::UNUSED.rgb().into()));
    editor.lsp_mut().inlay_hint_chip = Some(Rc::new(InlayHintChip {
        font: font(cx.theme().font_family.clone()),
        font_size: px(12.),
        color: look::CHIP_TEXT.rgb().into(),
        background: look::CHIP.rgb().into(),
        height: px(14.),
        lowered: px(1.),
        radius: px(4.),
        gap: px(2.),
        padding: (px(4.), px(4.)),
        type_padding: (px(3.), px(2.)),
        column: Some(px(8.)),
    }));
}

pub(super) fn stops(editor: &mut EditorState, cx: &mut Context<EditorState>) -> Stops {
    Stops {
        same: editor.create_range_decorations_collection(Vec::new(), cx),
        fills: editor.create_range_decorations_collection(Vec::new(), cx),
        bold: editor.create_decorations_collection(Vec::new(), cx),
        reassigned: editor.create_decorations_collection(Vec::new(), cx),
    }
}

/// The bytes of a row without the space around its text.
fn trimmed(text: &Rope, row: usize) -> Range<usize> {
    let line = text.slice_line(row).to_string();
    let start = text.line_start_offset(row) + line.len() - line.trim_start().len();
    start..start + line.trim().len()
}

/// How deep a row is indented, and an empty one like what is around it.
fn indent(text: &Rope, row: usize, step: usize) -> Option<usize> {
    let line = text.slice_line(row).to_string();
    let body = line.trim_start();
    (!body.trim().is_empty()).then(|| {
        line[..line.len() - body.len()].chars().map(|c| if c == '\t' { step } else { 1 }).sum()
    })
}

/// The rows that each guide passes, from top to bottom, by its column.
fn guides(text: &Rope, rows: Range<usize>, step: usize) -> Vec<(usize, Range<usize>)> {
    let last = text.lines_len();
    // An empty row is as deep as the less deep of its neighbours.
    let depth = |row: usize| {
        indent(text, row, step).unwrap_or_else(|| {
            let above = (0..row).rev().take(100).find_map(|row| indent(text, row, step)).unwrap_or(0);
            let below = (row..last).take(100).find_map(|row| indent(text, row, step)).unwrap_or(0);
            above.min(below)
        })
    };
    let (mut open, mut found) = (Vec::<usize>::new(), Vec::new());
    for row in rows.start..=rows.end.min(last) {
        let deep = if row < rows.end.min(last) { depth(row).saturating_sub(1) / step } else { 0 };
        while open.len() > deep {
            let start = open.pop().unwrap_or(row);
            found.push(((open.len() + 1) * step, start..row));
        }
        open.resize(deep, row);
    }
    found
}

pub(super) fn stamp(window: &mut Window, at: Point<Pixels>, size: f32, path: &'static str, color: Shade, cx: &App) {
    let bounds = Bounds::centered_at(at, gpui_kit::size(px(size), px(size)));
    let color = color.rgb().into();
    window.paint_svg(bounds, path.into(), None, TransformationMatrix::unit(), color, cx).ok();
}

impl Workspace {
    /// Colors the statements where the active file has breakpoints, and where
    /// the program stands in it.
    pub(super) fn show_stops(&self, document: &Document, cx: &mut App) {
        let Some(stops) = &document.stops else { return };
        let text = document.editor.read(cx).text().clone();
        let marks = self.debugger.marks.borrow();
        let (mut fills, mut bold) = (Vec::new(), Vec::new());
        let at = marks.at.as_ref().filter(|(path, row, _)| *path == document.path && *row < text.lines_len());
        for point in marks.files.get(&document.path).into_iter().flatten() {
            let stops = !point.rule.off && point.rule.log.is_none();
            if stops && point.row < text.lines_len() && at.is_none_or(|(_, row, _)| *row != point.row) {
                fills.push((trimmed(&text, point.row), look::STOP_LINE));
            }
        }
        if let Some((_, row, innermost)) = at {
            let exact = marks.statement.map(|(start, end)| {
                let offset = |at| text.position_to_offset(&crate::csharp::from_utf16(&text, at));
                offset(start)..offset(end)
            });
            let range = exact.filter(|range| !range.is_empty()).unwrap_or_else(|| trimmed(&text, *row));
            let color = if *innermost { look::AT_LINE } else { look::CALLER_LINE };
            if *innermost {
                let style = HighlightStyle { font_weight: Some(FontWeight::BOLD), ..Default::default() };
                bold.push(TextDecoration::new(range.clone(), style));
            }
            fills.push((range, color));
        }
        drop(marks);
        let fills = fills.into_iter().filter(|(range, _)| !range.is_empty());
        let fills = fills.map(|(range, color)| {
            RangeDecoration::new(range).with_color(color.rgb().into()).with_style(RangeDecorationStyle::Fill)
        });
        stops.fills.set(fills.collect(), cx);
        stops.bold.set(bold, cx);
    }

    /// Clicks on what is drawn around the code.
    pub(super) fn click_page(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active) else { return };
        let editor = document.editor.read(cx);
        let Some(hit) = editor.hit_test(event.position) else { return };
        let Some(row) = hit.row else { return };
        let left = event.button == MouseButton::Left;
        let from = |bounds: Bounds<Pixels>| event.position.x - bounds.left();
        match hit.area {
            InputHitArea::Gutter { column, .. } if column != Some(GutterColumn::FoldIcons) => {
                let edge = editor.input_bounds().left() + editor.line_number_width();
                if left && event.position.x > edge - px(EDGE + 7.) && self.peek_at(row, event.position, cx) {
                    return cx.stop_propagation();
                }
                let Some(document) = self.documents.get(self.active) else { return };
                let editor = document.editor.read(cx);
                let entry = document.page.found.borrow().entry == Some(row);
                let runs = document.page.runs.borrow().contains(&row);
                let icon = left && from(editor.input_bounds()) > editor.line_number_width() - px(ICON + 10.);
                let bulb = self.bulb(&document.editor).is_some_and(|(at, _)| at == row);
                let editor = document.editor.clone();
                if icon && entry {
                    self.start(Task::Run, window, cx);
                } else if icon && self.offer_tests(row, event.position, window, cx) {
                    // The menu does the rest.
                } else if icon && runs {
                    self.run_requests(vec![row], window, cx);
                } else if icon && bulb {
                    editor.update(cx, |editor, cx| editor.focus(window, cx));
                    window.dispatch_action(Box::new(ToggleCodeActions), cx);
                } else if !self.click_gutter(row, event.button, window, cx) {
                    return;
                }
            }
            InputHitArea::Text { .. } if hit.spacer && left => {
                let used = document.page.found.borrow().used.get(&row).copied();
                let (Some((_, column)), Some(buffer)) = (used, document.buffer.clone()) else { return };
                let text = editor.text().clone();
                let offset = (text.line_start_offset(row) + column).min(text.line_end_offset(row));
                let place = Place { buffer, editor: document.editor.clone(), text, offset };
                self.list_usages(place, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Paints over the editor, whose layout it needs, and so comes after it.
    pub(super) fn render_page(&self, document: &Document, cx: &App) -> impl IntoElement + use<> {
        let marks = self.debugger.marks.borrow();
        let mut icons = Vec::new();
        for point in marks.files.get(&document.path).into_iter().flatten() {
            icons.push((point.row, breakpoints::icon(point, marks.live)));
        }
        let at = marks.at.as_ref().filter(|(path, ..)| *path == document.path).map(|(_, row, _)| *row);
        let booked: Vec<_> = self.bookmarks.of(&document.path).iter().map(|mark| (mark.row, mark.digit)).collect();
        let mut problems: Vec<_> = self.checked.get(&document.path).into_iter().flatten().collect();
        // The worst are painted last.
        problems.sort_by_key(|problem| std::cmp::Reverse(problem.severity as u8));
        let problems: Vec<_> = problems
            .iter()
            .map(|p| (p.line.saturating_sub(1) as usize, analysis::color(p.severity)))
            .collect();
        let settings = Settings::of(cx).clone();
        let line_height = look::code_line(cx);
        let mono = font(cx.theme().mono_font_family.clone());
        let hunks = if settings.changes { document.hunks.clone() } else { Rc::default() };
        let (editor, page) = (document.editor.clone(), document.page.clone());
        let inter = font(cx.theme().font_family.clone());
        let covers = !self.coverage.hidden;
        let outcomes = self.tests.outcomes.clone();
        let bulb = self.bulb(&document.editor);
        let paint = move |whole_area: Bounds<Pixels>, (), window: &mut Window, cx: &mut App| {
            let app: &App = cx;
            let state = editor.read(app);
            let (area, Some(rows), Some(text_area)) =
                (state.input_bounds(), state.visible_row_range(), state.text_bounds())
            else {
                return;
            };
            let found = page.found.borrow();
            let covered = page.covered.borrow();
            let unused = BTreeMap::new();
            let used = if settings.usages { &found.used } else { &unused };
            // Every character of the code font is this wide.
            let run = TextRun {
                len: 1,
                font: mono.clone(),
                color: transparent_black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let advance = window.text_system().shape_line("0".into(), px(settings.code_size), &[run], None).width;
            let (left, width) = (area.left(), state.line_number_width());
            let code = left + width;
            // Where the first column is, which may be scrolled out of sight.
            let first = text_area.left() + width;
            let text = state.text();
            let middle = |row| state.row_bounds(row).map(|bounds| bounds.top() + px(line_height / 2.));
            let line = |x: Pixels, top: Pixels, bottom: Pixels| {
                fill(Bounds::from_corners(point(x, top), point(x + px(1.), bottom)), look::GUIDE.rgb())
            };
            let (mut labels, mut digits) = (Vec::new(), Vec::new());
            window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
                window.paint_quad(line(code - px(EDGE), area.top(), area.bottom()));
                for hunk in hunks.iter().filter(|hunk| hunk.new.start <= rows.end && hunk.new.end >= rows.start) {
                    if hunk.new.is_empty() {
                        // Lines are gone from between two rows.
                        let last = text.lines_len().saturating_sub(1);
                        let row = state.row_bounds(hunk.new.start.min(last));
                        let Some(row) = row else { continue };
                        let y = if hunk.new.start > last { row.bottom() } else { row.top() };
                        let x = code - px(EDGE);
                        let mut path = PathBuilder::fill();
                        path.move_to(point(x, y - px(4.)));
                        path.line_to(point(x + px(5.), y));
                        path.line_to(point(x, y + px(4.)));
                        path.close();
                        if let Ok(path) = path.build() {
                            window.paint_path(path, look::MARK_DELETED.rgb());
                        }
                        continue;
                    }
                    let mut seen = hunk.new.clone().filter_map(|row| state.row_bounds(row));
                    let Some(top) = seen.next() else { continue };
                    let bottom = seen.last().unwrap_or(top).bottom();
                    let color = if hunk.old.is_empty() { look::MARK_ADDED } else { look::MARK_MODIFIED };
                    let bar = Bounds::from_corners(point(code - px(EDGE), top.top()), point(code + px(1.), bottom));
                    window.paint_quad(fill(bar, color.rgb()).corner_radii(px(2.)));
                }
                let end = first + advance * settings.margin_at as f32;
                if settings.margin && end > code {
                    window.paint_quad(line(end, area.top(), area.bottom()));
                }
                for (column, passed) in guides(text, rows.clone(), page.indent.get().size) {
                    if !settings.guides {
                        break;
                    }
                    let x = first + advance * column as f32 - px(2.);
                    let mut seen = passed.filter_map(|row| state.row_bounds(row));
                    if x > code && let Some(top) = seen.next() {
                        let bottom = seen.last().unwrap_or(top);
                        window.paint_quad(line(x, top.top(), bottom.bottom()));
                    }
                }
                // What is there takes the place of the number.
                let clear = |window: &mut Window, row: usize, y: Pixels| {
                    let back = Bounds::from_corners(
                        point(left, y - px(line_height / 2.)),
                        point(left + px(BREAKPOINT * 2. - 4.), y + px(line_height / 2.)),
                    );
                    window.paint_quad(fill(back, look::PANEL.rgb()));
                    if state.cursor_position().line as usize == row {
                        window.paint_quad(fill(back, look::CURRENT_LINE.rgba()));
                    }
                };
                for (row, digit) in booked.iter().filter(|(row, _)| rows.contains(row)) {
                    let Some(y) = middle(*row) else { continue };
                    // Beside the number, unless something to click or the statement is there.
                    let taken = found.entry == Some(*row)
                        || at == Some(*row)
                        || page.runs.borrow().contains(row)
                        || page.tests.borrow().iter().any(|test| test.row == *row);
                    let x = if taken { left + px(BREAKPOINT) } else { code - px(ICON) };
                    if taken {
                        clear(window, *row, y);
                    }
                    let at = point(x, y);
                    stamp(window, at, 16., icons::BOOKMARK.path(), look::AT, app);
                    digits.extend(digit.map(|digit| (at, digit)));
                }
                for (row, (path, color, bound)) in icons.iter().filter(|(row, _)| rows.contains(row)) {
                    let Some(y) = middle(*row) else { continue };
                    clear(window, *row, y);
                    let at = point(left + px(BREAKPOINT), y);
                    stamp(window, at, 14., path, *color, app);
                    if *bound {
                        stamp(window, at, 14., look::BREAKPOINT_CHECK, look::CHECK, app);
                    }
                }
                for (row, state_of) in covered.iter().filter(|(row, _)| covers && rows.contains(row)) {
                    let Some(bounds) = state.row_bounds(*row) else { continue };
                    let color = match state_of {
                        State::Covered => look::COVERED,
                        State::Partly => look::PARTLY_COVERED,
                        State::Uncovered => look::UNCOVERED,
                    };
                    let bar = Bounds::from_corners(point(left, bounds.top()), point(left + px(COVER), bounds.bottom()));
                    window.paint_quad(fill(bar, color.rgb()));
                }
                if let Some(y) = at.and_then(middle) {
                    let icon = icons::STATEMENT.path();
                    stamp(window, point(code - px(ICON), y), 16., icon, look::AT, app);
                }
                if let Some(y) = found.entry.filter(|row| at != Some(*row)).and_then(middle) {
                    stamp(window, point(code - px(ICON), y), 14., icons::RUN.path(), look::RUNS, app);
                }
                for y in page.runs.borrow().iter().copied().filter(|row| rows.contains(row)).filter_map(middle) {
                    stamp(window, point(code - px(ICON), y), 14., icons::RUN.path(), look::RUNS, app);
                }
                let mut marked = None;
                for test in page.tests.borrow().iter().filter(|test| rows.contains(&test.row)) {
                    // One mark for a class and its test in one row.
                    if at == Some(test.row) || marked.replace(test.row) == Some(test.row) {
                        continue;
                    }
                    let Some(y) = middle(test.row) else { continue };
                    let key = (test.class.clone(), test.method.clone().unwrap_or_default());
                    let (icon, color) = match outcomes.get(&key) {
                        None => (icons::RUN, look::RUNS),
                        Some(outcome) => (testing::icon(*outcome), match outcome {
                            Outcome::Passed => look::RUNS,
                            Outcome::Failed => look::WARNING,
                            Outcome::Skipped => look::ASIDE_ICON,
                        }),
                    };
                    stamp(window, point(code - px(ICON), y), 14., icon.path(), color, app);
                }
                // Where nothing else is.
                let free = |row| {
                    let booked = booked.iter().any(|(at, _)| *at == row);
                    at != Some(row) && found.entry != Some(row) && marked != Some(row) && !booked && !page.runs.borrow().contains(&row)
                };
                if let Some((row, color)) = bulb.filter(|(row, _)| free(*row))
                    && let Some(y) = middle(row)
                {
                    stamp(window, point(code - px(ICON), y), 14., icons::BULB.path(), color, app);
                }
                for (row, (count, _)) in used.range(rows.clone()) {
                    let Some(bounds) = state.row_bounds(*row) else { continue };
                    let x = first + advance * indent(text, *row, page.indent.get().size).unwrap_or(0) as f32;
                    let top = bounds.top() - px(USAGES);
                    let label = format!("{count} usage{}", if *count == 1 { "" } else { "s" });
                    labels.push((point(x, top), label));
                }
            });
            // The cursor and every problem, on the scrollbar, as far down as in the file.
            let height =
                |rows: usize| rows as f32 * line_height + used.range(..rows).count() as f32 * USAGES;
            let track = whole_area.size.height - px(TALLY);
            let whole = px(height(text.lines_len()) + BEYOND as f32 * line_height).max(track);
            let caret = (state.cursor_position().line as usize, look::CARET_MARK);
            for (row, color) in std::iter::once(&caret).chain(&problems) {
                let y = whole_area.top() + px(TALLY) + track * (px(height(*row)) / whole);
                let mark = Bounds::new(point(whole_area.right() - px(14.), y), gpui_kit::size(px(13.), px(2.)));
                window.paint_quad(fill(mark, color.rgb()));
            }
            window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
                for (at, digit) in digits {
                    bookmarks::paint(window, at, digit, inter.clone(), cx);
                }
            });
            let beside = Bounds::from_corners(point(code, area.top()), area.bottom_right());
            window.with_content_mask(Some(ContentMask { bounds: beside }), |window| {
                for (at, label) in labels {
                    let icon = at + point(px(6.), px(7.5));
                    stamp(window, icon, 11., icons::USAGES.path(), look::ASIDE_ICON, cx);
                    let run = TextRun {
                        len: label.len(),
                        font: inter.clone(),
                        color: look::ASIDE.rgb().into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped = window.text_system().shape_line(label.into(), px(USAGES_TEXT), &[run], None);
                    let origin = at + point(px(13.), px(0.));
                    shaped.paint(origin, px(USAGES), TextAlign::Left, None, window, cx).ok();
                }
            });
        };
        canvas(|_, _, _| (), paint).absolute().top_0().left_0().size_full()
    }

    /// How many problems the file has, and buttons that go from one to the next.
    pub(super) fn render_tally(&self, document: &Document, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let problems = self.checked.get(&document.path)?;
        let count = |severity| problems.iter().filter(|problem| problem.severity == severity).count();
        let (errors, warnings, suggestions) =
            (count(Severity::Error), count(Severity::Warning), count(Severity::Suggestion));
        let of = |icon: icons::Glyph, count: usize| {
            (count > 0).then(|| h_flex().gap(px(3.)).child(icon.sized(14.)).child(count.to_string()))
        };
        let step = |id, icon, tooltip, forward| {
            frame::tool(id, icon, 20., tooltip, true)
                .on_click(cx.listener(move |this, _, window, cx| this.go_to_problem(forward, window, cx)))
        };
        Some(
            h_flex()
                .absolute()
                .top_0()
                .right_0()
                .h(px(TALLY - 3.))
                .pt(px(3.))
                .pl(px(8.))
                .pr(px(3.))
                .rounded_tl(px(6.))
                .bg(look::PANEL.rgb())
                .font_family(cx.theme().font_family.clone())
                .text_sm()
                .occlude()
                .when(problems.is_empty(), |tally| tally.pr(px(6.)).child(icons::NO_PROBLEMS))
                .when(!problems.is_empty(), |tally| {
                    tally
                        .gap(px(5.))
                        .children(of(icons::ERROR, errors))
                        .children(of(icons::WARNING, warnings))
                        .children(of(icons::SUGGESTION, suggestions))
                        .child(
                            h_flex()
                                .gap(px(1.))
                                .child(step("problem-before", icons::CHEVRON_UP, "Previous problem", false))
                                .child(step("problem-after", icons::CHEVRON_DOWN, "Next problem", true)),
                        )
                }),
        )
    }

    fn go_to_problem(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, here)) = self.here(cx) else { return };
        let mut places: Vec<_> = self.checked.get(&path).into_iter().flatten().map(|problem| {
            lsp_types::Position::new(problem.line.saturating_sub(1), problem.column.saturating_sub(1))
        }).collect();
        places.sort();
        let next = match forward {
            true => places.iter().find(|at| **at > here).or(places.first()),
            false => places.iter().rev().find(|at| **at < here).or(places.last()),
        };
        if let Some(at) = next.copied() {
            self.open_file(Path::new(&path), Some(at), window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::input::Rope;
    use std::ops::Range;

    use super::{changing, guides};

    #[test]
    fn variables_that_change_are_told_from_others() {
        let code = "int a = 0; a += 1; int b = 1; if (b == 1) f(b); c = 2; d => d; ++e; var g = b; f(ref h);";
        let at = |name: &str| code.match_indices(name).map(|(i, _)| i..i + 1).collect::<Vec<_>>();
        let word = |r: &Range<usize>| {
            let near = |i: usize| code.as_bytes().get(i).is_some_and(|c| c.is_ascii_alphanumeric());
            !(r.start > 0 && near(r.start - 1)) && !near(r.end)
        };
        let locals = ["a", "b", "c", "d", "e", "g", "h"].iter().flat_map(|name| at(name)).filter(word).collect();
        let names = changing(code, locals, |_| 0).into_iter().map(|at| &code[at]).collect::<Vec<_>>();
        assert_eq!(names, ["a", "a", "c", "e", "h"]);
    }

    #[test]
    fn guides_pass_what_is_inside_a_block() {
        let text = Rope::from("a\n{\n    b\n    {\n        c\n\n        d\n    }\n}\n");
        // The outermost runs along the gutter, which has a line already.
        assert_eq!(guides(&text, 0..9, 4), [(4, 4..7)]);
        assert_eq!(guides(&text, 5..6, 4), [(4, 5..6)]);
        assert_eq!(guides(&Rope::from("            x\n"), 0..1, 4), [(8, 0..1), (4, 0..1)]);
        assert_eq!(guides(&Rope::from("\t\tx\n"), 0..1, 3), [(3, 0..1)]);
    }
}
