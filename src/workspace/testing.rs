//! The panel with the solution's tests and their last results, and running tests
//! from the code.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::Position,
    native_menu::NativeMenu,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Level, Notice, Panel, Task, Workspace};
use crate::settings::Group;
use crate::{
    icons,
    look,
    solution::Node,
    testing::{self, Outcome, TestResult, Written},
};

actions!([RunTestsHere, DebugTestsHere, CoverTestsHere]);

/// Runs, debugs or covers some tests, each a class and a method.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = ridercraft, no_json)]
pub(super) struct RunThese {
    task: Task,
    tests: Vec<(String, String)>,
}

/// How long after typing the tests of a file are looked for again.
pub(super) const FIND_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Counts {
    passed: usize,
    failed: usize,
    skipped: usize,
}

impl Counts {
    fn of<'a>(tests: impl IntoIterator<Item = &'a TestResult>) -> Self {
        let mut counts = Self::default();
        tests.into_iter().for_each(|test| counts.add(test.outcome));
        counts
    }

    fn add(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Passed => self.passed += 1,
            Outcome::Failed => self.failed += 1,
            Outcome::Skipped => self.skipped += 1,
        }
    }

    fn outcome(self) -> Outcome {
        match self {
            Self { failed: 1.., .. } => Outcome::Failed,
            Self { passed: 1.., .. } => Outcome::Passed,
            _ => Outcome::Skipped,
        }
    }

    fn text(self) -> String {
        let parts = [(self.failed, "failed"), (self.passed, "passed"), (self.skipped, "skipped")];
        let parts: Vec<String> =
            parts.iter().filter(|(n, _)| *n > 0).map(|(n, what)| format!("{n} {what}")).collect();
        if parts.is_empty() { "No tests were run".into() } else { parts.join(", ") }
    }
}

/// A class, or a test in it. Stays the same when tests run again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Key {
    assembly: String,
    class: String,
    name: Option<String>,
}

impl Key {
    fn class(test: &TestResult) -> Self {
        Self { assembly: test.assembly.clone(), class: test.class.clone(), name: None }
    }

    fn test(test: &TestResult) -> Self {
        Self { name: Some(test.name.clone()), ..Self::class(test) }
    }

    fn holds(&self, test: &TestResult) -> bool {
        // Tests that never ran have no assembly.
        (self.assembly.is_empty() || self.assembly == test.assembly)
            && self.class == test.class
            && self.name.as_ref().is_none_or(|name| *name == test.name)
    }

    fn covers(&self, test: &Written) -> bool {
        self.class == test.class && (self.name.is_none() || self.name == test.method)
    }
}

#[derive(Clone)]
pub(super) struct Row {
    pub key: Key,
    label: SharedString,
    note: SharedString,
    /// None for what has not run.
    outcome: Option<Outcome>,
    folded: bool,
}

#[cfg(test)]
impl Row {
    pub fn text(&self) -> String {
        format!("{}: {}", self.label, self.note)
    }
}

#[derive(Default)]
pub(super) struct Tests {
    pub list: Vec<TestResult>,
    /// The tests in the code, and when their file was changed last.
    written: BTreeMap<PathBuf, (Option<SystemTime>, Vec<Written>)>,
    /// How the tests of each method and of each class went, the latter without a method.
    pub outcomes: Rc<HashMap<(String, String), Outcome>>,
    _find: Option<gpui_kit::Task<()>>,
    pub rows: Rc<Vec<Row>>,
    folded: HashSet<Key>,
    selected: Option<Key>,
    /// What is known about the selected test: lines, some with a place.
    pub details: Rc<Vec<(SharedString, Option<(PathBuf, u32)>)>>,
}

/// A run that will leave results.
pub(super) struct TestRun {
    pub folder: PathBuf,
    /// Whether it leaves out tests.
    pub some: bool,
    pub solution: PathBuf,
}

impl Tests {
    /// Takes over the tests that are in the code.
    fn write(&mut self, written: BTreeMap<PathBuf, (Option<SystemTime>, Vec<Written>)>) {
        self.written = written;
        self.arrange();
    }

    fn methods(&self) -> impl Iterator<Item = (&Path, &Written)> {
        let all = self.written.iter().flat_map(|(path, (_, tests))| tests.iter().map(|test| (path.as_path(), test)));
        all.filter(|(_, test)| test.method.is_some())
    }

