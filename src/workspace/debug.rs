//! Debugging: the session with a running program, and its panel.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime},
};

use futures::{StreamExt as _, channel::mpsc::UnboundedReceiver};
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    input::{
        EditorState, Input, InputEditsEvent, InputEvent, InputState,
        Position, RopeExt as _,
    },
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;

use super::{
    Debug, MAX_OUTPUT_LINES, Panel, Task, Workspace,
    breakpoints::SharedMarks, chosen_tab, frame, lit,
    heap::Heap,
    graph::Zoom,
    tables::Sort,
    views::{Found, View, thread_name},
};
use crate::{
    configuration::Configuration,
    debug::{self, After, Client, Event, Frame, Rule, Target, Variable},
    document, dotnet, icons, lldb, look, processes,
    settings::Settings,
    terminal::{Link, Terminal},
};

actions!([
    ToggleBreakpoint, StepOver, StepInto, StepOut, Pause, RunToCursor, JumpToCursor, ApplyChanges
]);

/// How long a step may take before the panel stops showing the last place.
const STEP_DELAY: Duration = Duration::from_millis(250);

/// How long to wait before looking for test hosts again.
const HOST_DELAY: Duration = Duration::from_millis(300);

/// How much of a value is shown in the code.
const MAX_BESIDE: usize = 80;

/// The thread that was looked at before, or else the main one.
fn thread_to_see(threads: &[(i64, String)], last: i64) -> i64 {
    let known = threads.iter().find(|(id, _)| *id == last);
    let main = || threads.iter().find(|(_, name)| name.starts_with("Main") || name == "GameThread");
    known.or_else(main).or(threads.first()).map_or(0, |(id, _)| *id)
}

/// Where code can be evaluated, while the program stands still.
pub(crate) type Paused = Rc<RefCell<Option<(Client, i64)>>>;

pub(super) struct Debugger {
    pub marks: SharedMarks,
    pub paused: Paused,
    pub session: Option<Session>,
    /// When its build started: what was saved since is not in the program.
    pub since: Option<SystemTime>,
    /// Test hosts that wait for the debugger while it is at another.
    pub hosts: VecDeque<(u32, String)>,
    /// Whether to stop at exceptions that the program catches too.
    all_exceptions: bool,
    pub watches: Vec<String>,
    /// Values that are unfolded, by path. Outlives steps.
    open: HashSet<String>,
    pub log: Log,
    /// The terminal of the program that is or was debugged last.
    pub console: Option<Entity<Terminal>>,
    /// What the panel shows.
    pub view: View,
    /// Where to read memory, and how many pages after that.
    pub place: Entity<InputState>,
    pub pages: i64,
    pub memory_scroll: UniformListScrollHandle,
    _place: Subscription,
    /// Which classes or modules to list.
    pub class_filter: Entity<InputState>,
    pub module_filter: Entity<InputState>,
    /// Whether keys go to the modules' filter.
    pub filtering: bool,
    pub module_sort: Sort,
    pub task_sort: Sort,
    /// Whether tasks are drawn, not listed.
    pub task_graph: bool,
    pub stack_zoom: Zoom,
    pub task_zoom: Zoom,
    pub graph_focus: FocusHandle,
    _filters: [Subscription; 2],
    input: Entity<InputState>,
    frame_scroll: UniformListScrollHandle,
    _input: Subscription,
}

/// What the program told only the debugger, in the last session.
#[derive(Default)]
pub(super) struct Log {
    pub lines: Rc<Vec<SharedString>>,
    /// Whether the last line has not ended yet.
    partial: bool,
    pub scroll: UniformListScrollHandle,
}

/// Adds text that may be parts of lines. `partial` is whether the last line is.
fn append(lines: &mut Vec<SharedString>, partial: &mut bool, text: &str) {
    for piece in text.split_inclusive('\n') {
        let line = piece.trim_end_matches(['\r', '\n']);
        match lines.last_mut() {
            Some(last) if *partial => *last = format!("{last}{line}").into(),
            _ => lines.push(line.to_string().into()),
        }
        *partial = !piece.ends_with('\n');
    }
    if lines.len() > MAX_OUTPUT_LINES {
        lines.drain(..lines.len() - MAX_OUTPUT_LINES);
    }
}

#[derive(Default)]
pub(super) struct Session {
    pub client: Option<Client>,
    name: String,
    /// The thread that stopped last, even while running again.
    pub thread: i64,
    /// The frame to show next, and its method.
    aim: Option<(usize, String)>,
    pub found: Found,
    pub heap: Heap,
    pub threads: Vec<(i64, String)>,
    pub frames: Rc<Vec<Frame>>,
    pub frame: usize,
    pub rows: Rc<Vec<Row>>,
    /// What to show behind the lines of the file where the frame is.
    pub beside: Rc<Vec<(usize, SharedString)>>,
    pub error: Option<SharedString>,
    pub stopped: bool,
    framework: String,
    /// Whether it is C++.
    pub native: bool,
    /// Where to stop once, besides at the breakpoints.
    until: Option<(PathBuf, usize)>,
    applying: bool,
    /// Whether to run past all breakpoints.
    muted: bool,
    /// Whether to list the frames outside the user's code one by one.
    all_frames: bool,
    /// Counts stops and goes, to tell what an answer is about.
    pub turn: usize,
    /// Breakpoints the debugger reported before their ids were known.
    bound: HashMap<i64, bool>,
    ending: bool,
    /// Whether stopping leaves the program running.
    pub lets_go: bool,
    /// Whether it is a test host, one of those that a test run starts.
    pub(super) tests: bool,
    exit: Option<i64>,
    /// Whether the last output ended in the middle of a line.
    partial: bool,
    _run: Option<gpui_kit::Task<()>>,
    _look: Option<gpui_kit::Task<()>>,
    _values: Option<gpui_kit::Task<()>>,
}

/// A line in the list of values.
#[derive(Clone, Debug)]
pub(super) struct Row {
    /// The names that lead to it.
    pub path: String,
    depth: usize,
    pub variable: Variable,
    open: bool,
    /// Its number, if it is a watch.
    watch: Option<usize>,
    failed: bool,
}

impl Row {
    /// One that is inside of what is at `path`.
    pub fn new(path: &str, depth: usize, variable: Variable) -> Self {
        let path = format!("{path}\n{}", variable.name);
        Self { path, depth, variable, open: false, watch: None, failed: false }
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        format!("{}{} = {}", "  ".repeat(self.depth), self.variable.name, self.variable.value)
    }
}

impl Debugger {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Expression to watch (Enter)"));
        let mut filter = || cx.new(|cx| InputState::new(window, cx));
        let (class_filter, module_filter) = (filter(), filter());
        let filters = [&class_filter, &module_filter].map(|filter| {
            cx.subscribe(filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
        });
        let place = cx.new(|cx| InputState::new(window, cx).placeholder("Address or expression (Enter)"));
        Self {
            marks: SharedMarks::default(),
            paused: Paused::default(),
            session: None,
            since: None,
            hosts: VecDeque::new(),
            all_exceptions: false,
            watches: Vec::new(),
            open: HashSet::new(),
            log: Log::default(),
            console: None,
            view: View::default(),
            pages: 0,
            memory_scroll: UniformListScrollHandle::new(),
            _place: cx.subscribe_in(&place, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.turn_pages(None, cx);
                }
            }),
            place,
            _filters: filters,
            class_filter,
            module_filter,
            filtering: false,
            module_sort: Sort::new(3),
            task_sort: Sort::new(0),
            task_graph: false,
            stack_zoom: Zoom::default(),
            task_zoom: Zoom::default(),
            graph_focus: cx.focus_handle(),
            _input: cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let text = input.read(cx).value().trim().to_string();
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                    this.watch(text, cx);
                }
            }),
            input,
            frame_scroll: UniformListScrollHandle::new(),
        }
    }
}

