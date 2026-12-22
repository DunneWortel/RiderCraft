//! Stacks that have frames in common, drawn as boxes that lead to each other:
//! those of threads, and those of tasks that wait for tasks.

use std::{cell::Cell, collections::HashMap, path::PathBuf, rc::Rc};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::Position,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Workspace, button, tables::status_icon, views::{View, thread_name}};
use crate::{
    debug::{Frame, Job},
    look,
};

actions!([ZoomIn, ZoomOut, ZoomToFit, ZoomToActive]);

const MOST: f32 = 2.;
/// Three steps make it twice as big.
const STEP: f32 = 1.259_921;
/// How many ways through the tasks are drawn.
const WAYS: usize = 500;

/// A thread and its frames, innermost first. For tasks it is a way through
/// those that wait for each other, and turned around.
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
    pub depth: usize,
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

/// The ways from tasks that wait for none to those that nobody waits for,
/// put together where they begin. A frame's id is its task's index.
pub(super) fn ways(tasks: &[Job]) -> Vec<Stack> {
    let index: HashMap<&str, usize> = tasks.iter().enumerate().map(|(i, task)| (&*task.address, i)).collect();
    let next: Vec<Vec<usize>> =
        tasks.iter().map(|task| task.next.iter().filter_map(|next| index.get(&**next).copied()).collect()).collect();
    let mut waits = vec![false; tasks.len()];
    next.iter().flatten().for_each(|i| waits[*i] = true);
    let mut open: Vec<Vec<usize>> = (0..tasks.len()).rev().filter(|i| !waits[*i]).map(|i| vec![i]).collect();
    let mut done = Vec::new();
    while let Some(way) = open.pop()
        && done.len() < WAYS
    {
        let after = next[way[way.len() - 1]].iter().rev().filter(|i| !way.contains(i));
        let count = open.len();
        open.extend(after.map(|i| way.iter().copied().chain([*i]).collect()));
        if open.len() == count {
            done.push(way);
        }
    }
    let thread = |(id, way): (usize, Vec<usize>)| {
        let frames = way.iter().flat_map(|i| {
            tasks[*i].frames.iter().map(|frame| Frame { id: *i as i64, ..frame.clone() })
        });
        let mut frames: Vec<Frame> = frames.collect();
        frames.reverse();
        Rc::new(Thread { id: id as i64, name: String::new(), frames })
    };
    merge(&done.into_iter().enumerate().map(thread).collect::<Vec<_>>(), 0)
}

/// How big a graph is drawn, and which part of it is seen.
#[derive(Clone)]
pub(super) struct Zoom {
    pub scale: f32,
    scroll: ScrollHandle,
    /// Where all of it was drawn last, and how big.
    all: Rc<Cell<(Bounds<Pixels>, f32)>>,
    /// Where the box with the frame that is looked at was drawn.
    active: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl Default for Zoom {
    fn default() -> Self {
        Self { scale: 1., scroll: ScrollHandle::new(), all: Rc::new(Cell::new((Bounds::default(), 1.))), active: Rc::default() }
    }
}

impl Zoom {
    /// The scale at which all of it can be seen.
    fn fit(&self) -> f32 {
        let (all, scale) = self.all.get();
        let view = self.scroll.bounds().size;
        if all.size.width <= px(0.) || all.size.height <= px(0.) {
            return 1.;
        }
        let fit = (view.width / all.size.width).min(view.height / all.size.height) * scale;
        // A little less, so that rounding leaves nothing to scroll.
        if fit >= 1. { 1. } else { (fit * 0.995).max(0.05) }
    }

    /// Takes a scale, and moves what is at `from` to `to`.
    fn turn(&mut self, scale: f32, from: Point<Pixels>, to: Point<Pixels>) {
        let scale = scale.clamp(self.fit(), MOST);
        // Steps there and back are not exact.
        let scale = if (scale - 1.).abs() < 0.01 { 1. } else { scale };
        let ((all, old), view) = (self.all.get(), self.scroll.bounds());
        let grow = scale / old;
        // It is in the middle if there is room.
        let edge = |view: Pixels, size: Pixels| ((view - size * grow) / 2.).max(px(0.));
        let x = to.x - (from.x - all.origin.x) * grow - view.origin.x - edge(view.size.width, all.size.width);
        let y = to.y - (from.y - all.origin.y) * grow - view.origin.y - edge(view.size.height, all.size.height);
        self.scroll.set_offset(point(x.min(px(0.)), y.min(px(0.))));
        self.scale = scale;
    }

