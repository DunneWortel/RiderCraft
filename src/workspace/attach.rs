//! Attaching the debugger to a program that runs already.

use std::{collections::HashSet, path::PathBuf};

use gpui_kit::base::actions::Cancel;
use gpui_kit::component::{
    ActiveTheme as _, IndexPath, WindowExt as _,
    command::{Command, CommandGroup, CommandItem, CommandState},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::Workspace;
use crate::{debug::Target, icons, processes::{self, Process}};

actions!([AttachToProcess]);

/// A list of running programs to choose from.
pub(super) struct Programs {
    state: Entity<CommandState>,
    all: Vec<Process>,
    pub shown: Vec<Process>,
    asking: bool,
    hint: &'static str,
    /// Whether there may be C++ among them.
    native: bool,
    _ask: gpui_kit::Task<()>,
}

/// One was chosen.
pub(super) struct Picked(pub Process);

impl EventEmitter<Picked> for Programs {}

impl Programs {
    /// `folder` is the solution's; its programs come first. `native` is
    /// whether to list those of the Unreal Engine too.
    pub fn new(folder: Option<PathBuf>, native: bool, hint: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.new(|cx| CommandState::new(window, cx));
        state.update(cx, |state, cx| state.set_loading(true, window, cx));
        let unreal = folder.clone().filter(|_| native);
        let look = cx.background_spawn(async move {
            let mut found = unreal.map(|folder| processes::unreal(&folder)).unwrap_or_default();
            // The editor has .NET in it too, for its tools.
            let others = processes::list(&found.iter().map(|process| process.id).collect::<HashSet<_>>());
            found.extend(others);
            found
        });
        let _ask = cx.spawn_in(window, async move |this, cx| {
            let found = look.await;
            this.update_in(cx, |this, window, cx| {
                this.state.update(cx, |state, cx| state.set_loading(false, window, cx));
                this.take(found, folder.as_deref(), cx);
            })
            .ok();
        });
        Self { state, all: Vec::new(), shown: Vec::new(), asking: true, hint, native, _ask }
    }

    pub fn take(&mut self, mut found: Vec<Process>, folder: Option<&std::path::Path>, cx: &mut Context<Self>) {
        found.retain(|process| !process.is_tool());
        found.sort_by_key(|process| !folder.is_some_and(|folder| process.is_from(folder)));
        (self.all, self.asking) = (found, false);
        let typed = self.state.read(cx).query(cx).to_string();
        self.narrow(&typed, cx);
    }

    /// Lists those whose name, number or command line has all that is typed.
    pub fn narrow(&mut self, typed: &str, cx: &mut Context<Self>) {
        let typed = typed.to_lowercase();
        let fits = |process: &&Process| {
            let text = format!("{} {} {}", process.name, process.id, process.command).to_lowercase();
            typed.split_whitespace().all(|word| text.contains(word))
        };
        self.shown = self.all.iter().filter(fits).cloned().collect();
        cx.notify();
    }

    pub fn pick(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(process) = self.shown.get(row) {
            cx.emit(Picked(process.clone()));
        }
    }
}

impl Render for Programs {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quiet = cx.theme().muted_foreground;
        let asking = self.asking;
        let label = if self.native { "Running Unreal and .NET programs" } else { "Running .NET programs" };
        let item = |process: &Process| {
            let process = process.clone();
            CommandItem::new().label(process.name.clone()).child(move |_, _| {
                let kind = if process.runtime.is_empty() { "C++".into() } else { format!(".NET {}", process.runtime) };
                let note = format!("{}   {kind}   {}", process.id, process.command);
                div()
                    .flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .whitespace_nowrap()
                    .child(icons::TASKS)
                    .child(div().flex_none().child(process.name.clone()))
                    .child(div().min_w_0().truncate().text_color(quiet).child(note))
            })
        };
        let this = cx.entity().downgrade();
        let palette = Command::new(&self.state)
            .filterable(false)
            .bordered(false)
            .placeholder(self.hint)
            .group(CommandGroup::new().label(label).items(self.shown.iter().map(item)))
            .empty(move |_, _, _| {
                let text = if asking { "Looking…" } else { "No such program runs" };
                div().py_4().text_center().text_color(quiet).child(text)
            })
            .on_query({
                let this = this.clone();
                move |typed, _, cx| drop(this.update(cx, |this, cx| this.narrow(typed, cx)))
            })
            .on_confirm(move |index: IndexPath, _, cx| drop(this.update(cx, |this, cx| this.pick(index.row, cx))));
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
    pub(super) fn ask_process(&mut self, _: &AttachToProcess, window: &mut Window, cx: &mut Context<Self>) {
        if self.debugger.session.is_some() {
            return self.set_status("Something is being debugged already", cx);
        }
        let native = self.scan.as_ref().is_some_and(|scan| scan.solution.is_unreal());
        let hint = if native { "Attach to a running editor, game or .NET program" } else { "Attach to a running .NET program" };
        self.choose_process(hint, native, window, cx, |this, process, window, cx| {
            let target = Target::Process { id: process.id, greets: false, native: process.runtime.is_empty() };
            this.debug_target(process.name, move || Ok(target), window, cx);
        });
    }

    /// Lets the user choose a running program, and goes on with it.
    pub(super) fn choose_process(
        &mut self,
        hint: &'static str,
        native: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl Fn(&mut Self, Process, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let folder = self.scan.as_ref().map(|scan| scan.solution.dir().to_path_buf());
        let programs = cx.new(|cx| Programs::new(folder, native, hint, window, cx));
        cx.subscribe_in(&programs, window, move |this, _, Picked(process), window, cx| {
            window.close_dialog(cx);
            then(this, process.clone(), window, cx);
        })
        .detach();
        let opening = std::cell::Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if opening.replace(false) {
                let state = programs.read(cx).state.clone();
                state.update(cx, |state, cx| state.focus(window, cx));
            }
            dialog.close_button(false).w(px(760.)).margin_top(px(90.)).p_0().child(programs.clone())
        });
    }
}
