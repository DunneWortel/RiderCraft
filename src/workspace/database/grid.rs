//! Rows in a grid: what a statement gave, or a table's data, which can be changed.

use std::cmp::Ordering;

use gpui_kit::component::{
    input::{Escape, Textarea, TextareaState},
    menu::ContextMenuExt as _,
    table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState},
};

use super::*;
use crate::database::{Cell as Value, Draft, Shown, Table};

#[derive(Clone, Copy, PartialEq)]
pub(in crate::workspace) enum Saved {
    Csv,
    Json,
}

impl Saved {
    fn label(self) -> &'static str {
        if self == Saved::Csv { "CSV" } else { "JSON" }
    }

    fn write(self, table: &Table) -> String {
        if self == Saved::Csv { database::csv(table) } else { database::json(table) }
    }
}

pub(in crate::workspace) struct Grid {
    pub id: u64,
    title: SharedString,
    /// The id of its source.
    pub source: String,
    /// The console it came from, if it is not a table's data.
    from: Option<PathBuf>,
    pub table: Entity<TableState<Rows>>,
    _events: Subscription,
}

impl Grid {
    pub fn is_of(&self, path: &Path) -> bool {
        self.from.as_deref() == Some(path)
    }

    pub fn title(&self, cx: &App) -> SharedString {
        let open = !self.table.read(cx).delegate().draft.is_empty();
        if open { format!("{} *", self.title).into() } else { self.title.clone() }
    }
}

/// A cell that is being changed.
struct Editing {
    row: usize,
    column: usize,
    input: Entity<InputState>,
    _events: Subscription,
}

/// What a grid shows. Columns count from the first that is shown, unless
/// something else is said.
pub(in crate::workspace) struct Rows {
    this: WeakEntity<Workspace>,
    grid: u64,
    columns: Vec<String>,
    /// How many columns in front only tell the rows apart.
    hidden: usize,
    /// All rows of an answer, or one page of a table.
    pub rows: Vec<Vec<Value>>,
    /// The order of an answer's rows.
    order: Vec<usize>,
    more: bool,
    page: usize,
    sorted: Option<(usize, bool)>,
    /// The table whose data this is.
    entry: Option<(Kind, Entry)>,
    pub draft: Draft,
    editing: Option<Editing>,
    widths: Vec<Pixels>,
    /// Whether the database works on it.
    pub busy: bool,
    pub failed: Option<SharedString>,
    note: SharedString,
}

impl Rows {
    fn new(this: WeakEntity<Workspace>, grid: u64) -> Self {
        Self {
            this,
            grid,
            columns: Vec::new(),
            hidden: 0,
            rows: Vec::new(),
            order: Vec::new(),
            more: false,
            page: 0,
            sorted: None,
            entry: None,
            draft: Draft::default(),
            editing: None,
            widths: Vec::new(),
            busy: false,
            failed: None,
            note: "".into(),
        }
    }

    fn fill(&mut self, table: Table) {
        if self.columns != table.columns {
            self.widths = widths(&table);
        }
        self.order = (0..table.rows.len()).collect();
        (self.columns, self.rows, self.more) = (table.columns, table.rows, table.more);
        self.editing = None;
    }

    /// Whether this is a page of a table and not a whole answer.
    fn paged(&self) -> bool {
        self.entry.is_some()
    }

    /// Where a row of the grid is in `rows`, or after them if it is new.
    fn at(&self, row: usize) -> usize {
        if self.paged() { row } else { self.order.get(self.page * PAGE + row).copied().unwrap_or(row) }
    }

    fn count(&self) -> usize {
        match self.paged() {
            true => self.rows.len() + self.draft.added(),
            false => self.rows.len().saturating_sub(self.page * PAGE).min(PAGE),
        }
    }

    fn has_next(&self) -> bool {
        if self.paged() { self.more } else { (self.page + 1) * PAGE < self.rows.len() }
    }

