//! The programs that were run, each in a tab of its own, and what Stop stops.

use std::{collections::VecDeque, ffi::OsString, path::PathBuf, time::{Duration, SystemTime}};

use debugger::pty::{Size, Start};
use gpui_kit::base::actions::Cancel;
use gpui_kit::component::{
    ActiveTheme as _, IndexPath, WindowExt as _,
    command::{Command, CommandGroup, CommandItem, CommandState},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Level, Notice, Panel, Task, Work, Workspace, chosen_tab, editor, frame, keymap, lit};
use crate::{
    configuration::Configuration,
    debug::{self, Launch},
    icons::{self, Glyph},
    look,
    settings::Group,
    steps::{self, Step},
    terminal::{Event, Terminal},
    unreal,
};

/// How long a program that was asked to stop may take.
const PATIENCE: Duration = Duration::from_secs(2);

/// The programs that were run, those that ended too until their tab is closed.
#[derive(Default)]
pub(super) struct Runs {
    pub list: Vec<Running>,
    pub shown: usize,
    /// One that is about to run, and what it waits for.
    pub starting: Option<(SharedString, gpui_kit::Task<()>)>,
    plan: Option<Plan>,
}

/// What is still to be done to start what was asked for.
struct Plan {
    name: String,
    steps: VecDeque<Step>,
    /// How the first one starts. The others just run.
    task: Task,
    /// Whether something of it was done.
    begun: bool,
    waits: Waits,
}

/// What a plan needs before it goes on.
#[derive(PartialEq)]
enum Waits {
    /// The program that starts now has to have started.
    Start,
    /// It has to have ended too.
    End,
    /// This one has to end.
    Program(Entity<Terminal>),
}

pub(super) struct Running {
    pub name: SharedString,
    pub view: Entity<Terminal>,
    pub live: bool,
    stopping: bool,
    /// Whether its tab goes away when it ends.
    closing: bool,
    how: How,
    /// The scratch file it runs, if it is not of a configuration.
    pub scratch: Option<PathBuf>,
    _events: Subscription,
}

/// How a program is run.
#[derive(Clone)]
pub(super) struct How {
    pub task: Task,
    /// Where it leaves what was measured.
    pub report: Option<PathBuf>,
}

impl Runs {
    pub fn live(&self) -> impl Iterator<Item = &Running> {
        self.list.iter().filter(|one| one.live)
    }

    /// Whether something was asked for that has not all started yet.
    pub fn is_starting(&self) -> bool {
        self.starting.is_some() || self.plan.is_some()
    }

    /// Whether what is done now belongs to what was done just before.
    pub fn goes_on(&self) -> bool {
        self.plan.as_ref().is_some_and(|plan| plan.begun)
    }

    /// Does nothing more of what was planned.
    pub fn give_up(&mut self) {
        self.plan = None;
    }

    pub fn is_live(&self, name: &str) -> bool {
        self.live().any(|one| one.name == name)
    }

    fn of(&mut self, view: &Entity<Terminal>) -> Option<&mut Running> {
        self.list.iter_mut().find(|one| one.view == *view)
    }
}

/// Something that Stop can end.
#[derive(Clone, PartialEq)]
pub(super) enum Halt {
    /// A build or tests.
    Job,
    Starting,
    Debugged,
    Program(Entity<Terminal>),
}

/// A short list to choose from. The one chosen is told by its place.
struct Choices {
    state: Entity<CommandState>,
    all: Vec<(Glyph, SharedString)>,
    shown: Vec<usize>,
    title: &'static str,
}

struct Chose(usize);

impl EventEmitter<Chose> for Choices {}

impl Choices {
    fn narrow(&mut self, typed: &str, cx: &mut Context<Self>) {
        let typed = typed.to_lowercase();
        let fits = |at: &usize| {
            let name = self.all[*at].1.to_lowercase();
            typed.split_whitespace().all(|word| name.contains(word))
        };
        self.shown = (0..self.all.len()).filter(fits).collect();
        cx.notify();
    }
}

