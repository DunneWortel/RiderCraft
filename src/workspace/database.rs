//! The Database panel: data sources, what is in them, and the SQL files that run against them.

mod grid;
mod source;
mod tree;

use std::{
    ops::ControlFlow,
    sync::Mutex,
    time::Instant,
};

use gpui_kit::component::{
    input::{CompletionProvider, Input, InputState},
    menu::PopupMenu,
};
use jiff::ZonedDateTime;
use lsp_types::{CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit, TextEdit};
use serde::{Deserialize, Serialize};

use super::*;
use crate::database::{self, Catalog, Entry, Kind, Offered, Outcome, Session, Source, Stopper};
use grid::Grid;
#[cfg(test)]
pub(super) use grid::Saved;

actions!([ShowDatabase, NewConsole]);

/// How many rows a page has.
pub(super) const PAGE: usize = 500;
/// How many rows of a statement's answer are read.
const MOST: usize = 10_000;
/// How many lines are kept about what was done.
const TOLD: usize = 2_000;

/// What is kept between runs. The passwords are not in it.
#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Kept {
    sources: Vec<Source>,
    /// Which source an SQL file runs against, by its id.
    uses: BTreeMap<PathBuf, String>,
}

/// What completion needs to know while the workspace is busy.
#[derive(Default)]
struct Known {
    uses: BTreeMap<PathBuf, String>,
    read: HashMap<String, (Kind, Arc<Catalog>)>,
}

/// How reading what is in a source goes, unless it went well.
enum State {
    Reading,
    Failed(SharedString),
}

/// One connection, which opens when it is needed.
#[derive(Clone, Default)]
struct Line {
    session: Arc<Mutex<Option<Box<dyn Session>>>>,
    stop: Arc<Mutex<Option<Stopper>>>,
}

impl Line {
    /// Uses the connection, which takes its time.
    fn work<T>(&self, source: &Source, work: impl FnOnce(&mut dyn Session) -> Result<T>) -> Result<T> {
        let mut session = self.session.lock().unwrap_or_else(|broken| broken.into_inner());
        if session.as_ref().is_none_or(|session| session.closed()) {
            *session = None;
            let password = database::password(&source.id).filter(|_| source.needs_password());
            match database::connect(source, password.as_deref()) {
                Ok(new) => {
                    if let Some(password) = password.filter(|_| source.remember) {
                        database::keep(&source.id, &password, true)?;
                    }
                    *session = Some(new);
                }
                Err(error) => {
                    // It may be the wrong one, so it is asked for again.
                    database::forget_typed(&source.id);
                    return Err(error.context(format!("Could not connect to {}", source.title())));
                }
            }
        }
        let open = session.as_mut().expect("it was just opened");
        *self.stop.lock().unwrap() = Some(open.stopper());
        let done = work(open.as_mut());
        *self.stop.lock().unwrap() = None;
        if open.closed() {
            *session = None;
        }
        done
    }

    fn stop(&self, cx: &App) {
        if let Some(stop) = self.stop.lock().unwrap().clone() {
            cx.background_spawn(async move { stop() }).detach();
        }
    }
}

pub(super) struct Databases {
    pub sources: Vec<Source>,
    known: Rc<RefCell<Known>>,
    states: HashMap<String, State>,
    /// The rows of the tree that are unfolded.
    open: HashSet<String>,
    /// The chosen row.
    chosen: String,
    /// By the source, and the console that has a connection of its own.
    lines: HashMap<(String, Option<PathBuf>), Line>,
    pub grids: Vec<Grid>,
    /// The tab: what was done, and then the grids.
    shown: usize,
    next: u64,
    pub told: Rc<Vec<SharedString>>,
    running: Option<(SharedString, Line)>,
    /// Where consoles are.
    pub folder: Option<PathBuf>,
    scroll: UniformListScrollHandle,
}

