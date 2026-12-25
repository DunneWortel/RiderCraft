//! Scratch files: making, listing and running them.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gpui_kit::component::{
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    tree::TreeItem,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{
    Task, Workspace, replace_roots,
    runs::{Halt, How, Running},
};
use crate::{
    debug::Launch,
    scratches::{self, Entry, LANGUAGES},
    settings::{self, Settings},
    terminal::Terminal,
};

actions!([NewScratch, RunScratch]);

pub(super) struct Scratches {
    /// Where they are kept.
    pub root: Option<PathBuf>,
    list: Vec<Entry>,
    _read: Option<gpui_kit::Task<()>>,
}

impl Default for Scratches {
    fn default() -> Self {
        Self { root: settings::file("scratches"), list: Vec::new(), _read: None }
    }
}

impl Scratches {
    /// Their part of the explorer.
    pub fn item(&self) -> Option<TreeItem> {
        self.root.as_ref()?;
        Some(TreeItem::new("scratches", "Scratches and Consoles").folder(true).children(items(&self.list)))
    }

    fn holds(&self, path: &Path) -> bool {
        self.root.as_ref().is_some_and(|root| path.starts_with(root))
    }
}

fn items(entries: &[Entry]) -> Vec<TreeItem> {
    let item = |entry: &Entry| {
        let name = entry.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let item = TreeItem::new(entry.path.to_string_lossy().into_owned(), name);
        match &entry.inside {
            Some(inside) => item.folder(true).children(items(inside)),
            None => item,
        }
    };
    entries.iter().map(item).collect()
}

impl Workspace {
    /// Reads which there are, and shows them if that changed.
    pub(super) fn list_scratches(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.scratches.root.clone() else { return };
        let read = cx.background_spawn(async move { scratches::list(&root) });
        self.scratches._read = Some(cx.spawn(async move |this, cx| {
            let list = read.await;
            this.update(cx, |this, cx| {
                if this.scratches.list != list {
                    this.scratches.list = list;
                    this.show_scratches(cx);
                }
            })
            .ok();
        }));
    }

    fn show_scratches(&mut self, cx: &mut Context<Self>) {
        let item = self.scratches.item();
        self.tree.update(cx, |tree, cx| {
            let Some(solution) = tree.entry(0).map(|entry| entry.item().clone()) else { return };
            replace_roots(tree, std::iter::once(solution).chain(item).collect(), cx);
        });
        cx.notify();
    }

    /// Asks for the language of a new one, which starts with the selected text.
    pub(super) fn ask_scratch(&mut self, _: &NewScratch, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let make = |extension: &'static str| {
                let this = this.clone();
                move |window: &mut Window, cx: &mut App| {
                    this.update(cx, |this, cx| this.new_scratch(extension, window, cx)).ok();
                }
            };
            let buttons = LANGUAGES.iter().enumerate().map(|(i, (name, extension))| {
                let make = make(extension);
                let button = Button::new(*name).label(*name).when(i == 0, |button| button.primary());
                div().debug_selector(move || format!("scratch-{extension}")).child(button.on_click(
                    move |_, window, cx| {
                        window.close_dialog(cx);
                        make(window, cx);
                    },
                ))
            });

            dialog
                .title("New Scratch File")
                .w(px(420.))

                .child(div().flex().flex_wrap().gap_2().children(buttons))
        });
    }

    pub(super) fn new_scratch(&mut self, extension: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.scratches.root.clone() else {
            return self.set_status("There is no folder for scratch files", cx);
        };
        let document = self.documents.get(self.active);
        let mut text = document.map(|document| document.editor.read(cx).selected_value().to_string()).unwrap_or_default();
        if Settings::of(cx).endings.crlf() {
            text = text.replace("\r\n", "\n").replace('\n', "\r\n");
        }
        match scratches::create(&root, extension, &text) {
            Ok(path) => {
                self.open_file(&path, None, window, cx);
                self.list_scratches(cx);
            }
            Err(error) => self.failed("The scratch file was not made", &error, cx),
        }
    }

    pub(super) fn is_scratch_to_run(&self, path: &Path) -> bool {
        self.scratches.holds(path) && scratches::run(path).is_some()
    }

    pub(super) fn run_scratch(&mut self, _: &RunScratch, window: &mut Window, cx: &mut Context<Self>) {
        match self.documents.get(self.active).map(|document| document.path.clone()) {
            Some(path) if self.is_scratch_to_run(&path) => self.run_scratch_at(&path, window, cx),
            _ => self.set_status("Only scratch files of C# and F# can be run", cx),
        }
    }

    pub(super) fn run_scratch_at(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(args), Some(dir)) = (scratches::run(path), path.parent()) else { return };
        if self.busy() {
            return self.set_status("A task is already running", cx);
        }
        if !self.save_dirty(window, cx) {
            return;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let of_it = |one: &&Running| one.scratch.as_deref() == Some(path);
        let live = self.runs.live().find(of_it).map(|one| one.view.clone());
        if let Some(view) = live {
            return self.run_scratch_after(view, path.into(), window, cx);
        }
        let launch = Launch { program: "dotnet".into(), args, dir: dir.into(), ..Default::default() };
        match self.begin(&name, &launch, How { task: Task::Run, report: None }, window, cx) {
            // The new one is in front.
            Ok(()) => self.runs.list[self.runs.shown].scratch = Some(path.into()),
            Err(error) => self.set_status(format!("{name} did not start: {error:#}"), cx),
        }
    }

    /// Ends the last run of a scratch file, then runs it once more.
    fn run_scratch_after(
        &mut self,
        last: Entity<Terminal>,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.halt(&Halt::Program(last.clone()), cx);
        cx.spawn_in(window, async move |this, cx| {
            // A program that does not end within this time is left alone.
            for _ in 0..300 {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                let over = this.update_in(cx, |this, window, cx| {
                    let over = !this.runs.live().any(|one| one.view == last);
                    if over {
                        this.run_scratch_at(&path, window, cx);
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
}
