//! What the language server knows across files: usages, rename and formatting.

use std::{cell::Cell, collections::HashMap, ops::Range, path::PathBuf, rc::Rc};

use anyhow::{Context as _, Result};
use gpui_kit::component::{
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    input::{EditorState, Input, InputState, Position, default_context_menu},
    native_menu::NativeMenu,
};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, SharedString, Window, actions, div, px};
use lsp_types::TextEdit;
use ropey::Rope;

use super::{Panel, Workspace};
use crate::{
    csharp::{self, Buffer, Change},
    document, lsp,
};

actions!([FindUsages, Rename, FormatFile]);

/// The usages of one symbol.
pub struct Usages {
    pub name: SharedString,
    pub list: Vec<Usage>,
}

pub struct Usage {
    pub path: PathBuf,
    /// In UTF-16 columns, as the server counts.
    pub at: Position,
    /// The line it is on, and the bytes of the usage in it.
    pub line: SharedString,
    pub hit: Range<usize>,
}

/// Where a command was given.
struct Place {
    buffer: Rc<Buffer>,
    editor: Entity<EditorState>,
    text: Rope,
    offset: usize,
}

/// A file that is not open, with a rename already worked in.
struct Rewrite {
    path: PathBuf,
    text: String,
    format: document::Format,
    stamp: document::Stamp,
}

impl Workspace {
    /// The cursor's place in the open C# file, with the server up to date
    /// about every open file.
    fn place(&mut self, cx: &mut Context<Self>) -> Option<Place> {
        for document in &self.documents {
            if let Some(buffer) = &document.buffer {
                buffer.sync(document.editor.read(cx).text());
            }
        }
        let place = self.documents.get(self.active).and_then(|document| {
            let editor = document.editor.read(cx);
            Some(Place {
                buffer: document.buffer.clone()?,
                editor: document.editor.clone(),
                text: editor.text().clone(),
                offset: editor.cursor(),
            })
        });
        if place.is_none() {
            self.set_status("This needs an open C# file and C# support", cx);
        }
        place
    }

    pub(super) fn find_usages(&mut self, _: &FindUsages, _: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.place(cx) else { return };
        let name = csharp::name_at(&place.text, place.offset);
        if name.is_empty() {
            return self.set_status("Put the cursor on a name to find its usages", cx);
        }
        let answer = place.buffer.usages(&place.text, place.offset);
        let open: HashMap<PathBuf, Rope> = self
            .documents
            .iter()
            .map(|d| (d.path.clone(), d.editor.read(cx).text().clone()))
            .collect();
        self.set_status(format!("Looking for usages of {name}…"), cx);
        self._code = cx.spawn(async move |this, cx| {
            let found = match answer.await {
                Ok(found) => Ok(cx.background_spawn(async move { read_usages(found, open) }).await),
                Err(error) => Err(error),
            };
            this.update(cx, |this, cx| match found {
                Ok(list) => {
                    let count = list.len();
                    let s = if count == 1 { "" } else { "s" };
                    this.set_status(format!("{count} usage{s} of {name}"), cx);
                    this.usages = Some(Rc::new(Usages { name: name.into(), list }));
                    this.panel = Some(Panel::Usages);
                }
                Err(error) => this.set_status(format!("Could not find usages: {error:#}"), cx),
            })
            .ok();
        });
    }