/// All values to list: watches, then locals, each with what is unfolded in it.
async fn list(client: &Client, frame: i64, watches: &[String], open: &HashSet<String>) -> Vec<Row> {
    let mut stack = Vec::new();
    for (index, watch) in watches.iter().enumerate() {
        let found = client.evaluate(frame, watch).await;
        let failed = found.is_err();
        let variable = found.unwrap_or_else(|error| Variable {
            name: watch.clone(),
            value: format!("{error:#}"),
            ..Variable::default()
        });
        let path = format!("watch\n{watch}");
        stack.push(Row { path, depth: 0, variable, open: false, watch: Some(index), failed });
    }
    match client.locals(frame).await {
        Ok(locals) => stack.extend(locals.into_iter().map(|variable| Row::new("", 0, variable))),
        Err(error) => {
            let value = format!("{error:#}");
            let mut row = Row::new("", 0, Variable { name: "Locals".into(), value, ..Variable::default() });
            row.failed = true;
            stack.push(row);
        }
    }
    unfolded(client, stack, open).await
}

/// The rows, each with what is unfolded in it.
pub(super) async fn unfolded(client: &Client, mut stack: Vec<Row>, open: &HashSet<String>) -> Vec<Row> {
    stack.reverse();
    let mut rows = Vec::new();
    while let Some(mut next) = stack.pop() {
        if next.variable.holds()
            && open.contains(&next.path)
            && let Ok(children) = client.children(&next.variable).await
        {
            next.open = true;
            let children = children.into_iter().rev();
            stack.extend(children.map(|child| Row::new(&next.path, next.depth + 1, child)));
        }
        rows.push(next);
    }
    rows
}

/// A name and its value, as in lists of them.
pub(super) fn value_line(id: usize, row: &Row, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let quiet = theme.muted_foreground;
    let variable = &row.variable;
    let arrow = if row.open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
    let color = match variable.value.chars().next() {
        _ if row.failed => theme.danger,
        Some('"' | '\'') => look::STRING.rgb().into(),
        Some('0'..='9' | '-') => look::NUMBER.rgb().into(),
        _ => theme.foreground,
    };
    // One line each, and no longer than anyone reads.
    let value: String = variable.value.chars().take(400).collect();
    let value = value.replace(['\r', '\n'], " ");
    div()
        .id(id)
        .group("value")
        .w_full()
        .flex()
        .items_center()
        .gap_1()
        .pl(px(8. + 16. * row.depth as f32))
        .pr_2()
        .whitespace_nowrap()
        .overflow_hidden()
        .hover(|line| line.bg(theme.list_hover))
        .child(
            div()
                .flex_none()
                .w(px(14.))
                .when(variable.holds(), |slot| slot.child(arrow)),
        )
        .when(row.watch.is_some(), |line| line.child(icons::WATCHED))
        .child(div().flex_none().text_color(look::NAME.rgb()).child(variable.name.clone()))
        .child(div().flex_none().text_color(quiet).child("="))
        .when(!variable.kind.is_empty() && !variable.value.starts_with('{'), |line| {
            let kind = format!("{{{}}}", variable.short_kind());
            line.child(div().min_w_0().truncate().text_color(quiet).child(kind))
        })
        .child(match value.len() {
            0..20 => div().flex_none().text_color(color).child(value),
            _ => div().min_w(px(140.)).truncate().text_color(color).child(value),
        })
}

/// Where breakpoints are kept between runs, by solution.
fn store() -> Option<PathBuf> {
    // Tests must not touch the user's.
    if cfg!(test) {
        return None;
    }
    Some(dirs::data_local_dir()?.join("RiderCraft").join("breakpoints.json"))
}

fn stored() -> Value {
    let text = store().and_then(|path| std::fs::read(path).ok());
    text.and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default()
}

/// `Task[3]` for `System.Threading.Tasks.Task[3]`. Leaves all but arrays alone.
fn without_namespace(value: &str) -> &str {
    let name = value.split(['[', '<']).next().unwrap_or_default();
    let plain = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '.' || c == '_');
    match name.rfind('.').filter(|_| plain && value.ends_with(']')) {
        Some(dot) => &value[dot + 1..],
        None => value,
    }
}

impl Workspace {
    // Breakpoints

    /// Keeps the breakpoints in a file of code with their lines.
    pub(super) fn show_breakpoints(
        &self,
        path: &Path,
        editor: &Entity<EditorState>,
        cx: &mut Context<Self>,
    ) -> Option<Subscription> {
        let code = crate::lsp::Language::of(path).is_some() || document::language(path) == "vb";
        if !code || super::decompiled(path) {
            return None;
        }
        let path = path.to_path_buf();
        let edits = cx.subscribe(editor, move |this, editor, event: &InputEditsEvent, _| {
            // The file's other tab changes in the same way.
            if this.documents.iter().find(|document| document.path == path).is_some_and(|first| first.editor != editor) {
                return;
            }
            let mut marks = this.debugger.marks.borrow_mut();
            for (edit, text) in event.edits() {
                marks.follow(&path, edit, text);
            }
            // Their lines may be others now.
            if let Some(session) = &mut this.debugger.session {
                session.beside = Rc::default();
            }
        });
        Some(edits)
    }

    pub(super) fn load_breakpoints(&mut self, solution: &Path) {
        self.debugger.marks.borrow_mut().load(&stored()[&*solution.to_string_lossy()]);
        self.debugger.watches.clear();
        self.debugger.open.clear();
    }

    pub(super) fn save_breakpoints(&self) {
        let (Some(scan), Some(path)) = (&self.scan, store()) else { return };
        let mut all = stored();
        if !all.is_object() {
            all = Value::Object(Default::default());
        }
        all[&*scan.solution.path.to_string_lossy()] = self.debugger.marks.borrow().save();
        let written = path.parent().map_or(Ok(()), std::fs::create_dir_all);
        if let Err(error) = written.and_then(|()| std::fs::write(&path, all.to_string())) {
            log::warn!("saving breakpoints: {error}");
        }
    }

    /// The active file, if it can have breakpoints.
    fn breakable(&self) -> Option<&super::Document> {
        self.documents.get(self.active).filter(|document| document.stops.is_some())
    }

    pub(super) fn toggle_breakpoint(&mut self, _: &ToggleBreakpoint, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(document) = self.breakable() {
            let row = document.editor.read(cx).cursor_position().line as usize;
            self.toggle_at(row, cx);
        }
    }

    pub(super) fn toggle_at(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(document) = self.breakable() else { return };
        let path = document.path.clone();
        self.debugger.marks.borrow_mut().toggle(&path, row);
        self.breakpoints_changed(&path, cx);
    }

    pub(super) fn breakpoints_changed(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.save_breakpoints();
        if self.debugger.marks.borrow().live {
            self.send_breakpoints(path, cx);
            // Some may no longer wait for one that is gone.
            let mut files: Vec<PathBuf> = self.debugger.marks.borrow().files.keys().cloned().collect();
            files.retain(|file| file != path);
            files.iter().for_each(|file| self.send_breakpoints(file, cx));
        }
        self.redraw(cx);
    }

