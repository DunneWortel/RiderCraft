//! The panel with the results of the last tests.

use std::{collections::HashSet, path::PathBuf, rc::Rc};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::Position,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Level, Notice, Panel, Task, Workspace};
use crate::settings::Group;
use crate::{
    icons,
    look,
    testing::{self, Outcome, TestResult},
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Counts {
    passed: usize,
    failed: usize,
    skipped: usize,
}

impl Counts {
    fn of<'a>(tests: impl IntoIterator<Item = &'a TestResult>) -> Self {
        let mut counts = Self::default();
        for test in tests {
            match test.outcome {
                Outcome::Passed => counts.passed += 1,
                Outcome::Failed => counts.failed += 1,
                Outcome::Skipped => counts.skipped += 1,
            }
        }
        counts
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
        self.assembly == test.assembly
            && self.class == test.class
            && self.name.as_ref().is_none_or(|name| *name == test.name)
    }
}

#[derive(Clone)]
pub(super) struct Row {
    pub key: Key,
    label: SharedString,
    note: SharedString,
    outcome: Outcome,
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
        let gone = self.selected.as_ref().is_none_or(|key| !self.list.iter().any(|t| key.holds(t)));
        if gone {
            self.selected = self.list.iter().find(|t| t.outcome == Outcome::Failed).map(Key::test);
        }
        self.arrange();
    }

    fn arrange(&mut self) {
        let mut rows = Vec::new();
        for class in self.list.chunk_by(|a, b| a.class == b.class && a.assembly == b.assembly) {
            let (key, counts) = (Key::class(&class[0]), Counts::of(class));
            let folded = self.folded.contains(&key);
            rows.push(Row {
                label: key.class.clone().into(),
                note: counts.text().into(),
                outcome: counts.outcome(),
                key,
                folded,
            });
            if !folded {
                rows.extend(class.iter().map(|test| Row {
                    key: Key::test(test),
                    label: test.name.clone().into(),
                    note: match test.outcome {
                        Outcome::Passed => duration(test.seconds).into(),
                        _ => test.message.lines().next().unwrap_or_default().to_string().into(),
                    },
                    outcome: test.outcome,
                    folded: false,
                }));
            }
        }
        self.rows = Rc::new(rows);
        let test = self.selected.as_ref().filter(|key| key.name.is_some());
        let test = test.and_then(|key| self.list.iter().find(|t| key.holds(t)));
        self.details = Rc::new(test.map(details).unwrap_or_default());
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
        let filter = testing::filter(failed);
        self.start_with(Task::Test, filter, window, cx);
    }

    /// `task` says whether to debug or to cover them.
    pub(super) fn run_selected(&mut self, task: Task, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = &self.tests.selected else { return };
        let filter = testing::filter(self.tests.list.iter().filter(|t| key.holds(t)));
        match task {
            Task::CoverTests => self.cover(task, filter, window, cx),
            _ => self.start_with(task, filter, window, cx),
        }
    }

    fn open_place(&mut self, place: &(PathBuf, u32), window: &mut Window, cx: &mut Context<Self>) {
        self.open_file(&place.0, Some(Position::new(place.1.saturating_sub(1), 0)), window, cx);
    }

    /// Opens the first line of the selected test's stack trace that has a file.
    pub(super) fn open_failure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let place = self.tests.details.iter().find_map(|(_, place)| place.clone());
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
                    Outcome::Passed => icons::TEST_PASSED,
                    Outcome::Failed => icons::TEST_FAILED,
                    Outcome::Skipped => icons::TEST_IGNORED,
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
