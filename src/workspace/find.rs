//! The panel that finds text in all files.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Entity, FontWeight, HighlightStyle, PromptButton, PromptLevel, ScrollStrategy, SharedString, StyledText,
    Subscription, Task, UniformList, UniformListScrollHandle, Window, actions, div, px,
    uniform_list,
};

use super::{Panel, Workspace, refactor::Report};
use crate::{
    look,
    find::{self, Found, MAX_MATCHES, Match, Query, Replacement},
    mask::Mask,
    search,
    solution::Scan,
};

actions!([FindInFiles, ReplaceInFiles, ReplaceAll, NextMatch, PreviousMatch, LeaveFind]);

/// How long typing has to pause before the files are read.
const DELAY: Duration = Duration::from_millis(200);

/// Where to search.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Scope {
    #[default]
    Solution,
    Project(PathBuf),
    /// The files of the solution below it.
    Folder(PathBuf),
}

impl Scope {
    fn paths(&self, scan: &Scan) -> Vec<PathBuf> {
        match self {
            Self::Solution => search::paths(scan),
            Self::Project(path) => search::paths_of(scan, path),
            Self::Folder(dir) => search::paths(scan).into_iter().filter(|path| path.starts_with(dir)).collect(),
        }
    }

    fn name(&self, base: &Path) -> String {
        match self {
            Self::Solution => "Whole Solution".into(),
            Self::Project(path) => path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            Self::Folder(dir) => {
                let inside = dir.strip_prefix(base).ok().filter(|inside| !inside.as_os_str().is_empty());
                inside.unwrap_or(dir).to_string_lossy().into_owned()
            }
        }
    }
}

pub struct Find {
    pub input: Entity<InputState>,
    /// The names of the files to search, and what was last there.
    mask: Entity<InputState>,
    masked: String,
    pub scope: Scope,
    /// What to put in place of the matches, and whether that is shown.
    with: Entity<InputState>,
    replacing: bool,
    /// Not every match is in the list.
    more: bool,
    /// What was last searched for.
    query: Query,
    pub list: Rc<Vec<Match>>,
    pub selected: usize,
    pub summary: SharedString,
    pub scroll: UniformListScrollHandle,
    searching: bool,
    /// Enter was pressed before the search was done.
    open_first: bool,
    _task: Task<()>,
    _asking: Task<()>,
    _events: [Subscription; 2],
}

/// Stops a search on other threads when its task is dropped.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

impl Find {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in files"));
        let events = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            // Enter also counts as a change, of nothing.
            InputEvent::Change if this.find.input.read(cx).value() == this.find.query.text => {}
            InputEvent::Change => this.find_text(DELAY, window, cx),
            InputEvent::PressEnter { .. } if this.find.searching => this.find.open_first = true,
            InputEvent::PressEnter { .. } => this.open_match(this.find.selected, window, cx),
            _ => {}
        });
        let mask = cx.new(|cx| InputState::new(window, cx).placeholder("File mask: *.cs, !*.g.cs"));
        let masks = cx.subscribe_in(&mask, window, |this, _, event, window, cx| match event {
            InputEvent::Change if this.find.mask.read(cx).value() == this.find.masked => {}
            InputEvent::Change => this.find_text(DELAY, window, cx),
            InputEvent::PressEnter { .. } if this.find.searching => this.find.open_first = true,
            InputEvent::PressEnter { .. } => this.open_match(this.find.selected, window, cx),
            _ => {}
        });
        Self {
            input,
            mask,
            masked: String::new(),
            scope: Scope::default(),
            with: cx.new(|cx| InputState::new(window, cx).placeholder("Replace with")),
            replacing: false,
            more: false,
            query: Query::default(),
            list: Rc::default(),
            selected: 0,
            summary: SharedString::default(),
            scroll: UniformListScrollHandle::new(),
            searching: false,
            open_first: false,
            _task: Task::ready(()),
            _asking: Task::ready(()),
            _events: [events, masks],
        }
    }

    #[cfg(test)]
    pub fn set_regex(&mut self) {
        self.query.regex = true;
    }

    #[cfg(test)]
    pub fn set_replacement(&mut self, text: &str, window: &mut Window, cx: &mut Context<Workspace>) {
        self.with.update(cx, |input, cx| input.set_value(text.to_string(), window, cx));
    }

    #[cfg(test)]
    pub fn set_mask(&mut self, text: &str, window: &mut Window, cx: &mut Context<Workspace>) {
        self.mask.update(cx, |mask, cx| {
            mask.select_all(window, cx);
            mask.replace(text.to_string(), window, cx);
        });
    }

    /// Forgets what was found.
    pub fn clear(&mut self) {
        self.show(Rc::default(), "");
        self._task = Task::ready(());
    }

    fn show(&mut self, list: Rc<Vec<Match>>, summary: impl Into<SharedString>) {
        self.list = list;
        self.summary = summary.into();
        self.selected = 0;
        self.searching = false;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }
}

