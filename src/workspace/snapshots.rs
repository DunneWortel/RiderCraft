//! The profiler's view of memory: what a program has on its heap, how that
//! grew since an earlier snapshot, and what keeps an object alive.

use std::{cmp::Reverse, rc::Rc};

use futures::channel::oneshot;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{
    Level, Notice, Panel, Workspace, button,
    heap::{difference, grouped, number},
    views::line,
};
use crate::{
    icons, look,
    processes::Process,
    settings::Group,
    snapshot::{self, Growth, Snapshot},
    sources::bytes,
};

actions!([TakeSnapshot]);

/// How many objects are listed under one.
const MANY: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Column {
    Name,
    Count,
    Newer,
    Bytes,
    Grown,
    #[default]
    Held,
}

/// One that was taken.
struct Taken {
    name: SharedString,
    number: usize,
    heap: Rc<Snapshot>,
}

impl Taken {
    fn label(&self) -> String {
        format!("#{} {}, {}", self.number, self.name, bytes(self.heap.bytes))
    }
}

/// What a line of the tree under an object stands for.
#[derive(Clone, Debug, PartialEq)]
enum What {
    Object(u32),
    /// Why the program itself keeps the one above, or that there is more.
    Reason(SharedString),
}

#[derive(Clone, Debug, PartialEq)]
struct Line {
    depth: usize,
    what: What,
    open: bool,
}

/// The objects of one type, and what keeps one of them.
struct Objects {
    name: SharedString,
    all: Rc<Vec<u32>>,
    chosen: Option<u32>,
    /// Shows what it holds, not what holds it.
    down: bool,
    lines: Rc<Vec<Line>>,
}

pub(super) struct Snapshots {
    /// Whether the panel shows memory, not time.
    pub open: bool,
    /// The program that the last one was taken of.
    process: Option<(SharedString, u32)>,
    taking: Option<gpui_kit::Task<()>>,
    all: Vec<Taken>,
    count: usize,
    /// The one that is shown, and the one it is compared with.
    shown: usize,
    before: Option<usize>,
    kinds: Rc<Vec<Growth>>,
    by: Column,
    /// Whether the least comes first.
    up: bool,
    filter: Entity<InputState>,
    objects: Option<Objects>,
    _typed: Subscription,
}

