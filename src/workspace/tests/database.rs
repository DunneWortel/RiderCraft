//! The Database panel, against real SQLite files.

use gpui_kit::{MouseButton, MouseDownEvent, MouseUpEvent};

use super::*;
use crate::{
    database::{Kind, Source},
    workspace::{database::{NewConsole, Saved, ShowDatabase}, http::ExecuteHere},
};

const MADE: &str = "
    create table author (id integer primary key, name text not null, born integer);
    create table book (
        id integer primary key, title text, author integer references author (id)
    );
    create index book_title on book (title);
    create view old_author as select * from author where born < 1900;
    insert into author values (1, 'Ada', 1815), (2, 'Grace', 1906), (3, 'Alan', null);
    create table many (id integer primary key, n integer);
    with recursive c(n) as (select 1 union all select n + 1 from c where n < 700) insert into many select n, 700 - n from c;
";

struct Data {
    sample: Sample,
    file: PathBuf,
}

impl Data {
    fn new() -> Self {
        let sample = Sample::new();
        let file = sample.path("library.db");
        rusqlite::Connection::open(&file).unwrap().execute_batch(MADE).unwrap();
        Self { sample, file }
    }

    fn open<'a>(&self, cx: &'a mut TestAppContext) -> (Entity<Workspace>, &'a mut VisualTestContext) {
        let (this, cx) = self.sample.open(cx);
        let source = Source { id: "one".into(), name: "Library".into(), file: self.file.clone(), ..Source::new(Kind::Sqlite) };
        let folder = self.sample.path("consoles");
        this.update(cx, |this, _| {
            this.databases.sources.push(source);
            this.databases.folder = Some(folder);
        });
        cx.dispatch_action(ShowDatabase);
        this.update_in(cx, |this, window, cx| this.read_source("one", window, cx));
        cx.run_until_parked();
        (this, cx)
    }

    fn ask<T: rusqlite::types::FromSql>(&self, sql: &str) -> T {
        rusqlite::Connection::open(&self.file).unwrap().query_row(sql, [], |row| row.get(0)).unwrap()
    }
}

