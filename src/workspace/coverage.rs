//! The panel that says how much of the code ran, and the marks beside it.

use std::{collections::HashSet, path::PathBuf, rc::Rc, sync::Arc, time::SystemTime};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::Position,
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Level, Notice, Panel, Task, Workspace, preferences, terminal::How};
use crate::{
    configuration::Configuration,
    coverage::{self, Filter, Kind, Measured, Node, Report, SWITCHES},
    debug::Launch,
    icons, look,
    settings::{Group, Settings},
};

actions!([RunWithCoverage, CoverTests, ToggleCoverageMarks, OpenCoverage, ExportCobertura, ExportCoveragePage]);

const ASK: &str = "Coverage is measured with Microsoft's dotnet-coverage, which is not installed yet. It comes from \
nuget.org, takes about 95 MB, and is under Microsoft's licence: https://aka.ms/dotnet-coverage. RiderCraft turns \
its usage data off.\n\nBy downloading it you accept that licence.";

#[derive(Default)]
pub(super) struct Coverage {
    /// All that is known, also what the filter leaves out.
    measured: Arc<Measured>,
    filter: Filter,
    /// What the filter keeps.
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
    fn sift(&mut self) {
        let report = self.measured.sifted(&self.filter).report();
        // What the last report had folded stays so. What is new shows its types.
        let known: HashSet<String> = self.report.nodes.iter().map(|node| node.key.clone()).collect();
        let new = report.nodes.iter().filter(|node| node.kind == Kind::Type && !known.contains(&node.key));
        self.folded.extend(new.map(|node| node.key.clone()));
        self.report = report;
        self.arrange();
    }

    /// A pattern for the selected row, or for the type of a method.
    fn pattern(&self) -> Option<String> {
        let parts: Vec<&str> = self.selected.as_ref()?.splitn(6, '/').skip(2).collect();
        Some(match parts[..] {
            [assembly] => format!("assembly:{assembly}"),
            [_, space] => format!("namespace:{space}"),
            [_, "", class, ..] => format!("type:{class}"),
            [_, space, class, ..] => format!("type:{space}.{class}"),
            _ => return None,
        })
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
        let since = self.coverage.began.unwrap_or_else(SystemTime::now);
        self.take_coverage(cx, move |roots| (vec![coverage::collect(&file, roots).map(|found| (found, since))], None));
    }

