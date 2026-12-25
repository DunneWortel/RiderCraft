//! The panel with shells.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use debugger::pty::{Size, Start};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Panel, View, Workspace, chosen_tab, frame, lit};
// Coverage and the profiler look for it here.
pub(super) use super::runs::How;
use crate::{
    icons, look,
    settings::Settings,
    terminal::{Event, Terminal},
};

actions!([ShowTerminal]);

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
        let run = self.runs.list.get(self.runs.shown).map(|running| &running.view);
        let console = self.debugger.console.as_ref();
        let shown = match self.panel {
            Some(Panel::Terminal) => shell,
            Some(Panel::Run) => run,
            Some(Panel::Debug) if self.debugger.view == View::Console => console,
            _ => None,
        };
        let typed = |view: &&Entity<Terminal>| view.read(cx).focus.is_focused(window);
        let runs = self.runs.list.iter().map(|running| &running.view);
        let hidden = [shell, console].into_iter().flatten().chain(runs).any(|view| Some(view) != shown && typed(&view));
        if !hidden {
            return;
        }
        let shown = shown.map(|view| view.focus_handle(cx));
        cx.defer_in(window, move |this, window, cx| match shown {
            Some(focus) => focus.focus(window, cx),
            None => this.focus_code(window, cx),
        });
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