impl Workspace {
    pub(super) fn find_in_files(&mut self, _: &FindInFiles, window: &mut Window, cx: &mut Context<Self>) {
        self.show_find(false, window, cx);
    }

    pub(super) fn replace_in_files(
        &mut self,
        _: &ReplaceInFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_find(true, window, cx);
    }

    /// Opens the panel to search only there.
    pub(super) fn find_in(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        self.find.scope = scope;
        self.show_find(false, window, cx);
    }

    fn show_find(&mut self, replacing: bool, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let selected = self.documents.get(self.active).map(|document| {
            let editor = document.editor.read(cx);
            editor.text().slice(editor.selected_range()).to_string()
        });
        self.panel = Some(Panel::Find);
        self.find.replacing = replacing;
        self.find.input.update(cx, |input, cx| {
            if let Some(text) = selected.filter(|text| !text.is_empty() && !text.contains('\n')) {
                input.set_value(text, window, cx);
            }
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        // Also with the same text: the files may have changed.
        self.find_text(Duration::ZERO, window, cx);
    }

    /// After files were changed.
    pub(super) fn find_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find.list.is_empty() {
            self.find_text(Duration::ZERO, window, cx);
        }
    }

    /// Asks before replacing: only open files can undo it.
    pub(super) fn replace_all(&mut self, _: &ReplaceAll, window: &mut Window, cx: &mut Context<Self>) {
        let find = &self.find;
        if !find.replacing || find.searching || find.list.is_empty() || window.has_active_dialog(cx) {
            return;
        }
        if find.more {
            return self.set_status("Too many matches to replace at once: narrow the search", cx);
        }
        let Ok(pattern) = find.query.pattern() else { return };
        let list = find.list.clone();
        let with = Replacement { text: find.with.read(cx).value().to_string(), groups: find.query.regex };
        let count = count(list.len(), "match", "es");
        let files = self::count(list.chunk_by(|a, b| a.path == b.path).count(), "file", "s");
        let question = if with.text.is_empty() {
            format!("Remove {count} in {files}?")
        } else {
            format!("Replace {count} in {files} with “{}”?", with.text)
        };
        let answer = self.prompt(
            PromptLevel::Warning,
            "Replace All",
            Some(&format!("{question}\nFiles that are not open are changed on disk, without undo.")),
            &[PromptButton::ok("Replace"), PromptButton::cancel("Cancel")],
            window,
            cx,
        );
        self.find._asking = cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| this.replace(&list, pattern, with, &count, window, cx))
                    .ok();
            }
        });
    }

    fn replace(
        &mut self,
        list: &[Match],
        pattern: regex::Regex,
        with: Replacement,
        count: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (list, open) = (list.to_vec(), self.texts(cx));
        let edits = cx.background_spawn(async move {
            find::replace(&list, &open, &pattern, &with).map(|edits| Some(edits).filter(|e| !e.files.is_empty()))
        });
        let report = Report {
            done: format!("Replaced {count}"),
            failed: "Nothing was replaced",
            refused: "The matches are like that already".into(),
            ..Default::default()
        };
        self.carry_out(edits, report, window, cx);
    }

    /// Searches after `delay`, in place of any search that still runs.
    fn find_text(&mut self, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        self.find.open_first = false;
        self.find.searching = false;
        self.find.query.text = self.find.input.read(cx).value().to_string();
        self.find.masked = self.find.mask.read(cx).value().to_string();
        if self.find.query.text.is_empty() {
            return self.find.clear();
        }
        let Some(scan) = &self.scan else {
            self.find.clear();
            self.find.summary = "Open a solution first".into();
            return;
        };
        let pattern = match self.find.query.pattern() {
            Ok(pattern) => pattern,
            Err(error) => {
                self.find.clear();
                self.find.summary = format!("Not a valid pattern: {error}").into();
                return;
            }
        };
        let mask = Mask::new(&self.find.masked);
        let mut paths = self.find.scope.paths(scan);
        paths.retain(|path| mask.takes(path));
        self.find.searching = true;
        let stop = StopOnDrop(Arc::default());
        self.find._task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            // Read now, not when the typing began.
            let Ok(open) = this.read_with(cx, |this, cx| this.texts(cx)) else { return };
            let stopped = stop.0.clone();
            let found = cx.background_spawn(async move {
                let files: Vec<_> = paths
                    .into_iter()
                    .map(|path| {
                        let text = open.iter().find(|(open, _)| *open == path);
                        let text = text.map(|(_, text)| text.clone());
                        (path, text)
                    })
                    .collect();
                find::find(&files, &pattern, &stopped)
            });
            let found = found.await;
            this.update_in(cx, |this, window, cx| {
                let summary = summary(&found);
                this.find.more = found.more;
                this.find.show(Rc::new(found.list), summary);
                if std::mem::take(&mut this.find.open_first) {
                    this.open_match(0, window, cx);
                }
                cx.notify();
            })
            .ok();
            drop(stop);
        });
    }

    pub(super) fn open_match(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(found) = self.find.list.get(index).cloned() {
            self.find.selected = index;
            self.open_file(&found.path, Some(found.at), window, cx);
        }
    }

    pub(super) fn next_match(&mut self, _: &NextMatch, _: &mut Window, cx: &mut Context<Self>) {
        self.select_match(self.find.selected + 1, cx);
    }

    pub(super) fn previous_match(&mut self, _: &PreviousMatch, _: &mut Window, cx: &mut Context<Self>) {
        self.select_match(self.find.selected.saturating_sub(1), cx);
    }

    fn select_match(&mut self, index: usize, cx: &mut Context<Self>) {
        self.find.selected = index.min(self.find.list.len().saturating_sub(1));
        self.find.scroll.scroll_to_item(self.find.selected, ScrollStrategy::Center);
        cx.notify();
    }

    pub(super) fn leave_find(&mut self, _: &LeaveFind, window: &mut Window, cx: &mut Context<Self>) {
        match self.documents.get(self.active) {
            Some(document) => document.editor.update(cx, |editor, cx| editor.focus(window, cx)),
            None => self.focus.focus(window, cx),
        }
    }

    /// The button that says where to search, with a menu of what else there is.
    fn render_scope(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let now = self.find.scope.clone();
        let mut scopes = vec![Scope::Solution];
        let mut base = PathBuf::new();
        if let Some(scan) = &self.scan {
            base = scan.solution.dir().to_path_buf();
            scopes.extend(scan.solution.projects.iter().map(|project| Scope::Project(project.path.clone())));
        }
        let open = self.documents.get(self.active).and_then(|open| open.path.parent());
        scopes.extend(open.map(|dir| Scope::Folder(dir.to_path_buf())));
        if !scopes.contains(&now) {
            scopes.push(now.clone());
        }
        let this = cx.entity();
        let label = now.name(&base);
        Button::new("find-scope").ghost().small().label(label).tooltip("Where to search").dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                scopes.iter().fold(menu, |menu, scope| {
                    let (this, chosen) = (this.clone(), scope.clone());
                    let menu = if matches!(scope, Scope::Folder(_)) { menu.separator() } else { menu };
                    let item = PopupMenuItem::new(scope.name(&base)).checked(*scope == now);
                    menu.item(item.on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| {
                            this.find.scope = chosen.clone();
                            this.find_text(Duration::ZERO, window, cx);
                        });
                    }))
                })
            },
        )
    }

    /// The row with the text to find and its switches.
    pub(super) fn render_find(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        type Switch = fn(&mut Query) -> &mut bool;
        let switch = |id, label, tooltip, on: bool, switch: Switch| {
            Button::new(id).ghost().small().label(label).tooltip(tooltip).selected(on).on_click(
                cx.listener(move |this, _, window, cx| {
                    let on = switch(&mut this.find.query);
                    *on = !*on;
                    this.find_text(Duration::ZERO, window, cx);
                }),
            )
        };
        let Query { case, word, regex, .. } = self.find.query;
        let replace = self.find.replacing.then(|| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .pb_1()
                .child(div().w(px(360.)).child(Input::new(&self.find.with).small()))
                .child(
                    Button::new("replace-all")
                        .small()
                        .label("Replace All")
                        .tooltip(super::keymap::tip("Replace every match", &ReplaceAll, cx))
                        .disabled(self.find.searching || self.find.list.is_empty())
                        .on_click(cx.listener(|this, _, w, cx| this.replace_all(&ReplaceAll, w, cx))),
                )
        });
        let row = div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .pb_1()
            .child(div().w(px(360.)).child(Input::new(&self.find.input).small()))
            .child(switch("find-case", "Aa", "Match case", case, |query| &mut query.case))
            .child(switch("find-word", "W", "Whole words", word, |query| &mut query.word))
            .child(switch("find-regex", ".*", "Regular expression", regex, |query| &mut query.regex))
            .child(div().w(px(190.)).flex_none().child(Input::new(&self.find.mask).small()))
            .child(self.render_scope(cx))
            .child(
                div()
                    .min_w_0()
                    .pl_2()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.find.summary.clone()),
            );
        div().key_context("Find").child(row).children(replace)
    }
}