    /// The selected tests by class and method, whether they ran or not.
    pub fn chosen(&self) -> Vec<(String, String)> {
        let Some(key) = &self.selected else { return Vec::new() };
        let ran = self.list.iter().filter(|test| key.holds(test)).map(|test| (test.class.clone(), test.method.clone()));
        let written = self.methods().filter(|(_, test)| key.covers(test));
        ran.chain(written.map(|(_, test)| (test.class.clone(), test.method.clone().unwrap_or_default()))).collect()
    }

    /// Where the selected test is in the code.
    fn place(&self) -> Option<(PathBuf, u32)> {
        let key = self.selected.as_ref()?;
        let method = self.list.iter().find(|test| key.holds(test)).map(|test| &test.method).or(key.name.as_ref())?;
        let (path, test) =
            self.methods().find(|(_, test)| test.class == key.class && test.method.as_ref() == Some(method))?;
        Some((path.to_path_buf(), test.row as u32 + 1))
    }

    /// Takes over results. Those of a run of only `some` tests join the others.
    pub fn take(&mut self, new: Vec<TestResult>, some: bool) {
        if some {
            let ran: HashSet<(&str, &str, &str)> =
                new.iter().map(|t| (&*t.assembly, &*t.class, &*t.method)).collect();
            self.list.retain(|t| !ran.contains(&(&*t.assembly, &*t.class, &*t.method)));
            self.list.extend(new);
        } else {
            self.list = new;
        }
        let broken: HashSet<Key> =
            self.list.iter().filter(|t| t.outcome == Outcome::Failed).map(Key::class).collect();
        // Classes with failures come first.
        self.list.sort_by_cached_key(|t| {
            let class = Key::class(t);
            (!broken.contains(&class), class.class, class.assembly, t.name.clone())
        });
        self.settle();
        let mut outcomes = HashMap::<_, Counts>::new();
        for test in &self.list {
            let mut add = |class: &str, method: &str| {
                let counts = outcomes.entry((class.to_string(), method.to_string())).or_default();
                counts.add(test.outcome);
            };
            add(&test.class, &test.method);
            add(&test.class, "");
            // The classes around it too.
            test.class.match_indices('+').for_each(|(at, _)| add(&test.class[..at], ""));
        }
        self.outcomes = Rc::new(outcomes.into_iter().map(|(key, counts)| (key, counts.outcome())).collect());
        let gone = self.selected.as_ref().is_none_or(|key| {
            !self.list.iter().any(|t| key.holds(t)) && !self.methods().any(|(_, t)| key.covers(t))
        });
        if gone {
            self.selected = self.list.iter().find(|t| t.outcome == Outcome::Failed).map(Key::test);
        }
        self.arrange();
    }

    /// Gives what was chosen before a test ran the assembly that it came from.
    fn settle(&mut self) {
        if let Some(key) = self.selected.as_mut().filter(|key| key.assembly.is_empty()) {
            let is = |t: &&TestResult| t.class == key.class && key.name.as_ref().is_none_or(|name| *name == t.method);
            if let Some(test) = self.list.iter().find(is) {
                *key = if key.name.is_some() { Key::test(test) } else { Key::class(test) };
            }
        }
        let folded = &mut self.folded;
        let classes = self.list.iter().map(Key::class);
        let new: Vec<Key> = classes.filter(|key| folded.contains(&Key { assembly: String::new(), ..key.clone() })).collect();
        folded.extend(new);
    }

