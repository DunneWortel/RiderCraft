//! A tab that shows how a file changed.

use gpui_kit::component::diff::{
    Diff, DiffChangeIndicator, DiffConflictResolution, DiffFile, DiffGutterMarker, DiffHunkSeparator, DiffLinePosition,
    DiffMode, DiffSide, DiffState,
};

use super::{refactor::Plan, versions::revert_part, *};
use crate::{
    git::{self, Change, Commit, Kind},
    local_history::Version,
};

actions!([NextChange, PreviousChange]);

/// How many lines around a change are shown when the rest is folded.
const AROUND: usize = 3;

/// What is compared.
#[derive(Clone, PartialEq)]
pub(super) enum Source {
    /// The file as it is now, with the last commit.
    Now(Change),
    /// The file in a commit, with the one before that.
    Then(Commit, Change),
    /// A file with conflicts, whose sides are chosen between.
    Merge(Change),
    /// The file as it is now, with a version from the local history.
    Kept(Change, Version),
    /// Files as they are, with what a refactoring would make of them.
    Planned(String),
}

impl Source {
    fn change(&self) -> Option<&Change> {
        match self {
            Self::Now(change) | Self::Then(_, change) | Self::Merge(change) | Self::Kept(change, _) => Some(change),
            Self::Planned(_) => None,
        }
    }
}

/// The two texts, without one that did not exist. An error says why it cannot be shown.
type Sides = Result<[Option<String>; 2], &'static str>;

pub(super) struct Compare {
    pub source: Source,
    pub state: Entity<DiffState>,
    pub sides: Option<Sides>,
    pub folded: bool,
    /// Where changes that can be taken back one by one are shown.
    parts: Vec<DiffGutterMarker>,
    plan: Option<Plan>,
    _read: gpui_kit::Task<()>,
    /// Shows anew how many conflicts are left.
    _chosen: Subscription,
}

impl Compare {
    fn title(&self) -> String {
        match &self.source {
            Source::Now(change) => format!("Diff {}", name_of(change)),
            Source::Then(commit, change) => format!("{} ({})", name_of(change), short(&commit.id)),
            Source::Merge(change) => format!("Merge {}", name_of(change)),
            Source::Kept(change, version) => format!("{} ({})", name_of(change), history::when(version.at as i64 / 1000)),
            Source::Planned(_) => "Preview".into(),
        }
    }
}

fn name_of(change: &Change) -> String {
    change.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

pub(super) fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}

/// A mark for each change, at its first line.
fn parts(file: &DiffFile, before: &str, after: &str) -> Vec<DiffGutterMarker> {
    let mark = |(i, hunk): (usize, git::Hunk)| {
        let (side, line) = match hunk.new.is_empty() {
            true => (DiffSide::Original, hunk.old.start),
            false => (DiffSide::Modified, hunk.new.start),
        };
        DiffGutterMarker::new(i, DiffLinePosition::new(file.path().clone(), side, line + 1)).with_label("Revert this change")
    };
    git::hunks(before, after).into_iter().enumerate().map(mark).collect()
}

fn decoded(bytes: Option<Vec<u8>>) -> Result<Option<String>, &'static str> {
    let decode = |bytes| document::decode(bytes).map(|(text, _)| text).map_err(|_| "This is not a text file");
    bytes.map(decode).transpose()
}

impl Workspace {
    pub(super) fn comparing(&self) -> bool {
        self.compare.is_some() && self.active == self.documents.len()
    }

    /// Shows a change in the tab for that, which there is one of.
    pub(super) fn show_change(&mut self, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        if self.compare.as_ref().is_none_or(|compare| compare.source != source) {
            let mode = if Settings::of(cx).side_by_side { DiffMode::Split } else { DiffMode::Unified };
            let folded = self.compare.as_ref().is_some_and(|compare| compare.folded);
            let lines = folded.then_some(AROUND);
            let state = cx.new(|cx| DiffState::new([], cx).with_mode(mode).with_context_lines(lines));
            let _read = gpui_kit::Task::ready(());
            if self.compare.is_none() {
                self.compare_here();
            }
            self.drop_plan(cx);
            let _chosen = cx.observe(&state, |_, _, cx| cx.notify());
            self.compare =
                Some(Compare { source, state, sides: None, folded, parts: Vec::new(), plan: None, _read, _chosen });
            self.reread_change(cx);
        }
        self.activate(self.documents.len(), window, cx);
    }