fn count(number: usize, what: &str, plural: &str) -> String {
    format!("{number} {what}{}", if number == 1 { "" } else { plural })
}

fn summary(found: &Found) -> String {
    let mut text = if found.more {
        format!("More than {MAX_MATCHES} matches, not all are listed")
    } else if found.list.is_empty() {
        "Nothing found".into()
    } else {
        format!("{} in {}", count(found.list.len(), "match", "es"), count(found.files, "file", "s"))
    };
    if found.skipped > 0 {
        text += &format!(", {} not searched", count(found.skipped, "file", "s"));
    }
    text
}

/// Places in files, one on each row.
pub(super) fn match_list(
    id: &'static str,
    list: Rc<Vec<Match>>,
    selected: Option<usize>,
    open: fn(&mut Workspace, usize, &mut Window, &mut Context<Workspace>),
    cx: &Context<Workspace>,
) -> UniformList {
    let this = cx.entity();
    uniform_list(id, list.len(), move |range, _, cx| {
        let theme = cx.theme();
        let style = HighlightStyle {
            color: Some(theme.primary),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let row = |i: usize| {
            let (found, this) = (&list[i], this.clone());
            let file = found.path.file_name().unwrap_or_default().to_string_lossy();
            let place = format!("{file}:{}", found.at.line + 1);
            let line = StyledText::new(found.line.clone()).with_highlights([(found.hit.clone(), style)]);
            div()
                .id(i)
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .whitespace_nowrap()
                .cursor_pointer()
                .when(selected == Some(i), |row| row.bg(theme.list_active))
                .hover(|row| row.bg(theme.list_hover))
                .child(
                    div()
                        .flex_none()
                        .w(px(180.))
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(place),
                )
                .child(look::code(div(), cx).child(line))
                .on_click(move |_, window, cx| this.update(cx, |this, cx| open(this, i, window, cx)))
        };
        range.map(row).collect()
    })
}