    /// Asks for files with results, and shows them together.
    pub(super) fn open_coverage(&mut self, _: &OpenCoverage, _: &mut Window, cx: &mut Context<Self>) {
        if self.scan.is_none() {
            return self.set_status("Open a solution first", cx);
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Open coverage results".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            this.update(cx, |this, cx| {
                this.set_status("Reading coverage results…", cx);
                this.take_coverage(cx, move |roots| {
                    let tool = coverage::installed();
                    let read = |path: &PathBuf| {
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        coverage::open(path, roots, tool.as_deref()).map_err(|error| anyhow::anyhow!("{name}: {error:#}"))
                    };
                    let all: Vec<_> = paths.iter().map(read).collect();
                    let good = all.iter().filter(|result| result.is_ok()).count();
                    (all, Some(format!("{good} of {} files with coverage opened", paths.len())))
                });
            })
            .ok();
        })
        .detach();
    }

    /// Reads results, puts them together, also with those there are if that
    /// is chosen, and shows them.
    fn take_coverage(
        &mut self,
        cx: &mut Context<Self>,
        read: impl FnOnce(&[PathBuf]) -> (Vec<anyhow::Result<(Measured, SystemTime)>>, Option<String>) + Send + 'static,
    ) {
        let Some(scan) = &self.scan else { return };
        let solution = scan.solution.path.clone();
        let projects = scan.solution.projects.iter().map(|project| project.dir().to_path_buf());
        let roots: Vec<_> = projects.chain([scan.solution.dir().to_path_buf()]).collect();
        let merges = Settings::of(cx).coverage_merge && !self.coverage.measured.is_empty();
        let old = self.coverage.since.filter(|_| merges).map(|since| (self.coverage.measured.clone(), since));
        let work = cx.background_spawn(async move {
            let (all, status) = read(&roots);
            let (mut parts, mut errors) = (Vec::new(), Vec::new());
            for result in all {
                match result {
                    Ok(part) => parts.push(part),
                    Err(error) => errors.push(format!("{error:#}")),
                }
            }
            if !parts.is_empty() {
                parts.extend(old.map(|(old, since)| (Measured::clone(&old), since)));
            }
            ((!parts.is_empty()).then(|| coverage::join(parts)), errors, status)
        });
        cx.spawn(async move |this, cx| {
            let (found, errors, status) = work.await;
            this.update(cx, |this, cx| {
                // Another solution may have been opened since.
                if this.scan.as_ref().is_none_or(|scan| scan.solution.path != solution) {
                    return;
                }
                if let Some((measured, since)) = found {
                    this.show_coverage(measured, since, cx);
                }
                if let Some(status) = status {
                    this.set_status(status, cx);
                }
                if !errors.is_empty() {
                    let notice = Notice::new(Group::Build, Level::Warning, "No coverage");
                    this.notify(notice.text(errors.join("\n")), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn show_coverage(&mut self, measured: Measured, since: SystemTime, cx: &mut Context<Self>) {
        self.coverage.filter = filter(cx);
        (self.coverage.measured, self.coverage.since) = (Arc::new(measured), Some(since));
        self.coverage.sift();
        self.coverage.hidden = false;
        for index in 0..self.documents.len() {
            self.mark_coverage(index);
        }
        self.show_panel(Panel::Coverage, cx);
    }

    /// Lists again what counts, if that changed in the settings.
    pub(super) fn sift_coverage(&mut self, cx: &mut Context<Self>) {
        let filter = filter(cx);
        if self.coverage.filter == filter {
            return;
        }
        self.coverage.filter = filter;
        self.coverage.sift();
        for index in 0..self.documents.len() {
            self.mark_coverage(index);
        }
        cx.notify();
    }

    /// Adds a pattern to the settings, or takes it away if it is there.
    pub(super) fn filter_coverage(&mut self, only: bool, pattern: &str, cx: &mut Context<Self>) {
        let mut settings = Settings::of(cx).clone();
        let text = if only { &mut settings.coverage_only } else { &mut settings.coverage_leave };
        let mut all: Vec<&str> = coverage::split(text).collect();
        let before = all.len();
        all.retain(|other| *other != pattern);
        if all.len() == before {
            all.push(pattern);
        }
        *text = all.join("; ");
        settings.set(cx);
        self.sift_coverage(cx);
    }

    fn merge_coverage(&mut self, cx: &mut Context<Self>) {
        let mut settings = Settings::of(cx).clone();
        settings.coverage_merge = !settings.coverage_merge;
        settings.set(cx);
        cx.notify();
    }

    /// Writes what is listed to a file, as a page or as Cobertura.
    pub(super) fn export_coverage(&mut self, page: bool, cx: &mut Context<Self>) {
        let (Some(scan), false) = (&self.scan, self.coverage.rows.is_empty()) else {
            return self.set_status("There is no coverage to export", cx);
        };
        let root = scan.solution.dir().to_path_buf();
        let title = scan.solution.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let since = self.coverage.since.unwrap_or_else(SystemTime::now);
        let (measured, filter) = (self.coverage.measured.clone(), self.coverage.filter.clone());
        let name = if page { "coverage.html" } else { "coverage.cobertura.xml" };
        let asked = cx.prompt_for_new_path(&root, Some(name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = asked.await else { return };
            let into = path.clone();
            let work = cx.background_spawn(async move {
                let measured = measured.sifted(&filter);
                std::fs::write(into, if page { measured.page(&title, &root, since) } else { measured.cobertura(&root, since) })
            });
            let done = work.await;
            this.update(cx, |this, cx| match done {
                Ok(()) => this.set_status(format!("{} was written", path.display()), cx),
                Err(error) => this.failed("The coverage was not written", &error.into(), cx),
            })
            .ok();
        })
        .detach();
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
        let known = !self.coverage.measured.is_empty();
        let settings = Settings::of(cx);
        let merges = settings.coverage_merge;
        let texts = [(true, "Only", &settings.coverage_only), (false, "Without", &settings.coverage_leave)];
        let patterns: Vec<(bool, String, String)> = texts
            .into_iter()
            .flat_map(|(only, word, text)| {
                coverage::split(text).map(move |pattern| (only, format!("{word} {pattern}"), pattern.to_string()))
            })
            .collect();
        let (chosen, filtered, this) = (self.coverage.pattern(), !patterns.is_empty(), cx.entity());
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
            .child(
                button("cover-merge", "Merge Runs", "Add new runs and files to the results, instead of replacing them", true)
                    .debug_selector(|| "cover-merge".into())
                    .selected(merges)
                    .on_click(cx.listener(|this, _, _, cx| this.merge_coverage(cx))),
            )
            .child(div().w(px(1.)).h(px(16.)).mx_1().bg(look::EDGE.rgb()))
            .child(
                button("cover-open", "Open…", "Open files with results: Cobertura, or of dotnet-coverage", self.scan.is_some())
                    .on_click(cx.listener(|this, _, w, cx| this.open_coverage(&OpenCoverage, w, cx))),
            )
            .child(button("cover-export", "Export", "Write what is listed to a file", any).dropdown_caret(true).dropdown_menu(
                |menu, _, _| {
                    menu.menu("Cobertura XML…", Box::new(ExportCobertura)).menu("HTML…", Box::new(ExportCoveragePage))
                },
            ))
            .child(
                button("cover-filter", "Filter", "What counts", true)
                    .selected(filtered)
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, _| {
                        let toggle = |label: String, only: bool, pattern: String, on: bool| {
                            let this = this.clone();
                            PopupMenuItem::new(label).checked(on).on_click(move |_, _, cx| {
                                this.update(cx, |this, cx| this.filter_coverage(only, &pattern, cx))
                            })
                        };
                        let mut menu = menu;
                        if let Some(chosen) = &chosen {
                            menu = menu
                                .item(toggle(format!("Leave Out {chosen}"), false, chosen.clone(), false))
                                .item(toggle(format!("Only Count {chosen}"), true, chosen.clone(), false))
                                .separator();
                        }
                        for (only, label, pattern) in &patterns {
                            menu = menu.item(toggle(label.clone(), *only, pattern.clone(), true));
                        }
                        let this = this.clone();
                        menu.item(PopupMenuItem::new("Patterns…").on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| this.show_settings_page(preferences::COVERAGE, window, cx))
                        }))
                    }),
            )
            .child(div().w(px(1.)).h(px(16.)).mx_1().bg(look::EDGE.rgb()))
            .child(
                button("cover-marks", marks, "The marks beside the code", any)
                    .on_click(cx.listener(|this, _, w, cx| this.toggle_coverage(&ToggleCoverageMarks, w, cx))),
            )
            .child(
                button("cover-clear", "Clear", "Forget what was measured", known)
                    .on_click(cx.listener(|this, _, _, cx| this.clear_coverage(cx))),
            )
    }

    pub(super) fn render_coverage(&self, cx: &Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        if self.coverage.rows.is_empty() {
            let text = match self.coverage.measured.is_empty() {
                true => "How much of the code runs appears here after a run with coverage",
                false => "The filter leaves out all that was measured",
            };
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

fn filter(cx: &App) -> Filter {
    let settings = Settings::of(cx);
    Filter::new(&settings.coverage_only, &settings.coverage_leave)
}