    fn send_breakpoints(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(client) = self.debugger.session.as_ref().and_then(|s| s.client.clone()) else { return };
        let marks = self.debugger.marks.borrow();
        let points: Vec<_> = marks.files.get(path).into_iter().flatten().collect();
        let muted = self.debugger.session.as_ref().is_some_and(|session| session.muted);
        let on = points.iter().filter(|point| !point.rule.off && !muted);
        let mut points: Vec<_> = on.map(|p| (p.row, p.rule.clone())).collect();
        drop(marks);
        let until = self.debugger.session.as_ref().and_then(|session| session.until.as_ref());
        points.extend(until.filter(|(file, _)| file == path).map(|(_, row)| (*row, Rule::default())));
        let answer = client.set_breakpoints(path, &points);
        let path = path.to_path_buf();
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                let Some(session) = &this.debugger.session else { return };
                let set = match answer {
                    Ok(set) => set,
                    Err(error) => return this.set_status(format!("Breakpoints: {error:#}"), cx),
                };
                let mut marks = this.debugger.marks.borrow_mut();
                let now = marks.files.get_mut(&path).into_iter().flatten();
                for point in now {
                    let index = points.iter().position(|(row, _)| *row == point.row);
                    if let Some((id, bound)) = index.and_then(|index| set.get(index)) {
                        point.id = *id;
                        point.bound = *bound || session.bound.get(id) == Some(&true);
                    }
                }
                drop(marks);
                this.redraw(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Editors draw breakpoints and the current line, but do not know when they change.
    pub(super) fn redraw(&self, cx: &mut Context<Self>) {
        for document in &self.documents {
            self.show_stops(document, cx);
        }
        for index in self.fronts() {
            if let Some(document) = self.documents.get(index) {
                document.editor.update(cx, |_, cx| cx.notify());
            }
        }
        cx.notify();
    }

    /// A click beside the text: the left button toggles, the right one asks
    /// what the breakpoint is to do.
    pub(super) fn click_gutter(
        &mut self,
        row: usize,
        button: MouseButton,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match button {
            _ if self.breakable().is_none() => return false,
            MouseButton::Left => self.toggle_at(row, cx),
            MouseButton::Right => self.ask_rule(row, window, cx),
            _ => return false,
        }
        true
    }

    /// Asks what a breakpoint is to do.
    fn ask_rule(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.breakable() else { return };
        let path = document.path.clone();
        let old = self.debugger.marks.borrow().rule(&path, row).cloned().unwrap_or_default();
        let mut input = |text: Option<String>, hint: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(hint).default_value(text.unwrap_or_default()))
        };
        let cpp = crate::lsp::Language::of(&path).is_some_and(|(language, _)| language == crate::lsp::Language::Cpp);
        let (such, braces) = match cpp {
            true => ("C++, such as  i > 10", "Text with C++ in braces: i is {i}"),
            false => ("C#, such as  i > 10", "Text with C# in braces: i is {i}"),
        };
        let condition = input(old.condition, such);
        let hits = input(old.hits, "5,  >= 5,  < 5,  or  % 5  for every fifth");
        let log = input(old.log, braces);
        let (on, once) = (Rc::new(Cell::new(!old.off)), Rc::new(Cell::new(old.once)));
        let masters = self.debugger.marks.borrow().masters(&path, row);
        let after = Rc::new(RefCell::new(old.after));
        let (this, opening) = (cx.entity().downgrade(), Cell::new(true));
        window.open_dialog(cx, move |dialog, window, cx| {
            if opening.replace(false) {
                condition.update(cx, |input, cx| input.focus(window, cx));
            }
            // Whether it was fine, so that the dialog can close.
            let accept = {
                let (this, path, on) = (this.clone(), path.clone(), on.clone());
                let (once, after) = (once.clone(), after.clone());
                let inputs = [condition.clone(), hits.clone(), log.clone()];
                move |_: &mut Window, cx: &mut App| {
                    let [condition, hits, log] = inputs.each_ref().map(|input| {
                        Some(input.read(cx).value().trim().to_string()).filter(|text| !text.is_empty())
                    });
                    let fine = hits.as_deref().is_none_or(debugger::is_hit_count);
                    let after = after.borrow().clone();
                    let rule = Rule { condition, hits, log, off: !on.get(), once: once.get(), after };
                    this.update(cx, |this, cx| {
                        if !fine {
                            return this.set_status("A hit count is a number, or one after <, <=, >, >= or %", cx);
                        }
                        this.debugger.marks.borrow_mut().set(&path, row, rule);
                        this.breakpoints_changed(&path, cx);
                    })
                    .ok();
                    fine
                }
            };
            let labeled = |label: &'static str| {
                let label = div().w(px(110.)).flex_none().text_color(cx.theme().muted_foreground).child(label);
                div().flex().items_center().gap_2().child(label)
            };
            let field = |label, input| labeled(label).child(div().flex_1().child(Input::new(input)));
            let check = |id, label, value: &Rc<Cell<bool>>| {
                let value = value.clone();
                Checkbox::new(id).label(label).checked(value.get()).on_click(move |checked, window, _| {
                    value.set(*checked);
                    window.refresh();
                })
            };
            let place = |path: &Path, row: usize| {
                format!("{}:{}", path.file_name().unwrap_or_default().to_string_lossy(), row + 1)
            };
            let now = after.borrow().clone();
            let master = now.as_ref().map_or("nothing".into(), |after| place(&after.path, after.row));
            let choices = {
                let (masters, after, now) = (masters.clone(), after.clone(), now.clone());
                Button::new("after").outline().small().label(master).dropdown_caret(true).dropdown_menu(
                    move |menu, _, _| {
                        let again = now.as_ref().is_some_and(|now| now.again);
                        let none = std::iter::once((None, "nothing".to_string()));
                        let all = none.chain(masters.iter().map(|(path, row)| {
                            let after = After { path: path.clone(), row: *row, again };
                            (Some(after), place(path, *row))
                        }));
                        all.fold(menu, |menu, (choice, label)| {
                            let after = after.clone();
                            menu.item(PopupMenuItem::new(label).checked(choice == now).on_click(
                                move |_, window, _| {
                                    after.replace(choice.clone());
                                    window.refresh();
                                },
                            ))
                        })
                    },
                )
            };
            let again = now.map(|now| {
                let after = after.clone();
                Checkbox::new("again").label("each time again").checked(now.again).on_click(
                    move |checked, window, _| {
                        if let Some(after) = &mut *after.borrow_mut() {
                            after.again = *checked;
                        }
                        window.refresh();
                    },
                )
            });
            dialog
                .title(format!("Breakpoint at line {}", row + 1))
                .w(px(520.))
                .on_ok({
                    let accept = accept.clone();
                    move |_, window, cx| accept(window, cx)
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .text_sm()
                        .child(field("Condition", &condition))
                        .child(field("Hit count", &hits))
                        .child(field("Print instead", &log))
                        // The debugger for C++ knows no more than the above.
                        .children((!cpp).then(|| labeled("Only after").child(choices).children(again)))
                        .child(
                            div()
                                .pt_2()
                                .flex()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_4()
                                        .child(check("on", "Enabled", &on))
                                        .children((!cpp).then(|| check("once", "Remove once hit", &once))),
                                )
                                .child(Button::new("accept").primary().label("Set").on_click(
                                    move |_, window, cx| {
                                        if accept(window, cx) {
                                            window.close_dialog(cx);
                                        }
                                    },
                                )),
                        ),
                )
        });
    }

    /// Asks for a line of text in a dialog.
    pub(super) fn ask(
        &mut self,
        title: impl Into<SharedString>,
        label: &'static str,
        old: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        accept: impl Fn(&mut Self, String, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.ask_with(title, label, None, old, window, cx, move |this, new, _, window, cx| {
            accept(this, new, window, cx)
        });
    }

    /// The same with a second button, and `accept` learns whether that was it.
    pub(super) fn ask_with(
        &mut self,
        title: impl Into<SharedString>,
        label: &'static str,
        other: Option<&'static str>,
        old: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        accept: impl Fn(&mut Self, String, bool, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let (title, old) = (title.into(), old.into());
        let input = cx.new(|cx| InputState::new(window, cx).default_value(old));
        let (this, accept) = (cx.entity().downgrade(), Rc::new(accept));
        let opening = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if opening.replace(false) {
                input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.select_all(window, cx);
                });
            }
            let accept = {
                let (this, accept, input) = (this.clone(), accept.clone(), input.clone());
                move |other: bool, window: &mut Window, cx: &mut App| {
                    let new = input.read(cx).value().trim().to_string();
                    this.update(cx, |this, cx| accept(this, new, other, window, cx)).ok();
                }
            };
            let second = other.map(|label| {
                let accept = accept.clone();
                Button::new("other").label(label).on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    accept(true, window, cx);
                })
            });
            dialog
                .title(title.clone())
                .w(px(420.))
                .on_ok({
                    let accept = accept.clone();
                    move |_, window, cx| {
                        accept(false, window, cx);
                        true
                    }
                })
                .child(div().flex().gap_2().child(div().flex_1().child(Input::new(&input))).children(second).child(
                    Button::new("accept").primary().label(label).on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        accept(false, window, cx);
                    }),
                ))
        });
    }

    // The session

    /// Starts debugging, or goes on where the program stands.
    pub(super) fn debug(&mut self, _: &Debug, window: &mut Window, cx: &mut Context<Self>) {
        match &self.debugger.session {
            Some(_) => self.go("continue", cx),
            None => self.start(Task::Debug, window, cx),
        }
    }

    /// Starts a project that was just built.
    pub(super) fn launch(&mut self, starts: Configuration, window: &mut Window, cx: &mut Context<Self>) {
        let listener = self.unreal.listener.clone();
        let name = starts.name.clone();
        let find = move || {
            let mut launch = debug::target(&starts)?;
            super::editor::invite(listener.as_deref(), &mut launch);
            Ok(Target::Program(launch))
        };
        self.debug_target(name, find, window, cx);
    }

    /// Starts the debugger for what `find` returns, which may take a while.
    pub(super) fn debug_target(
        &mut self,
        name: String,
        find: impl FnOnce() -> anyhow::Result<Target> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_status(format!("Starting to debug {name}…"), cx);
        let find = cx.background_spawn(async move { find() });
        let run = cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let target = find.await?;
                let native = target.native();
                let there = if native { lldb::installed() } else { debug::installed() };
                if there.is_none() {
                    this.update(cx, |this, cx| this.set_status("Downloading the debugger…", cx))?;
                }
                let start = cx.background_spawn(async move {
                    let debugger = match there {
                        Some(debugger) => debugger,
                        None if native => lldb::install()?,
                        None => debug::install()?,
                    };
                    let (client, events) = Client::start(&debugger, &target)?;
                    anyhow::Ok((client, events, target))
                });
                start.await
            }
            .await;
            this.update_in(cx, |this, window, cx| match result {
                Ok((client, events, target)) => this.converse(client, events, target, window, cx),
                Err(error) => this.end_session(format!("Debugging failed: {error:#}"), cx),
            })
            .ok();
        });
        self.debugger.session = Some(Session { name, _run: Some(run), ..Session::default() });
    }

    /// Runs the program and follows what happens to it.
    pub(super) fn converse(
        &mut self,
        client: Client,
        mut events: UnboundedReceiver<Event>,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &mut self.debugger.session else { return };
        session.client = Some(client.clone());
        session.native = target.native();
        if session.native && matches!(self.debugger.view, View::Memory | View::Tasks) {
            self.debugger.view = View::Frames;
        }
        self.debugger.log = Log::default();
        let old = self.debugger.console.take();
        self.debugger.console = matches!(target, Target::Program(_))
            .then(|| cx.new(|cx| Terminal::new(Link::Debugged(client.clone()), cx)));
        if self.debugger.console.is_some() {
            self.debugger.view = View::Console;
            self.panel = Some(Panel::Debug);
        }
        let console = self.debugger.console.clone();
        // Whoever typed into the last one goes on in this one.
        if old.is_some_and(|old| old.read(cx).focus.is_focused(window)) {
            match &console {
                Some(console) => console.focus_handle(cx).focus(window, cx),
                None => self.focus.focus(window, cx),
            }
        }
        let line = match &target {
            Target::Program(launch) => {
                session.framework = launch.framework.clone();
                format!("> {} {}", launch.program, launch.args.join(" "))
            }
            Target::Process { id, greets, .. } => {
                (session.lets_go, session.tests) = (!greets, *greets);
                format!("> attached to {}, process {id}", session.name)
            }
        };
        let status = format!("Debugging {}", session.name);
        self.set_status(status, cx);
        self.print(&format!("{}\n", line.trim_end()));
        let run = cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = client.launch(&target).await {
                let status = format!("Debugging failed: {error:#}");
                this.update(cx, |this, cx| this.end_session(status, cx)).ok();
                return;
            }
            if let Some(console) = console {
                console.update(cx, |console, _| console.tell_size());
            }
            while let Some(first) = events.next().await {
                let mut batch = vec![first];
                while batch.len() < 1000
                    && let Ok(event) = events.try_recv()
                {
                    batch.push(event);
                }
                if let Some(Event::Failed(error)) = batch.iter().find(|event| matches!(event, Event::Failed(_))) {
                    client.stop(true);
                    let status = format!("Debugging failed: {error}");
                    this.update(cx, |this, cx| this.end_session(status, cx)).ok();
                    return;
                }
                // A large program tells this a thousand times as it starts.
                batch.dedup_by(|next, last| *next == Event::Modules && *last == Event::Modules);
                let handled = this.update_in(cx, |this, window, cx| {
                    for event in batch {
                        this.handle(event, window, cx);
                    }
                    cx.notify();
                });
                if handled.is_err() {
                    break;
                }
            }
        });
        // This may run inside the task that it replaces, which is at its end.
        if let Some(session) = &mut self.debugger.session
            && let Some(old) = session._run.replace(run)
        {
            old.detach();
        }
    }

    fn handle(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &mut self.debugger.session else { return };
        let Some(client) = session.client.clone() else { return };
        match event {
            Event::Ready => {
                let files: Vec<PathBuf> = {
                    let mut marks = self.debugger.marks.borrow_mut();
                    marks.live = true;
                    marks.files.values_mut().flatten().for_each(|point| point.bound = false);
                    marks.files.keys().cloned().collect()
                };
                for path in files {
                    self.send_breakpoints(&path, cx);
                }
                client.begin(self.debugger.all_exceptions);
                self.redraw(cx);
            }
            Event::Breakpoint { id, verified } => {
                session.bound.insert(id, verified);
                let mut marks = self.debugger.marks.borrow_mut();
                let mut points = marks.files.values_mut().flatten();
                if let Some(point) = points.find(|point| point.id == id) {
                    point.bound = verified;
                }
                drop(marks);
                self.redraw(cx);
            }
            Event::Removed(id) => {
                let path = self.debugger.marks.borrow_mut().remove(id);
                if let Some(path) = path {
                    self.breakpoints_changed(&path, cx);
                }
            }
            // Text of others would put the program's in the wrong place.
            Event::Output(text) if self.debugger.console.is_some() => self.log(&text),
            Event::Output(text) => self.print(&text),
            Event::Terminal(text) => {
                if let Some(console) = &self.debugger.console {
                    console.update(cx, |console, cx| console.feed(text.as_bytes(), cx));
                }
            }
            Event::Log(text) => self.log(&text),
            Event::Stopped { thread, reason, text } => {
                session.stopped = true;
                session.turn += 1;
                session.error = None;
                let until = session.until.take();
                self.panel = Some(Panel::Debug);
                if reason != "step" && self.debugger.view == View::Console {
                    self.debugger.view = View::Frames;
                }
                if let Some((path, _)) = until {
                    self.send_breakpoints(&path, cx);
                }
                if reason != "step" && reason != "pause" && !cfg!(test) {
                    window.activate_window();
                }
                let error = (reason == "exception").then_some(text);
                self.look_at(thread, error, true, window, cx);
            }
            Event::Modules => {
                if self.debugger.view == View::Modules {
                    self.load_view(cx);
                }
            }
            Event::Changed => {
                if session.stopped {
                    let thread = session.thread;
                    self.look_at(thread, None, false, window, cx);
                }
            }
            Event::Exited(code) => {
                session.exit = Some(code);
                // What it printed last may still be on its way; the end comes after.
                client.stop(true);
            }
            Event::Ended => {
                let name = &session.name;
                if let Some(console) = &self.debugger.console {
                    let note = match session.exit {
                        Some(code) if !session.ending => format!("Process finished with exit code {code}."),
                        _ => "The process was stopped.".into(),
                    };
                    console.update(cx, |console, cx| console.finish(&note, cx));
                }
                let status = match session.exit {
                    _ if session.ending && session.lets_go => format!("Detached from {name}, which runs on"),
                    _ if session.ending => format!("Stopped debugging {name}"),
                    // The debugger reports 0 then.
                    Some(_) if session.error.is_some() => format!("{name} ended with an exception"),
                    Some(code) => format!("{name} exited with code {code}"),
                    None => "The debugger ended unexpectedly".into(),
                };
                self.end_session(status, cx);
                self.next_host(window, cx);
            }
            Event::Started => {
                // It may not have said which of them became known meanwhile:
                // it drops events while a thousand libraries load.
                let files: Vec<PathBuf> = self.debugger.marks.borrow().files.keys().cloned().collect();
                files.iter().for_each(|path| self.send_breakpoints(path, cx));
            }
            // Ends the session before it gets here.
            Event::Failed(_) => {}
        }
    }

    /// Adds what the program printed, which may be parts of lines.
    fn print(&mut self, text: &str) {
        let Some(session) = &mut self.debugger.session else { return };
        append(Rc::make_mut(&mut self.output), &mut session.partial, text);
        self.output_scroll.scroll_to_item(self.output.len().max(1) - 1, ScrollStrategy::Bottom);
    }

    /// Adds what the program told only the debugger.
    fn log(&mut self, text: &str) {
        let log = &mut self.debugger.log;
        append(Rc::make_mut(&mut log.lines), &mut log.partial, text);
        log.scroll.scroll_to_item(log.lines.len().max(1) - 1, ScrollStrategy::Bottom);
    }

    fn end_session(&mut self, status: String, cx: &mut Context<Self>) {
        // One of the session's own tasks may be what calls this.
        let mut tests = false;
        if let Some(session) = self.debugger.session.take() {
            tests = session.tests;
            session._run.into_iter().for_each(gpui_kit::Task::detach);
        }
        *self.debugger.paused.borrow_mut() = None;
        let mut marks = self.debugger.marks.borrow_mut();
        (marks.at, marks.live) = (None, false);
        drop(marks);
        self.redraw(cx);
        let results = tests && self.job.is_none() && !self.tests.list.is_empty();
        // What was logged can be read afterwards too.
        let console = self.debugger.console.is_some() && !tests;
        if self.panel == Some(Panel::Debug) && console {
            if self.debugger.view != View::Log {
                self.debugger.view = View::Console;
            }
        } else if self.panel == Some(Panel::Debug) && self.debugger.view != View::Log {
            self.panel = Some(if results { Panel::Tests } else { Panel::Output });
        }
        self.redraw(cx);
        // What the tests led to says more than how their host ended.
        if !tests || self.job.is_some() {
            self.set_status(status, cx);
        }
    }

    /// Debugs a test host that waits for it, now or after the ones before it.
    pub(super) fn debug_host(&mut self, id: u32, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.debugger.hosts.push_back((id, name));
        self.next_host(window, cx);
    }

    fn next_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_none() || self.stopped {
            self.debugger.hosts.clear();
        }
        if self.debugger.session.is_none()
            && let Some((id, name)) = self.debugger.hosts.pop_front()
        {
            self.debug_target(name, move || Ok(Target::Process { id, greets: true, native: false }), window, cx);
        }
    }

    /// Finds the test hosts of a run that does not name them.
    pub(super) fn look_for_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let (mut known, mut first) = (HashSet::new(), true);
            loop {
                let found = cx.background_spawn({
                    let known = known.clone();
                    async move { processes::list(&known) }
                });
                let found = found.await;
                known.extend(found.iter().map(|process| process.id));
                let goes_on = this.update_in(cx, |this, window, cx| {
                    // Those that were there before are not of this run.
                    for process in found.into_iter().filter(|process| !first && process.runs_tests()) {
                        this.debug_host(process.id, process.name, window, cx);
                    }
                    matches!(this.job, Some((Task::DebugTests, _)))
                });
                first = false;
                if !goes_on.unwrap_or(false) {
                    return;
                }
                cx.background_executor().timer(HOST_DELAY).await;
            }
        })
        .detach();
    }

    /// Ends the program, then builds and debugs it once more.
    pub(super) fn debug_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.debugged().unwrap_or_default();
        if let Some(starts) = self.named(&name) {
            self.restart(starts, Task::Debug, window, cx);
        }
    }

    /// The name of what is being debugged.
    pub(super) fn debugged(&self) -> Option<SharedString> {
        Some(self.debugger.session.as_ref()?.name.clone().into())
    }

    pub(super) fn stop_debugging(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &mut self.debugger.session else { return };
        // Without its host the test run has no point.
        if let Some((_, job)) = self.job.as_ref().filter(|_| session.tests) {
            self.stopped = true;
            job.stop();
        }
        match &session.client {
            Some(client) => {
                session.ending = true;
                client.stop(!session.lets_go);
            }
            None => self.end_session("Debugging stopped".into(), cx),
        }
    }

    /// Lets the program run on: `continue`, `next`, `stepIn` or `stepOut`.
    pub(super) fn go(&mut self, how: &'static str, cx: &mut Context<Self>) {
        let Some(session) = &mut self.debugger.session else { return };
        let Some(client) = session.client.as_ref().filter(|_| session.stopped) else { return };
        let answer = client.go(how, session.thread);
        session.stopped = false;
        session.turn += 1;
        (session._look, session._values) = (None, None);
        session.heap.go();
        *self.debugger.paused.borrow_mut() = None;
        let (turn, name) = (session.turn, session.name.clone());
        self.set_status(format!("Debugging {name}"), cx);
        cx.spawn(async move |this, cx| {
            if let Err(error) = answer.await {
                this.update(cx, |this, cx| this.set_status(format!("{error:#}"), cx)).ok();
            }
        })
        .detach();
        // A step is over at once, mostly; what is shown stays until it takes longer.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STEP_DELAY).await;
            this.update(cx, |this, cx| {
                let Some(session) = &mut this.debugger.session else { return };
                if session.turn == turn {
                    (session.frames, session.rows) = Default::default();
                    session.beside = Rc::default();
                    session.error = None;
                    session.found.go();
                    this.debugger.marks.borrow_mut().at = None;
                    this.redraw(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn pause(&mut self, _: &Pause, _: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.debugger.session.as_ref().filter(|session| !session.stopped) else { return };
        let (Some(client), last) = (session.client.clone(), session.thread) else { return };
        cx.spawn(async move |this, cx| {
            let paused = async {
                let threads = client.threads().await?;
                client.go("pause", thread_to_see(&threads, last)).await
            };
            if let Err(error) = paused.await {
                this.update(cx, |this, cx| this.set_status(format!("Could not pause: {error:#}"), cx)).ok();
            }
        })
        .detach();
    }

    /// The file and row of the cursor, if the program can stop there.
    fn cursor_place(&self, cx: &App) -> Option<(PathBuf, usize)> {
        let document = self.breakable()?;
        Some((document.path.clone(), document.editor.read(cx).cursor_position().line as usize))
    }

    pub(super) fn run_to_cursor(&mut self, _: &RunToCursor, _: &mut Window, cx: &mut Context<Self>) {
        let Some((path, row)) = self.cursor_place(cx) else { return };
        let Some(session) = self.debugger.session.as_mut().filter(|session| session.stopped) else {
            return self.set_status("The program is not stopped", cx);
        };
        session.until = Some((path.clone(), row));
        self.send_breakpoints(&path, cx);
        self.go("continue", cx);
    }

    /// Goes on from the cursor's line, without running what is in between.
    pub(super) fn jump_to_cursor(&mut self, _: &JumpToCursor, _: &mut Window, cx: &mut Context<Self>) {
        let Some((path, row)) = self.cursor_place(cx) else { return };
        let session = self.debugger.session.as_ref().filter(|session| session.stopped);
        let Some((client, thread)) = session.and_then(|s| Some((s.client.clone()?, s.thread))) else {
            return self.set_status("The program is not stopped", cx);
        };
        cx.spawn(async move |this, cx| {
            if let Err(error) = client.jump(thread, &path, row).await {
                this.update(cx, |this, cx| this.set_status(format!("{error:#}"), cx)).ok();
            }
        })
        .detach();
    }

    fn toggle_exceptions(&mut self, cx: &mut Context<Self>) {
        self.debugger.all_exceptions ^= true;
        if let Some(client) = self.debugger.session.as_ref().and_then(|session| session.client.as_ref()) {
            client.stop_at_exceptions(self.debugger.all_exceptions);
        }
        cx.notify();
    }

    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &mut self.debugger.session else { return };
        session.muted ^= true;
        let mut marks = self.debugger.marks.borrow_mut();
        marks.files.values_mut().flatten().for_each(|point| point.bound = false);
        let files: Vec<PathBuf> = marks.files.keys().cloned().collect();
        drop(marks);
        files.iter().for_each(|file| self.send_breakpoints(file, cx));
        self.redraw(cx);
        cx.notify();
    }

    /// Gives the running program the code as it is now.
    pub(super) fn apply_changes(&mut self, _: &ApplyChanges, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.debugger.session.as_ref().filter(|session| !session.applying);
        let Some((client, framework)) = session.and_then(|s| Some((s.client.clone()?, s.framework.clone())))
        else {
            return;
        };
        if self.debugger.session.as_ref().is_some_and(|session| session.native) {
            return self.compile_live(&super::CompileLive, window, cx);
        }
        let (Some(scan), Some(since)) = (&self.scan, self.debugger.since) else { return };
        let projects: Vec<PathBuf> = scan.solution.projects.iter().map(|project| project.path.clone()).collect();
        if !self.save_dirty(window, cx) {
            return;
        }
        if let Some(session) = &mut self.debugger.session {
            session.applying = true;
        }
        self.set_status("Applying changes…", cx);
        let started = SystemTime::now();
        let place = std::env::temp_dir().join(format!("ridercraft-changes-{}", std::process::id()));
        let compile = cx.background_spawn({
            let place = place.clone();
            async move {
                let _ = std::fs::remove_dir_all(&place);
                let mut made = Vec::new();
                for (index, project) in debug::edited(&projects, since).iter().enumerate() {
                    made.push(debug::compile(project, &framework, &made, &place.join(index.to_string()))?);
                }
                anyhow::Ok(made)
            }
        });
        cx.spawn(async move |this, cx| {
            let made = compile.await;
            let result = match &made {
                Ok(made) if made.is_empty() => Ok((0, 0)),
                Ok(made) => client.hot_reload(made).await,
                Err(error) => Err(anyhow::anyhow!("{error:#}")),
            };
            cx.background_spawn(async move { std::fs::remove_dir_all(place) }).detach();
            this.update(cx, |this, cx| {
                let Some(session) = &mut this.debugger.session else { return };
                session.applying = false;
                if let Ok(made) = &made {
                    this.built.clear();
                    if result.is_ok() && !made.is_empty() {
                        this.debugger.since = Some(started);
                        // Their lines are those of the new code from now on.
                        let files: Vec<PathBuf> = this.debugger.marks.borrow().files.keys().cloned().collect();
                        files.iter().for_each(|path| this.send_breakpoints(path, cx));
                    }
                }
                let count = |n: i64, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
                let status = match &result {
                    Ok((0, 0)) => "The program has all changes already".to_string(),
                    Ok((changed, 0)) => format!("Applied: {} changed", count(*changed, "member")),
                    Ok((0, added)) => format!("Applied: {} added", count(*added, "member")),
                    Ok((changed, added)) => format!("Applied: {} changed, {added} added", count(*changed, "member")),
                    Err(error) => {
                        let text = format!("{error:#}");
                        let problems: Vec<_> = text.lines().filter_map(dotnet::parse_problem).collect();
                        let first = problems.iter().find(|problem| problem.severity == dotnet::Severity::Error);
                        let line = first.map(|problem| problem.message.clone());
                        let line = line.or_else(|| text.trim().lines().next().map(Into::into)).unwrap_or_default();
                        if !problems.is_empty() {
                            this.built = problems;
                            if Settings::of(cx).show_problems {
                                this.panel = Some(Panel::Problems);
                            }
                        }
                        format!("Changes not applied: {line}")
                    }
                };
                this.list_problems();
                this.set_status(status, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Shows where a thread stands. `error` is what the debugger said of an
    /// exception, `open` whether to bring the place into view.
    fn look_at(&mut self, thread: i64, error: Option<String>, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &mut self.debugger.session else { return };
        let Some(client) = session.client.clone() else { return };
        let last = session.thread;
        if thread != 0 {
            session.thread = thread;
        }
        session._look = Some(cx.spawn_in(window, async move |this, cx| {
            let mut threads = Vec::new();
            let thread = match thread {
                0 => {
                    threads = client.threads().await.unwrap_or_default();
                    thread_to_see(&threads, last)
                }
                thread => thread,
            };
            let frames = client.frames(thread, true).await;
            if threads.is_empty() {
                threads = client.threads().await.unwrap_or_default();
            }
            let error = match error {
                Some(text) => Some(client.exception(thread).await.unwrap_or(text)),
                None => None,
            };
            this.update_in(cx, |this, window, cx| {
                let Some(session) = &mut this.debugger.session else { return };
                let frames = match frames {
                    Ok(frames) => frames,
                    Err(error) => return this.set_status(format!("No call stack: {error:#}"), cx),
                };
                // The program may stand in code that has no source here.
                let own = |frame: &Frame| frame.path.as_ref().is_some_and(|path| path.is_file());
                let aim = session.aim.take().and_then(|(index, name)| {
                    let there = frames.get(index).is_some_and(|frame| frame.name == name);
                    if there { Some(index) } else { frames.iter().position(|frame| frame.name == name) }
                });
                let first = aim.or_else(|| frames.iter().position(own)).unwrap_or(0);
                session.thread = thread;
                (session.frames, session.threads) = (Rc::new(frames), threads);
                if error.is_some() {
                    session.error = error.map(Into::into);
                }
                if session.frames.is_empty() {
                    this.load_view(cx);
                }
                this.enter_frame(first, open, window, cx);
            })
            .ok();
        }));
    }

    pub(super) fn look_at_thread(&mut self, thread: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.look_at(thread, None, true, window, cx);
    }

    /// Goes to a frame of any thread, by its number and method.
    pub(super) fn look_at_frame(&mut self, thread: i64, aim: (usize, String), window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.debugger.session.as_mut().filter(|session| session.stopped) else { return };
        session.aim = Some(aim);
        self.look_at(thread, None, true, window, cx);
    }

    pub(super) fn show_frame(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_frame(index, true, window, cx);
    }

    fn enter_frame(&mut self, index: usize, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.debugger.session.as_mut().filter(|session| session.stopped) else { return };
        let Some(frame) = session.frames.get(index).cloned() else { return };
        session.frame = index;
        self.debugger.frame_scroll.scroll_to_item(index, ScrollStrategy::Center);
        *self.debugger.paused.borrow_mut() = session.client.clone().map(|client| (client, frame.id));
        let status = match (&session.error, &frame.path) {
            (Some(error), _) => error.lines().next().unwrap_or_default().to_string(),
            // The code shows it.
            (None, Some(_)) => String::new(),
            (None, None) => format!("Stopped in {}", frame.name),
        };
        if open {
            self.set_status(status, cx);
        }
        let source = frame.path.filter(|path| path.is_file());
        let mut marks = self.debugger.marks.borrow_mut();
        marks.at = source.as_ref().map(|path| (path.clone(), frame.row, index == 0));
        marks.statement = frame.statement;
        drop(marks);
        if let Some(path) = source.filter(|_| open) {
            let start = frame.statement.map(|(start, _)| start).filter(|at| at.line as usize == frame.row);
            let at = start.unwrap_or(Position::new(frame.row as u32, 0));
            self.open_file(&path, Some(at), window, cx);
        }
        self.redraw(cx);
        self.list_values(cx);
    }

    /// Asks for all values again: others may have changed with one of them.
    pub(super) fn list_values(&mut self, cx: &mut Context<Self>) {
        self.load_view(cx);
        let Some((client, frame)) = self.debugger.paused.borrow().clone() else { return };
        let (watches, open) = (self.debugger.watches.clone(), self.debugger.open.clone());
        let Some(session) = &mut self.debugger.session else { return };
        session._values = Some(cx.spawn(async move |this, cx| {
            let rows = list(&client, frame, &watches, &open).await;
            this.update(cx, |this, cx| {
                let beside = this.beside(&rows, cx);
                if let Some(session) = &mut this.debugger.session {
                    session.rows = Rc::new(rows);
                    session.beside = Rc::new(beside);
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// The locals' values, by the lines above the program's where they start, and
    /// by its own line if it mentions them.
    fn beside(&self, rows: &[Row], cx: &App) -> Vec<(usize, SharedString)> {
        let at = self.debugger.marks.borrow().at.clone();
        let Some((path, row, _)) = at else { return Vec::new() };
        let Some(document) = self.documents.iter().find(|document| document.path == path) else {
            return Vec::new();
        };
        let text = document.editor.read(cx).text().to_string();
        let locals: HashMap<&str, &str> = rows
            .iter()
            .filter(|row| row.depth == 0 && row.watch.is_none() && !row.failed && !row.variable.value.is_empty())
            .map(|row| (&*row.variable.name, &*row.variable.value))
            .collect();
        let mut found: Vec<(usize, String)> = Vec::new();
        let mut seen = HashSet::new();
        for (at, name) in debugger::names(&text, row) {
            let Some(value) = locals.get(&*name) else { continue };
            if !seen.insert(name.clone()) && at != row {
                continue;
            }
            let value = without_namespace(value);
            let short: String = value.chars().take(MAX_BESIDE).collect();
            let more = if short.len() < value.len() { "…" } else { "" };
            let shown = format!("{name}: {short}{more}");
            match found.last_mut() {
                Some((last, text)) if *last == at => *text += &format!("    {shown}"),
                _ => found.push((at, shown)),
            }
        }
        found.into_iter().map(|(row, text)| (row, text.into())).collect()
    }

    /// Paints values behind the lines. Comes after the editor, whose layout it needs.
    pub(super) fn render_beside(&self, document: &super::Document, cx: &App) -> Option<impl IntoElement + use<>> {
        let session = self.debugger.session.as_ref().filter(|session| !session.beside.is_empty())?;
        self.debugger.marks.borrow().at.as_ref().filter(|(path, ..)| *path == document.path)?;
        let (beside, editor) = (session.beside.clone(), document.editor.clone());
        let font = Font { style: FontStyle::Italic, ..font(cx.theme().mono_font_family.clone()) };
        let size = cx.theme().mono_font_size;
        let paint = move |_: Bounds<Pixels>, (), window: &mut Window, cx: &mut App| {
            let state = editor.read(cx);
            let area = state.input_bounds();
            let Some(rows) = state.visible_row_range() else { return };
            let mut lines = Vec::new();
            for (row, text) in beside.iter().filter(|(row, _)| rows.contains(row)) {
                let end = state.text().line_end_offset(*row);
                if let Some(place) = state.range_to_bounds(&(end..end)) {
                    lines.push((place, text.clone()));
                }
            }
            window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
                for (place, text) in lines {
                    let run = TextRun {
                        len: text.len(),
                        font: font.clone(),
                        color: look::BESIDE.rgb().into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let line = window.text_system().shape_line(text, size, &[run], None);
                    let origin = point(place.right() + px(20.), place.top());
                    line.paint(origin, px(look::code_line(cx)), TextAlign::Left, None, window, cx).ok();
                }
            });
        };
        Some(canvas(|_, _, _| (), paint).absolute().size_full())
    }

    pub(super) fn watch(&mut self, expression: String, cx: &mut Context<Self>) {
        if !expression.is_empty() && !self.debugger.watches.contains(&expression) {
            self.debugger.watches.push(expression);
            self.list_values(cx);
        }
    }

    pub(super) fn unfold(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(row) = self.debugger.session.as_ref().and_then(|s| s.rows.get(row)) else { return };
        if row.variable.holds() {
            let path = row.path.clone();
            if !self.debugger.open.remove(&path) {
                self.debugger.open.insert(path);
            }
            self.list_values(cx);
        }
    }

    fn ask_value(&mut self, variable: Variable, window: &mut Window, cx: &mut Context<Self>) {
        let title = format!("Set {}", variable.name);
        self.ask(title, "Set", variable.value.clone(), window, cx, move |this, value, _, cx| {
            let Some((client, _)) = this.debugger.paused.borrow().clone() else { return };
            let variable = variable.clone();
            cx.spawn(async move |this, cx| {
                let done = client.set(&variable, &value).await;
                this.update(cx, |this, cx| {
                    if let Err(error) = done {
                        this.set_status(format!("{} was not set: {error:#}", variable.name), cx);
                    }
                    this.list_values(cx);
                })
                .ok();
            })
            .detach();
        });
    }

    // The panel

    /// What is being debugged, in the panel's header.
    pub(super) fn render_session_tab(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let session = self.debugger.session.as_ref()?;
        Some(
            lit(chosen_tab(false), !self.typing)
                .gap(px(5.))
                .pl(px(8.))
                .pr(px(1.))
                .child(icons::RUN_CONFIG_LIVE)
                .child(div().pt(px(1.)).child(session.name.clone()))
                .child(
                    frame::tool("end-session", icons::CLOSE, 18., super::keymap::tip("Stop", &super::Stop, cx), true)
                        .ml(px(2.))
                        .rounded(px(4.))
                        .on_click(cx.listener(|this, _, _, cx| this.stop_debugging(cx))),
                ),
        )
    }

    pub(super) fn render_debug_bar(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let session = self.debugger.session.as_ref();
        let stopped = session.is_some_and(|session| session.stopped);
        let running = session.is_some_and(|session| session.client.is_some() && !session.stopped);
        let lets_go = session.is_some_and(|session| session.lets_go);
        let step = |id, icon, tooltip, how| {
            frame::tool(id, icon, 24., tooltip, stopped)
                .on_click(cx.listener(move |this, _, _, cx| this.go(how, cx)))
        };
        let restarts = session.is_some_and(|session| !session.lets_go && !session.tests);
        let applies = session.is_some_and(|session| !session.framework.is_empty() && !session.applying);
        let stop = if lets_go { super::keymap::tip("Detach", &super::Stop, cx) } else { super::keymap::tip("Stop", &super::Stop, cx) };
        let line = || frame::line(20.).mx(px(2.));
        let muted = session.is_some_and(|session| session.muted);
        let caught = self.debugger.all_exceptions;
        let this = cx.entity();
        let points: Vec<(PathBuf, usize, bool)> = {
            let marks = self.debugger.marks.borrow();
            let files = marks.files.iter();
            files.flat_map(|(path, points)| points.iter().map(|p| (path.clone(), p.row, !p.rule.off))).collect()
        };
        let breakpoints = frame::tool("breakpoints", icons::BREAKPOINTS, 24., "Breakpoints", !points.is_empty())
            .dropdown_menu({
                let this = this.clone();
                move |menu, _, _| {
                    points.iter().fold(menu, |menu, (path, row, on)| {
                        let (this, path, row) = (this.clone(), path.clone(), *row);
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        let item = PopupMenuItem::new(format!("{name}:{}", row + 1)).checked(*on);
                        menu.item(item.on_click(move |_, window, cx| {
                            let at = Some(Position::new(row as u32, 0));
                            this.update(cx, |this, cx| this.open_file(&path, at, window, cx))
                        }))
                    })
                }
            });
        let more = frame::tool("debug-more", icons::MORE, 24., "More", true).dropdown_menu(move |menu, _, _| {
            let (stops, changes) = (this.clone(), this.clone());
            menu.item(PopupMenuItem::new("Stop at exceptions that are caught too").checked(caught).on_click(
                move |_, _, cx| stops.update(cx, |this, cx| this.toggle_exceptions(cx)),
            ))
            .item(PopupMenuItem::new("Apply changes to the running program").disabled(!applies).on_click(
                move |_, window, cx| {
                    changes.update(cx, |this, cx| this.apply_changes(&ApplyChanges, window, cx))
                },
            ))
        });
        div()
            .flex()
            .items_center()
            .flex_none()
            .h(px(35.))
            .gap(px(2.))
            .pl(px(11.))
            .pr(px(12.))
            .border_b_1()
            .border_color(look::FRAME.rgb())
            .child(
                frame::tool("restart", icons::RESTART_DEBUG, 24., "Debug again", restarts)
                    .on_click(cx.listener(|this, _, w, cx| this.debug_again(w, cx))),
            )
            .child(
                frame::tool("stop-debugging", icons::STOP, 24., stop, session.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.stop_debugging(cx))),
            )
            .child(line())
            .child(step("resume-program", icons::RESUME, super::keymap::tip("Resume", &super::Debug, cx), "continue"))
            .child(
                frame::tool("pause", icons::PAUSE, 24., "Pause", running)
                    .on_click(cx.listener(|this, _, w, cx| this.pause(&Pause, w, cx))),
            )
            .child(step("step-over", icons::STEP_OVER, super::keymap::tip("Step over", &StepOver, cx), "next"))
            .child(step("step-into", icons::STEP_INTO, super::keymap::tip("Step into", &StepInto, cx), "stepIn"))
            .child(step("step-out", icons::STEP_OUT, super::keymap::tip("Step out", &StepOut, cx), "stepOut"))
            .child(line())
            .child(breakpoints)
            .child(
                frame::tool("mute", icons::MUTE, 24., "Mute breakpoints", session.is_some())
                    .selected(muted)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx))),
            )
            .child(more)
            .child(div().w(px(13.)))
            .child(self.render_views(cx))
            .children(session.and_then(|session| session.error.clone()).map(|error| {
                let first = error.lines().next().unwrap_or_default().to_string();
                div().pl_2().min_w_0().truncate().text_sm().text_color(cx.theme().danger).child(first)
            }))
    }

    /// Which thread's frames are listed below, and the others to choose from.
    pub(super) fn render_threads(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let session = self.debugger.session.as_ref().filter(|session| session.stopped)?;
        let (threads, thread) = (session.threads.clone(), session.thread);
        let name = |(id, name): &(i64, String)| thread_name(*id, name);
        let current = threads.iter().find(|(id, _)| *id == thread).map(name)?;
        let this = cx.entity();
        let choice = Button::new("threads")
            .ghost()
            .w_full()
            .h(px(28.))
            .px(px(8.))
            .rounded(px(4.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .gap(px(6.))
                    .text_sm()
                    .child(icons::THREADS)
                    .child(div().flex_1().min_w_0().truncate().child(current))
                    .child(icons::CHEVRON_DOWN),
            )
            .dropdown_menu(move |menu, _, _| {
                threads.iter().fold(menu, |menu, entry| {
                    let (this, id) = (this.clone(), entry.0);
                    menu.item(PopupMenuItem::new(name(entry)).checked(id == thread).on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| this.look_at(id, None, true, window, cx))
                    }))
                })
            });
        Some(div().flex_none().w_full().p(px(3.)).child(choice))
    }

    pub(super) fn render_frames(&self, cx: &Context<Self>) -> UniformList {
        let session = self.debugger.session.as_ref();
        let frames = session.map(|session| session.frames.clone()).unwrap_or_default();
        let (selected, this) = (session.map_or(0, |session| session.frame), cx.entity());
        let all = session.is_some_and(|session| session.all_frames);
        // Each line's frame, and how many it stands for.
        let mut lines: Vec<(usize, usize)> = Vec::new();
        for (i, frame) in frames.iter().enumerate() {
            match lines.last_mut() {
                Some((first, count)) if !all && frame.path.is_none() && frames[*first].path.is_none() => *count += 1,
                _ => lines.push((i, 1)),
            }
        }
        uniform_list("frames", lines.len(), move |range, _, cx| {
            let theme = cx.theme();
            let row = |line: usize| {
                let (i, count) = lines[line];
                let (frame, this) = (&frames[i], this.clone());
                let place = frame.path.as_ref().map(|path| {
                    format!("{}:{}", path.file_name().unwrap_or_default().to_string_lossy(), frame.row + 1)
                });
                div()
                    .id(i)
                    .w_full()
                    .flex()
                    .gap_2()
                    .px_3()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .cursor_pointer()
                    .when((i..i + count).contains(&selected), |line| line.bg(theme.list_active))
                    .hover(|line| line.bg(theme.list_hover))
                    .when(place.is_none(), |line| line.text_color(theme.muted_foreground))
                    .child(match count {
                        1 => frame.name.clone(),
                        _ => format!("{count} frames of external code"),
                    })
                    .children(place.map(|place| div().text_color(theme.muted_foreground).child(place)))
                    .on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| match &mut this.debugger.session {
                            Some(session) if count > 1 => {
                                session.all_frames = true;
                                cx.notify();
                            }
                            _ => this.show_frame(i, window, cx),
                        })
                    })
            };
            range.map(row).collect()
        })
        .track_scroll(&self.debugger.frame_scroll)
    }

    pub(super) fn render_values(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let session = self.debugger.session.as_ref();
        let rows = session.map(|session| session.rows.clone()).unwrap_or_default();
        let this = cx.entity();
        let list = uniform_list("values", rows.len(), move |range, _, cx| {
            let row = |i: usize| {
                let (row, this) = (&rows[i], this.clone());
                let variable = row.variable.clone();
                let holds = variable.holds();
                let remove = this.clone();
                value_line(i, row, cx)
                    .children(row.watch.map(|index| {
                        div().flex_1().flex().justify_end().child(
                            frame::tool("unwatch", icons::CLOSE, 18., "Remove", true).on_click(
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    remove.update(cx, |this, cx| {
                                        if index < this.debugger.watches.len() {
                                            this.debugger.watches.remove(index);
                                        }
                                        this.list_values(cx);
                                    })
                                },
                            ),
                        )
                    }))
                    .on_click(move |event, window, cx| {
                        this.update(cx, |this, cx| {
                            if holds {
                                this.unfold(i, cx);
                            } else if variable.owner != 0 && event.click_count() > 1 {
                                this.ask_value(variable.clone(), window, cx);
                            }
                        })
                    })
            };
            range.map(row).collect()
        });
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(cx.theme().border)
            .child(div().flex_none().px_2().py_1().child(Input::new(&self.debugger.input).small()))
            .child(look::code(list.flex_1().min_h_0().w_full(), cx))
    }
}
