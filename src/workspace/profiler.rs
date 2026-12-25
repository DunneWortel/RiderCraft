//! The panel that says where a program spends its time.

use std::{collections::HashSet, io::BufReader, rc::Rc, thread};

use futures::channel::oneshot;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    input::Position,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{
    Level, Notice, Panel, Task, Workspace,
    terminal::How,
    timeline::{OpenProfile, SaveProfile, Strip},
};
use crate::{
    configuration::Configuration,
    debug::Launch,
    icons, look,
    processes::Process,
    profiler::{self, Report, Session, Trace, WAIT},
    settings::Group,
    timeline::Timeline,
};

actions!([ProfileProcess, RunWithProfiler, StopProfiler]);

/// A line of the call tree or of the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Row {
    /// Where it is among the nodes or the spots.
    pub at: usize,
    depth: usize,
}

/// A measurement that goes on.
struct Live {
    name: SharedString,
    /// There once the program has answered.
    session: Option<Session>,
    /// It was asked to end.
    ending: bool,
    /// Whether the program ends with it.
    ends: bool,
    _work: gpui_kit::Task<()>,
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Some(session) = self.session.take().filter(|_| !self.ending) {
            thread::spawn(move || drop(session.stop()));
        }
    }
}

#[derive(Default)]
pub(super) struct Profiler {
    pub trace: Trace,
    pub report: Report,
    pub strip: Strip,
    /// What was measured.
    pub name: SharedString,
    /// Whether time counts in which a thread only waited.
    pub waiting: bool,
    /// The methods by their own time, not the call tree.
    pub flat: bool,
    opened: HashSet<usize>,
    pub rows: Rc<Vec<Row>>,
    selected: Option<usize>,
    live: Option<Live>,
}

impl Profiler {
    /// Draws the time line, once for each trace and way to count.
    fn lay_out(&mut self) {
        let methods = self.report.methods.clone();
        let time = Timeline::new(&self.trace, &methods, self.waiting);
        // The names come from what is listed without a limit.
        let nodes = &self.report.nodes;
        let of = |thread: u64| {
            let end = format!("({thread})");
            self.report.roots.iter().map(|at| &nodes[*at].name).find(|name| name.ends_with(&end)).cloned()
        };
        let names = time.lanes.iter().map(|lane| of(lane.thread).unwrap_or_default().into()).collect();
        (self.strip.time, self.strip.names) = (Rc::new(time), Rc::new(names));
    }

    pub fn add_up(&mut self) {
        let methods = match self.report.methods.is_empty() {
            true => Rc::new(std::mem::take(&mut self.trace.methods)),
            false => self.report.methods.clone(),
        };
        self.report = Report::new(&self.trace, methods, self.waiting, self.strip.chosen.as_ref());
        self.selected = None;
        self.opened.clear();
        // Down to where the time splits up.
        let nodes = &self.report.nodes;
        let mut next = self.report.roots.first().copied();
        while let Some(at) = next {
            self.opened.insert(at);
            next = nodes[at].children.first().copied().filter(|child| nodes[*child].total * 2 > nodes[at].total);
        }
        self.arrange();
    }

    /// Shows the methods by their own time, or what called what.
    pub fn turn(&mut self, flat: bool) {
        self.flat = flat;
        self.selected = None;
        self.arrange();
    }

    pub fn count_waiting(&mut self, waiting: bool) {
        self.waiting = waiting;
        let chosen = self.strip.chosen.take();
        self.add_up();
        self.lay_out();
        if chosen.is_some() {
            self.strip.chosen = chosen;
            self.add_up();
        }
    }

    fn arrange(&mut self) {
        let mut rows = Vec::new();
        if self.flat {
            rows.extend((0..self.report.spots.len()).map(|at| Row { at, depth: 0 }));
        } else {
            let mut left: Vec<Row> = self.report.roots.iter().rev().map(|at| Row { at: *at, depth: 0 }).collect();
            while let Some(row) = left.pop() {
                rows.push(row);
                if self.opened.contains(&row.at) {
                    let children = self.report.nodes[row.at].children.iter().rev();
                    left.extend(children.map(|at| Row { at: *at, depth: row.depth + 1 }));
                }
            }
        }
        self.rows = Rc::new(rows);
    }

