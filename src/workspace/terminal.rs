//! The panels with terminals: shells, and the program that was run.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use debugger::pty::{Size, Start};
use gpui_kit::component::{
    ActiveTheme as _,
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Panel, Task, View, Workspace, chosen_tab, frame, lit};
use crate::{
    configuration::Configuration,
    debug::{self, Launch},
    icons, look,
    settings::Settings,
    terminal::{Event, Terminal},
};

actions!([ShowTerminal]);

/// How long a program that was asked to stop may take.
const PATIENCE: Duration = Duration::from_secs(2);

/// A shell that ends sooner than this failed to start.
const FAILS_WITHIN: Duration = Duration::from_secs(2);

/// A shell that can be opened.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Kind {
    pub name: String,
    program: PathBuf,
    args: Vec<String>,
}

impl Kind {
    fn new(name: &str, program: impl Into<PathBuf>, args: &[&str]) -> Self {
        let args = args.iter().map(|arg| arg.to_string()).collect();
        Self { name: name.into(), program: program.into(), args }
    }
}

pub(super) struct Shell {
    name: SharedString,
    pub view: Entity<Terminal>,
    since: Instant,
    /// Whether what it wrote is wanted when it is done.
    stays: bool,
    _events: Subscription,
}

#[derive(Default)]
pub(super) struct Shells {
    pub list: Vec<Shell>,
    shown: usize,
}

/// The program that was run last.
pub(super) struct Running {
    name: SharedString,
    pub view: Entity<Terminal>,
    pub live: bool,
    stopping: bool,
    how: How,
    _events: Subscription,
}

/// How a program is run.
#[derive(Clone)]
pub(super) struct How {
    pub task: Task,
    /// Where it leaves what was measured.
    pub report: Option<PathBuf>,
}

/// The shells on this computer, the usual one first.
pub(super) fn kinds() -> Vec<Kind> {
    #[cfg(windows)]
    {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let find = |name: &str| std::env::split_paths(&path).map(|dir| dir.join(name)).find(|file| file.is_file());
        let mut found = Vec::new();
        found.extend(find("pwsh.exe").map(|file| Kind::new("PowerShell", file, &["-NoLogo"])));
        found.extend(find("powershell.exe").map(|file| Kind::new("Windows PowerShell", file, &["-NoLogo"])));
        found.extend(find("cmd.exe").map(|file| Kind::new("Command Prompt", file, &[])));
        // The `bash` on the path may be the one of WSL.
        let git = find("git.exe").and_then(|git| Some(git.parent()?.parent()?.join("bin").join("bash.exe")));
        let bash = git.filter(|file| file.is_file());
        found.extend(bash.map(|file| Kind::new("Git Bash", file, &["--login", "-i"])));
        found.extend(find("wsl.exe").map(|file| Kind::new("WSL", file, &[])));
        found
    }
    #[cfg(not(windows))]
    {
        // Terminals on a Mac start shells as if one logs in.
        let args: &[&str] = if cfg!(target_os = "macos") { &["-l"] } else { &[] };
        let usual = std::env::var("SHELL").ok();
        let others = std::fs::read_to_string("/etc/shells").unwrap_or_default();
        let others = others.lines().filter(|line| line.starts_with('/')).map(str::to_string);
        let mut found: Vec<Kind> = Vec::new();
        // Listed as shells, but not to type in.
        let no_use = ["nologin", "git-shell", "systemd-home-fallback-shell"];
        for file in usual.into_iter().chain(others).chain(["/bin/sh".to_string()]) {
            let name = std::path::Path::new(&file).file_name().unwrap_or_default().to_string_lossy().into_owned();
            let known = found.iter().any(|kind| kind.name == name) || no_use.contains(&name.as_str());
            if !known && std::path::Path::new(&file).is_file() {
                found.push(Kind::new(&name, file, args));
            }
        }
        found
    }
}

/// What to call one more shell: `Local`, then `Local (2)`.
fn next_name(name: &str, taken: &[SharedString]) -> SharedString {
    let names = std::iter::once(name.to_string()).chain((2..).map(|n| format!("{name} ({n})")));
    names.into_iter().find(|name| !taken.iter().any(|other| other == name)).unwrap_or_default().into()
}

impl Workspace {
    // Shells