impl Databases {
    pub fn new() -> Self {
        let kept: Kept = crate::settings::read("databases.json").unwrap_or_default();
        let folder = dirs::data_local_dir().filter(|_| !cfg!(test));
        Self {
            sources: kept.sources,
            known: Rc::new(RefCell::new(Known { uses: kept.uses, ..Default::default() })),
            states: HashMap::new(),
            open: HashSet::new(),
            chosen: String::new(),
            lines: HashMap::new(),
            grids: Vec::new(),
            shown: 0,
            next: 0,
            told: Rc::default(),
            running: None,
            folder: folder.map(|folder| folder.join("RiderCraft").join("consoles")),
            scroll: UniformListScrollHandle::new(),
        }
    }

    fn save(&self) {
        let kept = Kept { sources: self.sources.clone(), uses: self.known.borrow().uses.clone() };
        crate::settings::write("databases.json", &kept);
    }

    pub fn source(&self, id: &str) -> Option<&Source> {
        self.sources.iter().find(|source| source.id == id)
    }

    /// The source an SQL file runs against.
    pub fn used(&self, path: &Path) -> Option<&Source> {
        self.source(self.known.borrow().uses.get(path)?)
    }

    pub fn catalog(&self, id: &str) -> Option<Arc<Catalog>> {
        self.known.borrow().read.get(id).map(|(_, catalog)| catalog.clone())
    }

    fn line(&mut self, id: &str, console: Option<&Path>) -> Line {
        self.lines.entry((id.into(), console.map(Path::to_path_buf))).or_default().clone()
    }

    /// Closes the connections to a source, and forgets what was in it.
    fn leave(&mut self, id: &str) {
        self.lines.retain(|(source, _), _| source != id);
        self.known.borrow_mut().read.remove(id);
        self.states.remove(id);
    }

    fn tell(&mut self, line: String) {
        let told = Rc::make_mut(&mut self.told);
        let now = ZonedDateTime::now().strftime("%H:%M:%S").to_string();
        for (at, line) in line.lines().enumerate() {
            let start = if at == 0 { format!("[{now}] ") } else { " ".repeat(now.len() + 3) };
            told.push(format!("{start}{line}").into());
        }
        let over = told.len().saturating_sub(TOLD);
        told.drain(..over);
    }
}