    /// Why nothing can be changed here, if that is so.
    fn fixed(&self) -> Option<&'static str> {
        match &self.entry {
            None => Some("Only a table's own data can be changed"),
            Some((_, entry)) if entry.view => Some("A view cannot be changed here"),
            Some((kind, entry)) if entry.identity(*kind).is_empty() => {
                Some("Without a primary key the rows cannot be told apart")
            }
            Some(_) => None,
        }
    }

    fn may_edit(&self, column: usize) -> bool {
        let fixed = |name: &String| {
            self.entry.as_ref().and_then(|(_, entry)| entry.column(name)).is_some_and(|column| column.fixed)
        };
        self.fixed().is_none() && !self.busy && self.columns.get(self.hidden + column).is_some_and(|name| !fixed(name))
    }

    fn text(&self, row: usize, column: usize) -> Option<String> {
        self.draft.text(self.at(row), self.hidden + column, &self.rows)
    }

    fn set(&mut self, row: usize, column: usize, value: Option<String>) {
        let (row, column) = (self.at(row), self.hidden + column);
        self.draft.set(row, column, value, &self.rows);
    }

    /// The rows as the grid has them, without what is hidden.
    fn whole(&self) -> Table {
        let row = |row: &usize| self.rows[*row][self.hidden..].to_vec();
        Table { columns: self.columns[self.hidden..].to_vec(), rows: self.order.iter().map(row).collect(), more: false }
    }

    fn sort(&mut self) {
        self.order = (0..self.rows.len()).collect();
        if let Some((column, down)) = self.sorted {
            let rows = &self.rows;
            self.order.sort_by(|a, b| {
                let order = compare(&rows[*a][column], &rows[*b][column]);
                if down { order.reverse() } else { order }
            });
        }
    }

    fn range(&self) -> String {
        let first = self.page * PAGE;
        match (self.count(), self.more) {
            (0, _) => "No rows".into(),
            (count, true) if self.paged() => format!("{}–{} of more", first + 1, first + count - self.draft.added()),
            (count, _) if self.paged() => format!("{}–{}", first + 1, first + count),
            (count, _) => format!("{}–{} of {}", first + 1, first + count, self.rows.len()),
        }
    }

    /// Lets a cell be typed into.
    fn edit(&mut self, row: usize, column: usize, window: &mut Window, cx: &mut Context<TableState<Self>>) {
        if row >= self.count() || !self.may_edit(column) || self.draft.is_deleted(self.at(row)) {
            return;
        }
        let text = self.text(row, column).unwrap_or_default();
        // One line cannot hold it.
        if text.contains(['\n', '\r']) {
            let (this, grid) = (self.this.clone(), self.grid);
            return window.defer(cx, move |window, cx| {
                this.update(cx, |this, cx| this.edit_long(grid, row, column, text, window, cx)).ok();
            });
        }
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let events = cx.subscribe_in(&input, window, |table, _, event, window, cx| match event {
            InputEvent::PressEnter { .. } => {
                table.delegate_mut().accept(cx);
                table.focus_handle(cx).focus(window, cx);
            }
            InputEvent::Blur => table.delegate_mut().accept(cx),
            _ => {}
        });
        self.editing = Some(Editing { row, column, input, _events: events });
        cx.notify();
    }

    fn accept(&mut self, cx: &mut Context<TableState<Self>>) {
        let Some(Editing { row, column, input, .. }) = self.editing.take() else { return };
        let new = input.read(cx).value().to_string();
        // `NULL` stays what it is while nothing is typed.
        if new != self.text(row, column).unwrap_or_default() {
            self.set(row, column, Some(new));
        }
        self.tell(cx);
        cx.notify();
    }

    /// The panel shows whether there is something to submit.
    fn tell(&self, cx: &mut Context<TableState<Self>>) {
        let this = self.this.clone();
        cx.defer(move |cx| drop(this.update(cx, |_, cx| cx.notify())));
    }
}

/// How wide columns are for what is in them.
fn widths(table: &Table) -> Vec<Pixels> {
    let width = |column: usize| {
        let cells = table.rows.iter().take(50).filter_map(|row| row.get(column)).map(|cell| cell.shown().chars().count());
        let longest = cells.chain([table.columns[column].chars().count() + 3]).max().unwrap_or(0);
        px((longest as f32 * 7.6 + 18.).clamp(60., 360.))
    };
    (0..table.columns.len()).map(width).collect()
}

