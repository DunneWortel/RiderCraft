//! What a build says: a tree of the projects beside the text, whose places are links.

use std::time::Instant;

use super::*;
use crate::{
    build::{self, Part, Report},
    steps::{Build as What, Verb},
};

actions!([BuildProject, RebuildSolution, CleanSolution]);

/// The last build.
#[derive(Default)]
pub struct Builds {
    pub report: Option<Report>,
    began: Option<Instant>,
    /// Goes up with each build.
    number: usize,
    /// The projects whose problems are hidden.
    folded: HashSet<(PathBuf, Option<String>)>,
}

/// A row of the tree.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Whole,
    Part(usize),
    /// A problem of a part, or of none.
    Problem(Option<usize>, usize),
}

impl Builds {
    /// Something starts: a build if it has a title.
    pub fn start(&mut self, title: Option<String>, goes_on: bool, scan: Option<&Scan>) {
        self.number += 1;
        self.began = Some(Instant::now());
        match (title, &mut self.report) {
            (Some(title), Some(report)) if goes_on => report.go_on(title),
            (Some(title), _) => {
                let projects = scan.map(|scan| scan.solution.projects.iter().map(|one| one.path.clone()).collect());
                self.report = Some(Report::new(title, projects.unwrap_or_default()));
                self.folded.clear();
            }
            (None, _) if !goes_on => self.report = None,
            _ => {}
        }
    }

    pub fn read(&mut self, line: &str) {
        if let Some(report) = &mut self.report {
            report.read(line);
        }
    }

    pub fn rows(&self) -> Vec<Row> {
        let Some(report) = &self.report else { return Vec::new() };
        let mut rows = vec![Row::Whole];
        rows.extend((0..report.loose.len()).map(|at| Row::Problem(None, at)));
        for (index, part) in report.parts.iter().enumerate() {
            rows.push(Row::Part(index));
            if !self.folded.contains(&(part.project.clone(), part.framework.clone())) {
                rows.extend((0..part.problems.len()).map(|at| Row::Problem(Some(index), at)));
            }
        }
        rows
    }
}

fn state(done: Option<bool>) -> icons::Glyph {
    match done {
        Some(true) => icons::TEST_PASSED,
        Some(false) => icons::TEST_FAILED,
        None => icons::WAITING,
    }
}

