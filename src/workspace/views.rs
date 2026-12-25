//! The debug panel's other views: parallel stacks, memory, modules and tasks.

use std::{collections::HashSet, rc::Rc};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    input::Input,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{
    Workspace, chosen_tab, frame, lines, lit,
    graph::{Stack, Thread, merge, ways},
};
use crate::{
    debug::{self, Client, Job, Module},
    icons::{self, Glyph},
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
    /// What the program printed.
    Console,
    /// What it told only the debugger.
    Log,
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
    /// The modules whose symbols are on their way.
    pub loading: HashSet<i64>,
    pub tasks: Rc<Vec<Job>>,
    /// How the tasks wait for each other.
    pub ways: Rc<Vec<Stack>>,
    pub memory: Rc<Memory>,
    pub error: Option<SharedString>,
    _load: Option<gpui_kit::Task<()>>,
}

impl Found {
    /// Forgets what is only true while the program stands still.
    pub fn go(&mut self) {
        (self.stacks, self.tasks, self.ways, self.error) = Default::default();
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
        View::Frames | View::Console | View::Log | View::Memory => Answer::Nothing,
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
                    Ok(Answer::Tasks(tasks)) => {
                        found.ways = Rc::new(ways(&tasks));
                        found.tasks = Rc::new(tasks);
                    }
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
            ("Threads & Variables", icons::THREADS, View::Frames),
            ("Console", icons::CONSOLE, View::Console),
            ("Debug Output", icons::CONSOLE, View::Log),
            ("Parallel Stacks", icons::STACKS, View::Stacks),
            ("Memory", icons::MEMORY, View::Memory),
            ("Modules", icons::MODULES, View::Modules),
            ("Tasks", icons::TASKS, View::Tasks),
            ("Bytes", icons::BYTES, View::Bytes),
        ];
        let tab = |(label, icon, view): (&'static str, Glyph, View)| {
            chosen_tab(false)
                .id(label)
                .gap(px(5.))
                .px(px(7.))
                .cursor_pointer()
                .map(|tab| match view == shown {
                    true => lit(tab, !self.typing),
                    false => tab.hover(|tab| tab.bg(look::FRAME.rgb())),
                })
                .child(icon)
                .child(div().pt(px(1.)).child(label))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_view(view, cx);
                    match view {
                        View::Modules => {
                            this.debugger.module_filter.update(cx, |filter, cx| filter.focus(window, cx))
                        }
                        _ => window.focus(&this.focus, cx),
                    }
                }))
        };
        // C++ has neither.
        let native = self.debugger.session.as_ref().is_some_and(|session| session.native);
        let tabs = tabs.into_iter().filter(|(_, _, view)| !native || !matches!(view, View::Memory | View::Tasks));
        div().flex_none().flex().gap(px(8.)).children(tabs.map(tab))
    }

    /// What is shown instead of one thread's frames and values.
    pub(super) fn render_view(&self, cx: &Context<Self>) -> AnyElement {
        let session = self.debugger.session.as_ref();
        let stopped = session.is_some_and(|session| session.stopped);
        let say = |text: SharedString| {
            div().p_3().text_sm().text_color(cx.theme().muted_foreground).child(text).into_any_element()
        };
        if self.debugger.view == View::Log {
            let log = &self.debugger.log;
            if log.lines.is_empty() {
                return say("What the program writes with Debug and Trace appears here".into());
            }
            let list = lines("log", log.lines.clone()).track_scroll(&log.scroll);
            return look::code(list.size_full().py(px(4.)), cx).into_any_element();
        }
        if let Some(console) = &self.debugger.console
            && self.debugger.view == View::Console
        {
            return console.clone().into_any_element();
        }
        let Some(session) = session else { return say("Nothing is being debugged".into()) };
        let (view, found) = (self.debugger.view, &session.found);
        if view == View::Memory {
            return self.render_heap(cx);
        }
        if view == View::Console {
            return look::code(self.render_output(cx).size_full().py(px(4.)), cx).into_any_element();
        }
        let empty = match view {
            View::Frames | View::Console | View::Log | View::Memory | View::Bytes => false,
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
            (None, View::Stacks) => self.render_stacks(&found.stacks, (session.thread, session.frame), cx),
            (None, View::Modules) => self.render_modules(found.modules.clone(), cx),
            (None, View::Tasks) => self.render_tasks(cx),
            (None, _) => match found.memory.start {
                0 if !stopped => say("The program is running".into()),
                0 => say("Type an address like 0x1f00, or an expression".into()),
                _ => self.render_memory(found.memory.clone(), stopped, cx),
            },
        };
        let search = (view == View::Modules).then(|| {
            let edge = if self.debugger.filtering { look::FOCUS.rgb().into() } else { transparent_black() };
            div()
                .flex_none()
                .h(px(30.))
                .mt(px(2.))
                .ml(px(2.))
                .mr(px(3.))
                .mb(px(2.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .border_2()
                .border_color(edge)
                .pl(px(9.))
                .child(icons::SEARCH)
                .child(Input::new(&self.debugger.module_filter).small().appearance(false))
        });
        let search = search.map(|field| div().flex_none().border_b_1().border_color(look::FRAME.rgb()).child(field));
        let bar = (view == View::Bytes).then(|| {
            let ready = stopped && found.memory.start != 0;
            let page = |id, icon, tooltip, pages| {
                frame::tool(id, icon, 24., tooltip, ready)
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
                .child(page("memory-before", icons::CHEVRON_UP, "Lower addresses", -1))
                .child(page("memory-after", icons::CHEVRON_DOWN, "Higher addresses", 1))
        });
        let body = div().flex_1().min_h_0().w_full().flex().flex_col().child(body);
        div().size_full().min_w_0().flex().flex_col().children(search).children(bar).child(body).into_any_element()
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
                    .child(div().flex_none().ml_4().text_color(look::STRING.rgb()).child(text))
            };
            range.map(row).collect()
        })
        .track_scroll(&self.debugger.memory_scroll);
        look::code(list.size_full(), cx).into_any_element()
    }

}

pub(super) fn line(_: &App) -> Div {
    div().w_full().flex().items_center().gap_2().px_3().whitespace_nowrap().overflow_hidden()
}

pub(super) fn cell(width: f32) -> Div {
    div().flex_none().w(px(width)).truncate()
}

#[cfg(test)]
mod tests {
    use super::{Memory, bytes};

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
