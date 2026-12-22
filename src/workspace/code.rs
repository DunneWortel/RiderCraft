//! What the language server knows across files: usages, rename, formatting,
//! fixes and refactorings.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context as _, Result};
use gpui_kit::component::{
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    input::{
        CodeActionProvider, Copy, Cut, EditorState, GoToDefinition, Input, InputState, Paste,
        SelectAll, ToggleCodeActions,
    },
    native_menu::NativeMenu,
};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Entity, SharedString, Task, WeakEntity, Window, actions, div, px};
use lsp_types::{CodeAction, TextEdit};
use ropey::Rope;
use serde_json::Value;

use super::{Panel, Workspace};
use crate::{
    csharp::{self, Buffer, Change, Edits},
    document,
    find::Match,
    lsp,
    search::Search,
};

actions!([FindUsages, GoToImplementation, FileMembers, Rename, FormatFile]);

/// Places that have to do with one symbol.
pub struct Usages {
    /// Such as "Usages of Greet".
    pub title: SharedString,
    pub list: Rc<Vec<Match>>,
}

/// Where a command was given.
struct Place {
    buffer: Rc<Buffer>,
    editor: Entity<EditorState>,
    text: Rope,
    offset: usize,
}

/// A file that is not open, with its changes already worked in.
struct Rewrite {
    path: PathBuf,
    text: String,
    format: document::Format,
    /// What was read, or `None` for a new file.
    stamp: Option<document::Stamp>,
}

/// What the status bar says about a change.
pub(super) struct Report {
    pub done: String,
    pub failed: &'static str,
    pub refused: String,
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

    /// The texts in the editors, which may not be saved.
    fn open_texts(&self, cx: &Context<Self>) -> HashMap<PathBuf, Rope> {
        self.documents.iter().map(|d| (d.path.clone(), d.editor.read(cx).text().clone())).collect()
    }

    pub(super) fn go_to_implementation(
        &mut self,
        _: &GoToImplementation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(place) = self.place(cx) else { return };
        let name = csharp::name_at(&place.text, place.offset);
        if name.is_empty() {
            return self.set_status("Put the cursor on a name to find its implementations", cx);
        }
        let answer = place.buffer.implementations(&place.text, place.offset);
        let open = self.open_texts(cx);
        let here = self.documents[self.active].path.clone();
        let cursor = csharp::to_utf16(&place.text, place.offset);
        self.set_status(format!("Looking for implementations of {name}…"), cx);
        self._code = cx.spawn_in(window, async move |this, cx| {
            let found = match answer.await {
                Ok(found) => Ok(cx.background_spawn(async move { read_usages(found, open) }).await),
                Err(error) => Err(error),
            };
            this.update_in(cx, |this, window, cx| {
                let mut list = match found {
                    Ok(list) => list,
                    Err(error) => {
                        return this.set_status(format!("Could not find implementations: {error:#}"), cx);
                    }
                };
                // The server also names the symbol itself, if it has a body.
                list.retain(|found| {
                    let length = found.line[found.hit.clone()].encode_utf16().count() as u32;
                    let name = found.at.character..=found.at.character + length;
                    let under_cursor = found.at.line == cursor.line && name.contains(&cursor.character);
                    found.path != here || !under_cursor
                });
                match list.as_slice() {
                    [] => this.set_status(format!("{name} has no other implementations"), cx),
                    [only] => {
                        this.set_status(format!("The implementation of {name}"), cx);
                        this.open_file(&only.path, Some(only.at), window, cx);
                    }
                    several => {
                        this.set_status(format!("{} implementations of {name}", several.len()), cx);
                        let title = format!("Implementations of {name}").into();
                        this.usages = Some(Rc::new(Usages { title, list: Rc::new(list) }));
                        this.panel = Some(Panel::Usages);
                    }
                }
            })
            .ok();
        });
    }