impl Render for Choices {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let item = |at: &usize| {
            let (icon, name) = self.all[*at].clone();
            CommandItem::new().label(name.clone()).child(move |_, _| {
                div().flex().items_center().gap_2().child(icon).child(name.clone())
            })
        };
        let this = cx.entity().downgrade();
        let palette = Command::new(&self.state)
            .filterable(false)
            .bordered(false)
            .placeholder(self.title)
            .group(CommandGroup::new().items(self.shown.iter().map(item)))
            .on_query({
                let this = this.clone();
                move |typed, _, cx| drop(this.update(cx, |this, cx| this.narrow(typed, cx)))
            })
            .on_confirm(move |index: IndexPath, _, cx| {
                this.update(cx, |this, cx| {
                    if let Some(at) = this.shown.get(index.row) {
                        cx.emit(Chose(*at));
                    }
                })
                .ok();
            });
        // On its own, the palette's Escape first clears the text.
        div()
            .capture_action(|_: &Cancel, window, cx| {
                cx.stop_propagation();
                window.close_dialog(cx);
            })
            .child(palette)
    }
}

impl Workspace {
    /// Lets the user choose one of a few, and goes on with its place.
    pub(super) fn choose(
        &mut self,
        title: &'static str,
        all: Vec<(Glyph, SharedString)>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let choices = cx.new(|cx| {
            let state = cx.new(|cx| CommandState::new(window, cx));
            Choices { state, shown: (0..all.len()).collect(), all, title }
        });
        cx.subscribe_in(&choices, window, move |this, _, Chose(at), window, cx| {
            window.close_dialog(cx);
            then(this, *at, window, cx);
        })
        .detach();
        let opening = std::cell::Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if opening.replace(false) {
                let state = choices.read(cx).state.clone();
                state.update(cx, |state, cx| state.focus(window, cx));
            }
            dialog.close_button(false).w(px(460.)).margin_top(px(90.)).p_0().child(choices.clone())
        });
    }

    // Starting

    /// Runs a project that was just built. `change` can start it in another way.
    pub(super) fn run_program(
        &mut self,
        starts: Configuration,
        how: How,
        change: impl FnOnce(&mut Launch) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = starts.name.clone();
        self.set_status(format!("Starting {name}…"), cx);
        let find = cx.background_spawn(async move { debug::target(&starts) });
        let listener = self.unreal.listener.clone();
        let starting = cx.spawn_in(window, {
            let name = name.clone();
            async move |this, cx| {
                let found = find.await;
                this.update_in(cx, |this, window, cx| {
                    let task = this.runs.starting.take();
                    let started = found.and_then(|mut launch| {
                        change(&mut launch);
                        editor::invite(listener.as_deref(), &mut launch);
                        this.begin(&name, &launch, how, window, cx)
                    });
                    match started {
                        Ok(()) => this.started(window, cx),
                        Err(error) => {
                            this.runs.give_up();
                            this.set_status(format!("{name} did not start: {error:#}"), cx);
                        }
                    }
                    // This is that task, which ends here anyway.
                    task.into_iter().for_each(|(_, task)| task.detach());
                })
                .ok();
            }
        });
        self.runs.starting = Some((name.into(), starting));
    }

    /// Goes on with the plan once a program of it has started.
    fn started(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.runs.list.get(self.runs.shown).map(|running| running.view.clone());
        match (&mut self.runs.plan, view) {
            (Some(plan), Some(view)) if plan.waits == Waits::End => plan.waits = Waits::Program(view),
            _ => self.go_on(window, cx),
        }
    }

    /// Does the next step of the plan.
    pub(super) fn go_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = &mut self.runs.plan else { return };
        let Some(step) = plan.steps.pop_front() else { return self.runs.give_up() };
        plan.waits = Waits::Start;
        let work = match step {
            // One of blueprints alone starts as it is.
            Step::Build(build) if unreal::is_project(&build.target) && unreal::target(&build.target).is_none() => {
                return self.go_on(window, cx);
            }
            Step::Build(build) => Work::Build(build),
            Step::Tool(tool) => Work::Tool(tool),
            Step::Finish(one) => {
                plan.waits = Waits::End;
                plan.begun = true;
                return self.run_program(one, How { task: Task::Run, report: None }, |_| {}, window, cx);
            }
            Step::Start(one) => {
                let task = std::mem::replace(&mut plan.task, Task::Run);
                plan.begun = true;
                if plan.steps.is_empty() {
                    self.runs.give_up();
                }
                return match task {
                    Task::Debug => {
                        self.launch(one, window, cx);
                        self.go_on(window, cx);
                    }
                    Task::Cover => self.run_covered(one, window, cx),
                    Task::Profile => self.run_profiled(one, window, cx),
                    _ => self.run_program(one, How { task, report: None }, |_| {}, window, cx),
                };
            }
        };
        let task = plan.task;
        match self.start_job(task, work, window, cx) {
            true => self.runs.plan.iter_mut().for_each(|plan| plan.begun = true),
            false => self.runs.give_up(),
        }
    }

    pub(super) fn begin(
        &mut self,
        name: &str,
        launch: &Launch,
        how: How,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let env: Vec<_> = launch.env.iter().map(|(name, value)| (name.clone(), Some(value.clone()))).collect();
        let view = Terminal::start(
            &Start {
                program: &OsString::from(&launch.program),
                args: &launch.args,
                dir: Some(&launch.dir),
                env: &env,
                size: Size::default(),
                held: false,
            },
            cx,
        )?;
        let measured = view.read(cx).process().filter(|_| how.task == Task::Profile);
        self.watch_program(name.to_string().into(), view, how, window, cx);
        self.set_status(format!("Running {name}"), cx);
        if let Some(process) = measured {
            self.measure(name.to_string().into(), process, true, cx);
        }
        Ok(())
    }

    fn watch_program(
        &mut self,
        name: SharedString,
        view: Entity<Terminal>,
        how: How,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let events = cx.subscribe_in(&view, window, |this, view, event, window, cx| {
            if let Event::Ended(code) = event {
                this.program_ended(view, i64::from(*code), window, cx);
            }
        });
        // It takes the place of the one before it of that name.
        let old = self.runs.list.iter().position(|one| one.name == name && !one.live);
        // Whoever typed into the last one, or the debugged one, goes on here.
        let last = self.runs.list.get(old.unwrap_or(self.runs.shown)).map(|one| &one.view);
        if [last, self.debugger.console.as_ref()].into_iter().flatten().any(|old| old.read(cx).focus.is_focused(window)) {
            view.focus_handle(cx).focus(window, cx);
        }
        let new = Running { name, view, live: true, stopping: false, closing: false, how, scratch: None, _events: events };
        match old {
            Some(at) => {
                self.runs.list[at] = new;
                self.runs.shown = at;
            }
            None => {
                self.runs.list.push(new);
                self.runs.shown = self.runs.list.len() - 1;
            }
        }
        self.panel = Some(Panel::Run);
        cx.notify();
    }

    fn program_ended(&mut self, view: &Entity<Terminal>, code: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(running) = self.runs.of(view) else { return };
        running.live = false;
        let (report, closing) = (running.how.report.take(), running.closing);
        let status = match running.stopping {
            true => format!("{} was stopped", running.name),
            false => format!("{} exited with code {code}", running.name),
        };
        let failed = running.stopping || code != 0;
        let name = running.name.clone();
        let note = format!("Process finished with exit code {code}.");
        view.update(cx, |view, cx| view.finish(&note, cx));
        self.set_status(status, cx);
        if let Some(file) = report {
            self.read_coverage(file, cx);
        }
        if closing {
            self.drop_run(view, window, cx);
        }
        // Something may wait for its end.
        match self.runs.plan.as_ref().filter(|plan| plan.waits == Waits::Program(view.clone())) {
            Some(plan) if failed => {
                let text = format!("{name} runs before it, and ended with code {code}.");
                let notice = Notice::new(Group::Build, Level::Error, format!("{} did not start", plan.name));
                self.runs.give_up();
                self.notify(notice.text(text), cx);
            }
            Some(_) => self.go_on(window, cx),
            None => {}
        }
    }

    /// All that starting this one takes. Says so if it cannot be.
    fn plan(&mut self, starts: &Configuration, cx: &mut Context<Self>) -> Option<Vec<Step>> {
        let solution = &self.scan.as_ref()?.solution.path;
        let all = self.configurations.all();
        let steps = steps::parts(starts, all).and_then(|parts| steps::plan(&parts, all, solution));
        steps.map_err(|error| self.set_status(error.to_string(), cx)).ok()
    }

    /// The names of the configurations that run on the way.
    fn runs_with(&mut self, starts: &Configuration, cx: &mut Context<Self>) -> Option<Vec<String>> {
        let mut names = Vec::new();
        for step in self.plan(starts, cx)? {
            if let Step::Start(one) | Step::Finish(one) = step
                && !names.contains(&one.name)
            {
                names.push(one.name);
            }
        }
        Some(names)
    }

    /// Starts a configuration. What of it runs already has to end first.
    pub(super) fn start_configuration(
        &mut self,
        starts: Configuration,
        task: Task,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(why) = self.cannot(task) {
            return self.set_status(why, cx);
        }
        let Some(names) = self.runs_with(&starts, cx) else { return };
        if starts.parts.is_some() && matches!(task, Task::Cover | Task::Profile) {
            return self.set_status("Only one program is measured at a time: choose one of the compound", cx);
        }
        let live: Vec<_> = names.iter().map(|name| name.as_str()).filter(|name| self.is_live(name)).collect();
        let question = match live[..] {
            [] => return self.prepare(starts, task, window, cx),
            [name] => format!("{name} is running already. Stop it and start it again?"),
            _ => format!("{} are running already. Stop them and start them again?", live.join(", ")),
        };
        self.confirm(PromptLevel::Info, "Already Running", &question, "Stop and Rerun", window, cx, move |this, w, cx| {
            this.restart(starts, task, w, cx);
        });
    }

    /// Does what a configuration needs before it starts, and starts it.
    fn prepare(&mut self, starts: Configuration, task: Task, window: &mut Window, cx: &mut Context<Self>) {
        let Some(steps) = self.plan(&starts, cx).map(VecDeque::from) else { return };
        if !self.save_dirty(window, cx) {
            return;
        }
        match task {
            Task::Cover => self.coverage.began = Some(SystemTime::now()),
            Task::Debug => self.debugger.since = Some(SystemTime::now()),
            _ => {}
        }
        self.runs.plan = Some(Plan { name: starts.name, steps, task, begun: false, waits: Waits::Start });
        self.go_on(window, cx);
    }

    /// What stands before a configuration in the toolbar.
    pub(super) fn icon_of(&self, name: &str) -> icons::Glyph {
        let parts = self.configurations.all().iter().find(|one| one.name == name).and_then(|one| one.parts.as_ref());
        match parts {
            _ if self.is_live(name) => icons::RUN_CONFIG_LIVE,
            Some(parts) if parts.iter().any(|part| self.is_live(part)) => icons::RUN_CONFIG_LIVE,
            Some(_) => icons::COMPOUND,
            None => icons::RUN_CONFIG,
        }
    }

    /// Whether a program of that name runs or is debugged.
    pub(super) fn is_live(&self, name: &str) -> bool {
        self.runs.is_live(name) || self.debugged().is_some_and(|debugged| debugged == name)
    }

    /// Ends the programs of a configuration, then builds and starts it once more.
    pub(super) fn restart(&mut self, starts: Configuration, task: Task, window: &mut Window, cx: &mut Context<Self>) {
        let Some(names) = self.runs_with(&starts, cx) else { return };
        let live = self.runs.live().filter(|one| names.iter().any(|name| one.name == *name));
        for view in live.map(|one| one.view.clone()).collect::<Vec<_>>() {
            self.halt(&Halt::Program(view), cx);
        }
        if task == Task::Debug || self.debugged().is_some_and(|debugged| names.iter().any(|name| debugged == *name)) {
            self.halt(&Halt::Debugged, cx);
        }
        cx.spawn_in(window, async move |this, cx| {
            // A program that does not end within this time is left alone.
            for _ in 0..300 {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                let over = this.update_in(cx, |this, window, cx| {
                    let in_use = task == Task::Debug && this.debugged().is_some();
                    let over = !this.busy() && !in_use && !names.iter().any(|name| this.is_live(name));
                    if over {
                        this.prepare(starts.clone(), task, window, cx);
                    }
                    over
                });
                if over.unwrap_or(true) {
                    return;
                }
            }
        })
        .detach();
    }

    /// The configuration of that name, or the chosen one if it is gone.
    pub(super) fn named(&self, name: &str) -> Option<Configuration> {
        let all = self.configurations.all().iter();
        all.clone().find(|one| one.name == name).or(self.configurations.chosen()).cloned()
    }

    /// Runs what the tab in front ran once more.
    pub(super) fn run_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(running) = self.runs.list.get(self.runs.shown) else { return };
        if let Some(path) = running.scratch.clone() {
            return self.run_scratch_at(&path, window, cx);
        }
        let task = running.how.task;
        if let Some(starts) = self.named(&running.name) {
            self.restart(starts, task, window, cx);
        }
    }

    // Stopping

    /// Everything that Stop could end now.
    pub(super) fn stoppable(&self) -> Vec<(Halt, SharedString)> {
        let mut found = Vec::new();
        let tests = self.debugger.session.as_ref().is_some_and(|session| session.tests);
        // Tests that are debugged end with their host.
        if let Some((task, _)) = self.job.as_ref().filter(|_| !tests) {
            found.push((Halt::Job, task.label().into()));
        }
        found.extend(self.runs.starting.iter().map(|(name, _)| (Halt::Starting, name.clone())));
        found.extend(self.debugged().map(|name| (Halt::Debugged, format!("{name} (debugged)").into())));
        found.extend(self.runs.live().map(|one| (Halt::Program(one.view.clone()), one.name.clone())));
        found
    }

    /// Stops what runs. If there is more than one, asks which.
    pub(super) fn stop(&mut self, _: &super::Stop, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.stoppable();
        match &found[..] {
            [] => {}
            [(only, _)] => self.halt(only, cx),
            _ => {
                let mut rows: Vec<_> = found.iter().map(|(_, name)| (icons::RUN_CONFIG_LIVE, name.clone())).collect();
                rows.push((icons::STOP, "Stop all".into()));
                self.choose("Stop which one?", rows, window, cx, move |this, at, _, cx| match found.get(at) {
                    Some((one, _)) => this.halt(one, cx),
                    None => this.stop_job(cx),
                });
            }
        }
    }

    pub(super) fn halt(&mut self, what: &Halt, cx: &mut Context<Self>) {
        match what {
            Halt::Job => {
                if let Some((_, job)) = &self.job {
                    self.stopped = true;
                    job.stop();
                }
            }
            Halt::Starting => {
                self.runs.give_up();
                if self.runs.starting.take().is_some() {
                    self.set_status("Run stopped", cx);
                }
            }
            Halt::Debugged => self.stop_debugging(cx),
            Halt::Program(view) => self.stop_program(view, cx),
        }
    }

    /// Asks the program to end as Ctrl+C does, and ends it if it does not or
    /// if it is asked again.
    fn stop_program(&mut self, view: &Entity<Terminal>, cx: &mut Context<Self>) {
        let Some(running) = self.runs.of(view).filter(|one| one.live) else { return };
        if std::mem::replace(&mut running.stopping, true) {
            return view.read(cx).end();
        }
        let (profiled, covered) = (running.how.task == Task::Profile, running.how.report.is_some());
        if profiled && self.measures_before_end(cx) {
            return;
        }
        if !covered {
            return interrupt(view, cx);
        }
        // The tool that measures it would keep Ctrl+C to itself. It needs a
        // moment to write what it found.
        view.read(cx).end_inner();
        end_after(view, PATIENCE * 10, cx);
    }

    /// Ends the program that was measured.
    pub(super) fn interrupt_program(&mut self, cx: &mut Context<Self>) {
        let measured = self.runs.live().find(|one| one.how.task == Task::Profile).map(|one| one.view.clone());
        if let Some(view) = measured {
            interrupt(&view, cx);
        }
    }

    // The window

    /// Closes a tab. If its program runs, asks first and ends it.
    pub(super) fn close_run(&mut self, view: &Entity<Terminal>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(running) = self.runs.of(view) else { return };
        if !running.live {
            return self.drop_run(view, window, cx);
        }
        let question = format!("{} is still running.", running.name);
        let view = view.clone();
        self.confirm(PromptLevel::Warning, "Close Tab", &question, "Stop and Close", window, cx, move |this, w, cx| {
            match this.runs.of(&view) {
                Some(running) if running.live => {
                    running.closing = true;
                    this.halt(&Halt::Program(view), cx);
                }
                // It ended while the question stood there.
                _ => this.drop_run(&view, w, cx),
            }
        });
    }

    fn drop_run(&mut self, view: &Entity<Terminal>, window: &mut Window, cx: &mut Context<Self>) {
        let runs = &mut self.runs;
        let Some(at) = runs.list.iter().position(|one| one.view == *view) else { return };
        let typed = view.read(cx).focus.is_focused(window);
        runs.list.remove(at);
        if runs.shown > at || runs.shown == runs.list.len() {
            runs.shown = runs.shown.saturating_sub(1);
        }
        if typed {
            match runs.list.get(runs.shown) {
                Some(next) => next.view.focus_handle(cx).focus(window, cx),
                None => self.focus_code(window, cx),
            }
        }
        cx.notify();
    }

    /// The tabs of what was run, in the panel's header.
    pub(super) fn render_run_tabs(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let tabs = self.runs.list.iter().enumerate().map(|(at, running)| {
            let icon = if running.live { icons::RUN_CONFIG_LIVE } else { icons::RUN_CONFIG };
            let view = running.view.clone();
            chosen_tab(false)
                .id(("run", at))
                .gap(px(5.))
                .pl(px(8.))
                .pr(px(1.))
                .cursor_pointer()
                .map(|tab| match at == self.runs.shown {
                    true => lit(tab, !self.typing),
                    false => tab.hover(|tab| tab.bg(look::FRAME.rgb())),
                })
                .child(icon)
                .child(div().pt(px(1.)).child(running.name.clone()))
                .child(frame::tool("close-run", icons::CLOSE, 18., "Close", true).rounded(px(4.)).on_click(cx.listener(
                    move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_run(&view, window, cx);
                    },
                )))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.runs.shown = at;
                    if let Some(running) = this.runs.list.get(at) {
                        running.view.focus_handle(cx).focus(window, cx);
                    }
                    cx.notify();
                }))
        });
        div().flex().items_center().gap(px(4.)).children(tabs)
    }

    pub(super) fn render_run_bar(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let shown = self.runs.list.get(self.runs.shown);
        let live = shown.is_some_and(|running| running.live);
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
                frame::tool("run-again", icons::RERUN, 24., "Run again", shown.is_some() && !self.busy())
                    .on_click(cx.listener(|this, _, w, cx| this.run_again(w, cx))),
            )
            .child(
                frame::tool("stop-program", icons::STOP, 24., keymap::tip("Stop", &super::Stop, cx), live).on_click(
                    cx.listener(|this, _, _, cx| {
                        let shown = this.runs.list.get(this.runs.shown).map(|running| running.view.clone());
                        if let Some(view) = shown {
                            this.halt(&Halt::Program(view), cx);
                        }
                    }),
                ),
            )
    }

    pub(super) fn render_run(&self, cx: &Context<Self>) -> AnyElement {
        match self.runs.list.get(self.runs.shown) {
            Some(running) => running.view.clone().into_any_element(),
            None => div()
                .p_3()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("What a program writes appears here when it is run")
                .into_any_element(),
        }
    }
}

/// Ends the program as Ctrl+C does, and if that does nothing, at once.
fn interrupt(view: &Entity<Terminal>, cx: &mut Context<Workspace>) {
    view.update(cx, |view, _| view.interrupt());
    end_after(view, PATIENCE, cx);
}

fn end_after(view: &Entity<Terminal>, patience: Duration, cx: &mut Context<Workspace>) {
    let view = view.clone();
    cx.spawn(async move |_, cx| {
        cx.background_executor().timer(patience).await;
        view.update(cx, |view, _| view.end());
    })
    .detach();
}
