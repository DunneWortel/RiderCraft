//! The panel that finds text in all files.

use std::{
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Entity, FontWeight, HighlightStyle, ScrollStrategy, SharedString, StyledText,
    Subscription, Task, UniformList, UniformListScrollHandle, Window, actions, div, px,
    uniform_list,
};

use super::{Panel, Workspace};
use crate::{
    find::{self, Found, MAX_MATCHES, Match, Query},
    search,
};

actions!([FindInFiles, NextMatch, PreviousMatch, LeaveFind]);

/// How long typing has to pause before the files are read.
const DELAY: Duration = Duration::from_millis(200);

pub struct Find {
    pub input: Entity<InputState>,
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
    _events: Subscription,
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
        Self {
            input,
            query: Query::default(),
            list: Rc::default(),
            selected: 0,
            summary: SharedString::default(),
            scroll: UniformListScrollHandle::new(),
            searching: false,
            open_first: false,
            _task: Task::ready(()),
            _events: events,
        }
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
        if window.has_active_dialog(cx) {
            return;
        }
        let selected = self.documents.get(self.active).map(|document| {
            let editor = document.editor.read(cx);
            editor.text().slice(editor.selected_range()).to_string()
        });
        self.panel = Some(Panel::Find);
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

    /// Searches after `delay`, in place of any search that still runs.
    fn find_text(&mut self, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        self.find.open_first = false;
        self.find.searching = false;
        self.find.query.text = self.find.input.read(cx).value().to_string();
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
        let paths: Vec<PathBuf> = search::paths(scan);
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
        div()
            .key_context("Find")
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .pb_1()
            .child(div().w(px(360.)).child(Input::new(&self.find.input).small()))
            .child(switch("find-case", "Aa", "Match case", case, |query| &mut query.case))
            .child(switch("find-word", "W", "Whole words", word, |query| &mut query.word))
            .child(switch("find-regex", ".*", "Regular expression", regex, |query| &mut query.regex))
            .child(
                div()
                    .min_w_0()
                    .pl_2()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.find.summary.clone()),
            )
    }
}

fn summary(found: &Found) -> String {
    let s = |count| if count == 1 { "" } else { "s" };
    let (count, files) = (found.list.len(), found.files);
    let es = if count == 1 { "" } else { "es" };
    let mut text = if found.more {
        format!("More than {MAX_MATCHES} matches, not all are listed")
    } else if count == 0 {
        "Nothing found".into()
    } else {
        format!("{count} match{es} in {files} file{}", s(files))
    };
    if found.skipped > 0 {
        text += &format!(", {} file{} not searched", found.skipped, s(found.skipped));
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
                .child(div().font_family(theme.mono_font_family.clone()).child(line))
                .on_click(move |_, window, cx| this.update(cx, |this, cx| open(this, i, window, cx)))
        };
        range.map(row).collect()
    })
}