impl Workspace {
    pub(super) fn start_build(&mut self, what: What, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return self.set_status("A task is already running", cx);
        }
        self.start_job(Task::Build, Work::Build(what), window, cx);
    }

    fn build_solution(&mut self, verb: Verb, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scan) = &self.scan else { return self.set_status("Open a solution first", cx) };
        let target = scan.solution.path.clone();
        self.start_build(What { verb, target, framework: None }, window, cx);
    }

    pub(super) fn rebuild_solution(&mut self, _: &RebuildSolution, window: &mut Window, cx: &mut Context<Self>) {
        self.build_solution(Verb::Rebuild, window, cx);
    }

    pub(super) fn clean_solution(&mut self, _: &CleanSolution, window: &mut Window, cx: &mut Context<Self>) {
        self.build_solution(Verb::Clean, window, cx);
    }

    /// Builds the project of what is selected in the explorer, if the keys go
    /// there, or of the file that is open.
    pub(super) fn build_project(&mut self, _: &BuildProject, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.documents.get(self.active).map(|document| document.path.clone());
        let chosen = match self.chosen_row(cx) {
            Some(files::Row::Project(path) | files::Row::File(path) | files::Row::Folder(path)) => Some(path),
            Some(files::Row::Need { project, .. }) => Some(project),
            _ => None,
        };
        let there = self.shown_tree().focus_handle(cx).contains_focused(window, cx);
        let path = if there { chosen.or(open) } else { open.or(chosen) };
        match path.and_then(|path| Some(self.project_of(&path)?.path.clone())) {
            Some(target) => self.start_build(What { target, ..What::default() }, window, cx),
            None => self.set_status("Select a project, or open a file of one", cx),
        }
    }

    /// Build, rebuild and clean for a row of the explorer.
    pub(super) fn build_items(&self, target: &Path, this: &Entity<Self>) -> Vec<Option<PopupMenuItem>> {
        let item = |verb: Verb| {
            let (this, target) = (this.clone(), target.to_path_buf());
            let item = PopupMenuItem::new(verb.name()).disabled(self.busy());
            Some(item.on_click(move |_, window, cx| {
                let what = What { verb, target: target.clone(), framework: None };
                this.update(cx, |this, cx| this.start_build(what, window, cx));
            }))
        };
        Verb::ALL.into_iter().map(item).collect()
    }

    /// Reads the log of a build that has ended, and removes it.
    pub(super) fn build_ended(&mut self, file: PathBuf, succeeded: bool, cx: &mut Context<Self>) {
        let (number, stopped) = (self.builds.number, self.stopped);
        let took = self.builds.began.map(|began| began.elapsed()).unwrap_or_default();
        if let Some(report) = &mut self.builds.report {
            report.finish(succeeded, stopped, took);
        }
        if self.scan.as_ref().is_some_and(|scan| scan.solution.is_unreal()) {
            return; // Only MSBuild writes a log.
        }
        let read = cx.background_spawn(async move {
            let built = build::read_log(&file);
            let _ = std::fs::remove_file(&file);
            built
        });
        cx.spawn(async move |this, cx| {
            let built = match read.await {
                Ok(built) => built,
                // The tree stays without times.
                Err(error) => return log::warn!("reading the build's log: {error:#}"),
            };
            this.update(cx, |this, cx| {
                if this.builds.number == number
                    && let Some(report) = &mut this.builds.report
                {
                    report.know(&built);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens a path as a build or a program printed it.
    pub(super) fn open_printed(&mut self, path: &Path, at: Position, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.scan.as_ref().map(|scan| scan.solution.dir().to_path_buf()).unwrap_or_default();
        self.open_file(&dir.join(path), Some(at), window, cx);
    }

    /// The text, with links where it names places in files.
    pub(super) fn render_output(&self, cx: &Context<Self>) -> UniformList {
        let (lines, this) = (self.output.clone(), cx.entity());
        let list = uniform_list("output", lines.len(), move |range, _, cx| {
            let style = HighlightStyle { color: Some(cx.theme().link), ..HighlightStyle::default() };
            let line = |i: usize| {
                let text = lines[i].clone();
                let links = build::links(&text);
                let row = div().px_3().whitespace_nowrap();
                if links.is_empty() {
                    return row.child(text);
                }
                let ranges: Vec<_> = links.iter().map(|link| link.range.clone()).collect();
                let styled = StyledText::new(text).with_highlights(ranges.iter().map(|range| (range.clone(), style)));
                let this = this.clone();
                row.child(InteractiveText::new(i, styled).on_click(ranges, move |at, window, cx| {
                    let link = &links[at];
                    let at = Position::new(link.line - 1, link.column - 1);
                    this.update(cx, |this, cx| this.open_printed(&link.path, at, window, cx));
                }))
                .debug_selector(|| format!("output-link-{i}"))
            };
            range.map(line).collect()
        });
        list.track_scroll(&self.output_scroll)
    }

    /// The tree beside the text, if the last thing done was a build.
    pub(super) fn render_build(&self, text: UniformList, cx: &Context<Self>) -> AnyElement {
        let rows = self.builds.rows();
        if rows.is_empty() {
            return text.into_any_element();
        }
        let this = cx.entity();
        let tree = uniform_list("build", rows.len(), move |range, _, cx| {
            range.map(|i| this.update(cx, |this, cx| this.render_build_row(i, &rows[i], cx))).collect()
        });
        let line = cx.theme().border;
        h_resizable("build-output")
            .child(resizable_panel().size(px(420.)).child(tree.size_full().text_sm()))
            .child(resizable_panel().child(div().size_full().border_l_1().border_color(line).child(text.size_full())))
            .into_any_element()
    }

    fn render_build_row(&self, i: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let Some(report) = &self.builds.report else { return div().into_any_element() };
        let quiet = cx.theme().muted_foreground;
        let hover = cx.theme().list_hover;
        let line = div()
            .id(i)
            .debug_selector(|| format!("build-row-{i}"))
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .whitespace_nowrap()
            .hover(move |row| row.bg(hover));
        let note = |errors, warnings, took: Option<Duration>| {
            let said = [build::counts(errors, warnings), took.map(build::time).unwrap_or_default()];
            let said: Vec<_> = said.into_iter().filter(|text| !text.is_empty()).collect();
            div().text_color(quiet).child(said.join(", "))
        };
        match *row {
            Row::Whole => {
                let said = match report.done {
                    _ if report.stopped => "stopped",
                    None => "running…",
                    Some(true) => "succeeded",
                    Some(false) => "failed",
                };
                line.child(state(report.done))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("{} {said}", report.title)))
                    .child(note(report.count(Severity::Error), report.count(Severity::Warning), report.took))
                    .into_any_element()
            }
            Row::Part(index) => {
                let part: &Part = &report.parts[index];
                let key = (part.project.clone(), part.framework.clone());
                let folded = self.builds.folded.contains(&key);
                let arrow = if folded { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN };
                let slot = div().w(px(16.)).flex_none().when(!part.problems.is_empty(), |slot| slot.child(arrow));
                line.pl(px(20.))
                    .child(slot)
                    .child(state(part.done))
                    .child(build::name(&part.project))
                    .children(part.framework.clone().map(|name| div().text_color(quiet).child(name)))
                    .child(note(part.count(Severity::Error), part.count(Severity::Warning), part.took))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.builds.folded.remove(&key) {
                            this.builds.folded.insert(key.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Row::Problem(of, at) => {
                let list = of.map_or(&report.loose, |index| &report.parts[index].problems);
                let problem = list[at].clone();
                let file = problem.path.file_name().unwrap_or_default().to_string_lossy();
                let place = format!("{file}:{}", problem.line);
                line.pl(px(if of.is_some() { 60. } else { 36. }))
                    .child(analysis::icon(problem.severity))
                    .child(format!("{}  {}", problem.code, problem.message))
                    .child(div().text_color(quiet).child(place))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_printed(&problem.path, analysis::place(&problem), window, cx)
                    }))
                    .into_any_element()
            }
        }
    }
}