/// A statement as one short line.
fn brief(sql: &str) -> String {
    let line = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(120) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

fn counted(count: u64, what: &str) -> String {
    if count == 1 { format!("1 {what}") } else { format!("{count} {what}s") }
}

/// What a statement of a console did.
struct Ran {
    sql: String,
    time: Duration,
    done: Result<Vec<Outcome>>,
}

/// Runs statements up to the first that fails.
fn run_all(session: &mut dyn Session, statements: Vec<String>) -> Vec<Ran> {
    let mut all = Vec::new();
    _ = statements.into_iter().try_for_each(|sql| {
        let start = Instant::now();
        let done = session.run(&sql, MOST);
        let failed = done.is_err();
        all.push(Ran { sql, time: start.elapsed(), done });
        if failed { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    });
    all
}

impl Workspace {
    pub(super) fn show_database(&mut self, _: &ShowDatabase, _: &mut Window, cx: &mut Context<Self>) {
        self.show_panel(Panel::Database, cx);
    }

    /// Goes on with the password of a source, which may have to be asked for.
    fn with_password(
        &mut self,
        source: &Source,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if !source.needs_password() || database::password(&source.id).is_some() {
            return then(self, window, cx);
        }
        let input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let (this, id, then) = (cx.entity().downgrade(), source.id.clone(), Rc::new(Cell::new(Some(then))));
        let title = format!("Password of {} for {}", source.user, source.title());
        let opening = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if opening.replace(false) {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
            let (this, id, then, typed) = (this.clone(), id.clone(), then.clone(), input.clone());
            let accept = move |window: &mut Window, cx: &mut App| {
                let password = typed.read(cx).value().to_string();
                // It is kept for good once it has worked.
                _ = database::keep(&id, &password, false);
                if let Some(then) = then.take() {
                    this.update(cx, |this, cx| then(this, window, cx)).ok();
                }
            };
            let connect = Button::new("connect").primary().label("Connect").on_click({
                let accept = accept.clone();
                move |_, window, cx| {
                    window.close_dialog(cx);
                    accept(window, cx);
                }
            });
            dialog
                .title(title.clone())
                .w(px(420.))
                .on_ok(move |_, window, cx| {
                    accept(window, cx);
                    true
                })
                .child(div().flex().gap_2().child(div().flex_1().child(Input::new(&input))).child(connect))
        });
    }

    /// Does something with a connection, in the background.
    fn on_line<T: Send + 'static>(
        &mut self,
        source: &Source,
        line: Line,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&mut dyn Session) -> Result<T> + Send + 'static,
        then: impl FnOnce(&mut Self, Result<T>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let source = source.clone();
        let done = cx.background_spawn(async move { line.work(&source, work) });
        cx.spawn_in(window, async move |this, cx| {
            let done = done.await;
            this.update_in(cx, |this, window, cx| {
                then(this, done, window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Reads what is in a source.
    pub(super) fn read_source(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.databases.source(id).cloned() else { return };
        self.with_password(&source.clone(), window, cx, move |this, window, cx| {
            if matches!(this.databases.states.get(&source.id), Some(State::Reading)) {
                return;
            }
            this.databases.states.insert(source.id.clone(), State::Reading);
            let (line, kind, id) = (this.databases.line(&source.id, None), source.kind, source.id.clone());
            let read = move |session: &mut dyn Session| database::read_catalog(session, kind);
            this.on_line(&source, line, window, cx, read, move |this, read, _, _| {
                this.databases.states.remove(&id);
                match read {
                    // It may have been removed meanwhile.
                    Ok(_) if this.databases.source(&id).is_none() => {}
                    Ok(catalog) => {
                        let first = this.databases.catalog(&id).is_none();
                        this.databases.open.insert(id.clone());
                        if first {
                            this.databases.open.insert(tree::key(&[&id, &catalog.home]));
                        }
                        this.databases.known.borrow_mut().read.insert(id, (kind, Arc::new(catalog)));
                    }
                    Err(error) => {
                        let text = format!("{error:#}");
                        this.databases.tell(text.clone());
                        this.databases.states.insert(id, State::Failed(text.into()));
                    }
                }
            });
            cx.notify();
        });
    }

    // Consoles

    pub(super) fn new_console(&mut self, _: &NewConsole, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.databases.chosen.split(tree::BETWEEN).next().unwrap_or_default().to_string();
        let sources = &self.databases.sources;
        match sources.iter().find(|source| source.id == chosen).or(sources.first()).map(|source| source.id.clone()) {
            Some(id) => self.open_console(&id, true, window, cx),
            None => {
                self.show_panel(Panel::Database, cx);
                self.set_status("Add a data source first", cx);
            }
        }
    }

    /// Opens the SQL file that goes with a source, or a `fresh` one.
    fn open_console(&mut self, id: &str, fresh: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(source), Some(folder)) = (self.databases.source(id).cloned(), self.databases.folder.clone()) else {
            return;
        };
        let known = self.databases.known.borrow().uses.iter().find_map(|(path, used)| {
            (used == id && path.starts_with(&folder) && path.is_file()).then(|| path.clone())
        });
        let path = match known.filter(|_| !fresh) {
            Some(path) => path,
            None => {
                let name = source.title().replace(|c: char| c.is_control() || "<>:\"/\\|?*".contains(c), "-");
                let names = (1..).map(|count| if count == 1 { format!("{name}.sql") } else { format!("{name} {count}.sql") });
                let path = names.map(|name| folder.join(name)).find(|path| !path.exists()).expect("there are many");
                let made = std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&path, ""));
                if let Err(error) = made {
                    return self.failed("The console was not made", &error.into(), cx);
                }
                path
            }
        };
        self.use_source(&path, id, cx);
        self.open_file(&path, None, window, cx);
        let known = !source.needs_password() || database::password(id).is_some();
        if known && self.databases.catalog(id).is_none() {
            self.read_source(id, window, cx);
        }
    }

    /// Says which source an SQL file runs against.
    pub(super) fn use_source(&mut self, path: &Path, id: &str, cx: &mut Context<Self>) {
        self.databases.known.borrow_mut().uses.insert(path.to_path_buf(), id.to_string());
        self.databases.save();
        for document in self.documents.iter().filter(|document| document.path == path) {
            self.paint(document, cx);
        }
        cx.notify();
    }

    /// Lets an SQL file complete names.
    pub(super) fn complete_sql(&self, document: &Document, cx: &mut App) {
        if !database::is_file(&document.path) {
            return;
        }
        let names = Names { path: document.path.clone(), known: self.databases.known.clone() };
        document.editor.update(cx, |editor, _| {
            let lsp = editor.lsp_mut();
            lsp.completion_provider = Some(Rc::new(names));
            lsp.completion_menu.max_width = px(480.);
            lsp.set_completion_highlighter(Rc::new(|query, item| {
                let typed = query.trim_start_matches(|c| !csharp::is_word(c));
                csharp::matched(typed, &item.label).map(|(_, ranges)| ranges).unwrap_or_default()
            }));
        });
    }

    /// Runs the selected statements of the active SQL file, or the one at the cursor.
    pub(super) fn execute_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active).filter(|document| database::is_file(&document.path)) else {
            return self.set_status("Open an SQL file first", cx);
        };
        let path = document.path.clone();
        if let Some((what, _)) = &self.databases.running {
            let what = what.clone();
            return self.set_status(format!("{what} is still running"), cx);
        }
        let Some(source) = self.databases.used(&path).cloned() else { return self.ask_source(path, window, cx) };
        let editor = document.editor.read(cx);
        let (text, selected) = (editor.value().to_string(), editor.selected_range());
        let statements: Vec<String> = match text.get(selected.clone()).filter(|part| !part.trim().is_empty()) {
            Some(part) => database::statements(part, Some(source.kind)).into_iter().map(|at| part[at].to_string()).collect(),
            None => database::statement_at(&text, Some(source.kind), selected.start).map(|at| text[at].to_string()).into_iter().collect(),
        };
        if statements.is_empty() {
            return self.set_status("There is no statement here", cx);
        }
        // A console is not something to save by hand.
        let console = self.databases.folder.as_ref().is_some_and(|folder| path.starts_with(folder));
        if console && self.documents[self.active].dirty && self.write(self.active, window, cx).is_err() {
            self.set_status("The console was not saved", cx);
        }
        self.with_password(&source.clone(), window, cx, move |this, window, cx| {
            this.run_statements(path, source, statements, window, cx)
        });
    }

    fn run_statements(
        &mut self,
        path: PathBuf,
        source: Source,
        statements: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let line = self.databases.line(&source.id, Some(&path));
        self.databases.running = Some((brief(&statements[0]).into(), line.clone()));
        self.show_panel(Panel::Database, cx);
        let work = move |session: &mut dyn Session| Ok(run_all(session, statements));
        self.on_line(&source.clone(), line, window, cx, work, move |this, all, window, cx| {
            this.databases.running = None;
            this.show_answers(&path, &source, all, window, cx);
        });
        cx.notify();
    }

    /// Shows what statements gave, in place of what their file gave before.
    fn show_answers(
        &mut self,
        path: &Path,
        source: &Source,
        all: Result<Vec<Ran>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.databases.grids.retain(|grid| !grid.is_of(path));
        let first = self.databases.grids.len();
        let all = match all {
            Ok(all) => all,
            Err(error) => {
                self.databases.shown = 0;
                self.databases.tell(format!("{error:#}"));
                return self.set_status(format!("{error:#}"), cx);
            }
        };
        let mut status = String::new();
        let mut failed = false;
        for Ran { sql, time, done } in all {
            let time = format!("{} ms", time.as_millis());
            match done {
                Ok(outcomes) => {
                    let mut done = Vec::new();
                    for outcome in outcomes {
                        done.push(match outcome {
                            Outcome::Changed(count) => format!("{} changed", counted(count, "row")),
                            Outcome::Rows(table) => {
                                let count = counted(table.rows.len() as u64, "row");
                                let count = if table.more { format!("the first {count}") } else { count };
                                let name = format!("Result {}", self.databases.grids.len() - first + 1);
                                self.add_result(name, path, source, table, format!("{count} in {time}"), window, cx);
                                count
                            }
                        });
                    }
                    let done = if done.is_empty() { "done".into() } else { done.join(", ") };
                    status = format!("{done} in {time}");
                }
                Err(error) => {
                    failed = true;
                    status = format!("{error:#}");
                }
            }
            self.databases.tell(format!("{}: {}\n{status}", source.title(), brief(&sql)));
            let word = sql.split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
            if !failed && ["create", "alter", "drop", "rename"].contains(&word.as_str()) {
                self.read_source(&source.id, window, cx);
            }
        }
        let results = self.databases.grids.len() > first;
        self.databases.shown = if results && !failed { first + 1 } else { 0 };
        self.set_status(status, cx);
    }

    /// Asks which source a file runs against, and runs it there.
    fn ask_source(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<_> = self.databases.sources.iter().map(|source| source.id.clone()).collect();
        let names: Vec<_> = self.databases.sources.iter().map(|source| SharedString::from(source.title())).collect();
        if ids.len() < 2 {
            let Some(id) = ids.first() else {
                self.show_panel(Panel::Database, cx);
                return self.set_status("Add a data source first", cx);
            };
            self.use_source(&path, id, cx);
            return self.execute_sql(window, cx);
        }
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let choices = ids.iter().zip(&names).enumerate().map(|(i, (id, name))| {
                let (this, id, path) = (this.clone(), id.clone(), path.clone());
                Button::new(("source", i)).outline().label(name.clone()).on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    this.update(cx, |this, cx| {
                        this.use_source(&path, &id, cx);
                        this.execute_sql(window, cx);
                    })
                    .ok();
                })
            });
            dialog.title("Run It Against").w(px(420.)).child(div().flex().flex_col().gap_2().children(choices))
        });
    }

    fn stop_sql(&mut self, cx: &mut Context<Self>) {
        if let Some((_, line)) = &self.databases.running {
            line.stop(cx);
            self.set_status("Stopping…", cx);
        }
    }

    // The panel

    /// What the open SQL file runs against, and what runs it.
    fn render_used(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let document = self.documents.get(self.active).filter(|document| database::is_file(&document.path))?;
        let path = document.path.clone();
        let used = self.databases.used(&path);
        let label = used.map_or("Choose a Source".into(), Source::title);
        let id = used.map(|source| source.id.clone());
        let all: Vec<_> = self.databases.sources.iter().map(|source| (source.id.clone(), source.title())).collect();
        let this = cx.entity();
        let choose = Button::new("sql-source").ghost().small().label(label).dropdown_caret(true).dropdown_menu(
            move |menu: PopupMenu, _, _| {
                all.iter().fold(menu, |menu, (one, title)| {
                    let (this, path, picked) = (this.clone(), path.clone(), one.clone());
                    let item = PopupMenuItem::new(title.clone()).checked(id.as_ref() == Some(one));
                    menu.item(item.on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| this.use_source(&path, &picked, cx));
                    }))
                })
            },
        );
        let run = button("sql-run", icons::RUN, keymap::tip("Execute", &ExecuteHere, cx))
            .disabled(self.databases.running.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.execute_sql(window, cx)));
        Some(div().flex_none().flex().items_center().gap(px(4.)).child(document.name()).child(choose).child(run))
    }

    pub(super) fn render_database(&self, cx: &mut Context<Self>) -> AnyElement {
        let shown = self.databases.shown;
        let tab = |i: usize, title: SharedString| {
            chosen_tab(shown == i).id(("database-tab", i)).debug_selector(move || format!("database-tab-{i}"))
                .px(px(8.)).gap(px(6.)).cursor_pointer().child(title).on_click(cx.listener(move |this, _, _, cx| {
                    this.databases.shown = i;
                    cx.notify();
                }))
        };
        let grids = self.databases.grids.iter().enumerate().map(|(i, grid)| {
            let id = grid.id;
            let close = div().id(("database-close", i)).cursor_pointer().child(icons::CLOSE.into_element()).on_click(
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.close_grid(id, window, cx);
                }),
            );
            tab(i + 1, grid.title(cx)).child(close)
        });
        let tabs = div().id("database-tabs").flex_1().min_w_0().overflow_x_scroll().flex().items_center().gap(px(4.));
        let bar = div()
            .flex_none()
            .h(px(34.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(tabs.child(tab(0, "Output".into())).children(grids))
            .children(self.databases.running.as_ref().map(|(what, _)| {
                let quiet = cx.theme().muted_foreground;
                div().max_w(px(300.)).truncate().text_color(quiet).child(format!("Running {what}"))
            }))
            .children(self.databases.running.is_some().then(|| {
                button("sql-stop", icons::STOP, "Stop").on_click(cx.listener(|this, _, _, cx| this.stop_sql(cx)))
            }))
            .children(self.render_used(cx));
        let page = match shown.checked_sub(1).and_then(|at| self.databases.grids.get(at)) {
            Some(grid) => self.render_grid(grid, cx),
            None => lines("database-told", self.databases.told.clone())
                .size_full()
                .font_family(look::CODE_FONT)
                .text_xs()
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .text_sm()
            .child(self.render_sources(cx))
            .child(
                div().flex_1().min_w_0().h_full().flex().flex_col().child(bar).child(div().flex_1().min_h_0().child(page)),
            )
            .into_any_element()
    }
}

/// Completes the names of the source that a file runs against.
struct Names {
    path: PathBuf,
    known: Rc<RefCell<Known>>,
}

impl CompletionProvider for Names {
    fn completions(
        &self,
        text: &ropey::Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> gpui_kit::Task<Result<CompletionResponse>> {
        let known = self.known.borrow();
        let nothing = (Kind::default(), Arc::default());
        let (kind, catalog) = known.uses.get(&self.path).and_then(|id| known.read.get(id)).unwrap_or(&nothing);
        let (range, offers) = database::complete(&text.to_string(), offset, *kind, catalog);
        let range = lsp_types::Range {
            start: text.offset_to_position(range.start),
            end: text.offset_to_position(range.end),
        };
        let items = offers.into_iter().map(|offer| CompletionItem {
            label: offer.name,
            kind: Some(match offer.sort {
                Offered::Column => CompletionItemKind::FIELD,
                Offered::Alias => CompletionItemKind::VARIABLE,
                Offered::Table => CompletionItemKind::CLASS,
                Offered::View => CompletionItemKind::INTERFACE,
                Offered::Schema => CompletionItemKind::MODULE,
                Offered::Keyword => CompletionItemKind::KEYWORD,
            }),
            detail: Some(offer.detail).filter(|detail| !detail.is_empty()),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text: offer.text })),
            ..Default::default()
        });
        gpui_kit::Task::ready(Ok(CompletionResponse::Array(items.collect())))
    }

    fn is_completion_trigger(&self, _: usize, typed: &str, cx: &mut App) -> bool {
        if !Settings::of(cx).complete {
            return false;
        }
        let mut typed = typed.chars();
        matches!((typed.next(), typed.next()), (Some(c), None) if csharp::is_word(c) || ". \"[`".contains(c))
    }
}
