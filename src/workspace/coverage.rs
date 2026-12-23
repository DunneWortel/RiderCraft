//! The panel that says how much of the code ran, and the marks beside it.

use std::{collections::HashSet, path::PathBuf, rc::Rc, time::SystemTime};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::Position,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Level, Notice, Panel, Task, Workspace, terminal::How};
use crate::{
    configuration::Configuration,
    coverage::{self, Kind, Node, Report, SWITCHES},
    debug::Launch,
    icons, look,
    settings::Group,
};

actions!([RunWithCoverage, CoverTests, ToggleCoverageMarks]);

const ASK: &str = "Coverage is measured with Microsoft's dotnet-coverage, which is not installed yet. It comes from \
nuget.org, takes about 95 MB, and is under Microsoft's licence: https://aka.ms/dotnet-coverage. RiderCraft turns \
its usage data off.\n\nBy downloading it you accept that licence.";

#[derive(Default)]
pub(super) struct Coverage {
    pub report: Report,
    /// When what was measured started. Files changed since have no marks.
    since: Option<SystemTime>,
    /// When the last run that is measured started.
    pub began: Option<SystemTime>,
    folded: HashSet<String>,
    /// The nodes that are not in a folded one.
    pub rows: Rc<Vec<Node>>,
    selected: Option<String>,
    pub hidden: bool,
    /// The tool, while it is being downloaded.
    getting: Option<gpui_kit::Task<()>>,
}

impl Coverage {
    fn take(&mut self, report: Report) {
        // What the last report had folded stays so. What is new shows its types.
        let known: HashSet<String> = self.report.nodes.iter().map(|node| node.key.clone()).collect();
        let new = report.nodes.iter().filter(|node| node.kind == Kind::Type && !known.contains(&node.key));
        self.folded.extend(new.map(|node| node.key.clone()));
        (self.report, self.since) = (report, self.began);
        self.arrange();
    }

    fn arrange(&mut self) {
        let mut rows = Vec::new();
        // How deep the folded node is that hides what follows.
        let mut under = None;
        for node in &self.report.nodes {
            if under.is_some_and(|depth| node.kind as usize > depth) {
                continue;
            }
            under = self.folded.contains(&node.key).then_some(node.kind as usize);
            rows.push(node.clone());
        }
        self.rows = Rc::new(rows);
    }

    fn fold(&mut self, key: &str) {
        if !self.folded.remove(key) {
            self.folded.insert(key.to_string());
        }
        self.arrange();
    }
}

impl Workspace {
    /// Starts a task under the tool, which is downloaded first if need be.
    pub(super) fn cover(
        &mut self,
        task: Task,
        filter: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scan.is_none() {
            return self.set_status("Open a solution first", cx);
        }
        if coverage::installed().is_some() {
            return self.start_with(task, filter, window, cx);
        }
        if self.coverage.getting.is_some() {
            return self.set_status("dotnet-coverage is still being downloaded", cx);
        }
        self.confirm(PromptLevel::Info, "Download dotnet-coverage", ASK, "Download", window, cx, move |this, window, cx| {
            this.set_status("Downloading dotnet-coverage (once, about 95 MB)…", cx);
            let work = cx.background_spawn(async { coverage::TOOL.install() });
            this.coverage.getting = Some(cx.spawn_in(window, async move |this, cx| {
                let done = work.await;
                this.update_in(cx, |this, window, cx| {
                    this.coverage.getting = None;
                    match done {
                        Ok(_) => this.start_with(task, filter, window, cx),
                        Err(error) => {
                            this.set_status("", cx);
                            let notice = Notice::new(Group::Build, Level::Error, "dotnet-coverage was not installed");
                            this.notify(notice.text(format!("{error:#}")), cx);
                        }
                    }
                })
                .ok();
            }));
        });
    }