    fn arrange(&mut self) {
        let mut groups: Vec<(Key, Counts, Vec<Row>)> = Vec::new();
        for class in self.list.chunk_by(|a, b| a.class == b.class && a.assembly == b.assembly) {
            let rows = class.iter().map(|test| Row {
                key: Key::test(test),
                label: test.name.clone().into(),
                note: match test.outcome {
                    Outcome::Passed => duration(test.seconds).into(),
                    _ => test.message.lines().next().unwrap_or_default().to_string().into(),
                },
                outcome: Some(test.outcome),
                folded: false,
            });
            groups.push((Key::class(&class[0]), Counts::of(class), rows.collect()));
        }
        // What has not run joins its class.
        let ran: HashSet<_> = self.list.iter().map(TestResult::names).collect();
        let mut of_class = HashMap::<String, usize>::new();
        for (i, (key, ..)) in groups.iter().enumerate() {
            of_class.entry(key.class.clone()).or_insert(i);
        }
        for (_, test) in self.methods() {
            let Some(method) = &test.method else { continue };
            if ran.contains(&(&*test.class, &**method)) {
                continue;
            }
            let at = *of_class.entry(test.class.clone()).or_insert_with(|| {
                let key = Key { assembly: String::new(), class: test.class.clone(), name: None };
                groups.push((key, Counts::default(), Vec::new()));
                groups.len() - 1
            });
            let (class, _, rows) = &mut groups[at];
            let key = Key { name: Some(method.clone()), ..class.clone() };
            // Methods with one name and other parameters are one test here.
            if !rows.iter().any(|row| row.key == key) {
                let (label, note) = (method.clone().into(), "".into());
                rows.push(Row { key, label, note, outcome: None, folded: false });
            }
        }
        groups.sort_by_cached_key(|(key, counts, _)| (counts.failed == 0, key.class.clone(), key.assembly.clone()));
        let mut all = Vec::new();
        for (key, counts, mut rows) in groups {
            let waiting = rows.iter().filter(|row| row.outcome.is_none()).count();
            let some = waiting < rows.len();
            let note = match waiting {
                0 => counts.text(),
                _ if some => format!("{}, {waiting} not run", counts.text()),
                _ => format!("{waiting} not run"),
            };
            let folded = self.folded.contains(&key);
            let outcome = some.then(|| counts.outcome());
            all.push(Row { label: key.class.clone().into(), note: note.into(), outcome, key, folded });
            if !folded {
                rows.sort_by(|a, b| a.label.cmp(&b.label));
                all.extend(rows);
            }
        }
        self.rows = Rc::new(all);
        let test = self.selected.as_ref().filter(|key| key.name.is_some());
        let result = test.and_then(|key| self.list.iter().find(|t| key.holds(t)));
        self.details = Rc::new(match (result, test) {
            (Some(result), _) => details(result),
            (None, Some(key)) => {
                let name = format!("{}.{}", key.class, key.name.as_deref().unwrap_or_default());
                let place = self.place().map(|at| (format!("{}:{}", at.0.display(), at.1).into(), Some(at)));
                [(name.into(), None), ("Not run yet".into(), None)].into_iter().chain(place).collect()
            }
            _ => Vec::new(),
        });
    }

    pub fn select(&mut self, key: Key) {
        self.selected = Some(key);
        self.arrange();
    }

    fn fold(&mut self, key: Key) {
        if !self.folded.remove(&key) {
            self.folded.insert(key);
        }
        self.arrange();
    }

    pub fn counts(&self) -> Counts {
        Counts::of(&self.list)
    }
}

/// The mark of how a test went.
pub(super) fn icon(outcome: Outcome) -> icons::Glyph {
    match outcome {
        Outcome::Passed => icons::TEST_PASSED,
        Outcome::Failed => icons::TEST_FAILED,
        Outcome::Skipped => icons::TEST_IGNORED,
    }
}

fn duration(seconds: f64) -> String {
    if seconds < 1. { format!("{:.0} ms", seconds * 1000.) } else { format!("{seconds:.1} s") }
}

fn details(test: &TestResult) -> Vec<(SharedString, Option<(PathBuf, u32)>)> {
    let plain = |line: &str| (line.to_string().into(), None);
    let mut lines = vec![plain(&format!("{}.{}", test.class, test.name)), plain("")];
    lines.extend(test.message.lines().map(plain));
    lines.extend(test.trace.lines().map(|line| (line.to_string().into(), testing::place(line))));
    if !test.output.is_empty() {
        lines.extend([plain(""), plain("Output")]);
        lines.extend(test.output.lines().map(plain));
    }
    lines
}