    pub fn change(&mut self, how: Change) {
        let middle = self.scroll.bounds().center();
        match how {
            Change::By(factor, at) => {
                let at = at.unwrap_or(middle);
                self.turn(self.scale * factor, at, at)
            }
            Change::Whole => self.turn(1., middle, middle),
            Change::Fit => self.turn(self.fit(), middle, middle),
            Change::Active => {
                self.turn(1., self.active.get().map_or(middle, |active| active.center()), middle)
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Change {
    /// Around a place, or else the middle.
    By(f32, Option<Point<Pixels>>),
    Whole,
    Fit,
    /// To the frame that is looked at.
    Active,
}

/// What the boxes have in common.
struct Drawing<'a> {
    zoom: &'a Zoom,
    /// The thread and frame that are looked at.
    current: (i64, usize),
    /// If these are tasks and not threads.
    tasks: Option<&'a [Job]>,
}

impl Drawing<'_> {
    fn px(&self, size: f32) -> Pixels {
        px(size * self.zoom.scale)
    }

    /// Whether what is looked at is at this frame of a thread.
    fn is_at(&self, thread: &Thread, i: usize) -> bool {
        match self.tasks {
            None => (thread.id, i) == self.current,
            // The first frame of the task that the thread is on.
            Some(tasks) => {
                let task = thread.frames[i].id;
                let on = tasks[task as usize].thread;
                on != 0 && on == self.current.0 && thread.frames.get(i + 1).is_none_or(|frame| frame.id != task)
            }
        }
    }
}

impl Workspace {
    /// The graph that is shown.
    fn zoom(&mut self) -> &mut Zoom {
        let debugger = &mut self.debugger;
        if debugger.view == View::Tasks { &mut debugger.task_zoom } else { &mut debugger.stack_zoom }
    }

    fn change_zoom(&mut self, how: Change, cx: &mut Context<Self>) {
        self.zoom().change(how);
        cx.notify();
    }

    pub(super) fn render_stacks(&self, stacks: &[Stack], current: (i64, usize), cx: &Context<Self>) -> AnyElement {
        self.render_graph(stacks, Drawing { zoom: &self.debugger.stack_zoom, current, tasks: None }, cx)
    }

    pub(super) fn render_ways(&self, ways: &[Stack], tasks: &[Job], thread: i64, cx: &Context<Self>) -> AnyElement {
        let drawing = Drawing { zoom: &self.debugger.task_zoom, current: (thread, 0), tasks: Some(tasks) };
        self.render_graph(ways, drawing, cx)
    }

    fn render_graph(&self, stacks: &[Stack], drawing: Drawing, cx: &Context<Self>) -> AnyElement {
        let zoom = drawing.zoom;
        zoom.active.set(None);
        let trees = stacks.iter().enumerate().map(|(i, stack)| self.render_stack(stack, &i.to_string(), &drawing, cx));
        let (all, scale) = (zoom.all.clone(), zoom.scale);
        let measure = canvas(move |bounds, _, _| all.set((bounds, scale)), |_, _, _, _| ()).absolute().size_full();
        let graph = div()
            .relative()
            .flex_none()
            .flex()
            .map(|graph| if drawing.tasks.is_some() { graph.items_start() } else { graph.items_end() })
            .gap(drawing.px(16.))
            .p(drawing.px(12.))
            .text_size(drawing.px(13.))
            .line_height(drawing.px(20.))
            .child(measure)
            .children(trees);
        // The wheel zooms with Ctrl, before the graph itself scrolls.
        let this = cx.entity().downgrade();
        let wheel = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                window.on_mouse_event(move |event: &ScrollEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || !event.modifiers.secondary(cx) || !bounds.contains(&event.position) {
                        return;
                    }
                    let way = event.delta.pixel_delta(px(20.)).y;
                    if way != px(0.) {
                        let step = if way > px(0.) { STEP } else { 1. / STEP };
                        this.update(cx, |this, cx| this.change_zoom(Change::By(step, Some(event.position)), cx)).ok();
                    }
                    cx.stop_propagation();
                });
            },
        );
        let changes = |button: Button, how, off: bool| {
            button.disabled(off).on_click(cx.listener(move |this, _, window, cx| {
                // The keys are for the graph from now on.
                this.debugger.graph_focus.focus(window, cx);
                this.change_zoom(how, cx)
            }))
        };
        let change = |id, icon, tooltip, how, off| changes(button(id, icon, tooltip), how, off);
        let whole = Button::new("zoom-whole").ghost().small().label("1:1").tooltip("Actual Size");
        let bar = div()
            .flex_none()
            .flex()
            .items_center()
            .px_2()
            .pb_1()
            .child(change("zoom-in", IconName::ZoomIn, "Zoom In", Change::By(STEP, None), scale >= MOST))
            .child(change("zoom-out", IconName::ZoomOut, "Zoom Out", Change::By(1. / STEP, None), scale <= zoom.fit()))
            .child(changes(whole, Change::Whole, scale == 1.))
            .child(change("zoom-fit", IconName::Maximize, "Fit Content", Change::Fit, false))
            .child(change("zoom-active", IconName::LocateFixed, "Zoom to Active Frame", Change::Active, false))
            .child(
                div()
                    .px_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{}%", (scale * 100.).round())),
            );
        div()
            .id("graph")
            .key_context("Graph")
            .track_focus(&self.debugger.graph_focus)
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.change_zoom(Change::By(STEP, None), cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.change_zoom(Change::By(1. / STEP, None), cx)))
            .on_action(cx.listener(|this, _: &ZoomToFit, _, cx| this.change_zoom(Change::Fit, cx)))
            .on_action(cx.listener(|this, _: &ZoomToActive, _, cx| this.change_zoom(Change::Active, cx)))
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(
                div().relative().flex_1().min_h_0().w_full().child(wheel.absolute().size_full()).child(
                    div().id("graph-part").size_full().flex().items_start().overflow_scroll().track_scroll(&zoom.scroll).child(
                        div().flex_none().min_w_full().min_h_full().flex().items_center().justify_center().child(graph),
                    ),
                ),
            )
            .into_any_element()
    }

    /// The frames in a box, and the boxes that they lead to: above it for
    /// threads, below it for tasks.
    fn render_stack(&self, stack: &Stack, id: &str, drawing: &Drawing, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (quiet, edge) = (theme.muted_foreground, theme.muted_foreground.opacity(0.5));
        let has = |thread: &Rc<Thread>, i: usize| {
            let first = thread.frames.len() - stack.depth - stack.frames.len();
            drawing.is_at(thread, first + i)
        };
        let count = stack.threads.len();
        let title = match (&*stack.threads, drawing.tasks) {
            ([_], Some(_)) => "1 async logical stack".into(),
            (_, Some(_)) => format!("{count} async logical stacks"),
            ([thread], None) => thread_name(thread.id, &thread.name),
            (_, None) => format!("{count} threads"),
        };
        // The thread to look at when a frame is clicked.
        let of_current = |thread: &&Rc<Thread>| (0..stack.frames.len()).any(|i| has(thread, i));
        let active = stack.threads.iter().find(of_current);
        let same = stack.threads.iter().find(|thread| drawing.tasks.is_none() && thread.id == drawing.current.0);
        let thread = active.or(same).unwrap_or(&stack.threads[0]).clone();
        let first = thread.frames.len() - stack.depth - stack.frames.len();
        let mut lines: Vec<(usize, usize)> = Vec::new();
        for (i, frame) in stack.frames.iter().enumerate() {
            let external = |frame: &Frame| frame.path.is_none() && drawing.tasks.is_none();
            match lines.last_mut() {
                Some((line, count)) if external(frame) && external(&stack.frames[*line]) => *count += 1,
                _ => lines.push((i, 1)),
            }
        }
        if drawing.tasks.is_some() {
            lines.reverse();
        }
        let lines = lines.into_iter().map(|(i, count)| {
            // Threads may stand at different lines of the innermost method.
            let frame = &thread.frames[first + i];
            let place = frame.place();
            let at = (i..i + count).any(|i| has(&thread, i));
            let task = drawing.tasks.map(|tasks| &tasks[frame.id as usize]);
            let icon = task.map(|task| status_icon(&task.status, cx));
            let task = task.map(|task| {
                let at = task.frames.iter().position(|other| other.name == frame.name && other.row == frame.row);
                (task.clone(), at.unwrap_or(0))
            });
            let (id, name) = (thread.id, frame.name.clone());
            div()
                .id(i)
                .flex()
                .items_center()
                .gap(drawing.px(6.))
                .px(drawing.px(8.))
                .whitespace_nowrap()
                .cursor_pointer()
                .when(at, |line| line.bg(theme.list_active))
                .hover(|line| line.bg(theme.list_hover))
                .children(icon.map(|(icon, color)| Icon::new(icon).size(drawing.px(13.)).text_color(color)))
                .child(match count {
                    1 => outside(div(), place.is_none()).child(frame.name.clone()),
                    _ => div().text_color(quiet).child(format!("{count} frames of external code")),
                })
                .children(place.map(|place| div().text_color(quiet).child(place)))
                .on_click(cx.listener(move |this, _, window, cx| match &task {
                    Some((task, at)) => this.look_at_task(task, *at, window, cx),
                    None => this.look_at_frame(id, (first + i, name.clone()), window, cx),
                }))
        });
        let place = drawing.zoom.active.clone();
        let mark = canvas(move |bounds, _, _| place.set(Some(bounds)), |_, _, _, _| ()).absolute().size_full();
        let shape = div()
            .id(SharedString::from(format!("stack-{id}")))
            .relative()
            .flex_none()
            .rounded(drawing.px(6.))
            .map(|shape| if active.is_some() { shape.border_2() } else { shape.border_1() })
            .border_color(rgb(if active.is_some() { look::CHOSEN } else { look::EDGE }))
            .bg(rgb(look::FRAME))
            .overflow_hidden()
            .when(active.is_some(), |shape| shape.child(mark))
            .child(
                div()
                    .px(drawing.px(8.))
                    .py(drawing.px(2.))
                    .border_b_1()
                    .border_color(rgb(look::EDGE))
                    .whitespace_nowrap()
                    .child(title),
            )
            .child(div().py(drawing.px(4.)).children(lines));
        let count = stack.inner.len();
        let down = drawing.tasks.is_some();
        let post = || div().w(px(1.)).h(drawing.px(12.)).bg(edge);
        // Each box has half of the line to its neighbours on both sides.
        let half = |on: bool| div().flex_1().h(px(1.)).when(on, |half| half.bg(edge));
        let inner = stack.inner.iter().enumerate().map(|(i, inner)| {
            let tree = div().px(drawing.px(8.)).child(self.render_stack(inner, &format!("{id}-{i}"), drawing, cx));
            let line = div().w_full().flex().child(half(i > 0)).child(half(i + 1 < count));
            let arm = div().flex_none().flex().flex_col().items_center();
            if down { arm.child(line).child(post()).child(tree) } else { arm.child(tree).child(post()).child(line) }
        });
        let inner = (count > 0).then(|| {
            let row = div().flex().children(inner);
            if down { row.items_start() } else { row.items_end() }
        });
        let tree = div().flex_none().flex().flex_col().items_center();
        let tree = match (inner, down) {
            (None, _) => tree.child(shape),
            (Some(inner), false) => tree.child(inner).child(post()).child(shape),
            (Some(inner), true) => tree.child(shape).child(tip(drawing, edge)).child(post()).child(inner),
        };
        tree.into_any_element()
    }

    /// Opens the file that a task's frame is in.
    pub(super) fn open_frame(&mut self, frame: &Frame, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = frame.path.as_ref().filter(|path| path.is_file()) {
            self.open_file(path, Some(Position::new(frame.row as u32, 0)), window, cx);
        }
    }
}