impl Snapshots {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Type"));
        let _typed = cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            open: false,
            process: None,
            taking: None,
            all: Vec::new(),
            count: 0,
            shown: 0,
            before: None,
            kinds: Rc::default(),
            by: Column::default(),
            up: false,
            filter,
            objects: None,
            _typed,
        }
    }

    pub fn any(&self) -> bool {
        !self.all.is_empty() || self.taking.is_some()
    }

    pub fn clear(&mut self) {
        (self.all, self.kinds, self.objects, self.before) = Default::default();
        (self.process, self.taking, self.shown) = Default::default();
    }

    fn heap(&self) -> Option<&Rc<Snapshot>> {
        self.all.get(self.shown).map(|taken| &taken.heap)
    }

    /// Shows one of them, compared with another.
    fn show(&mut self, shown: usize, before: Option<usize>) {
        self.shown = shown;
        self.before = before.filter(|before| *before != shown);
        self.objects = None;
        let Some(now) = self.all.get(shown) else { return };
        let before = self.before.and_then(|at| self.all.get(at)).map(|taken| &*taken.heap);
        self.kinds = Rc::new(snapshot::compare(before, &now.heap));
        self.sort();
    }

    fn sort(&mut self) {
        let kinds = Rc::make_mut(&mut self.kinds);
        kinds.sort_by(|a, b| a.kind.name.cmp(&b.kind.name));
        match self.by {
            Column::Name => {}
            Column::Count => kinds.sort_by_key(|growth| Reverse(growth.kind.count)),
            Column::Newer => kinds.sort_by_key(|growth| Reverse(growth.count)),
            Column::Bytes => kinds.sort_by_key(|growth| Reverse(growth.kind.bytes)),
            Column::Grown => kinds.sort_by_key(|growth| Reverse(growth.bytes)),
            Column::Held => kinds.sort_by_key(|growth| Reverse(growth.kind.held)),
        }
        if self.up {
            kinds.reverse();
        }
    }

    fn open_kind(&mut self, kind: u32) {
        let Some(heap) = self.heap() else { return };
        let all = Rc::new(heap.of(kind));
        let (name, first) = (heap.kinds[kind as usize].name.clone().into(), all.first().copied());
        let down = self.objects.as_ref().is_some_and(|objects| objects.down);
        self.objects = Some(Objects { name, all, chosen: None, down, lines: Rc::default() });
        if let Some(first) = first {
            self.choose(first, down);
        }
    }

    /// Shows what holds an object, open along the shortest way to why the
    /// program keeps it, or what it holds.
    fn choose(&mut self, object: u32, down: bool) {
        let Some(heap) = self.heap().cloned() else { return };
        let Some(objects) = &mut self.objects else { return };
        (objects.chosen, objects.down) = (Some(object), down);
        let mut lines = vec![Line { depth: 0, what: What::Object(object), open: false }];
        let (mut at, mut next) = (0, Some(object));
        while let Some(object) = next {
            unfold(&heap, &mut lines, at, down);
            next = if down { None } else { heap.nearer(object) };
            let depth = lines[at].depth + 1;
            let below = lines[at..].iter().position(|line| line.depth == depth && next.is_some_and(|next| line.what == What::Object(next)));
            match below {
                Some(below) => at += below,
                None => break,
            }
        }
        objects.lines = Rc::new(lines);
    }

    fn fold(&mut self, at: usize) {
        let Some(heap) = self.heap().cloned() else { return };
        let Some(objects) = &mut self.objects else { return };
        let (down, lines) = (objects.down, Rc::make_mut(&mut objects.lines));
        let Some(line) = lines.get(at).cloned() else { return };
        if !line.open {
            return unfold(&heap, lines, at, down);
        }
        lines[at].open = false;
        let end = lines[at + 1..].iter().position(|below| below.depth <= line.depth);
        lines.drain(at + 1..end.map_or(lines.len(), |end| at + 1 + end));
    }

    #[cfg(test)]
    pub fn text(&self) -> Vec<String> {
        let line = |growth: &Growth| {
            let Growth { kind, count, bytes, .. } = growth;
            format!("{} {} {count:+} {} {bytes:+} {}", kind.name, kind.count, kind.bytes, kind.held)
        };
        self.kinds.iter().map(line).collect()
    }

    #[cfg(test)]
    pub fn tree(&self) -> Vec<String> {
        let (Some(heap), Some(objects)) = (self.heap(), &self.objects) else { return Vec::new() };
        let text = |line: &Line| match &line.what {
            What::Object(object) => heap.name(*object).to_string(),
            What::Reason(why) => format!("[{why}]"),
        };
        objects.lines.iter().map(|line| format!("{}{}", " ".repeat(line.depth), text(line))).collect()
    }
}

/// Lists what is under a line.
fn unfold(heap: &Snapshot, lines: &mut Vec<Line>, at: usize, down: bool) {
    let What::Object(object) = lines[at].what else { return };
    lines[at].open = true;
    let depth = lines[at].depth + 1;
    let reason = |why: String| Line { depth, what: What::Reason(why.into()), open: false };
    let mut below: Vec<Line> = match down {
        true => Vec::new(),
        false => heap.reasons(object).iter().map(|why| reason(why.clone())).collect(),
    };
    let all = if down { heap.holds(object) } else { heap.holders(object) };
    below.extend(all.iter().take(MANY).map(|at| Line { depth, what: What::Object(*at), open: false }));
    if all.len() > MANY {
        below.push(reason(format!("and {} more", grouped((all.len() - MANY) as u64))));
    }
    lines.splice(at + 1..at + 1, below);
}

impl Workspace {
    /// Takes one of the same program again, or asks of which.
    pub(super) fn take_snapshot(&mut self, _: &TakeSnapshot, window: &mut Window, cx: &mut Context<Self>) {
        match self.snapshots.process.clone() {
            Some((name, process)) => self.snapshot_of(name, process, cx),
            None => self.choose_snapshot(window, cx),
        }
    }

