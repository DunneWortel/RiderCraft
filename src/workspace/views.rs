//! The debug panel's other views: parallel stacks, memory, modules and tasks.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _,
    input::{Input, Position},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Workspace, button, debug::Session};
use crate::{
    debug::{self, Client, Frame, Job, Module},
    look,
};

/// How much memory is shown at once.
const PAGE: usize = 4096;
/// How many bytes a line of it has.
const LINE: usize = 16;

/// What the debug panel shows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum View {
    /// One thread's frames, and the values in them.
    #[default]
    Frames,
    Stacks,
    /// The classes on the heap.
    Memory,
    Bytes,
    Modules,
    Tasks,
}

/// What the program answered for the views.
#[derive(Default)]
pub(super) struct Found {
    pub stacks: Rc<Vec<Stack>>,
    pub modules: Rc<Vec<Module>>,
    pub tasks: Rc<Vec<Job>>,
    pub memory: Rc<Memory>,
    pub error: Option<SharedString>,
    _load: Option<gpui_kit::Task<()>>,
}

impl Found {
    /// Forgets what is only true while the program stands still.
    pub fn go(&mut self) {
        (self.stacks, self.tasks, self.error) = Default::default();
        self._load = None;
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Memory {
    pub start: u64,
    /// Fewer than a page if the rest cannot be read.
    pub bytes: Vec<u8>,
    /// The same place at the stop before.
    before: Vec<u8>,
    turn: usize,
}

impl Memory {
    fn changed(&self, i: usize) -> bool {
        self.before.get(i).is_some_and(|old| self.bytes.get(i) != Some(old))
    }

    /// Takes the place of what was read earlier.
    fn follow(&mut self, old: &Memory) {
        if old.start == self.start {
            self.before = if old.turn == self.turn { old.before.clone() } else { old.bytes.clone() };
        }
    }
}

/// A thread and its frames, innermost first.
#[derive(Clone, Debug)]
pub(super) struct Thread {
    pub id: i64,
    pub name: String,
    pub frames: Vec<Frame>,
}

/// Frames that some threads have in common.
#[derive(Clone, Debug)]
pub(super) struct Stack {
    pub threads: Vec<Rc<Thread>>,
    /// How many frames are outside of these.
    depth: usize,
    /// Innermost first.
    pub frames: Vec<Frame>,
    /// Where the threads part.
    pub inner: Vec<Stack>,
}

/// Puts the threads together that came the same way.
pub(super) fn merge(threads: &[Rc<Thread>], depth: usize) -> Vec<Stack> {
    let frame = |thread: &Rc<Thread>, depth: usize| -> Option<(String, Option<PathBuf>)> {
        let frame = thread.frames.iter().rev().nth(depth)?;
        Some((frame.name.clone(), frame.path.clone()))
    };
    let mut groups: Vec<(_, Vec<Rc<Thread>>)> = Vec::new();
    for thread in threads {
        let Some(key) = frame(thread, depth) else { continue };
        match groups.iter_mut().find(|(other, _)| *other == key) {
            Some((_, group)) => group.push(thread.clone()),
            None => groups.push((key, vec![thread.clone()])),
        }
    }
    let stack = |(_, threads): (_, Vec<Rc<Thread>>)| {
        let mut end = depth + 1;
        while let Some(key) = frame(&threads[0], end)
            && threads.iter().all(|thread| frame(thread, end).as_ref() == Some(&key))
        {
            end += 1;
        }
        let all = &threads[0].frames;
        let frames = all[all.len() - end..all.len() - depth].to_vec();
        Stack { inner: merge(&threads, end), depth, frames, threads }
    };
    groups.into_iter().map(stack).collect()
}

/// How a thread is called in lists.
pub(super) fn thread_name(id: i64, name: &str) -> String {
    match name.starts_with("Thread ") {
        true => name.into(),
        false => format!("{name} ({id})"),
    }
}

/// Reads `0f 1e` or `0f1e`.
fn bytes(text: &str) -> Option<Vec<u8>> {
    let digits: String = text.split_whitespace().collect();
    if digits.is_empty() || digits.len() % 2 != 0 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..digits.len()).step_by(2).map(|i| u8::from_str_radix(&digits[i..i + 2], 16).ok()).collect()
}

enum Answer {
    Stacks(Vec<Stack>),
    Modules(Vec<Module>),
    Tasks(Vec<Job>),
    Memory(Memory),
    Nothing,
}

async fn ask(client: Client, view: View, place: Place) -> anyhow::Result<Answer> {
    Ok(match view {
        View::Frames | View::Memory => Answer::Nothing,
        View::Modules => Answer::Modules(client.modules().await?),
        View::Tasks => Answer::Tasks(client.tasks().await?),
        View::Stacks => {
            let threads = client.threads().await?;
            let frames = threads.iter().map(|(id, _)| client.frames(*id, false));
            let frames = futures::future::join_all(frames).await;
            // Some threads run no code of .NET, and so have no frames.
            let threads = threads.into_iter().zip(frames).filter_map(|((id, name), frames)| {
                let frames = frames.ok().filter(|frames| !frames.is_empty())?;
                Some(Rc::new(Thread { id, name, frames }))
            });
            Answer::Stacks(merge(&threads.collect::<Vec<_>>(), 0))
        }
        View::Bytes => {
            let start = match (debug::hex(&place.text), place.frame) {
                _ if place.text.is_empty() => return Ok(Answer::Nothing),
                (Some(address), _) => address,
                (None, Some(frame)) => client.address(frame, &place.text).await?,
                (None, None) => anyhow::bail!("Nothing can be evaluated here"),
            };
            let start = start.saturating_add_signed(place.pages.saturating_mul(PAGE as i64));
            let bytes = client.read(start, PAGE).await?;
            Answer::Memory(Memory { start, bytes, ..Memory::default() })
        }
    })
}

/// Where to read memory.
struct Place {
    text: String,
    pages: i64,
    frame: Option<i64>,
}

impl Workspace {
    pub(super) fn show_view(&mut self, view: View, cx: &mut Context<Self>) {
        self.debugger.view = view;
        self.load_view(cx);
        cx.notify();
    }