/// The point of an arrow up.
fn tip(drawing: &Drawing, color: Hsla) -> impl IntoElement + use<> {
    let paint = move |bounds: Bounds<Pixels>, _: (), window: &mut Window, _: &mut App| {
        let mut path = PathBuilder::fill();
        path.move_to(point(bounds.center().x, bounds.top()));
        path.line_to(bounds.bottom_right());
        path.line_to(bounds.bottom_left());
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    };
    canvas(|_, _, _| (), paint).w(drawing.px(8.)).h(drawing.px(8.))
}

/// Shows that a method is not the user's own.
pub(super) fn outside(text: Div, is: bool) -> Div {
    text.when(is, |text| text.italic().text_color(rgb(look::OUTSIDE)))
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::{Stack, Thread, WAYS, merge, ways};
    use crate::debug::{Frame, Job};

    fn frame(name: &&str) -> Frame {
        Frame { id: 0, name: name.to_string(), path: None, row: 0 }
    }

    fn thread(id: i64, frames: &[&str]) -> Rc<Thread> {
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
    fn tasks_share_what_they_wait_for() {
        let task = |address: &str, frames: &[&str], next: &[&str]| Job {
            address: address.into(),
            frames: frames.iter().map(frame).collect(),
            next: next.iter().map(|next| next.to_string()).collect(),
            ..Job::default()
        };
        let tasks = [
            task("1", &["Delay"], &["2"]),
            task("2", &["Fetch"], &["3", "gone"]),
            task("3", &["Outer"], &[]),
            task("4", &["Delay"], &["5"]),
            task("5", &["Read"], &[]),
            task("6", &["Sleep", "Run"], &[]),
            // These wait for each other, and so begin nowhere.
            task("7", &["A"], &["8"]),
            task("8", &["B"], &["7"]),
        ];
        let ways = ways(&tasks);
        assert_eq!(text(&ways), "2xDelay[1xOuter,Fetch[] 1xRead[]] 1xRun,Sleep[]");
        assert_eq!(ways[0].inner[0].frames.iter().map(|frame| frame.id).collect::<Vec<_>>(), [2, 1]);
    }

    #[test]
    fn many_ways_are_cut_short() {
        // Each of these is awaited by both of the next two.
        let task = |i: usize| Job {
            address: i.to_string(),
            frames: vec![frame(&"A")],
            next: [i / 2 * 2 + 2, i / 2 * 2 + 3].map(|next| next.to_string()).into(),
            ..Job::default()
        };
        let ways = ways(&(0..60).map(task).collect::<Vec<_>>());
        assert_eq!(ways[0].threads.len(), WAYS);
    }
}