    /// Shows what a refactoring would change, until it is applied or closed.
    pub(super) fn compare_plan(
        &mut self,
        plan: Plan,
        title: String,
        files: Vec<DiffFile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mode = if Settings::of(cx).side_by_side { DiffMode::Split } else { DiffMode::Unified };
        let state = cx.new(|cx| DiffState::new(files, cx).with_mode(mode).with_context_lines(Some(AROUND)));
        let (_read, _chosen) = (gpui_kit::Task::ready(()), cx.observe(&state, |_, _, cx| cx.notify()));
        let (source, plan) = (Source::Planned(title), Some(plan));
        if self.compare.is_none() {
            self.compare_here();
        }
        self.compare = Some(Compare { source, state, sides: None, folded: true, parts: Vec::new(), plan, _read, _chosen });
        self.activate(self.documents.len(), window, cx);
    }

    /// Says that a refactoring that was only shown will not happen.
    fn drop_plan(&mut self, cx: &mut Context<Self>) {
        if let Some(plan) = self.compare.as_mut().and_then(|compare| compare.plan.take()) {
            self.set_status(plan.failed(), cx);
        }
    }

    pub(super) fn apply_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.compare.as_mut().and_then(|compare| compare.plan.take()) else { return };
        self.close_change(window, cx);
        self.carry(plan, window, cx);
    }

    /// Reads both sides again, and leaves the tab alone if they are the same.
    pub(super) fn reread_change(&mut self, cx: &mut Context<Self>) {
        let Some(compare) = &mut self.compare else { return };
        let source = compare.source.clone();
        let (repo, store) = (self.vcs.repo.clone(), self.versions.store.clone());
        if repo.is_none() && !matches!(source, Source::Kept(..)) {
            return;
        }
        let old = compare.sides.clone();
        let Some(change) = source.change().cloned() else { return };
        let read = cx.background_spawn(async move {
            let before = change.from.as_ref().unwrap_or(&change.path);
            let text = |at: &str, path: &Path| repo.as_ref().and_then(|repo| repo.text(at, path));
            let sides = match &source {
                Source::Merge(_) => [None, std::fs::read(&change.path).ok()],
                Source::Kept(_, version) => {
                    [store.and_then(|store| store.bytes(version).ok()), std::fs::read(&change.path).ok()]
                }
                Source::Now(_) | Source::Planned(_) => [text("HEAD", before), std::fs::read(&change.path).ok()],
                Source::Then(commit, _) => {
                    let parent = commit.parents.first();
                    [parent.and_then(|parent| text(parent, before)), text(&commit.id, &change.path)]
                }
            };
            let [before, after] = sides.map(decoded);
            let mut sides: Sides = before.and_then(|before| Ok([before, after?]));
            let mut conflicts = None;
            if let (Source::Merge(_), Ok([_, Some(text)])) = (&source, &sides) {
                match DiffFile::parse_conflicts(name_of(&change), text) {
                    Ok(file) => conflicts = Some(file).filter(|file| !file.conflicts().is_empty()),
                    Err(_) => sides = Err("The marks of the conflicts in this file are broken"),
                }
            }
            if old.as_ref() == Some(&sides) {
                return None;
            }
            let name = name_of(&change);
            let files = match &sides {
                _ if matches!(source, Source::Merge(_)) => conflicts.into_iter().collect(),
                Ok([before, after]) if before != after => {
                    DiffFile::parse(&git::patch(&name, before.as_deref(), after.as_deref())).unwrap_or_default()
                }
                _ => Vec::new(),
            };
            let parts = match (&source, &sides, files.first()) {
                (Source::Kept(..), Ok([Some(before), Some(after)]), Some(file)) => parts(file, before, after),
                _ => Vec::new(),
            };
            let language = document::language(&change.path);
            Some((sides, parts, files.into_iter().map(|file| file.with_language(language)).collect::<Vec<_>>()))
        });
        compare._read = cx.spawn(async move |this, cx| {
            let Some((sides, parts, files)) = read.await else { return };
            this.update(cx, |this, cx| {
                let Some(compare) = &mut this.compare else { return };
                (compare.sides, compare.parts) = (Some(sides), parts);
                compare.state.update(cx, |state, cx| state.set_files(files, cx));
                cx.notify();
            })
            .ok();
        });
    }

    /// Takes one side of every conflict that is shown.
    pub(super) fn choose_all(&mut self, how: DiffConflictResolution, cx: &mut Context<Self>) {
        let Some(compare) = &self.compare else { return };
        compare.state.update(cx, |state, cx| {
            let Some((name, many)) = state.files().first().map(|f| (f.path().clone(), f.conflicts().len())) else {
                return;
            };
            (0..many).for_each(|at| state.resolve_conflict(&name, at, Some(how), cx));
        });
    }

    /// Writes the file with the sides that were chosen, which ends its conflicts.
    pub(super) fn apply_merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Compare { source: Source::Merge(change), state, sides: Some(Ok([_, Some(old)])), .. }) = &self.compare
        else {
            return;
        };
        let Some(text) = state.read(cx).resolved_text(&name_of(change)) else { return };
        let (path, old, source) = (change.path.clone(), old.clone(), Source::Merge(change.clone()));
        let work = move |repo: &git::Repo| {
            let (now, format, stamp) = document::load(&path)?;
            let saved = now == old && document::save(&path, &text, format, stamp)?.is_some();
            anyhow::ensure!(saved, "The file was changed meanwhile. Choose again.");
            repo.resolved(&path)
        };
        let names = ("Resolving", "The conflict is not resolved");
        self.git_files(names, window, cx, work, move |this, (), window, cx| {
            if this.compare.as_ref().is_some_and(|compare| compare.source == source) {
                this.close_change(window, cx);
            }
        });
    }

    /// How a merge ends, above the file.
    fn render_merge(&self, compare: &Compare, cx: &mut Context<Self>) -> Option<Div> {
        let Source::Merge(change) = &compare.source else { return None };
        let state = compare.state.read(cx);
        let bar = div().flex().items_center().gap(px(6.));
        let Some(file) = state.files().first() else {
            // Such as when one side changed what the other deleted.
            compare.sides.as_ref()?;
            let side = |id, label, theirs| {
                let path = change.path.clone();
                Button::new(id).small().label(label).on_click(cx.listener(move |this, _, window, cx| {
                    this.close_change(window, cx);
                    this.resolve(path.clone(), theirs, window, cx);
                }))
            };
            let path = change.path.clone();
            return Some(bar.child(side("yours", "Accept Yours", false)).child(side("theirs", "Accept Theirs", true)).child(
                Button::new("as-is").small().label("Keep as It Is").on_click(cx.listener(move |this, _, window, cx| {
                    this.close_change(window, cx);
                    this.mark_resolved(path.clone(), window, cx);
                })),
            ));
        };
        let left = (0..file.conflicts().len()).filter(|at| state.conflict_resolution(file.path(), *at).is_none());
        let left = left.count();
        let all = |id, label, how| {
            Button::new(id).small().label(label).on_click(cx.listener(move |this, _, _, cx| this.choose_all(how, cx)))
        };
        Some(
            bar.child(div().text_color(cx.theme().muted_foreground).child(match left {
                0 => "All conflicts are resolved".to_string(),
                left => format!("{} left", super::vcs::count(left, "conflict")),
            }))
            .child(all("all-current", "Accept All Current", DiffConflictResolution::Current))
            .child(all("all-incoming", "Accept All Incoming", DiffConflictResolution::Incoming))
            .child(
                Button::new("apply-merge")
                    .small()
                    .primary()
                    .label("Apply")
                    .disabled(left > 0)
                    .on_click(cx.listener(|this, _, window, cx| this.apply_merge(window, cx))),
            ),
        )
    }

    pub(super) fn close_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.comparing();
        let active = self.leave(self.documents.len());
        self.drop_plan(cx);
        self.compare = None;
        self.active = active;
        self.settle();
        if shown {
            self.activate(active, window, cx);
        }
        cx.notify();
    }

    pub(super) fn next_change(&mut self, _: &NextChange, window: &mut Window, cx: &mut Context<Self>) {
        self.step_change(true, window, cx);
    }

    pub(super) fn previous_change(&mut self, _: &PreviousChange, window: &mut Window, cx: &mut Context<Self>) {
        self.step_change(false, window, cx);
    }

    fn step_change(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        match &self.compare {
            Some(compare) if self.comparing() => compare.state.update(cx, |state, cx| match forward {
                true => state.next_change(cx),
                false => state.previous_change(cx),
            }),
            _ => self.go_to_hunk(forward, window, cx),
        }
    }

    /// Opens the file itself, at a line counted from 1.
    fn open_changed(&mut self, line: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(change) = self.compare.as_ref().and_then(|compare| compare.source.change()) else { return };
        let path = change.path.clone();
        if !path.exists() {
            return self.set_status(format!("{} no longer exists", path.display()), cx);
        }
        let at = line.map(|line| Position::new(line.saturating_sub(1) as u32, 0));
        self.open_file(&path, at, window, cx);
    }

    pub(super) fn render_change_tab(&self, shown: bool, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let compare = self.compare.as_ref()?;
        let tab = chosen_tab(false).id("change");
        Some(
            self.draggable(tab, self.documents.len(), compare.title(), cx)
                .debug_selector(|| "tab-change".into())
                .gap(px(5.))
                .pl(px(7.))
                .pr(px(2.))
                .map(|tab| match shown {
                    true => lit(tab, self.comparing()),
                    false => tab.hover(|tab| tab.bg(look::FRAME.rgb())),
                })
                .on_click(cx.listener(|this, _, w, cx| this.activate(this.documents.len(), w, cx)))
                .child(icons::DIFF)
                .child(div().pt(px(1.)).child(compare.title()))
                .child(
                    frame::tool("close-change", icons::CLOSE, 18., keymap::tip("Close", &CloseTab, cx), true)
                        .ml(px(-3.))
                        .rounded(px(4.))
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_change(window, cx);
                        })),
                ),
        )
    }

    pub(super) fn render_change(&self, compare: &Compare, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let split = compare.state.read(cx).mode() == DiffMode::Split;
        let folded = compare.folded;
        let change = compare.source.change();
        let path = change.map(|change| self.within(&change.path)).unwrap_or_default();
        let about = match &compare.source {
            Source::Now(_) => format!("Last commit  →  Your version   {path}"),
            Source::Then(commit, _) => {
                let parent = commit.parents.first().map(|parent| short(parent).to_string());
                format!("{}  →  {}   {path}", parent.unwrap_or_default(), short(&commit.id))
            }
            Source::Merge(_) => path,
            Source::Kept(_, version) => {
                format!("{}, {}  →  Your version   {path}", version.why, history::when(version.at as i64 / 1000))
            }
            Source::Planned(title) => {
                let count = compare.state.read(cx).files().len();
                format!("{title}: {}", super::vcs::count(count, "file"))
            }
        };
        let (planned, merged) = (change.is_none(), matches!(compare.source, Source::Merge(_)));
        let hunks = match &compare.sides {
            Some(Ok(_)) if !merged => {
                let state = compare.state.read(cx);
                state.files().first().map(|file| (file.additions(), file.deletions()))
            }
            _ => None,
        };
        let decide = planned.then(|| {
            div()
                .flex()
                .gap(px(6.))
                .child(Button::new("apply-plan").small().primary().label("Apply").on_click(
                    cx.listener(|this, _, window, cx| this.apply_plan(window, cx)),
                ))
                .child(Button::new("cancel-plan").small().label("Cancel").on_click(
                    cx.listener(|this, _, window, cx| this.close_change(window, cx)),
                ))
        });
        let step = |id, icon, tooltip, forward| {
            button(id, icon, tooltip)
                .on_click(cx.listener(move |this, _, window, cx| this.step_change(forward, window, cx)))
        };
        let bar = div()
            .flex_none()
            .h(px(34.))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(2.))
            .text_sm()
            .border_b_1()
            .border_color(look::FRAME.rgb())
            .child(step("change-before", icons::UP, keymap::tip("Previous difference", &PreviousChange, cx), false))
            .child(step("change-after", icons::DOWN, keymap::tip("Next difference", &NextChange, cx), true))
            .when(!planned, |bar| {
                bar.child(
                    button("change-source", icons::EDIT, "Jump to source")
                        .on_click(cx.listener(|this, _, window, cx| this.open_changed(None, window, cx))),
                )
            })
            .child(
                button("change-split", icons::SPLIT, "Side by side").selected(split).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let Some(compare) = &this.compare else { return };
                        let mode = if split { DiffMode::Unified } else { DiffMode::Split };
                        compare.state.update(cx, |state, cx| state.set_mode(mode, cx));
                        cx.notify();
                    },
                )),
            )
            .child(
                button("change-fold", icons::FOLD, "Fold what is unchanged").selected(folded).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let Some(compare) = &mut this.compare else { return };
                        compare.folded = !folded;
                        let lines = compare.folded.then_some(AROUND);
                        compare.state.update(cx, |state, cx| state.set_context_lines(lines, cx));
                        cx.notify();
                    },
                )),
            )
            .child(
                div()
                    .ml(px(10.))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(quiet)
                    .child(about),
            )
            .children(decide)
            .children(self.render_merge(compare, cx))
            .children(self.render_kept(compare, cx))
            .children(hunks.map(|(added, removed)| {
                div()
                    .flex()
                    .gap(px(6.))
                    .px(px(6.))
                    .child(div().text_color(look::ADDED.rgb()).child(format!("+{added}")))
                    .child(div().text_color(look::CONFLICT.rgb()).child(format!("−{removed}")))
            }));
        let said = |text: &'static str| {
            div().size_full().flex().items_center().justify_center().text_color(quiet).child(text).into_any_element()
        };
        let body = match &compare.sides {
            None if planned => look::code(div(), cx)
                .size_full()
                .child(
                    Diff::new(&compare.state)
                        .hunk_separator(DiffHunkSeparator::LineInfo)
                        .change_indicator(DiffChangeIndicator::Bars),
                )
                .into_any_element(),
            None => said("Reading…"),
            Some(Err(why)) => said(why),
            Some(Ok([None, None])) => said("The file does not exist here"),
            Some(Ok([before, after])) if before == after => said("Contents are identical"),
            Some(Ok(_)) if merged && compare.state.read(cx).files().is_empty() => {
                said("No conflicts are marked in this file")
            }
            // Such as a new file without text.
            Some(Ok(_)) if compare.state.read(cx).files().is_empty() => said("The file is empty"),
            Some(Ok([_, after])) => {
                let this = cx.entity().downgrade();
                let reverted = this.clone();
                let exists = after.is_some();
                let there = exists && change.is_some_and(|change| change.kind != Kind::Deleted);
                look::code(div(), cx)
                    .size_full()
                    .child(
                        Diff::new(&compare.state)
                            .header_visible(false)
                            .hunk_separator(DiffHunkSeparator::LineInfo)
                            .change_indicator(DiffChangeIndicator::Bars)
                            .gutter_markers(compare.parts.clone())
                            .render_gutter_marker(move |marker, _, _| match marker.id() {
                                ElementId::Integer(part) => {
                                    revert_part(reverted.clone(), *part as usize).into_any_element()
                                }
                                _ => div().into_any_element(),
                            })
                            .on_line_click(move |at: &DiffLinePosition, click, window, cx| {
                                if click.click_count() == 2 && there && at.side() == DiffSide::Modified {
                                    let line = at.line();
                                    this.update(cx, |this, cx| this.open_changed(Some(line), window, cx)).ok();
                                }
                            }),
                    )
                    .into_any_element()
            }
        };
        div()
            .id("compare")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(bar)
            .child(div().flex_1().min_h_0().child(body))
    }

    /// A path from the repository's folder, or the solution's.
    pub(super) fn within(&self, path: &Path) -> String {
        let root = self.vcs.repo.as_ref().map(|repo| &*repo.root);
        root.and_then(|root| path.strip_prefix(root).ok()).unwrap_or(path).display().to_string()
    }
}