/// Numbers by what they are worth, and no value first.
fn compare(a: &Value, b: &Value) -> Ordering {
    let rank = |cell: &Value| match cell {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Number(_) => 2,
        Value::Text(_) => 3,
        Value::Bytes(_) => 4,
    };
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => {
            let worth = |text: &str| text.parse::<f64>().unwrap_or(f64::NAN);
            match (a.parse::<i128>(), b.parse::<i128>()) {
                (Ok(a), Ok(b)) => a.cmp(&b),
                _ => worth(a).total_cmp(&worth(b)),
            }
        }
        (Value::Text(a), Value::Text(b)) => a.cmp(b),
        (Value::Bytes(a), Value::Bytes(b)) => a.cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        _ => rank(a).cmp(&rank(b)),
    }
}

impl TableDelegate for Rows {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len() - self.hidden
    }

    fn rows_count(&self, _: &App) -> usize {
        self.count()
    }

    fn column(&self, index: usize, _: &App) -> Column {
        let at = self.hidden + index;
        let column = Column::new(at.to_string(), self.columns[at].clone())
            .width(self.widths.get(at).copied().unwrap_or(px(120.)))
            .resizable(true);
        match self.sorted {
            Some((sorted, true)) if sorted == at => column.descending(),
            Some((sorted, false)) if sorted == at => column.ascending(),
            _ => column.sortable(),
        }
    }

    fn perform_sort(&mut self, index: usize, sort: ColumnSort, window: &mut Window, cx: &mut Context<TableState<Self>>) {
        let sorted = match sort {
            ColumnSort::Default => None,
            ColumnSort::Ascending => Some((self.hidden + index, false)),
            ColumnSort::Descending => Some((self.hidden + index, true)),
        };
        if !self.paged() {
            (self.sorted, self.page) = (sorted, 0);
            self.sort();
            return cx.notify();
        }
        let (this, grid) = (self.this.clone(), self.grid);
        window.defer(cx, move |window, cx| {
            this.update(cx, |this, cx| this.turn(grid, 0, Some(sorted), window, cx)).ok();
        });
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        if let Some(editing) = self.editing.as_ref().filter(|editing| (editing.row, editing.column) == (row, column)) {
            return div()
                .size_full()
                .on_action(cx.listener(|table, _: &Escape, window, cx| {
                    table.delegate_mut().editing = None;
                    table.focus_handle(cx).focus(window, cx);
                    cx.notify();
                }))
                .child(Input::new(&editing.input).xsmall().appearance(false))
                .into_any_element();
        }
        let quiet = cx.theme().muted_foreground;
        let at = self.at(row);
        let shown = self.draft.shown(at, self.hidden + column, &self.rows);
        let cell = div().size_full().debug_selector(|| format!("cell-{row}-{column}")).truncate();
        let one_line = |text: String| text.replace("\r\n", "↵").replace(['\n', '\r'], "↵");
        let cell = match &shown {
            Shown::Open => cell.text_color(quiet).child("default"),
            Shown::Edited(None) => cell.text_color(quiet).child("NULL"),
            Shown::Edited(Some(text)) => cell.child(one_line(text.clone())),
            Shown::Same => match &self.rows[at][self.hidden + column] {
                Value::Null => cell.text_color(quiet).child("NULL"),
                value => cell.child(one_line(value.shown())),
            },
        };
        cell.when(matches!(shown, Shown::Edited(_)), |cell| cell.bg(look::MARK_MODIFIED.rgb()))
            .when(self.draft.is_deleted(at), |cell| cell.line_through().text_color(look::DELETED.rgb()))
            .into_any_element()
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let text = if self.busy { "Reading…" } else { "No rows" };
        div().size_full().flex().items_center().justify_center().text_color(cx.theme().muted_foreground).child(text)
    }

    fn cell_text(&self, row: usize, column: usize, _: &App) -> String {
        self.text(row, column).unwrap_or_default()
    }
}