    /// Shows the shells and types there, or hides them.
    pub(super) fn show_terminal(&mut self, _: &ShowTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let shell = self.shells.list.get(self.shells.shown);
        if self.panel == Some(Panel::Terminal)
            && shell.is_some_and(|shell| shell.view.read(cx).focus.is_focused(window))
        {
            self.panel = None;
            self.focus_code(window, cx);
            return cx.notify();
        }
        self.panel = Some(Panel::Terminal);
        match shell {
            Some(shell) => shell.view.focus_handle(cx).focus(window, cx),
            None => self.open_shell(None, window, cx),
        }
        cx.notify();
    }

    /// Types in the file in front again.
    pub(super) fn focus_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = match self.documents.get(self.active) {
            Some(document) => document.editor.focus_handle(cx),
            None => self.focus.clone(),
        };
        focus.focus(window, cx);
    }

    fn open_shell(&mut self, kind: Option<Kind>, window: &mut Window, cx: &mut Context<Self>) {
        let named = kind.is_some();
        let usual = || {
            let (mut all, wanted) = (kinds(), &Settings::of(cx).shell);
            let at = all.iter().position(|kind| kind.name == *wanted).unwrap_or(0);
            (at < all.len()).then(|| all.swap_remove(at))
        };
        let Some(kind) = kind.or_else(usual) else {
            return self.set_status("No shell was found", cx);
        };
        let taken: Vec<_> = self.shells.list.iter().map(|shell| shell.name.clone()).collect();
        let name = next_name(if named { &kind.name } else { "Local" }, &taken);
        let dir = self.scan.as_ref().map(|scan| scan.solution.dir().to_path_buf()).or_else(std::env::home_dir);
        let start = Start {
            program: kind.program.as_os_str(),
            args: &kind.args,
            dir: dir.as_deref().filter(|dir| dir.is_dir()),
            env: &[("TERM_PROGRAM".to_string(), Some("RiderCraft".to_string()))],
            size: Size::default(),
            held: false,
        };
        match Terminal::start(&start, cx) {
            Ok(view) => self.add_shell(name, view, window, cx),
            Err(error) => self.set_status(format!("{error:#}"), cx),
        }
    }

    /// Runs a command in a terminal of its own, which `stays` when it is done or goes.
    pub(super) fn run_in_terminal(
        &mut self,
        name: &str,
        program: &OsStr,
        args: &[String],
        dir: Option<&Path>,
        stays: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let taken: Vec<_> = self.shells.list.iter().map(|shell| shell.name.clone()).collect();
        let start = Start { program, args, dir, env: &[], size: Size::default(), held: false };
        match Terminal::start(&start, cx) {
            Ok(view) => {
                self.show_panel(Panel::Terminal, cx);
                self.add_shell(next_name(name, &taken), view, window, cx);
                self.shells.list.last_mut().expect("it was just added").stays = stays;
            }
            Err(error) => self.failed(&format!("{} did not start", program.to_string_lossy()), &error, cx),
        }
    }

    fn add_shell(
        &mut self,
        name: SharedString,
        view: Entity<Terminal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let events = cx.subscribe_in(&view, window, |this, view, event, window, cx| {
            let Some(at) = this.shells.list.iter().position(|shell| shell.view == *view) else { return };
            match event {
                Event::Title => cx.notify(),
                // What it said about that can still be read then.
                Event::Ended(code) if *code != 0 && this.shells.list[at].since.elapsed() < FAILS_WITHIN => {
                    let note = format!("The shell ended with exit code {code}.");
                    view.update(cx, |view, cx| view.finish(&note, cx));
                }
                Event::Ended(code) if this.shells.list[at].stays => {
                    let note = if *code == 0 { "Done.".into() } else { format!("It ended with exit code {code}.") };
                    view.update(cx, |view, cx| view.finish(&note, cx));
                }
                Event::Ended(_) => this.close_shell(at, window, cx),
            }
        });
        view.focus_handle(cx).focus(window, cx);
        self.shells.list.push(Shell { name, view, since: Instant::now(), stays: false, _events: events });
        self.shells.shown = self.shells.list.len() - 1;
        cx.notify();
    }

    fn close_shell(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let shells = &mut self.shells;
        let typed = shells.list[at].view.read(cx).focus.is_focused(window);
        shells.list.remove(at);
        if shells.shown > at || shells.shown == shells.list.len() {
            shells.shown = shells.shown.saturating_sub(1);
        }
        match shells.list.get(shells.shown) {
            Some(shell) if typed => shell.view.focus_handle(cx).focus(window, cx),
            Some(_) => {}
            None => {
                if self.panel == Some(Panel::Terminal) {
                    self.panel = None;
                }
                if typed {
                    self.focus_code(window, cx);
                }
            }
        }
        cx.notify();
    }

    /// The tabs of the shells, in the panel's header.
    pub(super) fn render_shells(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let tabs = self.shells.list.iter().enumerate().map(|(at, shell)| {
            let shown = at == self.shells.shown;
            let title = shell.view.read(cx).title.clone();
            chosen_tab(false)
                .id(("shell", at))
                .gap(px(5.))
                .pl(px(8.))
                .pr(px(1.))
                .cursor_pointer()
                .map(|tab| match shown {
                    true => lit(tab, !self.typing),
                    false => tab.hover(|tab| tab.bg(look::FRAME.rgb())),
                })
                .child(div().pt(px(1.)).child(shell.name.clone()))
                .child(
                    frame::tool("close-shell", icons::CLOSE, 18., "Close", true).rounded(px(4.)).on_click(
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_shell(at, window, cx);
                        }),
                    ),
                )
                .when_some(title, |tab, title| {
                    tab.tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(title.clone()).build(window, cx)
                    })
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.shells.shown = at;
                    if let Some(shell) = this.shells.list.get(at) {
                        shell.view.focus_handle(cx).focus(window, cx);
                    }
                    cx.notify();
                }))
        });
        let this = cx.entity();
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .children(tabs)
            .child(
                frame::tool("new-shell", icons::ADD, 24., "New tab", true)
                    .on_click(cx.listener(|this, _, window, cx| this.open_shell(None, window, cx))),
            )
            .child(frame::tool("shell-kinds", icons::CHEVRON_DOWN, 24., "Other shells", true).dropdown_menu(
                move |menu, _, _| {
                    kinds().into_iter().fold(menu, |menu, kind| {
                        let this = this.clone();
                        menu.item(PopupMenuItem::new(kind.name.clone()).on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| this.open_shell(Some(kind.clone()), window, cx));
                        }))
                    })
                },
            ))
    }

    pub(super) fn render_shell(&self) -> AnyElement {
        let shell = self.shells.list.get(self.shells.shown);
        div().size_full().children(shell.map(|shell| shell.view.clone())).into_any_element()
    }

    /// Keys go nowhere if the terminal they were typed in is not shown any
    /// more, so the one in its place gets them, or the code.
    pub(super) fn keep_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let shell = self.shells.list.get(self.shells.shown).map(|shell| &shell.view);
        let run = self.running.as_ref().map(|running| &running.view);
        let console = self.debugger.console.as_ref();
        let shown = match self.panel {
            Some(Panel::Terminal) => shell,
            Some(Panel::Run) => run,
            Some(Panel::Debug) if self.debugger.view == View::Console => console,
            _ => None,
        };
        let typed = |view: &&Entity<Terminal>| view.read(cx).focus.is_focused(window);
        let hidden = [shell, run, console].into_iter().flatten().any(|view| Some(view) != shown && typed(&view));
        if !hidden {
            return;
        }
        let shown = shown.map(|view| view.focus_handle(cx));
        cx.defer_in(window, move |this, window, cx| match shown {
            Some(focus) => focus.focus(window, cx),
            None => this.focus_code(window, cx),
        });
    }

    // The program that was run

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
        self.starting = Some(cx.spawn_in(window, async move |this, cx| {
            let found = find.await;
            this.update_in(cx, |this, window, cx| {
                this.starting = None;
                let started = found.and_then(|mut launch| {
                    change(&mut launch);
                    this.begin(&name, &launch, how, window, cx)
                });
                if let Err(error) = started {
                    this.set_status(format!("{name} did not start: {error:#}"), cx);
                }
            })
            .ok();
        }));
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
        let events = cx.subscribe_in(&view, window, |this, view, event, _, cx| {
            let Some(running) = this.running.as_mut().filter(|running| running.view == *view) else { return };
            if let Event::Ended(code) = event {
                running.live = false;
                let report = running.how.report.take();
                let status = match running.stopping {
                    true => format!("{} was stopped", running.name),
                    false => format!("{} exited with code {code}", running.name),
                };
                let note = format!("Process finished with exit code {code}.");
                view.update(cx, |view, cx| view.finish(&note, cx));
                this.set_status(status, cx);
                if let Some(file) = report {
                    this.read_coverage(file, cx);
                }
            }
        });
        // Whoever typed into the last one, or the debugged one, goes on here.
        let old = self.running.as_ref().map(|running| &running.view);
        if [old, self.debugger.console.as_ref()].into_iter().flatten().any(|old| old.read(cx).focus.is_focused(window)) {
            view.focus_handle(cx).focus(window, cx);
        }
        self.running = Some(Running { name, view, live: true, stopping: false, how, _events: events });
        self.panel = Some(Panel::Run);
        cx.notify();
    }

    pub(super) fn runs(&self) -> bool {
        self.starting.is_some() || self.running.as_ref().is_some_and(|running| running.live)
    }

    /// Asks the program to end as Ctrl+C does, and ends it if it does not or
    /// if it is asked again.
    pub(super) fn stop_program(&mut self, cx: &mut Context<Self>) {
        if self.starting.take().is_some() {
            self.set_status("Run stopped", cx);
        }
        let Some(running) = self.running.as_mut().filter(|running| running.live) else { return };
        let view = running.view.clone();
        if std::mem::replace(&mut running.stopping, true) {
            return view.read(cx).end();
        }
        let (profiled, covered) = (running.how.task == Task::Profile, running.how.report.is_some());
        if profiled && self.measures_before_end(cx) {
            return;
        }
        // The tool that measures it would keep Ctrl+C to itself. It needs a
        // moment to write what it found.
        let patience = match covered {
            true => {
                view.read(cx).end_inner();
                PATIENCE * 10
            }
            false => return self.interrupt_program(cx),
        };
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(patience).await;
            view.update(cx, |view, _| view.end());
        })
        .detach();
    }

    /// Ends the program as Ctrl+C does, and if that does nothing, at once.
    pub(super) fn interrupt_program(&mut self, cx: &mut Context<Self>) {
        let Some(running) = self.running.as_ref().filter(|running| running.live) else { return };
        let view = running.view.clone();
        view.update(cx, |view, _| view.interrupt());
        let patience = PATIENCE;
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(patience).await;
            view.update(cx, |view, _| view.end());
        })
        .detach();
    }

    /// Ends the program, then builds and runs it once more.
    fn run_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.running.as_ref().map_or(Task::Run, |running| running.how.task);
        self.stop_job(cx);
        self.start_when_idle(task, window, cx);
    }

    /// The name of what was run, in the panel's header.
    pub(super) fn render_run_tab(&self) -> Option<impl IntoElement + use<>> {
        let running = self.running.as_ref()?;
        let icon = if running.live { icons::RUN_CONFIG_LIVE } else { icons::RUN_CONFIG };
        Some(
            lit(chosen_tab(false), !self.typing)
                .gap(px(5.))
                .px(px(8.))
                .child(icon)
                .child(div().pt(px(1.)).child(running.name.clone())),
        )
    }

    pub(super) fn render_run_bar(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let ready = self.running.is_some() && self.job.is_none();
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
                frame::tool("run-again", icons::RERUN, 24., super::keymap::tip("Run again", &super::Run, cx), ready)
                    .on_click(cx.listener(|this, _, w, cx| this.run_again(w, cx))),
            )
            .child(
                frame::tool("stop-program", icons::STOP, 24., super::keymap::tip("Stop", &super::Stop, cx), self.runs())
                    .on_click(cx.listener(|this, _, _, cx| this.stop_job(cx))),
            )
    }

    pub(super) fn render_run(&self, cx: &Context<Self>) -> AnyElement {
        match &self.running {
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

#[cfg(test)]
mod tests {
    use super::{kinds, next_name};

    #[test]
    fn shells_have_names_of_their_own() {
        let taken = ["Local".into(), "Local (3)".into()];
        assert_eq!(next_name("Local", &taken), "Local (2)");
        assert_eq!(next_name("Git Bash", &taken), "Git Bash");
        assert!(kinds().iter().all(|kind| kind.program.is_file()));
        assert!(!kinds().is_empty());
        assert!(!kinds().iter().any(|kind| kind.name == "git-shell"));
    }
}