    /// Runs a project that was just built under the tool.
    pub(super) fn run_covered(&mut self, starts: Configuration, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tool) = coverage::installed() else { return };
        let report = coverage::place();
        let file = report.clone();
        let how = How { task: Task::Cover, report: Some(report) };
        let wrap = move |launch: &mut Launch| {
            let program = std::mem::replace(&mut launch.program, "dotnet".into());
            let args = std::mem::take(&mut launch.args);
            launch.args = [coverage::args(&tool, &file), vec![program], args].concat();
            launch.env.extend(SWITCHES.map(|name| (name.to_string(), "1".to_string())));
        };
        self.run_program(starts, how, wrap, window, cx);
    }

    /// Reads what a run left, once it is over.
    pub(super) fn read_coverage(&mut self, file: PathBuf, cx: &mut Context<Self>) {
        let Some(scan) = &self.scan else { return };
        let solution = scan.solution.path.clone();
        let projects = scan.solution.projects.iter().map(|project| project.dir().to_path_buf());
        let roots: Vec<_> = projects.chain([scan.solution.dir().to_path_buf()]).collect();
        let work = cx.background_spawn(async move { coverage::collect(&file, &roots) });
        cx.spawn(async move |this, cx| {
            let found = work.await;
            this.update(cx, |this, cx| {
                // Another solution may have been opened since.
                if this.scan.as_ref().is_none_or(|scan| scan.solution.path != solution) {
                    return;
                }
                match found {
                    Ok(report) => this.show_coverage(report, cx),
                    Err(error) => {
                        let notice = Notice::new(Group::Build, Level::Warning, "No coverage");
                        this.notify(notice.text(format!("{error:#}")), cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn show_coverage(&mut self, report: Report, cx: &mut Context<Self>) {
        self.coverage.take(report);
        self.coverage.hidden = false;
        for index in 0..self.documents.len() {
            self.mark_coverage(index);
        }
        self.show_panel(Panel::Coverage, cx);
    }

    /// Gives an open file its marks, if it is still what was measured.
    pub(super) fn mark_coverage(&self, index: usize) {
        let document = &self.documents[index];
        let changed = || std::fs::metadata(&document.path).and_then(|data| data.modified()).ok();
        let rows = self.coverage.report.files.get(&coverage::key(&document.path));
        let same = !document.dirty && self.coverage.since.zip(changed()).is_some_and(|(since, at)| at <= since);
        document.page.cover(rows.filter(|_| same).cloned().unwrap_or_default());
    }

    pub(super) fn clear_coverage(&mut self, cx: &mut Context<Self>) {
        self.coverage = Coverage { getting: self.coverage.getting.take(), ..Default::default() };
        for document in &self.documents {
            document.page.cover(Vec::new());
        }
        cx.notify();
    }

    pub(super) fn toggle_coverage(&mut self, _: &ToggleCoverageMarks, _: &mut Window, cx: &mut Context<Self>) {
        self.coverage.hidden = !self.coverage.hidden;
        cx.notify();
    }

    pub(super) fn render_coverage_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let idle = self.scan.is_some() && !self.busy() && self.coverage.getting.is_none();
        let any = !self.coverage.rows.is_empty();
        let button = |id, label, tooltip, enabled: bool| {
            Button::new(id).ghost().small().label(label).tooltip(tooltip).disabled(!enabled)
        };
        let marks = if self.coverage.hidden { "Show Marks" } else { "Hide Marks" };
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .pb_1()
            .child(
                button("cover-tests", "Cover Tests", "Run all tests with coverage", idle)
                    .on_click(cx.listener(|this, _, w, cx| this.cover(Task::CoverTests, None, w, cx))),
            )
            .child(
                button("cover-run", "Run with Coverage", "Run the program with coverage", idle)
                    .on_click(cx.listener(|this, _, w, cx| this.cover(Task::Cover, None, w, cx))),
            )
            .child(div().w(px(1.)).h(px(16.)).mx_1().bg(look::EDGE.rgb()))
            .child(
                button("cover-marks", marks, "The marks beside the code", any)
                    .on_click(cx.listener(|this, _, w, cx| this.toggle_coverage(&ToggleCoverageMarks, w, cx))),
            )
            .child(
                button("cover-clear", "Clear", "Forget what was measured", any)
                    .on_click(cx.listener(|this, _, _, cx| this.clear_coverage(cx))),
            )
    }

    pub(super) fn render_coverage(&self, cx: &Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        if self.coverage.rows.is_empty() {
            let text = "How much of the code runs appears here after a run with coverage";
            return div().p_3().text_sm().text_color(quiet).child(text).into_any_element();
        }
        // Wide enough for what stands in them.
        let percent = || div().flex_none().w(px(130.)).flex().items_center().gap(px(8.));
        let count = || div().flex_none().w(px(190.)).text_right();
        let title = div()
            .flex()
            .flex_none()
            .px_3()
            .pb(px(3.))
            .text_color(quiet)
            .child(div().flex_1().child("Symbol"))
            .child(percent().child("Coverage"))
            .child(count().child("Uncovered / Statements"));
        let (rows, folded, selected, this) =
            (self.coverage.rows.clone(), self.coverage.folded.clone(), self.coverage.selected.clone(), cx.entity());
        let list = uniform_list("coverage", rows.len(), move |range, _, cx| {
            let theme = cx.theme();
            let row = |i: usize| {
                let (node, this) = (rows[i].clone(), this.clone());
                let icon = match node.kind {
                    Kind::Solution => icons::SOLUTION,
                    Kind::Module => icons::MODULES,
                    Kind::Namespace => icons::NAMESPACE,
                    Kind::Type => icons::CLASS,
                    Kind::Method => icons::METHOD,
                };
                let inner = node.kind == Kind::Method;
                let arrow = if folded.contains(&node.key) { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN };
                let part = node.count.percent();
                let bar = div()
                    .w(px(64.))
                    .h(px(5.))
                    .rounded(px(2.))
                    .overflow_hidden()
                    .bg(look::UNCOVERED.rgb())
                    .child(div().h_full().w(relative(part as f32 / 100.)).bg(look::COVERED.rgb()));
                let left = node.count.total - node.count.covered;
                let key = node.key.clone();
                div()
                    .id(i)
                    .w_full()
                    .debug_selector(|| format!("coverage-row-{i}"))
                    .flex()
                    .items_center()
                    .px_3()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(selected.as_ref() == Some(&node.key), |line| line.bg(theme.list_active))
                    .hover(|line| line.bg(theme.list_hover))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .pl(px(18. * node.kind as usize as f32))
                            .child(
                                div().id("fold").flex_none().size(px(16.)).when(!inner, |place| {
                                    let this = this.clone();
                                    place.child(arrow).on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        this.update(cx, |this, cx| {
                                            this.coverage.fold(&key);
                                            cx.notify();
                                        })
                                    })
                                }),
                            )
                            .child(icon)
                            .child(node.name.clone()),
                    )
                    .child(percent().child(bar).child(format!("{part}%")))
                    .child(count().child(format!("{left} / {}", node.count.total)))
                    .on_click(move |event, window, cx| {
                        this.update(cx, |this, cx| {
                            this.coverage.selected = Some(node.key.clone());
                            match &node.place {
                                Some((path, row)) if inner || event.click_count() > 1 => {
                                    this.open_file(path, Some(Position::new(*row as u32, 0)), window, cx);
                                }
                                None if event.click_count() > 1 => this.coverage.fold(&node.key),
                                _ => {}
                            }
                            cx.notify();
                        })
                    })
            };
            range.map(row).collect()
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_sm()
            .child(title)
            .child(list.flex_1().min_h_0())
            .into_any_element()
    }
}