    pub(super) fn rename(&mut self, _: &Rename, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some(place) = self.place(cx) else { return };
        let answer = place.buffer.rename_target(&place.text, place.offset);
        self._code = cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(Some(range)) => {
                    let name = place.text.slice(range).to_string();
                    this.ask_new_name(Rc::new(place), name.into(), window, cx);
                }
                Ok(None) => this.set_status("What is at the cursor cannot be renamed", cx),
                Err(error) => this.set_status(format!("Could not rename: {error:#}"), cx),
            })
            .ok();
        });
    }

    fn ask_new_name(
        &mut self,
        place: Rc<Place>,
        old: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(old.clone()));
        let this = cx.entity().downgrade();
        let opening = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if opening.replace(false) {
                input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.select_all(window, cx);
                });
            }
            let accept = {
                let (this, place, old, input) = (this.clone(), place.clone(), old.clone(), input.clone());
                move |window: &mut Window, cx: &mut App| {
                    let new = input.read(cx).value().trim().to_string();
                    this.update(cx, |this, cx| this.rename_to(&place, &old, new, window, cx)).ok();
                }
            };
            dialog
                .title(format!("Rename {old}"))
                .w(px(420.))
                .on_ok({
                    let accept = accept.clone();
                    move |_, window, cx| {
                        accept(window, cx);
                        true
                    }
                })
                .child(
                    div().flex().gap_2().child(div().flex_1().child(Input::new(&input))).child(
                        Button::new("rename").primary().label("Rename").on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            accept(window, cx);
                        }),
                    ),
                )
        });
    }

    fn rename_to(
        &mut self,
        place: &Place,
        old: &SharedString,
        new: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The dialog would do this too, but only when it has faded out, and
        // what is typed until then would be lost.
        place.editor.update(cx, |editor, cx| editor.focus(window, cx));
        if new.is_empty() || new == *old {
            return;
        }
        if *place.editor.read(cx).text() != place.text {
            return self.set_status("Nothing was renamed: the file changed in the meantime", cx);
        }
        let before = self.texts(cx);
        let open: Vec<PathBuf> = before.iter().map(|(path, _)| path.clone()).collect();
        let answer = place.buffer.rename(&place.text, place.offset, &new);
        let old = old.clone();
        self.set_status(format!("Renaming {old} to {new}…"), cx);
        self._code = cx.spawn_in(window, async move |this, cx| {
            let work = async {
                let Some(changes) = answer.await? else { return Ok(None) };
                let (here, elsewhere): (Vec<_>, Vec<_>) =
                    changes.into_iter().partition(|(path, _)| open.contains(path));
                // All of it is worked out before anything is written.
                let elsewhere = cx.background_spawn(async move {
                    elsewhere.into_iter().map(rewrite).collect::<Result<Vec<_>>>()
                });
                anyhow::Ok(Some((here, elsewhere.await?)))
            };
            let work = work.await;
            this.update_in(cx, |this, window, cx| {
                let status = match work {
                    Ok(Some(_)) if this.texts(cx) != before => {
                        "Nothing was renamed: a file changed in the meantime".into()
                    }
                    Ok(Some((here, elsewhere))) => {
                        let count = here.len() + elsewhere.len();
                        let s = if count == 1 { "" } else { "s" };
                        let done = format!("Renamed {old} to {new} in {count} file{s}");
                        match this.change_files(here, elsewhere, done, window, cx) {
                            Ok(()) => return,
                            Err(error) => format!("Renaming {old} to {new}: {error:#}"),
                        }
                    }
                    Ok(None) => format!("{old} cannot be renamed to {new}"),
                    Err(error) => format!("Nothing was renamed: {error:#}"),
                };
                this.set_status(status, cx);
            })
            .ok();
        });
    }

    fn texts(&self, cx: &App) -> Vec<(PathBuf, Rope)> {
        self.documents.iter().map(|d| (d.path.clone(), d.editor.read(cx).text().clone())).collect()
    }

    /// Changes open files in their editors, where it can be undone, and the
    /// others on disk. The status becomes `done` when all are saved.
    fn change_files(
        &mut self,
        here: Vec<(PathBuf, Vec<TextEdit>)>,
        elsewhere: Vec<Rewrite>,
        done: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let mut open = Vec::new();
        for (path, edits) in here {
            let index = self.documents.iter().position(|d| d.path == path).context("a file was closed")?;
            open.push((index, csharp::changes(self.documents[index].editor.read(cx).text(), &edits)?));
        }
        let mut failed = Vec::new();
        for file in elsewhere {
            let name = file.path.display();
            match document::save(&file.path, &file.text, file.format, file.stamp) {
                Ok(Some(_)) => {}
                Ok(None) => failed.push(format!("{name} (another program changed it)")),
                Err(error) => failed.push(format!("{name} ({error})")),
            }
        }
        // The files that are not open are on disk already. Text that was
        // unsaved before stays the user's to save.
        let mut save = Vec::new();
        for (index, changes) in open {
            let document = &self.documents[index];
            if !document.dirty {
                save.push(document.path.clone());
            }
            change(&document.editor, &changes, window, cx);
        }
        let failed = failed.join(", ");
        // The editors announce their changes after this, which marks the
        // files as unsaved.
        cx.defer_in(window, move |this, window, cx| {
            for path in save {
                let index = this.documents.iter().position(|d| d.path == path);
                if index.is_some_and(|index| !this.save_at(index, window, cx)) {
                    return;
                }
            }
            let status = if failed.is_empty() { done } else { format!("Could not change {failed}") };
            this.set_status(status, cx);
        });
        Ok(())
    }

    pub(super) fn format_file(&mut self, _: &FormatFile, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Place { buffer, editor, text, .. }) = self.place(cx) else { return };
        if self.documents[self.active].generated() {
            return;
        }
        let answer = buffer.format(&text);
        self._code = cx.spawn_in(window, async move |this, cx| {
            let changes = answer.await.and_then(|edits| csharp::changes(&text, &edits));
            this.update_in(cx, |this, window, cx| {
                let status = match changes {
                    Ok(_) if *editor.read(cx).text() != text => "Not formatted: the file changed in the meantime".into(),
                    Ok(changes) if changes.is_empty() => "Already formatted".into(),
                    Ok(changes) => {
                        change(&editor, &changes, window, cx);
                        "Formatted".into()
                    }
                    Err(error) => format!("Could not format: {error:#}"),
                };
                this.set_status(status, cx);
            })
            .ok();
        });
    }
}