/// The cells of the last grid, as text.
fn cells(this: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<Vec<String>> {
    this.read_with(cx, |this, cx| {
        let grid = this.databases.grids.last().unwrap();
        let rows = grid.table.read(cx).delegate();
        rows.rows.iter().map(|row| row.iter().map(|cell| cell.shown()).collect()).collect()
    })
}

fn failed(this: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<SharedString> {
    this.read_with(cx, |this, cx| this.databases.grids.last().unwrap().table.read(cx).delegate().failed.clone())
}

fn told(this: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    this.read_with(cx, |this, _| this.databases.told.join("\n"))
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not there"));
    cx.simulate_click(bounds.center(), Default::default());
    cx.run_until_parked();
}

fn double_click(selector: &'static str, cx: &mut VisualTestContext) {
    let position = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not there")).center();
    for click_count in 1..=2 {
        let button = MouseButton::Left;
        cx.simulate_event(MouseDownEvent { position, button, click_count, modifiers: Default::default(), first_mouse: false });
        cx.simulate_event(MouseUpEvent { position, button, click_count, modifiers: Default::default() });
    }
    cx.run_until_parked();
}

fn open_data(this: &Entity<Workspace>, name: &str, cx: &mut VisualTestContext) {
    this.update_in(cx, |this, window, cx| this.open_data("one", "main", name, window, cx));
    cx.run_until_parked();
}

/// Types SQL into a new console and runs what the cursor is in.
fn run(this: &Entity<Workspace>, sql: &str, cx: &mut VisualTestContext) {
    this.update_in(cx, |this, window, cx| {
        let document = &this.documents[this.active];
        document.editor.update(cx, |editor, cx| {
            editor.select_all(window, cx);
            editor.replace(sql.to_string(), window, cx);
            editor.set_cursor_position(gpui_kit::component::input::Position::default(), window, cx);
            editor.focus(window, cx);
        });
    });
    cx.run_until_parked();
    cx.dispatch_action(ExecuteHere);
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_double_click_in_the_tree_opens_the_rows_of_a_table(cx: &mut TestAppContext) {
    let data = Data::new();
    let (this, cx) = data.open(cx);
    // The source, its schema, and then the tables by their names.
    double_click("database-row-2", cx);
    assert_eq!(cells(&this, cx)[0], ["1", "Ada", "1815"]);
    assert_eq!(cells(&this, cx)[2], ["3", "Alan", "NULL"]);
    let before = cx.debug_bounds("database-row-7").is_some();
    click("database-fold-2", cx);
    assert!(!before && cx.debug_bounds("database-row-7").is_some(), "the parts of the table are not there");
}

#[gpui_kit::test]
fn changed_rows_reach_the_database_when_they_are_submitted(cx: &mut TestAppContext) {
    let data = Data::new();
    let (this, cx) = data.open(cx);
    open_data(&this, "author", cx);
    double_click("cell-0-1", cx);
    cx.simulate_input("Ada L.");
    cx.simulate_keystrokes("enter");
    click("cell-1-0", cx);
    click("grid-delete", cx);
    click("grid-add", cx);
    double_click("cell-3-1", cx);
    cx.simulate_input("Edsger");
    cx.simulate_keystrokes("enter");
    assert_eq!(data.ask::<String>("select name from author where id = 1"), "Ada", "it was written too early");
    click("grid-submit", cx);
    assert_eq!(failed(&this, cx), None);
    assert_eq!(data.ask::<String>("select group_concat(name) from author"), "Ada L.,Alan,Edsger");
    assert_eq!(cells(&this, cx)[0], ["1", "Ada L.", "1815"]);
    assert!(told(&this, cx).contains("delete from"));
}

#[gpui_kit::test]
fn what_cannot_be_submitted_stays_in_the_grid(cx: &mut TestAppContext) {
    let data = Data::new();
    let (this, cx) = data.open(cx);
    open_data(&this, "author", cx);
    double_click("cell-0-1", cx);
    cx.simulate_input("Ada L.");
    cx.simulate_keystrokes("enter");
    let id = this.read_with(cx, |this, _| this.databases.grids[0].id);
    // A name is needed, so that the whole lot is refused.
    click("grid-add", cx);
    click("grid-submit", cx);
    assert!(failed(&this, cx).is_some_and(|text| text.contains("NOT NULL")));
    assert_eq!(data.ask::<String>("select name from author where id = 1"), "Ada");
    this.update_in(cx, |this, window, cx| this.close_grid(id, window, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(this.read_with(cx, |this, _| this.databases.grids.len()), 1);
    click("grid-revert", cx);
    this.update_in(cx, |this, window, cx| this.close_grid(id, window, cx));
    assert_eq!(this.read_with(cx, |this, _| this.databases.grids.len()), 0);
}

#[gpui_kit::test]
fn escape_leaves_a_cell_as_it_was(cx: &mut TestAppContext) {
    let data = Data::new();
    let (this, cx) = data.open(cx);
    open_data(&this, "author", cx);
    double_click("cell-0-1", cx);
    cx.simulate_input("Nobody");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    // `NULL` does not become an empty text either.
    double_click("cell-2-2", cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let empty = this.read_with(cx, |this, cx| this.databases.grids[0].table.read(cx).delegate().draft.is_empty());
    assert!(empty);
}

#[gpui_kit::test]
fn a_view_shows_its_rows_but_cannot_be_changed(cx: &mut TestAppContext) {
    let data = Data::new();
    let (this, cx) = data.open(cx);
    open_data(&this, "old_author", cx);
    assert_eq!(cells(&this, cx).len(), 1);
    assert!(cx.debug_bounds("grid-add").is_none());
}

#[gpui_kit::test]
fn a_table_is_read_in_pages_and_written_whole(cx: &mut TestAppContext) {
    let data = Data::new();
    let (this, cx) = data.open(cx);
    open_data(&this, "many", cx);
    assert_eq!(cells(&this, cx).len(), 500);
    click("grid-next", cx);
    assert_eq!(cells(&this, cx).len(), 200);
    assert_eq!(cells(&this, cx)[0][0], "501");
    let (csv, json) = (data.sample.path("many.csv"), data.sample.path("many.json"));
    for (how, path) in [(Saved::Csv, csv.clone()), (Saved::Json, json.clone())] {
        this.update_in(cx, |this, window, cx| this.export(this.databases.grids[0].id, how, window, cx));
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(path));
        cx.run_until_parked();
    }
    let csv = std::fs::read_to_string(csv).unwrap();
    assert_eq!((csv.lines().count(), csv.lines().next()), (701, Some("id,n")));
    let json: Value = serde_json::from_str(&std::fs::read_to_string(json).unwrap()).unwrap();
    assert_eq!(json[699]["n"], 0);
}

#[gpui_kit::test]
fn a_console_runs_the_statement_at_the_cursor(cx: &mut TestAppContext) {
    let data = Data::new();
    let (this, cx) = data.open(cx);
    cx.dispatch_action(NewConsole);
    cx.run_until_parked();
    let path = this.read_with(cx, |this, _| this.documents[this.active].path.clone());
    assert_eq!(path, data.sample.path("consoles/Library.sql"));
    run(&this, "select name from author order by id;\ndelete from author;", cx);
    assert_eq!(cells(&this, cx), [["Ada"], ["Grace"], ["Alan"]]);
    assert_eq!(data.ask::<i64>("select count(*) from author"), 3);
    assert!(std::fs::read_to_string(&path).unwrap().starts_with("select name"), "the console was not saved");
    // The next answer takes the place of this one.
    run(&this, "select 1 as one", cx);
    assert_eq!(this.read_with(cx, |this, _| this.databases.grids.len()), 1);
    run(&this, "selec 1", cx);
    assert!(told(&this, cx).contains("syntax error"), "{}", told(&this, cx));
}

#[gpui_kit::test]
fn a_console_runs_all_that_is_selected_and_the_tree_follows(cx: &mut TestAppContext) {
    let data = Data::new();
    let (this, cx) = data.open(cx);
    cx.dispatch_action(NewConsole);
    cx.run_until_parked();
    let sql = "create table shelf (id integer primary key); insert into shelf values (1), (2); select * from shelf;";
    this.update_in(cx, |this, window, cx| {
        this.documents[this.active].editor.update(cx, |editor, cx| {
            editor.set_value(sql, window, cx);
            editor.select_all(window, cx);
            editor.focus(window, cx);
        });
    });
    cx.dispatch_action(ExecuteHere);
    cx.run_until_parked();
    assert_eq!(cells(&this, cx).len(), 2);
    assert!(told(&this, cx).contains("2 rows changed"), "{}", told(&this, cx));
    let catalog = this.read_with(cx, |this, _| this.databases.catalog("one").unwrap());
    assert!(catalog.entry("main", "shelf").is_some());
}

#[gpui_kit::test]
fn a_console_completes_the_names_of_its_source(cx: &mut TestAppContext) {
    let data = Data::new();
    let (this, cx) = data.open(cx);
    cx.dispatch_action(NewConsole);
    cx.run_until_parked();
    let text = "select a. from author a";
    let answer = this.update_in(cx, |this, window, cx| {
        let editor = this.documents[this.active].editor.clone();
        let names = editor.read(cx).lsp().completion_provider.clone().unwrap();
        let asked = lsp_types::CompletionContext {
            trigger_kind: lsp_types::CompletionTriggerKind::INVOKED,
            trigger_character: None,
        };
        names.completions(&ropey::Rope::from(text), 9, asked, window, cx)
    });
    let Ok(lsp_types::CompletionResponse::Array(items)) = cx.foreground_executor().block_on(answer) else { panic!() };
    let names: Vec<_> = items.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(names, ["id", "name", "born"]);
}

#[gpui_kit::test]
fn a_source_is_added_through_its_dialog(cx: &mut TestAppContext) {
    let data = Data::new();
    let (this, cx) = data.sample.open(cx);
    let source = Source { file: data.file.clone(), ..Source::new(Kind::Sqlite) };
    this.update_in(cx, |this, window, cx| this.edit_source(source, window, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let (id, title) = this.read_with(cx, |this, _| {
        let source = &this.databases.sources[0];
        (source.id.clone(), source.title())
    });
    assert_eq!(title, "library.db");
    assert!(this.read_with(cx, |this, _| this.databases.catalog(&id).is_some()));
    this.update_in(cx, |this, window, cx| this.remove_source(&id, window, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Remove");
    cx.run_until_parked();
    assert!(this.read_with(cx, |this, _| this.databases.sources.is_empty()));
    assert!(data.file.exists());
}

#[gpui_kit::test]
fn a_password_is_asked_for_and_a_wrong_one_is_forgotten(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    // Nothing listens there once the listener is gone.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let source = Source {
        id: "asks".into(),
        host: "127.0.0.1".into(),
        port,
        user: "someone".into(),
        ..Source::new(Kind::Postgres)
    };
    this.update(cx, |this, _| this.databases.sources.push(source));
    this.update_in(cx, |this, window, cx| this.read_source("asks", window, cx));
    cx.run_until_parked();
    assert_eq!(told(&this, cx), "");
    cx.simulate_input("secret");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(told(&this, cx).contains("Could not connect"), "{}", told(&this, cx));
    assert_eq!(crate::database::password("asks"), None);
}