impl Workspace {
    /// Reads what a finished run left. `status` is what the exit code says.
    pub(super) fn show_results(
        &mut self,
        TestRun { folder, some, solution }: TestRun,
        failed: bool,
        status: String,
        cx: &mut Context<Self>,
    ) {
        let stopped = self.stopped;
        let read = cx.background_spawn(async move { testing::collect(&folder) });
        cx.spawn(async move |this, cx| {
            let found = read.await;
            this.update(cx, |this, cx| {
                // Another solution may have been opened since.
                if this.scan.as_ref().is_none_or(|scan| scan.solution.path != solution) {
                    return;
                }
                let new = match found {
                    Ok(new) => new,
                    Err(error) => return this.set_status(format!("No test results: {error:#}"), cx),
                };
                // A build that failed leaves the last results as they are.
                if new.is_empty() && (failed || stopped || some) {
                    return this.set_status(status, cx);
                }
                let counts = Counts::of(&new);
                this.tests.take(new, some);
                if this.panel == Some(Panel::Output) {
                    this.panel = Some(Panel::Tests);
                }
                // Such as a test host that crashed.
                let more = failed && counts.failed == 0 || stopped;
                if !stopped {
                    let bad = failed || counts.failed > 0;
                    let (level, title) = match bad {
                        true => (Level::Error, "Tests failed"),
                        false => (Level::Success, "Tests passed"),
                    };
                    let notice = Notice::new(Group::Tests, level, title).text(counts.text());
                    let show = |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| this.show_panel(Panel::Tests, cx);
                    this.notify(notice.action("Show Tests", show), cx);
                }
                this.set_status(if more { format!("{status}: {}", counts.text()) } else { counts.text() }, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn run_failed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let failed = self.tests.list.iter().filter(|t| t.outcome == Outcome::Failed);
        // Too many to name them: run everything.
        let filter = testing::filter(failed.map(TestResult::names));
        self.start_with(Task::Test, filter, window, cx);
    }

    /// `task` says whether to debug or to cover them.
    pub(super) fn run_selected(&mut self, task: Task, window: &mut Window, cx: &mut Context<Self>) {
        let tests = self.tests.chosen();
        self.run_these(&RunThese { task, tests }, window, cx);
    }

    pub(super) fn run_these(&mut self, these: &RunThese, window: &mut Window, cx: &mut Context<Self>) {
        if these.tests.is_empty() {
            return;
        }
        let filter = testing::filter(these.tests.iter().map(|(class, method)| (&**class, &**method)));
        let task = these.task;
        match task {
            Task::CoverTests => self.cover(task, filter, window, cx),
            _ => self.start_with(task, filter, window, cx),
        }
    }

    /// The tests that the active file has at a row: by the name there, or else
    /// the innermost around it. For a class these are all in it.
    pub(super) fn tests_at(&self, row: usize, named: bool) -> Vec<(String, String)> {
        let Some(document) = self.documents.get(self.active) else { return Vec::new() };
        let tests = document.page.tests.borrow();
        let found = match named {
            true => tests.iter().find(|test| test.row == row),
            false => tests.iter().rev().filter(|test| test.rows.contains(&row)).min_by_key(|test| test.rows.len()),
        };
        let Some(found) = found else { return Vec::new() };
        if let Some(method) = &found.method {
            return vec![(found.class.clone(), method.clone())];
        }
        let inside = |class: &str| class.strip_prefix(&*found.class).is_some_and(|rest| rest.is_empty() || rest.starts_with('+'));
        // A partial class has more in other files.
        let all = tests.iter().chain(self.tests.methods().map(|(_, test)| test)).filter(|test| inside(&test.class));
        let mut all: Vec<_> = all.filter_map(|test| Some((test.class.clone(), test.method.clone()?))).collect();
        all.sort();
        all.dedup();
        all
    }

    fn run_here(&mut self, task: Task, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, here)) = self.here(cx) else { return };
        let tests = self.tests_at(here.line as usize, false);
        if tests.is_empty() {
            return self.set_status("There is no test here", cx);
        }
        self.run_these(&RunThese { task, tests }, window, cx);
    }

    pub(super) fn run_tests_here(&mut self, _: &RunTestsHere, window: &mut Window, cx: &mut Context<Self>) {
        self.run_here(Task::Test, window, cx);
    }

    pub(super) fn debug_tests_here(&mut self, _: &DebugTestsHere, window: &mut Window, cx: &mut Context<Self>) {
        self.run_here(Task::DebugTests, window, cx);
    }

    pub(super) fn cover_tests_here(&mut self, _: &CoverTestsHere, window: &mut Window, cx: &mut Context<Self>) {
        self.run_here(Task::CoverTests, window, cx);
    }

    /// Offers what can be done with the tests named at a row. False if there are none.
    pub(super) fn offer_tests(&mut self, row: usize, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let tests = self.tests_at(row, true);
        if tests.is_empty() {
            return false;
        }
        // What is chosen goes to what has the focus.
        self.documents[self.active].editor.update(cx, |editor, cx| editor.focus(window, cx));
        let item = |task| Box::new(RunThese { task, tests: tests.clone() });
        let what = if tests.len() == 1 { "Test" } else { "Tests" };
        NativeMenu::new()
            .menu_with_icon(format!("Run {what}"), Icon::empty().path(icons::RUN.path()), item(Task::Test))
            .menu_with_icon(format!("Debug {what}"), Icon::empty().path(icons::DEBUG.path()), item(Task::DebugTests))
            .menu_with_icon(format!("Cover {what}"), Icon::empty().path(icons::COVER.path()), item(Task::CoverTests))
            .show(at, window, cx);
        true
    }

    /// Looks for tests in the solution's files, except those that are open.
    pub(super) fn list_tests(&mut self, cx: &mut Context<Self>) {
        fn add(nodes: &[Node], files: &mut Vec<PathBuf>) {
            for node in nodes {
                match node {
                    Node::Dir { children, .. } => add(children, files),
                    Node::File(path) if path.extension().is_some_and(|kind| kind == "cs") => files.push(path.clone()),
                    Node::File(_) => {}
                }
            }
        }
        let Some(scan) = &self.scan else { return };
        let mut files = Vec::new();
        scan.files.iter().for_each(|nodes| add(nodes, &mut files));
        let mut known = self.tests.written.clone();
        let read = cx.background_spawn(async move {
            let one = |path: PathBuf| {
                let changed = std::fs::metadata(&path).and_then(|data| data.modified()).ok();
                let old = known.remove(&path).filter(|(when, _)| when.is_some() && *when == changed);
                let tests = old.map(|(_, tests)| tests).unwrap_or_else(|| {
                    std::fs::read(&path).map(|bytes| testing::find(&String::from_utf8_lossy(&bytes))).unwrap_or_default()
                });
                (path, (changed, tests))
            };
            files.into_iter().map(one).collect::<BTreeMap<_, _>>()
        });
        self.tests._find = Some(cx.spawn(async move |this, cx| {
            let mut found = read.await;
            this.update(cx, |this, cx| {
                for document in &this.documents {
                    if let Some(tests) = found.get_mut(&document.path) {
                        *tests = (None, document.page.tests.borrow().clone());
                    }
                }
                this.tests.write(found);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Looks for the tests in an open file.
    pub(super) fn find_tests(&mut self, index: usize, delay: Duration, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get_mut(index) else { return };
        if document.path.extension().is_none_or(|kind| kind != "cs") || document.generated() {
            return;
        }
        let (editor, path) = (document.editor.downgrade(), document.path.clone());
        document._tests = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok(text) = editor.read_with(cx, |editor, _| editor.text().clone()) else { return };
            let tests = cx.background_spawn(async move { testing::find(&text.to_string()) }).await;
            this.update(cx, |this, cx| {
                let document = this.documents.iter().find(|document| document.editor.downgrade() == editor);
                let Some(document) = document else { return };
                *document.page.tests.borrow_mut() = tests.clone();
                // Only files of the solution are listed.
                if let Some(known) = this.tests.written.get_mut(&path)
                    && known.1 != tests
                {
                    *known = (None, tests);
                    this.tests.arrange();
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn open_place(&mut self, place: &(PathBuf, u32), window: &mut Window, cx: &mut Context<Self>) {
        self.open_file(&place.0, Some(Position::new(place.1.saturating_sub(1), 0)), window, cx);
    }

    /// Opens the first line of the selected test's stack trace that has a file, or else the test.
    pub(super) fn open_failure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let place = self.tests.details.iter().find_map(|(_, place)| place.clone()).or_else(|| self.tests.place());
        if let Some(place) = place {
            self.open_place(&place, window, cx);
        }
    }

    pub(super) fn render_test_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let idle = self.scan.is_some() && !self.busy();
        let counts = self.tests.counts();
        let summary = match self.job {
            Some((Task::Test | Task::CoverTests, _)) => "Running tests…".into(),
            Some((Task::DebugTests, _)) => "Debugging tests…".into(),
            _ if self.tests.list.is_empty() && self.tests.methods().next().is_some() => {
                let count = self.tests.methods().count();
                format!("{count} test{}, not run yet", if count == 1 { "" } else { "s" })
            }
            _ => counts.text(),
        };
        let run = |id, label, tooltip, enabled: bool| {
            Button::new(id).ghost().small().label(label).tooltip(tooltip).disabled(!(idle && enabled))
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .pb_1()
            .child(
                run("run-all", "Run All", "Run all tests", true)
                    .on_click(cx.listener(|this, _, w, cx| this.start(Task::Test, w, cx))),
            )
            .child(
                run("run-failed", "Run Failed", "Run the failed tests again", counts.failed > 0)
                    .on_click(cx.listener(|this, _, w, cx| this.run_failed(w, cx))),
            )
            .child(
                run("run-selected", "Run Selected", "Run the selected test or class", self.tests.selected.is_some())
                    .on_click(cx.listener(|this, _, w, cx| this.run_selected(Task::Test, w, cx))),
            )
            .child(div().w(px(1.)).h(px(16.)).mx_1().bg(look::EDGE.rgb()))
            .child(
                run("debug-all", "Debug All", "Run all tests in the debugger", true)
                    .on_click(cx.listener(|this, _, w, cx| this.start(Task::DebugTests, w, cx))),
            )
            .child(
                run("debug-selected", "Debug Selected", "Debug the selected test or class", self.tests.selected.is_some())
                    .on_click(cx.listener(|this, _, w, cx| this.run_selected(Task::DebugTests, w, cx))),
            )
            .child(div().w(px(1.)).h(px(16.)).mx_1().bg(look::EDGE.rgb()))
            .child(
                run("cover-all", "Cover All", "Run all tests with coverage", true)
                    .on_click(cx.listener(|this, _, w, cx| this.cover(Task::CoverTests, None, w, cx))),
            )
            .child(
                run("cover-selected", "Cover Selected", "Run the selected test or class with coverage", self.tests.selected.is_some())
                    .on_click(cx.listener(|this, _, w, cx| this.run_selected(Task::CoverTests, w, cx))),
            )
            .child(div().pl_2().text_sm().text_color(cx.theme().muted_foreground).child(summary))
    }

    pub(super) fn render_test_rows(&self, cx: &Context<Self>) -> UniformList {
        let (rows, selected, this) = (self.tests.rows.clone(), self.tests.selected.clone(), cx.entity());
        uniform_list("tests", rows.len(), move |range, _, cx| {
            let theme = cx.theme();
            let quiet = theme.muted_foreground;
            let row = |i: usize| {
                let (row, this) = (rows[i].clone(), this.clone());
                let icon = match row.outcome {
                    Some(outcome) => icon(outcome),
                    None => icons::TEST_NOT_RUN,
                };
                let is_class = row.key.name.is_none();
                let arrow = if row.folded { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN };
                div()
                    .id(i)
                    .w_full()
                    .debug_selector(|| format!("test-row-{i}"))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .when(!is_class, |line| line.pl(px(48.)))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .cursor_pointer()
                    .when(selected.as_ref() == Some(&row.key), |line| line.bg(theme.list_active))
                    .hover(|line| line.bg(theme.list_hover))
                    .when(is_class, |line| line.child(arrow))
                    .child(icon)
                    .child(row.label)
                    .child(div().text_color(quiet).child(row.note))
                    .on_click(move |event, window, cx| {
                        this.update(cx, |this, cx| {
                            let again = event.click_count() > 1;
                            this.tests.select(row.key.clone());
                            if is_class {
                                this.tests.fold(row.key.clone());
                            } else if again {
                                this.open_failure(window, cx);
                            }
                            cx.notify();
                        })
                    })
            };
            range.map(row).collect()
        })
    }

    pub(super) fn render_details(&self, cx: &mut Context<Self>) -> UniformList {
        let (lines, this) = (self.tests.details.clone(), cx.entity());
        let list = uniform_list("test-details", lines.len(), move |range, _, cx| {
            let theme = cx.theme();
            let line = |i: usize| {
                let ((text, place), this) = (lines[i].clone(), this.clone());
                // An empty line would have no height.
                let text = if text.is_empty() { " ".into() } else { text };
                let row = div().id(i).w_full().px_3().whitespace_nowrap().child(text);
                match place {
                    Some(place) => row
                        .cursor_pointer()
                        .text_color(theme.link)
                        .hover(|row| row.bg(theme.list_hover))
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| this.open_place(&place, window, cx))
                        }),
                    None => row,
                }
            };
            range.map(line).collect()
        })
        .flex_1()
        .min_w_0()
        .h_full()
        .border_l_1()
        .border_color(cx.theme().border);
        look::code(list, cx)
    }
}