impl Workspace {
    fn add_grid(
        &mut self,
        title: String,
        source: &Source,
        from: Option<PathBuf>,
        fill: impl FnOnce(&mut Rows),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.databases.next += 1;
        let id = self.databases.next;
        let mut rows = Rows::new(cx.entity().downgrade(), id);
        fill(&mut rows);
        let table = cx.new(|cx| TableState::new(rows, window, cx).cell_selectable(true).row_header(true).col_movable(false));
        let events = cx.subscribe_in(&table, window, |_, table, event, window, cx| match event {
            TableEvent::DoubleClickedCell(row, column) => {
                let (row, column) = (*row, *column);
                table.update(cx, |table, cx| table.delegate_mut().edit(row, column, window, cx));
            }
            TableEvent::RightClickedCell(row, column) => {
                let (row, column) = (*row, *column);
                table.update(cx, |table, cx| table.set_selected_cell(row, column, cx));
            }
            TableEvent::ColumnWidthsChanged(widths) => {
                let widths = widths.clone();
                table.update(cx, |table, _| {
                    let rows = table.delegate_mut();
                    let hidden = rows.widths.iter().take(rows.hidden).copied().collect::<Vec<_>>();
                    rows.widths = hidden.into_iter().chain(widths).collect();
                });
            }
            _ => cx.notify(),
        });
        self.databases.grids.push(Grid { id, title: title.into(), source: source.id.clone(), from, table, _events: events });
        self.databases.shown = self.databases.grids.len();
        id
    }

    pub(super) fn add_result(
        &mut self,
        title: String,
        path: &Path,
        source: &Source,
        table: Table,
        note: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fill = |rows: &mut Rows| {
            rows.fill(table);
            rows.note = note.into();
        };
        self.add_grid(title, source, Some(path.to_path_buf()), fill, window, cx);
    }

    fn rows_of<T>(&self, grid: u64, cx: &mut App, change: impl FnOnce(&mut Rows) -> T) -> Option<T> {
        let grid = self.databases.grids.iter().find(|one| one.id == grid)?;
        Some(grid.table.update(cx, |table, cx| {
            let done = change(table.delegate_mut());
            table.refresh(cx);
            cx.notify();
            done
        }))
    }