    pub(super) fn file_members(&mut self, _: &FileMembers, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.place(cx) else { return };
        let answer = place.buffer.members(&place.text);
        let path = self.documents[self.active].path.clone();
        let cursor = csharp::to_utf16(&place.text, place.offset);
        let search = cx.new(|cx| Search::in_file(path, cursor, answer, window, cx));
        self.show_search(search, window, cx);
    }

    pub(super) fn find_usages(&mut self, _: &FindUsages, _: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.place(cx) else { return };
        let name = csharp::name_at(&place.text, place.offset);
        if name.is_empty() {
            return self.set_status("Put the cursor on a name to find its usages", cx);
        }
        let answer = place.buffer.usages(&place.text, place.offset);
        let open = self.open_texts(cx);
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
                    this.usages = Some(Rc::new(Usages { title: format!("Usages of {name}").into(), list: Rc::new(list) }));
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
        let answer = place.buffer.rename(&place.text, place.offset, &new);
        self.set_status(format!("Renaming {old} to {new}…"), cx);
        let report = Report {
            done: format!("Renamed {old} to {new}"),
            failed: "Nothing was renamed",
            refused: format!("{old} cannot be renamed to {new}"),
        };
        self.carry_out(answer, report, window, cx);
    }

    /// Makes the changes in `answer`, unless a file changes before it is there.
    pub(super) fn carry_out(
        &mut self,
        answer: impl Future<Output = Result<Option<Edits>>> + 'static,
        report: Report,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.texts(cx);
        let open: Vec<PathBuf> = before.iter().map(|(path, _)| path.clone()).collect();
        // New files end their lines like the one they come from.
        let crlf = self.documents.get(self.active).is_some_and(|document| document.format.crlf);
        self._code = cx.spawn_in(window, async move |this, cx| {
            let work = async {
                let Some(Edits { files, new }) = answer.await? else { return Ok(None) };
                let (here, elsewhere): (Vec<_>, Vec<_>) =
                    files.into_iter().partition(|(path, _)| open.contains(path));
                // All of it is worked out before anything is written.
                let elsewhere = cx.background_spawn(async move {
                    let format = document::Format { bom: false, crlf };
                    let rewrite = |(path, edits): (PathBuf, Vec<TextEdit>)| {
                        let new = new.contains(&path).then_some(format);
                        rewrite(&path, &edits, new).with_context(|| path.display().to_string())
                    };
                    elsewhere.into_iter().map(rewrite).collect::<Result<Vec<_>>>()
                });
                anyhow::Ok(Some((here, elsewhere.await?)))
            };
            let work = work.await;
            this.update_in(cx, |this, window, cx| {
                let Report { done, failed, refused } = report;
                let status = match work {
                    Ok(Some(_)) if this.texts(cx) != before => {
                        format!("{failed}: a file changed in the meantime")
                    }
                    Ok(Some((here, elsewhere))) => {
                        let count = here.len() + elsewhere.len();
                        let s = if count == 1 { "" } else { "s" };
                        let done = format!("{done} in {count} file{s}");
                        match this.change_files(here, elsewhere, done, window, cx) {
                            Ok(()) => return,
                            Err(error) => format!("{failed}: {error:#}"),
                        }
                    }
                    Ok(None) => refused,
                    Err(error) => format!("{failed}: {error:#}"),
                };
                this.set_status(status, cx);
            })
            .ok();
        });
    }

    pub(super) fn texts(&self, cx: &App) -> Vec<(PathBuf, Rope)> {
        self.documents.iter().map(|d| (d.path.clone(), d.editor.read(cx).text().clone())).collect()
    }