/// Changes an editor's text in one undo step; the cursor stays with its text.
fn change(editor: &Entity<EditorState>, changes: &[Change], window: &mut Window, cx: &mut App) {
    editor.update(cx, |editor, cx| {
        let cursor = csharp::moved(changes, editor.cursor());
        // From the end, so that earlier places stay right.
        let edits = csharp::to_editor(editor.text(), changes).into_iter().rev().collect();
        editor.begin_undo_group();
        editor.apply_lsp_edits(&edits, window, cx);
        editor.end_undo_group();
        editor.set_selected_range(cursor..cursor, cx);
        editor.refresh(cx);
    });
}

fn rewrite((path, edits): (PathBuf, Vec<TextEdit>)) -> Result<Rewrite> {
    let read = || {
        let (text, format, stamp) = document::load(&path)?;
        let changes = csharp::changes(&Rope::from_str(&text), &edits)?;
        anyhow::Ok((csharp::apply(&text, &changes), format, stamp))
    };
    let (text, format, stamp) = read().with_context(|| path.display().to_string())?;
    Ok(Rewrite { path, text, format, stamp })
}

/// Adds the line of each usage, from the editor if the file is open.
fn read_usages(found: Vec<lsp_types::Location>, mut texts: HashMap<PathBuf, Rope>) -> Vec<Usage> {
    let mut list: Vec<Usage> = found
        .into_iter()
        .filter_map(|place| {
            let path = lsp::path(place.uri.as_str())?;
            let text = texts.entry(path.clone()).or_insert_with(|| {
                document::load(&path).map(|(text, ..)| Rope::from_str(&text)).unwrap_or_default()
            });
            let (line, hit) = csharp::line_of(text, place.range);
            Some(Usage { path, at: place.range.start, line: line.into(), hit })
        })
        .collect();
    list.sort_by(|a, b| (&a.path, a.at).cmp(&(&b.path, b.at)));
    // A project built for several frameworks reports each place once for each.
    list.dedup_by(|a, b| (&a.path, a.at) == (&b.path, b.at));
    list
}

/// The right-click menu of a C# file.
pub(super) fn menu(menu: NativeMenu, editor: &Entity<EditorState>, readonly: bool, cx: &App) -> NativeMenu {
    let menu = menu
        .menu("Find Usages", Box::new(FindUsages))
        .menu_with_disabled("Rename…", readonly, Box::new(Rename))
        .menu_with_disabled("Format File", readonly, Box::new(FormatFile));
    default_context_menu(menu, editor.read(cx).context_menu_capabilities())
}