    fn fold(&mut self, at: usize) {
        if !self.opened.remove(&at) {
            // What only has one way on opens as far as that goes.
            let mut next = Some(at);
            while let Some(at) = next {
                self.opened.insert(at);
                next = match &*self.report.nodes[at].children {
                    [one] => Some(*one),
                    _ => None,
                };
            }
        }
        self.arrange();
    }

    fn any(&self) -> bool {
        !self.trace.samples.is_empty()
    }
}

impl Workspace {
    pub(super) fn profile(&mut self, _: &RunWithProfiler, window: &mut Window, cx: &mut Context<Self>) {
        if self.profiler.live.is_some() {
            return self.set_status("A program is being profiled already", cx);
        }
        self.start(Task::Profile, window, cx);
    }

    /// Runs a project that was just built, and measures it from its start.
    pub(super) fn run_profiled(&mut self, starts: Configuration, window: &mut Window, cx: &mut Context<Self>) {
        let how = How { task: Task::Profile, report: None };
        let wait = |launch: &mut Launch| launch.env.push((WAIT.to_string(), "1".to_string()));
        self.run_program(starts, how, wait, window, cx);
    }

    pub(super) fn profile_process(&mut self, _: &ProfileProcess, window: &mut Window, cx: &mut Context<Self>) {
        if self.profiler.live.is_some() {
            return self.set_status("A program is being profiled already", cx);
        }
        self.choose_process("Profile a running .NET program", false, window, cx, |this, process: Process, _, cx| {
            this.measure(process.name.into(), process.id, false, cx);
            this.show_panel(Panel::Profiler, cx);
        });
    }

    /// Measures a process until it ends or that is asked for. `waits` says
    /// that it does nothing yet.
    pub(super) fn measure(&mut self, name: SharedString, process: u32, waits: bool, cx: &mut Context<Self>) {
        let (started, session) = oneshot::channel();
        let (ended, trace) = oneshot::channel();
        thread::spawn(move || match Session::start(process, waits) {
            Ok((session, stream)) => {
                drop(started.send(Ok(session)));
                drop(ended.send(Trace::read(BufReader::new(stream))));
            }
            Err(error) => drop(started.send(Err(error))),
        });
        let _work = cx.spawn(async move |this, cx| {
            let found = match session.await {
                Ok(Ok(session)) => {
                    let known = this.update(cx, |this, cx| {
                        if let Some(live) = &mut this.profiler.live {
                            live.session = Some(session);
                            if live.ending {
                                this.stop_measuring(cx);
                            }
                        }
                        cx.notify();
                    });
                    if known.is_err() {
                        return;
                    }
                    trace.await.unwrap_or_else(|_| Err(anyhow::anyhow!("The trace could not be read.")))
                }
                Ok(Err(error)) => Err(error),
                Err(_) => return,
            };
            this.update(cx, |this, cx| this.measured(found, cx)).ok();
        });
        self.set_status(format!("Profiling {name}"), cx);
        self.snapshots.open = false;
        self.profiler.live = Some(Live { name, session: None, ending: false, ends: false, _work });
        cx.notify();
    }

    fn measured(&mut self, found: anyhow::Result<Trace>, cx: &mut Context<Self>) {
        let Some(mut live) = self.profiler.live.take() else { return };
        live.ending = true;
        if live.ends {
            self.interrupt_program(cx);
        }
        match found {
            Ok(trace) if !trace.samples.is_empty() => self.show_profile(live.name.clone(), trace, cx),
            Ok(_) => {
                let notice = Notice::new(Group::Build, Level::Warning, "Nothing was measured");
                self.notify(notice.text(format!("{} ran no .NET code in that time.", live.name)), cx);
            }
            Err(error) => {
                let notice = Notice::new(Group::Build, Level::Warning, format!("{} was not profiled", live.name));
                self.notify(notice.text(format!("{error:#}")), cx);
            }
        }
        cx.notify();
    }