    /// Shows the rows of a table.
    pub(in crate::workspace) fn open_data(&mut self, id: &str, schema: &str, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(source), Some(catalog)) = (self.databases.source(id).cloned(), self.databases.catalog(id)) else { return };
        let Some(entry) = catalog.entry(schema, name).cloned() else { return };
        let same = self.databases.grids.iter().position(|grid| {
            let shown = &grid.table.read(cx).delegate().entry;
            grid.source == id && shown.as_ref().is_some_and(|(_, one)| (&one.schema, &one.name) == (&entry.schema, &entry.name))
        });
        if let Some(at) = same {
            self.databases.shown = at + 1;
            return cx.notify();
        }
        let hidden = entry.identity(source.kind).iter().filter(|name| entry.column(name).is_none()).count();
        let (title, kind) = (entry.name.clone(), source.kind);
        let grid = self.add_grid(title, &source, None, |rows| {
            // As the page will have them; until then there are none.
            rows.columns = vec![String::new(); hidden];
            rows.hidden = hidden;
            rows.entry = Some((kind, entry));
        }, window, cx);
        self.load_page(grid, window, cx);
    }

    /// Reads the page of a table that a grid is at.
    fn load_page(&mut self, grid: u64, window: &mut Window, cx: &mut Context<Self>) {
        let asked = self.rows_of(grid, cx, |rows| {
            let (kind, entry) = rows.entry.as_ref()?;
            let sorted = rows.sorted.map(|(column, down)| (rows.columns[column].as_str(), down));
            let sql = database::page(*kind, entry, sorted, PAGE + 1, rows.page * PAGE);
            rows.busy = true;
            Some(sql)
        });
        let Some(Some(sql)) = asked else { return };
        self.ask_grid(grid, window, cx, move |session| session.run(&sql, PAGE), |rows, outcomes| {
            let table = outcomes.into_iter().find_map(|outcome| match outcome {
                Outcome::Rows(table) => Some(table),
                Outcome::Changed(_) => None,
            });
            rows.draft = Draft::default();
            rows.fill(table.unwrap_or_default());
        }, |_, _, _, _| {});
    }

    /// Lets the source of a grid do something for it. If that fails the grid says so.
    fn ask_grid<T: Send + 'static>(
        &mut self,
        grid: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&mut dyn Session) -> Result<T> + Send + 'static,
        fill: impl FnOnce(&mut Rows, T) + 'static,
        then: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let source = self.databases.grids.iter().find(|one| one.id == grid).and_then(|one| self.databases.source(&one.source));
        let Some(source) = source.cloned() else { return };
        self.rows_of(grid, cx, |rows| rows.busy = false);
        self.with_password(&source.clone(), window, cx, move |this, window, cx| {
            this.rows_of(grid, cx, |rows| rows.busy = true);
            let line = this.databases.line(&source.id, None);
            this.on_line(&source, line, window, cx, work, move |this, done, window, cx| {
                let well = done.is_ok();
                this.rows_of(grid, cx, |rows| {
                    rows.busy = false;
                    match done {
                        Ok(done) => {
                            rows.failed = None;
                            fill(rows, done);
                        }
                        Err(error) => rows.failed = Some(format!("{error:#}").into()),
                    }
                });
                then(this, well, window, cx);
            });
            cx.notify();
        });
    }

    /// Goes on when nothing that was typed into a grid would be lost, or may be.
    fn leave_draft(
        &mut self,
        grid: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.rows_of(grid, cx, |rows| rows.draft.is_empty()).unwrap_or(true) {
            return then(self, window, cx);
        }
        let question = "The changes to the rows were not submitted.";
        self.confirm(PromptLevel::Warning, "Discard the changes?", question, "Discard", window, cx, then);
    }

    /// Goes to another page of a grid, `sorted` in another way if that is said.
    fn turn(&mut self, grid: u64, page: usize, sorted: Option<Option<(usize, bool)>>, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_draft(grid, window, cx, move |this, window, cx| {
            let paged = this.rows_of(grid, cx, |rows| {
                rows.page = page;
                rows.sorted = sorted.unwrap_or(rows.sorted);
                rows.paged()
            });
            if paged == Some(true) {
                this.load_page(grid, window, cx);
            }
            cx.notify();
        });
    }

    pub(in crate::workspace) fn close_grid(&mut self, grid: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_draft(grid, window, cx, move |this, _, cx| {
            let Some(at) = this.databases.grids.iter().position(|one| one.id == grid) else { return };
            this.databases.grids.remove(at);
            if this.databases.shown > at {
                this.databases.shown -= 1;
            }
            cx.notify();
        });
    }

    fn edit_long(&mut self, grid: u64, row: usize, column: usize, old: String, window: &mut Window, cx: &mut Context<Self>) {
        // The field knows only one way to end a line.
        let ends = old.contains("\r\n");
        let text = old.replace("\r\n", "\n");
        let input = cx.new(|cx| TextareaState::new(window, cx).default_value(text.clone()));
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let (this, typed, text) = (this.clone(), input.clone(), text.clone());
            let accept = Button::new("accept").primary().label("Change").on_click(move |_, window, cx| {
                window.close_dialog(cx);
                let new = typed.read(cx).value().to_string();
                if new == text {
                    return;
                }
                let new = if ends { new.replace('\n', "\r\n") } else { new };
                this.update(cx, |this, cx| {
                    this.rows_of(grid, cx, |rows| rows.set(row, column, Some(new)));
                    cx.notify();
                })
                .ok();
            });
            dialog.title("Edit Value").w(px(620.)).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().h(px(260.)).child(Textarea::new(&input).h_full()))
                    .child(div().flex().justify_end().child(accept)),
            )
        });
    }

    /// Changes a grid at its chosen cell.
    fn at_cell(&mut self, grid: u64, cx: &mut Context<Self>, change: fn(&mut Rows, usize, usize)) {
        let Some(one) = self.databases.grids.iter().find(|one| one.id == grid) else { return };
        let Some((row, column)) = one.table.read(cx).selected_cell() else {
            return self.set_status("Choose a cell first", cx);
        };
        if let Some(Some(why)) = self.rows_of(grid, cx, |rows| rows.fixed()) {
            return self.set_status(why, cx);
        }
        self.rows_of(grid, cx, |rows| {
            if !rows.busy && row < rows.count() {
                change(rows, row, column)
            }
        });
        cx.notify();
    }

    fn add_row(&mut self, grid: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Some(why)) = self.rows_of(grid, cx, |rows| rows.fixed()) {
            return self.set_status(why, cx);
        }
        let row = self.rows_of(grid, cx, |rows| {
            rows.draft.add();
            rows.count() - 1
        });
        let one = self.databases.grids.iter().find(|one| one.id == grid);
        if let (Some(row), Some(one)) = (row, one) {
            one.table.update(cx, |table, cx| {
                table.scroll_to_row(row, cx);
                table.set_selected_cell(row, 0, cx);
                table.focus_handle(cx).focus(window, cx);
            });
        }
        cx.notify();
    }

    fn delete_row(&mut self, grid: u64, cx: &mut Context<Self>) {
        self.at_cell(grid, cx, |rows, row, _| {
            let at = rows.at(row);
            rows.draft.delete(at, &rows.rows);
        });
    }

    fn set_null(&mut self, grid: u64, cx: &mut Context<Self>) {
        self.at_cell(grid, cx, |rows, row, column| {
            if rows.may_edit(column) {
                rows.set(row, column, None);
            }
        });
    }

    /// The statements that would submit what was changed in a grid.
    fn statements(&self, grid: u64, cx: &mut App) -> Vec<String> {
        let found = self.rows_of(grid, cx, |rows| {
            let (kind, entry) = rows.entry.as_ref()?;
            let changes = rows.draft.changes(&rows.columns, &rows.rows, &entry.identity(*kind));
            Some(database::submitted(*kind, entry, &changes))
        });
        found.flatten().unwrap_or_default()
    }

    fn preview(&mut self, grid: u64, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.statements(grid, cx).iter().map(|one| format!("{one};\n")).collect::<String>();
        let editor = cx.new(|cx| EditorState::new(window, cx).language("text").default_value(text.clone()));
        let inks = crate::workspace::ink::colors(database::inks(&text, None));
        let inks = editor.update(cx, |editor, cx| editor.create_decorations_collection(inks, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            _ = &inks;
            let text = Editor::new(&editor).xsmall().h_full().readonly(true);
            dialog.title("What Submit Runs").w(px(760.)).child(div().h(px(320.)).child(text))
        });
    }

    pub(super) fn submit_grid(&mut self, grid: u64, window: &mut Window, cx: &mut Context<Self>) {
        let statements = self.statements(grid, cx);
        let busy = self.rows_of(grid, cx, |rows| rows.busy);
        let kind = self.rows_of(grid, cx, |rows| rows.entry.as_ref().map(|(kind, _)| *kind)).flatten();
        let Some(kind) = kind.filter(|_| !statements.is_empty() && busy == Some(false)) else { return };
        let (count, told) = (statements.len() as u64, statements.join(";\n"));
        let work = move |session: &mut dyn Session| database::submit(session, kind, &statements);
        self.ask_grid(grid, window, cx, work, |rows, ()| rows.draft = Draft::default(), move |this, well, window, cx| {
            if well {
                this.databases.tell(format!("Submitted:\n{told}"));
                this.set_status(format!("{} submitted", counted(count, "change")), cx);
                this.load_page(grid, window, cx);
            }
        });
    }

    fn revert_rows(&mut self, grid: u64, cx: &mut Context<Self>) {
        self.rows_of(grid, cx, |rows| {
            (rows.draft, rows.editing, rows.failed) = (Draft::default(), None, None);
        });
        cx.notify();
    }

    /// Writes all rows of a grid to a file.
    pub(in crate::workspace) fn export(&mut self, grid: u64, how: Saved, window: &mut Window, cx: &mut Context<Self>) {
        let Some(one) = self.databases.grids.iter().find(|one| one.id == grid) else { return };
        let name = format!("{}.{}", one.title, how.label().to_lowercase());
        let folder = self.scan.as_ref().map(|scan| scan.solution.dir().to_path_buf());
        let folder = folder.or_else(dirs::document_dir).unwrap_or_default();
        let asked = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = asked.await else { return };
            this.update_in(cx, |this, window, cx| this.export_to(grid, how, path, window, cx)).ok();
        })
        .detach();
    }

    fn export_to(&mut self, grid: u64, how: Saved, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let asked = self.rows_of(grid, cx, |rows| match &rows.entry {
            // The grid has only one page of it.
            Some((kind, entry)) => {
                let sorted = rows.sorted.map(|(column, down)| (rows.columns[column].as_str(), down));
                Err(database::whole(*kind, entry, sorted))
            }
            None => Ok(rows.whole()),
        });
        let told = format!("{} was written", path.display());
        match asked {
            None => {}
            Some(Ok(table)) => match std::fs::write(&path, how.write(&table)) {
                Ok(()) => self.set_status(told, cx),
                Err(error) => self.failed("The rows were not written", &error.into(), cx),
            },
            Some(Err(sql)) => {
                let work = move |session: &mut dyn Session| {
                    let table = session.run(&sql, usize::MAX)?.into_iter().find_map(|outcome| match outcome {
                        Outcome::Rows(table) => Some(table),
                        Outcome::Changed(_) => None,
                    });
                    Ok(std::fs::write(&path, how.write(&table.unwrap_or_default()))?)
                };
                self.ask_grid(grid, window, cx, work, |_, ()| {}, move |this, well, _, cx| {
                    this.set_status(if well { told } else { "The rows were not written".into() }, cx)
                });
            }
        }
    }

    pub(super) fn render_grid(&self, grid: &Grid, cx: &mut Context<Self>) -> AnyElement {
        let id = grid.id;
        let rows = grid.table.read(cx).delegate();
        let (busy, open, page) = (rows.busy, !rows.draft.is_empty(), rows.page);
        let fixed = rows.fixed();
        let quiet = cx.theme().muted_foreground;
        type Do = fn(&mut Workspace, u64, &mut Window, &mut Context<Workspace>);
        let act = |name: &'static str, icon, tooltip: &'static str, ready: bool, act: Do| {
            frame::tool(name, icon, 24., tooltip, ready && !busy)
                .debug_selector(move || name.into())
                .on_click(cx.listener(move |this, _, window, cx| act(this, id, window, cx)))
        };
        let before = page > 0 && !busy;
        let turned = |name: &'static str, icon, tooltip: &'static str, ready: bool, to: usize| {
            frame::tool(name, icon, 24., tooltip, ready)
                .debug_selector(move || name.into())
                .on_click(cx.listener(move |this, _, window, cx| this.turn(id, to, None, window, cx)))
        };
        let this = cx.entity();
        let export = Button::new("grid-export").ghost().small().label("Export").disabled(busy).dropdown_caret(true);
        let export = export.dropdown_menu(move |menu: PopupMenu, _, _| {
            [Saved::Csv, Saved::Json].into_iter().fold(menu, |menu, how| {
                let this = this.clone();
                menu.item(PopupMenuItem::new(format!("{}…", how.label())).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| this.export(id, how, window, cx))
                }))
            })
        });
        let bar = div()
            .flex_none()
            .h(px(32.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(4.))
            .whitespace_nowrap()
            .child(turned("grid-before", icons::LEFT, "Previous Page", before, page.saturating_sub(1)))
            .child(turned("grid-next", icons::CHEVRON_RIGHT, "Next Page", rows.has_next() && !busy, page + 1))
            .child(div().px(px(4.)).text_color(quiet).child(rows.range()))
            .when(rows.paged(), |bar| {
                bar.child(act("grid-refresh", icons::REFRESH, "Refresh", true, |this, id, window, cx| {
                    let page = this.rows_of(id, cx, |rows| rows.page).unwrap_or(0);
                    this.turn(id, page, None, window, cx)
                }))
            })
            .when(fixed.is_none(), |bar| {
                bar.child(act("grid-add", icons::ADD, "Add Row", true, Self::add_row))
                    .child(act("grid-delete", icons::DELETE, "Delete Row", true, |this, id, _, cx| this.delete_row(id, cx)))
                    .child(act("grid-revert", icons::REVERT, "Revert Changes", open, |this, id, _, cx| this.revert_rows(id, cx)))
                    .child(act("grid-preview", icons::TEXT, "Show What Submit Runs", open, Self::preview))
                    .child(act("grid-submit", icons::COMMIT, "Submit Changes", open, Self::submit_grid))
            })
            .when(busy, |bar| {
                let source = grid.source.clone();
                bar.child(button("grid-stop", icons::STOP, "Stop").on_click(cx.listener(move |this, _, _, cx| {
                    let line = this.databases.line(&source, None);
                    line.stop(cx);
                })))
            })
            .child(div().flex_1().min_w_0().truncate().text_color(quiet).child(match fixed.filter(|_| rows.paged()) {
                Some(why) => why.into(),
                None => rows.note.clone(),
            }))
            .child(export);
        let failed = rows.failed.clone().map(|failed| {
            div().flex_none().max_h(px(90.)).overflow_hidden().px(px(10.)).py(px(4.)).text_color(look::ERROR.rgb()).child(failed)
        });
        let (table, this) = (grid.table.clone(), cx.entity().downgrade());
        let keys = grid.table.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .children(failed)
            .child(
                div()
                    .id("grid")
                    .flex_1()
                    .min_h_0()
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        let Some((row, column)) = keys.read(cx).selected_cell() else { return };
                        if keys.read(cx).delegate().editing.is_some() {
                            return;
                        }
                        let stroke = &event.keystroke;
                        match (stroke.key.as_str(), stroke.modifiers.secondary(cx)) {
                            ("enter" | "f2", false) => {
                                keys.update(cx, |table, cx| table.delegate_mut().edit(row, column, window, cx))
                            }
                            ("delete", false) => this.delete_row(id, cx),
                            ("c", true) => {
                                let text = keys.read(cx).delegate().text(row, column).unwrap_or_default();
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                            _ => return,
                        }
                        cx.stop_propagation();
                    }))
                    .child(DataTable::new(&grid.table).bordered(false).xsmall())
                    .context_menu(move |menu, _, cx| {
                        // The header has none.
                        let Some((row, column)) = table.read(cx).right_clicked_cell() else { return menu };
                        let rows = table.read(cx).delegate();
                        let (may, text) = (rows.may_edit(column), rows.text(row, column));
                        let deleted = rows.draft.is_deleted(rows.at(row));
                        let act = |label: &'static str, act: Do| {
                            let this = this.clone();
                            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                this.update(cx, |this, cx| act(this, id, window, cx)).ok();
                            })
                        };
                        let edit = table.clone();
                        menu.item(PopupMenuItem::new("Edit").disabled(!may).on_click(move |_, window, cx| {
                            edit.update(cx, |table, cx| table.delegate_mut().edit(row, column, window, cx))
                        }))
                        .item(act("Set to NULL", |this, id, _, cx| this.set_null(id, cx)).disabled(!may))
                        .item(PopupMenuItem::new("Copy").on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone().unwrap_or_default()))
                        }))
                        .separator()
                        .item(act("Add Row", Self::add_row).disabled(fixed.is_some()))
                        .item(
                            act(if deleted { "Keep Row" } else { "Delete Row" }, |this, id, _, cx| this.delete_row(id, cx))
                                .disabled(fixed.is_some()),
                        )
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Ordering, Value, compare};

    #[test]
    fn answers_sort_by_what_their_values_are_worth() {
        let number = |text: &str| Value::Number(text.into());
        assert_eq!(compare(&number("9"), &number("10")), Ordering::Less);
        assert_eq!(compare(&number("1.5"), &number("1.25")), Ordering::Greater);
        assert_eq!(compare(&Value::Null, &number("-1")), Ordering::Less);
        assert_eq!(compare(&Value::Text("b".into()), &Value::Text("a".into())), Ordering::Greater);
    }
}