    /// Changes open files in their editors, where it can be undone, and the
    /// others on disk. Several files are saved together, so that the project
    /// fits together on disk; a change to one open file is like typing.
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
        let several = open.len() + elsewhere.len() > 1;
        // New files first: what moves there must not vanish if that fails.
        let mut created = false;
        for file in elsewhere.iter().filter(|file| file.stamp.is_none()) {
            document::create(&file.path, &file.text, file.format)
                .with_context(|| format!("could not create {}", file.path.display()))?;
            created = true;
        }
        let mut failed = Vec::new();
        for Rewrite { path, text, format, stamp } in elsewhere {
            let Some(stamp) = stamp else { continue };
            match document::save(&path, &text, format, stamp) {
                Ok(Some(_)) => {}
                Ok(None) => failed.push(format!("{} (another program changed it)", path.display())),
                Err(error) => failed.push(format!("{} ({error})", path.display())),
            }
        }
        // The files that are not open are on disk already. Text that was
        // unsaved before stays the user's to save.
        let mut save = Vec::new();
        for (index, changes) in open {
            let document = &self.documents[index];
            if several && !document.dirty {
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
            this.find_again(window, cx);
            if created {
                this.refresh(window, cx);
            }
        });
        Ok(())
    }

    fn find_fixes(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Task<Result<(Rope, Vec<Value>)>> {
        let Some(place) = self.place(cx) else { return Task::ready(Ok(Default::default())) };
        if self.documents[self.active].generated() {
            self.set_status("This file cannot be changed", cx);
            return Task::ready(Ok(Default::default()));
        }
        let answer = place.buffer.fixes(&place.text, range.clone());
        self.set_status("Looking for fixes…", cx);
        cx.spawn(async move |this, cx| {
            let found = answer.await;
            this.update(cx, |this, cx| {
                let editor = place.editor.read(cx);
                let moved = *editor.text() != place.text || editor.selected_range() != range;
                let (status, found) = match found {
                    Ok(_) if moved => ("".into(), Vec::new()),
                    Ok(found) if found.is_empty() => ("Nothing to fix or refactor here".into(), found),
                    Ok(found) => ("".into(), found),
                    Err(error) => (format!("Could not look for fixes: {error:#}"), Vec::new()),
                };
                this.set_status(status, cx);
                (place.text, found)
            })
        })
    }

    fn apply_fix(&mut self, fix: Value, seen: &Rope, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Place { buffer, text, .. }) = self.place(cx) else { return };
        if text != *seen {
            return self.set_status("Nothing was changed: the file changed in the meantime", cx);
        }
        let title = fix["title"].as_str().unwrap_or_default();
        let report = Report {
            done: format!("Applied “{title}”"),
            failed: "Nothing was changed",
            refused: format!("“{title}” cannot be done here"),
        };
        self.set_status(format!("Applying “{title}”…"), cx);
        self.carry_out(buffer.fix(&text, fix), report, window, cx);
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

/// The menu of fixes and refactorings at the cursor.
#[derive(Clone)]
pub(super) struct Fixes {
    workspace: WeakEntity<Workspace>,
    /// The text the menu is about.
    text: Rc<RefCell<Rope>>,
    /// What the menu shows next, after a fix that leaves a choice.
    choices: Rc<RefCell<Vec<Value>>>,
}

impl Fixes {
    pub(super) fn new(workspace: WeakEntity<Workspace>) -> Self {
        Self { workspace, text: Rc::default(), choices: Rc::default() }
    }
}

pub(super) fn menu_items(fixes: Vec<Value>) -> Vec<CodeAction> {
    let item = |fix: Value| {
        let more = if csharp::choices(&fix).is_empty() { "" } else { " ›" };
        let title = format!("{}{more}", fix["title"].as_str().unwrap_or_default());
        CodeAction { title, data: Some(fix), ..Default::default() }
    };
    let mut items: Vec<_> = fixes.into_iter().map(item).collect();
    // The menu is as wide as the first item it ever showed, also when it goes
    // on to a list of choices. So all are this wide, the most it has room for.
    const WIDEST: usize = 44;
    for CodeAction { title, .. } in &mut items {
        if title.chars().count() > WIDEST {
            *title = title.chars().take(WIDEST - 1).chain(['…']).collect();
        }
    }
    if let Some(CodeAction { title, .. }) = items.first_mut() {
        title.extend(std::iter::repeat_n('\u{a0}', WIDEST - title.chars().count()));
    }
    items
}

impl CodeActionProvider for Fixes {
    fn id(&self) -> SharedString {
        "csharp".into()
    }

    fn code_actions(
        &self,
        _: Entity<EditorState>,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<CodeAction>>> {
        let choices = self.choices.take();
        if !choices.is_empty() {
            return Task::ready(Ok(menu_items(choices)));
        }
        let found = match self.workspace.update(cx, |this, cx| this.find_fixes(range, cx)) {
            Ok(found) => found,
            Err(error) => return Task::ready(Err(error)),
        };
        let this = self.clone();
        cx.spawn(async move |_| {
            let (text, found) = found.await?;
            this.text.replace(text);
            Ok(menu_items(found))
        })
    }

    fn perform_code_action(
        &self,
        editor: Entity<EditorState>,
        action: CodeAction,
        _: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let fix = action.data.unwrap_or_default();
        let choices = csharp::choices(&fix);
        let this = self.clone();
        // The editor is still being updated, and the menu still closing.
        window.spawn(cx, async move |cx| {
            cx.update(|window, cx| {
                editor.update(cx, |editor, cx| editor.focus(window, cx));
                if choices.is_empty() {
                    let text = this.text.borrow().clone();
                    this.workspace.update(cx, |workspace, cx| workspace.apply_fix(fix, &text, window, cx))
                } else {
                    this.choices.replace(choices);
                    window.dispatch_action(Box::new(ToggleCodeActions), cx);
                    Ok(())
                }
            })?
        })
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

/// `new` is the format for a file that is still to be made.
fn rewrite(path: &Path, edits: &[TextEdit], new: Option<document::Format>) -> Result<Rewrite> {
    let (text, format, stamp) = match new {
        Some(format) => (String::new(), format, None),
        None => document::load(path).map(|(text, format, stamp)| (text, format, Some(stamp)))?,
    };
    let changes = csharp::changes(&Rope::from_str(&text), edits)?;
    Ok(Rewrite { path: path.into(), text: csharp::apply(&text, &changes), format, stamp })
}

/// Adds the line of each usage, from the editor if the file is open.
fn read_usages(found: Vec<lsp_types::Location>, mut texts: HashMap<PathBuf, Rope>) -> Vec<Match> {
    let mut list: Vec<Match> = found
        .into_iter()
        .filter_map(|place| {
            let path = lsp::path(place.uri.as_str())?;
            let text = texts.entry(path.clone()).or_insert_with(|| {
                document::load(&path).map(|(text, ..)| Rope::from_str(&text)).unwrap_or_default()
            });
            let (line, hit) = csharp::line_of(text, place.range);
            Some(Match { path, at: place.range.start, line: line.into(), hit })
        })
        .collect();
    list.sort_by(|a, b| (&a.path, a.at).cmp(&(&b.path, b.at)));
    // A project built for several frameworks reports each place once for each.
    list.dedup_by(|a, b| (&a.path, a.at) == (&b.path, b.at));
    list
}

/// The right-click menu of a C# file.
pub(super) fn menu(menu: NativeMenu, editor: &Entity<EditorState>, readonly: bool, cx: &App) -> NativeMenu {
    let can = editor.read(cx).context_menu_capabilities();
    menu.menu_with_disabled("Fix or Refactor…", readonly, Box::new(ToggleCodeActions))
        .menu("Go to Definition", Box::new(GoToDefinition))
        .menu("Go to Implementation", Box::new(GoToImplementation))
        .menu("Find Usages", Box::new(FindUsages))
        .menu("Members of This File…", Box::new(FileMembers))
        .menu_with_disabled("Rename…", readonly, Box::new(Rename))
        .menu_with_disabled("Format File", readonly, Box::new(FormatFile))
        .separator()
        .menu_with_disabled("Cut", readonly || !can.is_copyable(), Box::new(Cut))
        .menu_with_disabled("Copy", !can.is_copyable(), Box::new(Copy))
        .menu_with_disabled("Paste", readonly, Box::new(Paste))
        .separator()
        .menu("Select All", Box::new(SelectAll))
}