    pub(super) fn show_profile(&mut self, name: SharedString, trace: Trace, cx: &mut Context<Self>) {
        let (waiting, flat) = (self.profiler.waiting, self.profiler.flat);
        self.profiler = Profiler { trace, name, waiting, flat, live: self.profiler.live.take(), ..Default::default() };
        self.profiler.add_up();
        self.profiler.lay_out();
        self.snapshots.open = false;
        self.set_status(format!("{} was profiled", self.profiler.name), cx);
        self.show_panel(Panel::Profiler, cx);
    }

    /// Ends the measurement. What it found shows when all has arrived.
    pub(super) fn stop_measuring(&mut self, cx: &mut Context<Self>) {
        let Some(live) = &mut self.profiler.live else { return };
        live.ending = true;
        let Some(session) = live.session.clone() else { return };
        let name = live.name.clone();
        self.set_status(format!("Reading what was measured of {name}…"), cx);
        let work = cx.background_spawn(async move { session.stop() });
        cx.spawn(async move |this, cx| {
            // One that has ended says so by itself.
            if let Err(error) = work.await {
                log::warn!("ending the measurement: {error:#}");
            }
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
    }

    /// Whether the program that runs waits for its measurement to end first.
    pub(super) fn measures_before_end(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(live) = self.profiler.live.as_mut().filter(|live| live.session.is_some()) else {
            self.profiler.live = None;
            return false;
        };
        live.ends = true;
        if !live.ending {
            self.stop_measuring(cx);
        }
        true
    }

    pub(super) fn clear_profile(&mut self, cx: &mut Context<Self>) {
        self.profiler = Profiler { live: self.profiler.live.take(), ..Default::default() };
        self.snapshots.clear();
        cx.notify();
    }

    /// Whether there is something for the panel to show.
    pub(super) fn has_profile(&self) -> bool {
        self.profiler.any() || self.profiler.live.is_some() || self.snapshots.any()
    }

    /// Opens the source of a method.
    fn show_method(&mut self, method: usize, window: &mut Window, cx: &mut Context<Self>) {
        let method = &self.profiler.report.methods[method];
        let name = method.shown();
        let (Some(module), token) = (method.module.clone(), method.token) else {
            return self.set_status(format!("Nothing is known about the source of {name}"), cx);
        };
        let find = cx.background_spawn(async move { profiler::source(&module, token) });
        cx.spawn_in(window, async move |this, cx| {
            let found = find.await.filter(|(file, _)| file.is_file());
            this.update_in(cx, |this, window, cx| match found {
                Some((file, row)) => this.open_file(&file, Some(Position::new(row as u32, 0)), window, cx),
                None => this.set_status(format!("The source of {name} is not on this computer"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// What is measured, and the buttons for that.
    pub(super) fn render_profiler_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let memory = self.snapshots.open;
        let side = |id, label, tooltip, to: bool| {
            Button::new(id).ghost().small().label(label).tooltip(tooltip).selected(memory == to).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.snapshots.open = to;
                    cx.notify();
                },
            ))
        };
        let (time, heap) = (
            side("profile-time", "Time", "Where a program spends its time", false),
            side("profile-memory", "Memory", "What a program has on its heap", true),
        );
        let bar = match memory {
            true => self.render_snapshot_bar(cx).into_any_element(),
            false => self.render_time_bar(cx).into_any_element(),
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .pb_1()
            .child(time)
            .child(heap)
            .child(div().w(px(1.)).h(px(16.)).mx_1().bg(look::EDGE.rgb()))
            .child(bar)
    }

    fn render_time_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let live = self.profiler.live.as_ref();
        let idle = live.is_none() && self.scan.is_some() && !self.busy();
        let any = self.profiler.any();
        let limited = self.profiler.strip.chosen.is_some();
        let button = |id, label, tooltip, enabled: bool| {
            Button::new(id).ghost().small().label(label).tooltip(tooltip).disabled(!enabled)
        };
        let line = || div().w(px(1.)).h(px(16.)).mx_1().bg(look::EDGE.rgb());
        let view = |id, label, tooltip, flat: bool| {
            button(id, label, tooltip, any).selected(any && self.profiler.flat == flat).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.profiler.turn(flat);
                    cx.notify();
                },
            ))
        };
        let total = any.then(|| format!("{}, {} ms", self.profiler.name, millis(self.profiler.report.total)));
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                button("profile-run", "Profile", "Run the program and measure where it spends its time", idle)
                    .on_click(cx.listener(|this, _, w, cx| this.profile(&RunWithProfiler, w, cx))),
            )
            .child(
                button("profile-process", "Profile Process…", "Measure a program that runs already", live.is_none())
                    .on_click(cx.listener(|this, _, w, cx| this.profile_process(&ProfileProcess, w, cx))),
            )
            .child(
                button(
                    "profile-stop",
                    "Stop and Show",
                    "End the measurement. The program goes on",
                    live.is_some_and(|live| !live.ending),
                )
                .on_click(cx.listener(|this, _, _, cx| this.stop_measuring(cx))),
            )
            .child(line())
            .child(view("profile-tree", "Call Tree", "What called what", false))
            .child(view("profile-spots", "Hot Spots", "The methods by the time they took themselves", true))
            .child(line())
            .child(
                button("profile-waiting", "Waiting", "Also count the time in which a thread only waited", any)
                    .selected(any && self.profiler.waiting)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.profiler.count_waiting(!this.profiler.waiting);
                        cx.notify();
                    })),
            )
            .child(
                button("profile-whole", "Whole Time", "List all again, not only the chosen stretch of time", limited)
                    .on_click(cx.listener(|this, _, _, cx| this.choose_time(None, cx))),
            )
            .child(line())
            .child(
                button("profile-save", "Save…", "Keep the result in a .nettrace file", any)
                    .on_click(cx.listener(|this, _, w, cx| this.save_profile(&SaveProfile, w, cx))),
            )
            .child(
                button("profile-open", "Open…", "Open a .nettrace file, also from dotnet-trace", live.is_none())
                    .on_click(cx.listener(|this, _, w, cx| this.open_profile(&OpenProfile, w, cx))),
            )
            .child(
                button("profile-clear", "Clear", "Forget what was measured", any)
                    .on_click(cx.listener(|this, _, _, cx| this.clear_profile(cx))),
            )
            .children(
                total.map(|total| div().ml_2().text_sm().text_color(cx.theme().muted_foreground).child(total)),
            )
    }

    pub(super) fn render_profiler(&self, cx: &Context<Self>) -> AnyElement {
        if self.snapshots.open {
            return self.render_snapshots(cx);
        }
        let quiet = cx.theme().muted_foreground;
        if let Some(live) = &self.profiler.live {
            let text = match live.ending {
                true => format!("Reading what was measured of {}…", live.name),
                false => format!(
                    "{} is being profiled. The result shows when it ends, or with Stop and Show.",
                    live.name,
                ),
            };
            return div().p_3().text_sm().text_color(quiet).child(text).into_any_element();
        }
        if !self.profiler.any() {
            let text = "Where a program spends its time appears here after it was profiled";
            return div().p_3().text_sm().text_color(quiet).child(text).into_any_element();
        }
        if self.profiler.rows.is_empty() {
            let text = "All threads only waited. Waiting shows for what.";
            let text = div().p_3().text_sm().text_color(quiet).child(text);
            return div().size_full().flex().flex_col().child(self.render_timeline(cx)).child(text).into_any_element();
        }
        let share = || div().flex_none().w(px(140.)).flex().items_center().gap(px(8.));
        let time = || div().flex_none().w(px(100.)).text_right();
        let flat = self.profiler.flat;
        let title = div()
            .flex()
            .flex_none()
            .px_3()
            .pb(px(3.))
            .text_color(quiet)
            .child(div().flex_1().child("Method"))
            .child(share().child(if flat { "Own Share" } else { "Share" }))
            .child(time().child("Total, ms"))
            .child(time().child("Own, ms"));
        let folder = self.scan.as_ref().map(|scan| crate::coverage::key(scan.solution.dir()));
        let report = &self.profiler.report;
        // What is not the user's own code steps back.
        let own: Rc<Vec<bool>> = Rc::new(
            report
                .methods
                .iter()
                .map(|method| {
                    let module = method.module.as_ref().map(|module| crate::coverage::key(module));
                    module.zip(folder.as_ref()).is_some_and(|(module, folder)| module.starts_with(folder))
                })
                .collect(),
        );
        let (rows, selected, all, this) =
            (self.profiler.rows.clone(), self.profiler.selected, report.total.max(1), cx.entity());
        let list = uniform_list("profile", rows.len(), move |range, _, cx| {
            let theme = cx.theme();
            let workspace = this.read(cx);
            let profiler = &workspace.profiler;
            let nodes = if flat { &profiler.report.spots } else { &profiler.report.nodes };
            let row = |i: usize| {
                // The rows can have changed since.
                let row = rows[i];
                let Some(node) = nodes.get(row.at).cloned() else { return div().id(i) };
                let this = this.clone();
                let method = node.method.and_then(|method| Some((method, profiler.report.methods.get(method)?)));
                let mine = method.is_none_or(|(method, _)| own.get(method).copied().unwrap_or(false));
                let inner = node.children.is_empty();
                let arrow = if profiler.opened.contains(&row.at) { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
                let part = if flat { node.own } else { node.total } as f32 / all as f32;
                let bar = div()
                    .w(px(64.))
                    .h(px(5.))
                    .rounded(px(2.))
                    .overflow_hidden()
                    .bg(look::EDGE.rgb())
                    .child(div().h_full().w(relative(part)).bg(look::HEAT.rgb()));
                let note = method.map(|(_, method)| {
                    let takes = if method.module.is_some() { format!("({})", method.takes) } else { String::new() };
                    (takes, method.namespace().to_string())
                });
                let at = row.at;
                div()
                    .id(i)
                    .w_full()
                    .debug_selector(|| format!("profile-row-{i}"))
                    .flex()
                    .items_center()
                    .px_3()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(selected == Some(at), |line| line.bg(theme.list_active))
                    .hover(|line| line.bg(theme.list_hover))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            // Deep calls stay within the panel.
                            .pl(px(12. * row.depth.min(40) as f32))
                            .when(!flat, |line| {
                                let this = this.clone();
                                line.child(div().id("fold").flex_none().size(px(16.)).when(!inner, |place| {
                                    place.child(arrow).on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        this.update(cx, |this, cx| {
                                            this.profiler.fold(at);
                                            cx.notify();
                                        })
                                    })
                                }))
                            })
                            .child(if method.is_some() { icons::METHOD } else { icons::TASKS })
                            .child(div().when(!mine, |name| name.text_color(quiet)).child(node.name.clone()))
                            .children(note.map(|(takes, space)| {
                                div().flex().gap(px(8.)).text_color(quiet).child(takes).child(space)
                            })),
                    )
                    .child(share().child(bar).child(format!("{:.1}%", part * 100.)))
                    .child(time().child(millis(node.total)))
                    .child(time().child(millis(node.own)))
                    .on_click(move |event, window, cx| {
                        this.update(cx, |this, cx| {
                            this.profiler.selected = Some(at);
                            if event.click_count() > 1 {
                                match node.method {
                                    Some(method) => this.show_method(method, window, cx),
                                    None => this.profiler.fold(at),
                                }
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
            .child(self.render_timeline(cx))
            .child(title)
            .child(list.flex_1().min_h_0())
            .into_any_element()
    }
}

/// Nanoseconds as milliseconds, with thousands apart.
pub(super) fn millis(time: u64) -> String {
    let whole = ((time + 500_000) / 1_000_000).to_string();
    let mut text = String::new();
    for (at, digit) in whole.chars().enumerate() {
        if at > 0 && (whole.len() - at) % 3 == 0 {
            text.push(',');
        }
        text.push(digit);
    }
    text
}