    /// Asks again for what the view shows.
    pub(super) fn load_view(&mut self, cx: &mut Context<Self>) {
        let view = self.debugger.view;
        // Counting objects takes long in a big program, so it waits to be asked.
        if view == View::Memory {
            return;
        }
        let place = Place {
            text: self.debugger.place.read(cx).value().trim().to_string(),
            pages: self.debugger.pages,
            frame: self.debugger.paused.borrow().as_ref().map(|(_, frame)| *frame),
        };
        let Some(session) = &mut self.debugger.session else { return };
        let Some(client) = session.client.clone() else { return };
        if !session.stopped && view != View::Modules {
            return;
        }
        let turn = session.turn;
        session.found._load = Some(cx.spawn(async move |this, cx| {
            let answer = ask(client, view, place).await;
            this.update(cx, |this, cx| {
                let Some(session) = &mut this.debugger.session else { return };
                let found = &mut session.found;
                found.error = None;
                match answer {
                    Ok(Answer::Stacks(stacks)) => found.stacks = Rc::new(stacks),
                    Ok(Answer::Modules(modules)) => found.modules = Rc::new(modules),
                    Ok(Answer::Tasks(tasks)) => found.tasks = Rc::new(tasks),
                    Ok(Answer::Memory(mut memory)) => {
                        memory.turn = turn;
                        memory.follow(&found.memory);
                        found.memory = Rc::new(memory);
                    }
                    Ok(Answer::Nothing) => found.memory = Rc::default(),
                    Err(error) => {
                        (found.memory, found.error) = (Rc::default(), Some(format!("{error:#}").into()));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Shows memory elsewhere: `pages` further, or where the input says.
    pub(super) fn turn_pages(&mut self, pages: Option<i64>, cx: &mut Context<Self>) {
        self.debugger.pages = pages.map_or(0, |pages| self.debugger.pages + pages);
        self.debugger.memory_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.load_view(cx);
    }

    fn ask_bytes(&mut self, address: u64, old: u8, window: &mut Window, cx: &mut Context<Self>) {
        let title = format!("Bytes from {address:#x}");
        self.ask(title, "Write", format!("{old:02x}"), window, cx, move |this, text, _, cx| {
            this.write_bytes(address, &text, cx);
        });
    }

    pub(super) fn write_bytes(&mut self, address: u64, text: &str, cx: &mut Context<Self>) {
        let Some(new) = bytes(text) else {
            return self.set_status(format!("{text} is not hexadecimal bytes"), cx);
        };
        let session = self.debugger.session.as_ref().filter(|session| session.stopped);
        let Some(client) = session.and_then(|session| session.client.clone()) else { return };
        cx.spawn(async move |this, cx| {
            let done = client.write(address, &new).await;
            this.update(cx, |this, cx| match done {
                // Variables may be there.
                Ok(()) => this.list_values(cx),
                Err(error) => this.set_status(format!("{error:#}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// The tabs of the views.
    pub(super) fn render_views(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let shown = self.debugger.view;
        let tabs = [
            ("Threads", View::Frames),
            ("Parallel Stacks", View::Stacks),
            ("Memory", View::Memory),
            ("Bytes", View::Bytes),
            ("Modules", View::Modules),
            ("Tasks", View::Tasks),
        ];
        let tab = |(label, view): (&'static str, View)| {
            let on = view == shown;
            let color = if on { cx.theme().foreground } else { cx.theme().muted_foreground };
            let line = if on { rgb(look::CHOSEN) } else { gpui::rgba(0) };
            div()
                .id(label)
                .flex_none()
                .px_2()
                .py_0p5()
                .border_b_2()
                .border_color(line)
                .text_sm()
                .text_color(color)
                .cursor_pointer()
                .hover(|tab| tab.text_color(cx.theme().foreground))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.show_view(view, cx)))
        };
        div().flex_none().flex().children(tabs.map(tab))
    }

    /// What is shown instead of one thread's frames and values.
    pub(super) fn render_view(&self, cx: &Context<Self>) -> AnyElement {
        let session = self.debugger.session.as_ref();
        let stopped = session.is_some_and(|session| session.stopped);
        let say = |text: SharedString| {
            div().p_3().text_sm().text_color(cx.theme().muted_foreground).child(text).into_any_element()
        };
        let Some(session) = session else { return say("Nothing is being debugged".into()) };
        let (view, found) = (self.debugger.view, &session.found);
        if view == View::Memory {
            return self.render_heap(cx);
        }
        let empty = match view {
            View::Frames | View::Memory | View::Bytes => false,
            View::Stacks => found.stacks.is_empty(),
            View::Modules => found.modules.is_empty(),
            View::Tasks => found.tasks.is_empty(),
        };
        let body = match (&found.error, view) {
            (Some(error), _) => say(error.clone()),
            (None, View::Modules) if empty => say("No modules".into()),
            _ if empty && !stopped => say("The program is running".into()),
            _ if empty && found._load.is_none() => say("Nothing here".into()),
            (None, View::Tasks) if empty => say("No tasks".into()),
            (None, View::Stacks) if empty => say("No threads with frames".into()),
            (None, View::Stacks) => self.render_stacks(found.stacks.clone(), session.thread, cx),
            (None, View::Modules) => self.render_modules(found.modules.clone(), cx),
            (None, View::Tasks) => self.render_tasks(found.tasks.clone(), session, cx),
            (None, _) => match found.memory.start {
                0 if !stopped => say("The program is running".into()),
                0 => say("Type an address like 0x1f00, or an expression".into()),
                _ => self.render_memory(found.memory.clone(), stopped, cx),
            },
        };
        let search = (view == View::Modules)
            .then(|| div().flex_none().px_2().pb_1().child(Input::new(&self.debugger.module_filter).small()));
        let bar = (view == View::Bytes).then(|| {
            let ready = stopped && found.memory.start != 0;
            let page = |id, icon, tooltip, pages| {
                button(id, icon, tooltip)
                    .disabled(!ready)
                    .on_click(cx.listener(move |this, _, _, cx| this.turn_pages(Some(pages), cx)))
            };
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .pb_1()
                .child(div().w(px(420.)).child(Input::new(&self.debugger.place).small()))
                .child(page("memory-before", IconName::ChevronUp, "Lower addresses", -1))
                .child(page("memory-after", IconName::ChevronDown, "Higher addresses", 1))
        });
        let body = div().flex_1().min_h_0().w_full().flex().flex_col().child(body);
        div().size_full().min_w_0().flex().flex_col().children(search).children(bar).child(body).into_any_element()
    }

    fn render_stacks(&self, stacks: Rc<Vec<Stack>>, current: i64, cx: &Context<Self>) -> AnyElement {
        let trees = stacks.iter().enumerate().map(|(i, stack)| self.render_stack(stack, &i.to_string(), current, cx));
        div()
            .id("stacks")
            .size_full()
            .overflow_scroll()
            .text_sm()
            .child(div().flex().flex_none().items_end().gap_4().p_3().children(trees))
            .into_any_element()
    }

    /// The frames in a box, below the boxes that they lead to.
    fn render_stack(&self, stack: &Stack, id: &str, current: i64, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (quiet, edge) = (theme.muted_foreground, theme.muted_foreground.opacity(0.5));
        let here = stack.threads.iter().any(|thread| thread.id == current);
        let title = match &*stack.threads {
            [thread] => thread_name(thread.id, &thread.name),
            threads => format!("{} threads", threads.len()),
        };
        // The thread to look at when a frame is clicked.
        let thread = stack.threads.iter().find(|thread| thread.id == current).unwrap_or(&stack.threads[0]).clone();
        let first = thread.frames.len() - stack.depth - stack.frames.len();
        let mut lines: Vec<(usize, usize)> = Vec::new();
        for (i, frame) in stack.frames.iter().enumerate() {
            match lines.last_mut() {
                Some((line, count)) if frame.path.is_none() && stack.frames[*line].path.is_none() => *count += 1,
                _ => lines.push((i, 1)),
            }
        }
        let lines = lines.into_iter().map(|(i, count)| {
            // Threads may stand at different lines of the innermost method.
            let frame = &thread.frames[first + i];
            let place = frame.path.as_ref().map(|path| {
                format!("{}:{}", path.file_name().unwrap_or_default().to_string_lossy(), frame.row + 1)
            });
            let (thread, name) = (thread.id, frame.name.clone());
            div()
                .id(i)
                .flex()
                .gap_2()
                .px_2()
                .whitespace_nowrap()
                .cursor_pointer()
                .hover(|line| line.bg(theme.list_hover))
                .when(place.is_none(), |line| line.text_color(quiet))
                .child(match count {
                    1 => frame.name.clone(),
                    _ => format!("{count} frames of external code"),
                })
                .children(place.map(|place| div().text_color(quiet).child(place)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.look_at_frame(thread, (first + i, name.clone()), window, cx)
                }))
        });
        let shape = div()
            .id(SharedString::from(format!("stack-{id}")))
            .flex_none()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(if here { look::CHOSEN } else { look::EDGE }))
            .bg(rgb(look::FRAME))
            .overflow_hidden()
            .child(div().px_2().py_0p5().border_b_1().border_color(rgb(look::EDGE)).child(title))
            .child(div().py_1().children(lines));
        let count = stack.inner.len();
        let up = || div().w(px(1.)).h(px(10.)).bg(edge);
        // Each box above has half of the line to its neighbours on both sides.
        let half = |on: bool| div().flex_1().h(px(1.)).when(on, |half| half.bg(edge));
        let inner = stack.inner.iter().enumerate().map(|(i, inner)| {
            div()
                .flex_none()
                .flex()
                .flex_col()
                .items_center()
                .child(div().px_2().child(self.render_stack(inner, &format!("{id}-{i}"), current, cx)))
                .child(up())
                .child(div().w_full().flex().child(half(i > 0)).child(half(i + 1 < count)))
        });
        div()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .when(count > 0, |tree| tree.child(div().flex().items_end().children(inner)).child(up()))
            .child(shape)
            .into_any_element()
    }

    fn render_memory(&self, memory: Rc<Memory>, stopped: bool, cx: &Context<Self>) -> AnyElement {
        let this = cx.entity();
        let list = uniform_list("memory", PAGE / LINE, move |range, _, cx| {
            let (quiet, danger) = (cx.theme().muted_foreground, cx.theme().danger);
            let row = |row: usize| {
                let from = row * LINE;
                let cells = (from..from + LINE).map(|i| {
                    let (byte, this) = (memory.bytes.get(i).copied(), this.clone());
                    let address = memory.start.wrapping_add(i as u64);
                    div()
                        .id(i)
                        .w(px(24.))
                        .when(i % 8 == 0 && i % LINE != 0, |cell| cell.ml_2())
                        .when(byte.is_none_or(|byte| byte == 0), |cell| cell.text_color(quiet))
                        .when(memory.changed(i), |cell| cell.text_color(danger))
                        .child(byte.map_or("??".into(), |byte| format!("{byte:02x}")))
                        .when_some(byte.filter(|_| stopped), |cell, byte| {
                            cell.hover(|cell| cell.bg(cx.theme().list_hover)).on_click(move |event, window, cx| {
                                if event.click_count() > 1 {
                                    this.update(cx, |this, cx| this.ask_bytes(address, byte, window, cx))
                                }
                            })
                        })
                });
                let letter = |i: usize| match memory.bytes.get(i) {
                    Some(byte @ 0x20..0x7f) => *byte as char,
                    Some(_) => '.',
                    None => ' ',
                };
                let text: String = (from..from + LINE).map(letter).collect();
                let address = format!("{:#018x}", memory.start.wrapping_add(from as u64));
                div()
                    .w_full()
                    .flex()
                    .px_3()
                    .whitespace_nowrap()
                    .child(div().flex_none().mr_4().text_color(quiet).child(address))
                    .children(cells)
                    .child(div().flex_none().ml_4().text_color(rgb(look::STRING)).child(text))
            };
            range.map(row).collect()
        })
        .track_scroll(&self.debugger.memory_scroll);
        look::code(list.size_full(), cx).into_any_element()
    }

    fn render_modules(&self, modules: Rc<Vec<Module>>, cx: &Context<Self>) -> AnyElement {
        let filter = self.debugger.module_filter.read(cx).value().trim().to_lowercase();
        let shown: Vec<usize> =
            (0..modules.len()).filter(|i| modules[*i].name.to_lowercase().contains(&filter)).collect();
        let list = uniform_list("modules", shown.len(), move |range, _, cx| {
            let quiet = cx.theme().muted_foreground;
            let row = |i: usize| {
                let module = &modules[shown[i]];
                line(cx)
                    .id(i)
                    .hover(|row| row.bg(cx.theme().list_hover))
                    .when(!module.own, |row| row.text_color(quiet))
                    .child(cell(300.).child(module.name.clone()))
                    .child(cell(80.).child(if module.own { "Yes" } else { "No" }))
                    .child(cell(130.).child(module.symbols.clone()))
                    .child(div().min_w_0().truncate().child(module.path.display().to_string()))
            };
            range.map(row).collect()
        });
        table(&[("Name", 300.), ("User Code", 80.), ("Symbols", 130.), ("Path", 0.)], list, cx)
    }

    fn render_tasks(&self, tasks: Rc<Vec<Job>>, session: &Session, cx: &Context<Self>) -> AnyElement {
        let this = cx.entity();
        let (current, threads) = (session.thread, session.threads.clone());
        let list = uniform_list("tasks", tasks.len(), move |range, _, cx| {
            let quiet = cx.theme().muted_foreground;
            let row = |i: usize| {
                let (task, this, tasks) = (&tasks[i], this.clone(), tasks.clone());
                let here = task.thread != 0 && task.thread == current;
                let place = task.path.as_ref().map(|path| {
                    format!("{}:{}", path.file_name().unwrap_or_default().to_string_lossy(), task.row + 1)
                });
                let id = task.id.map_or_else(|| task.address.clone(), |id| id.to_string());
                let thread = threads.iter().find(|(id, _)| *id == task.thread).map(|(id, name)| thread_name(*id, name));
                line(cx)
                    .id(i)
                    .cursor_pointer()
                    .hover(|row| row.bg(cx.theme().list_hover))
                    .child(cell(16.).when(here, |cell| {
                        cell.child(Icon::new(IconName::ArrowRight).xsmall().text_color(rgb(look::AT)))
                    }))
                    .child(cell(130.).text_color(quiet).child(id))
                    .child(cell(150.).child(task.status.clone()))
                    .child(cell(150.).text_color(quiet).children(thread))
                    .child(cell(360.).child(task.name.clone()))
                    .child(cell(170.).text_color(quiet).children(place))
                    .child(div().min_w_0().truncate().text_color(quiet).child(task.kind.clone()))
                    .on_click(move |_, window, cx| {
                        let task = &tasks[i];
                        this.update(cx, |this, cx| match &task.path {
                            _ if task.thread != 0 => this.look_at_thread(task.thread, window, cx),
                            Some(path) if path.is_file() => {
                                this.open_file(path, Some(Position::new(task.row as u32, 0)), window, cx)
                            }
                            _ => {}
                        })
                    })
            };
            range.map(row).collect()
        });
        let columns =
            [("", 16.), ("Id", 130.), ("Status", 150.), ("Thread", 150.), ("Task", 360.), ("Location", 170.), ("Type", 0.)];
        table(&columns, list, cx)
    }
}

pub(super) fn line(_: &App) -> Div {
    div().w_full().flex().items_center().gap_2().px_3().whitespace_nowrap().overflow_hidden()
}

pub(super) fn cell(width: f32) -> Div {
    div().flex_none().w(px(width)).truncate()
}

fn table(columns: &[(&'static str, f32)], list: UniformList, cx: &App) -> AnyElement {
    let head = columns.iter().map(|(name, width)| match *width {
        0. => div().child(*name),
        width => cell(width).child(*name),
    });
    div()
        .size_full()
        .flex()
        .flex_col()
        .text_sm()
        .child(
            line(cx)
                .flex_none()
                .pb_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_color(cx.theme().muted_foreground)
                .children(head),
        )
        .child(list.flex_1().min_h_0().w_full())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::{Memory, Stack, Thread, bytes, merge};
    use crate::debug::Frame;

    fn thread(id: i64, frames: &[&str]) -> Rc<Thread> {
        let frame = |name: &&str| Frame { id: 0, name: name.to_string(), path: None, row: 0 };
        Rc::new(Thread { id, name: format!("Thread {id}"), frames: frames.iter().map(frame).collect() })
    }

    fn text(stacks: &[Stack]) -> String {
        let stack = |stack: &Stack| {
            let names: Vec<_> = stack.frames.iter().map(|frame| &*frame.name).collect();
            format!("{}x{}[{}]", stack.threads.len(), names.join(","), text(&stack.inner))
        };
        stacks.iter().map(stack).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn threads_share_the_frames_they_have_in_common() {
        let threads =
            [thread(1, &["Main"]), thread(2, &["A", "Work", "Start"]), thread(3, &["C", "B", "Work", "Start"]), thread(4, &["Work", "Start"])];
        let stacks = merge(&threads, 0);
        assert_eq!(text(&stacks), "1xMain[] 3xWork,Start[1xA[] 1xC,B[]]");
        assert_eq!((stacks[1].depth, stacks[1].inner[1].depth), (0, 2));
        assert!(merge(&[], 0).is_empty());
    }

    #[test]
    fn memory_tells_what_changed_since_the_stop_before() {
        let read = |turn, bytes: &[u8]| Memory { start: 16, bytes: bytes.into(), turn, ..Memory::default() };
        let first = read(1, &[1, 2, 3]);
        let mut second = read(2, &[1, 5, 3]);
        second.follow(&first);
        assert_eq!([0, 1, 2, 3].map(|i| second.changed(i)), [false, true, false, false]);
        // Read again at the same stop.
        let mut again = read(2, &[1, 5, 3]);
        again.follow(&second);
        assert!(again.changed(1));
        assert_eq!(bytes("0f 1E"), Some(vec![15, 30]));
        assert_eq!((bytes("f"), bytes("+1"), bytes("")), (None, None, None));
    }
}