    fn choose_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_process("Look at the memory of a running .NET program", false, window, cx, |this, process: Process, _, cx| {
            this.snapshot_of(process.name.into(), process.id, cx)
        });
    }

    pub(super) fn snapshot_of(&mut self, name: SharedString, process: u32, cx: &mut Context<Self>) {
        if self.snapshots.taking.is_some() {
            return self.set_status("A snapshot is being taken already", cx);
        }
        let (send, taken) = oneshot::channel();
        std::thread::spawn(move || drop(send.send(Snapshot::take(process))));
        self.snapshots.process = Some((name.clone(), process));
        self.set_status(format!("Reading the memory of {name}…"), cx);
        self.snapshots.taking = Some(cx.spawn(async move |this, cx| {
            let taken = taken.await.unwrap_or_else(|_| Err(anyhow::anyhow!("The memory could not be read.")));
            this.update(cx, |this, cx| {
                this.snapshots.taking = None;
                match taken {
                    Ok(heap) => this.show_snapshot(name, heap, cx),
                    Err(error) => {
                        this.snapshots.process = None;
                        let title = format!("No snapshot of {name} was taken");
                        let notice = Notice::new(Group::Build, Level::Warning, title);
                        this.notify(notice.text(format!("{error:#}")), cx);
                        cx.notify();
                    }
                }
            })
            .ok();
        }));
        self.snapshots.open = true;
        self.show_panel(Panel::Profiler, cx);
    }

    /// Shows one, compared with the one of the same program before it.
    pub(super) fn show_snapshot(&mut self, name: SharedString, heap: Snapshot, cx: &mut Context<Self>) {
        let all = &mut self.snapshots;
        all.count += 1;
        let before = all.all.iter().rposition(|taken| taken.name == name);
        all.all.push(Taken { name, number: all.count, heap: Rc::new(heap) });
        all.open = true;
        all.show(all.all.len() - 1, before);
        let label = all.all[all.shown].label();
        self.set_status(format!("Snapshot {label}"), cx);
        self.show_panel(Panel::Profiler, cx);
    }

    fn sort_kinds(&mut self, by: Column, cx: &mut Context<Self>) {
        let all = &mut self.snapshots;
        all.up = all.by == by && !all.up;
        all.by = by;
        all.sort();
        cx.notify();
    }

    fn forget_snapshot(&mut self, cx: &mut Context<Self>) {
        let all = &mut self.snapshots;
        if all.shown < all.all.len() {
            all.all.remove(all.shown);
        }
        (all.kinds, all.objects) = Default::default();
        let last = all.all.len().saturating_sub(1);
        all.show(last, last.checked_sub(1));
        cx.notify();
    }

    pub(super) fn render_snapshot_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let all = &self.snapshots;
        let free = all.taking.is_none();
        let button = |id, label: SharedString, tooltip, enabled: bool| {
            Button::new(id).ghost().small().label(label).tooltip(tooltip).disabled(!enabled)
        };
        let labels: Rc<Vec<String>> = Rc::new(all.all.iter().map(Taken::label).collect());
        let choice = |id, label: String, tooltip, first: Option<&'static str>, chosen: Option<usize>, compares: bool| {
            let (labels, this) = (labels.clone(), cx.entity());
            button(id, label.into(), tooltip, !labels.is_empty()).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
                let choices = first.map(|first| (None, first.to_string())).into_iter();
                let choices = choices.chain(labels.iter().enumerate().map(|(at, label)| (Some(at), label.clone())));
                choices.fold(menu, |menu, (at, label)| {
                    let this = this.clone();
                    menu.item(PopupMenuItem::new(label).checked(at == chosen).on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            let all = &mut this.snapshots;
                            match (compares, at) {
                                (true, at) => all.show(all.shown, at),
                                (false, Some(at)) => all.show(at, all.before),
                                _ => {}
                            }
                            cx.notify();
                        })
                    }))
                })
            })
        };
        let shown = labels.get(all.shown).cloned().unwrap_or_else(|| "No snapshot".into());
        let before = all.before.and_then(|at| all.all.get(at)).map(|taken| format!("Compared with #{}", taken.number));
        let take = match &all.process {
            Some((name, _)) => format!("Take Snapshot of {name}"),
            None => "Take Snapshot…".into(),
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                button("snapshot-take", take.into(), "Read what a running program has on its heap", free)
                    .on_click(cx.listener(|this, _, w, cx| this.take_snapshot(&TakeSnapshot, w, cx))),
            )
            .when(all.process.is_some(), |bar| {
                bar.child(
                    button("snapshot-other", "Other Process…".into(), "Take one of another program", free)
                        .on_click(cx.listener(|this, _, w, cx| this.choose_snapshot(w, cx))),
                )
            })
            .child(div().w(px(1.)).h(px(16.)).mx_1().bg(look::EDGE.rgb()))
            .child(choice("snapshot-shown", shown, "The snapshot that is shown", None, Some(all.shown), false))
            .child(choice(
                "snapshot-before",
                before.unwrap_or_else(|| "Not Compared".into()),
                "The snapshot that shows what grew",
                Some("Do Not Compare"),
                all.before,
                true,
            ))
            .child(
                button("snapshot-forget", "Forget".into(), "Forget the snapshot that is shown", !labels.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.forget_snapshot(cx))),
            )
            .child(div().w(px(200.)).ml_2().child(Input::new(&all.filter).small().prefix(icons::SEARCH)))
    }

    pub(super) fn render_snapshots(&self, cx: &Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let text = match (self.snapshots.heap(), &self.snapshots.objects) {
            _ if self.snapshots.taking.is_some() => "Reading what is on the heap. The program stands still meanwhile…",
            (Some(heap), Some(objects)) => return self.render_objects_of(heap.clone(), objects, cx),
            (Some(_), None) => return self.render_kinds_of(cx),
            _ => "What a program has in memory appears here after a snapshot was taken",
        };
        div().p_3().text_sm().text_color(quiet).child(text).into_any_element()
    }

    fn render_kinds_of(&self, cx: &Context<Self>) -> AnyElement {
        let all = &self.snapshots;
        let filter = all.filter.read(cx).value().trim().to_lowercase();
        let kinds = all.kinds.clone();
        let shown: Vec<usize> =
            (0..kinds.len()).filter(|at| kinds[*at].kind.name.to_lowercase().contains(&filter)).collect();
        let (this, compared) = (cx.entity(), all.before.is_some());
        let list = uniform_list("snapshot-kinds", shown.len(), move |range, _, cx| {
            let (quiet, theme) = (cx.theme().muted_foreground, cx.theme());
            let row = |i: usize| {
                let (Growth { at, kind, count, bytes }, this) = (kinds[shown[i]].clone(), this.clone());
                let more = |more: i64| {
                    number().when(more == 0, |cell| cell.text_color(quiet)).child(difference(more))
                };
                line(cx)
                    .id(i)
                    .debug_selector(|| format!("snapshot-kind-{i}"))
                    .cursor_pointer()
                    .hover(|row| row.bg(theme.list_hover))
                    .child(div().flex_1().min_w_0().truncate().child(kind.name))
                    .child(number().child(grouped(kind.count)))
                    .when(compared, |row| row.child(more(count)))
                    .child(number().child(grouped(kind.bytes)))
                    .when(compared, |row| row.child(more(bytes)))
                    .child(number().child(grouped(kind.held)))
                    .on_click(move |event, _, cx| {
                        if let Some(at) = at.filter(|_| event.click_count() > 1) {
                            this.update(cx, |this, cx| {
                                this.snapshots.open_kind(at);
                                cx.notify();
                            })
                        }
                    })
            };
            range.map(row).collect()
        });
        let head = |label: &'static str, by: Column| {
            let arrow = match all.up == (by == Column::Name) {
                _ if all.by != by => "",
                true => " ▾",
                false => " ▴",
            };
            let cell = if by == Column::Name { div().flex_1() } else { number() };
            cell.id(label)
                .cursor_pointer()
                .hover(|cell| cell.text_color(cx.theme().foreground))
                .child(format!("{label}{arrow}"))
                .on_click(cx.listener(move |this, _, _, cx| this.sort_kinds(by, cx)))
        };
        let title = line(cx)
            .flex_none()
            .pb_1()
            .text_color(cx.theme().muted_foreground)
            .child(head("Type", Column::Name))
            .child(head("Objects", Column::Count))
            .when(compared, |row| row.child(head("New", Column::Newer)))
            .child(head("Bytes", Column::Bytes))
            .when(compared, |row| row.child(head("Growth", Column::Grown)))
            .child(head("Retained", Column::Held));
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_sm()
            .child(title)
            .child(list.flex_1().min_h_0().w_full())
            .into_any_element()
    }

    fn render_objects_of(&self, heap: Rc<Snapshot>, objects: &Objects, cx: &Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let (this, all, chosen, down) = (cx.entity(), objects.all.clone(), objects.chosen, objects.down);
        let shown = heap.clone();
        let list = uniform_list("snapshot-objects", all.len(), move |range, _, cx| {
            let theme = cx.theme();
            let row = |i: usize| {
                let (at, this) = (all[i], this.clone());
                let object = shown.objects[at as usize];
                line(cx)
                    .id(i)
                    .debug_selector(|| format!("snapshot-object-{i}"))
                    .cursor_pointer()
                    .when(chosen == Some(at), |row| row.bg(theme.list_active))
                    .hover(|row| row.bg(theme.list_hover))
                    .child(div().flex_1().child(format!("0x{:x}", object.address)))
                    .child(number().child(grouped(object.bytes)))
                    .child(number().child(grouped(object.held)))
                    .on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.snapshots.choose(at, down);
                            cx.notify();
                        })
                    })
            };
            range.map(row).collect()
        });
        let (this, lines) = (cx.entity(), objects.lines.clone());
        let tree = uniform_list("snapshot-tree", lines.len(), move |range, _, cx| {
            let theme = cx.theme();
            let row = |i: usize| {
                let (Line { depth, what, open }, this) = (lines[i].clone(), this.clone());
                let row = line(cx).id(i).debug_selector(|| format!("snapshot-line-{i}")).pl(px(12. + 14. * depth.min(40) as f32));
                let What::Object(at) = what else {
                    let What::Reason(why) = what else { unreachable!() };
                    return row.child(div().size(px(16.))).child(div().text_color(look::WARNING.rgb()).child(why));
                };
                let object = heap.objects[at as usize];
                row.cursor_pointer()
                    .hover(|row| row.bg(theme.list_hover))
                    .child(if open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT })
                    .child(icons::CLASS)
                    .child(div().child(heap.name(at).to_string()))
                    .child(div().text_color(theme.muted_foreground).child(format!(
                        "0x{:x}, {} bytes, retains {}",
                        object.address,
                        grouped(object.bytes),
                        grouped(object.held),
                    )))
                    .on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.snapshots.fold(i);
                            cx.notify();
                        })
                    })
            };
            range.map(row).collect()
        });
        let way = |id, label: &'static str, tooltip, to: bool| {
            use gpui_kit::component::Selectable as _;
            Button::new(id).ghost().small().label(label).tooltip(tooltip).selected(down == to).on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(chosen) = chosen {
                        this.snapshots.choose(chosen, to);
                        cx.notify();
                    }
                },
            ))
        };
        let head = line(cx)
            .flex_none()
            .text_color(quiet)
            .child(div().flex_1().child("Address"))
            .child(number().child("Bytes"))
            .child(number().child("Retained"));
        let bar = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .pb_1()
            .child(button("snapshot-back", icons::LEFT, "Back to the types").on_click(cx.listener(|this, _, _, cx| {
                this.snapshots.objects = None;
                cx.notify();
            })))
            .child(div().min_w_0().truncate().child(objects.name.clone()))
            .child(div().text_color(quiet).child(format!("{} objects", grouped(objects.all.len() as u64))))
            .child(div().flex_1())
            .child(way("snapshot-up", "Kept Alive By", "What holds the object, up to why the program keeps it", false))
            .child(way("snapshot-down", "Holds", "What the object holds", true));
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_sm()
            .child(bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .flex_none()
                            .w(relative(0.35))
                            .h_full()
                            .flex()
                            .flex_col()
                            .border_r_1()
                            .border_color(cx.theme().border)
                            .child(head)
                            .child(list.flex_1().min_h_0()),
                    )
                    .child(div().flex_1().min_w_0().h_full().child(tree.size_full())),
            )
            .into_any_element()
    }
}
