//! Local history: when versions of files are kept, and the panel that lists them.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::Button,
    menu::{ContextMenuExt as _, PopupMenuItem},
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{Panel, Workspace, code, compare::{Compare, Source}, history::when};
use crate::{
    document,
    git::{Change, Kind},
    icons,
    local_history::{self, History, Version},
    look, settings,
};

actions!([LocalHistory, PutLabel]);

/// What is kept of the solution's files, and what of it is listed.
pub(super) struct Versions {
    /// The folder for the histories of all solutions.
    pub root: Option<PathBuf>,
    pub store: Option<History>,
    /// The file or folder whose versions are listed.
    of: Option<PathBuf>,
    pub list: Rc<Vec<Version>>,
    /// Writes one after the other, so that they are in the order of what happened.
    work: Task<()>,
    _read: Task<()>,
}

impl Default for Versions {
    fn default() -> Self {
        let root = settings::file("history");
        Self { root, store: None, of: None, list: Rc::default(), work: Task::ready(()), _read: Task::ready(()) }
    }
}

impl Workspace {
    pub(super) fn load_versions(&mut self, solution: &Path, cx: &mut Context<Self>) {
        let versions = &mut self.versions;
        versions.store = versions.root.as_ref().map(|root| History::of(root, solution));
        (versions.of, versions.list) = (None, Rc::default());
        self.keep(cx, |store| store.clean(local_history::now()));
    }

    /// Writes to the history in the background, after what is being written already.
    pub(super) fn keep(&mut self, cx: &mut Context<Self>, write: impl FnOnce(&History) -> anyhow::Result<()> + Send + 'static) {
        let Some(store) = self.versions.store.clone() else { return };
        let before = std::mem::replace(&mut self.versions.work, Task::ready(()));
        self.versions.work = cx.spawn(async move |this, cx| {
            before.await;
            let written = cx.background_spawn(async move { write(&store) }).await;
            if let Err(error) = written {
                log::warn!("local history: {error:#}");
            }
            this.update(cx, |this, cx| {
                this.reread_versions(cx);
                if this.compare.as_ref().is_some_and(|compare| matches!(compare.source, Source::Kept(..))) {
                    this.reread_change(cx);
                }
            })
            .ok();
        });
    }

    /// Keeps what a file was and what it became, without what is not known.
    pub(super) fn keep_change(&mut self, path: &Path, [old, new]: [Option<Vec<u8>>; 2], why: [&'static str; 2], cx: &mut Context<Self>) {
        let (path, at) = (path.to_path_buf(), local_history::now());
        let versions: Vec<_> = [old, new].into_iter().zip(why).filter_map(|(bytes, why)| Some((at, why, bytes?))).collect();
        self.keep(cx, move |store| store.keep(&path, &versions));
    }

    /// Marks this moment in the history of all files.
    pub(super) fn put_label(&mut self, why: String, cx: &mut Context<Self>) {
        let at = local_history::now();
        self.keep(cx, move |store| store.label(&why, at));
    }

    pub(super) fn ask_label(&mut self, _: &PutLabel, window: &mut Window, cx: &mut Context<Self>) {
        self.ask("Put Label", "Put", "", window, cx, |this, label, _, cx| {
            if !label.trim().is_empty() {
                this.put_label(label.trim().to_string(), cx);
            }
        });
    }

    /// Lists the versions of the file in the editor, or of the whole solution.
    pub(super) fn local_history(&mut self, _: &LocalHistory, _: &mut Window, cx: &mut Context<Self>) {
        let file = self.documents.get(self.active).filter(|document| !document.generated());
        let whole = || self.scan.as_ref().map(|scan| scan.solution.dir().to_path_buf());
        if let Some(path) = file.map(|document| document.path.clone()).or_else(whole) {
            self.show_versions(path, cx);
        }
    }

    pub(super) fn show_versions(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.versions.of = Some(path);
        self.show_panel(Panel::Versions, cx);
        self.reread_versions(cx);
    }

    fn reread_versions(&mut self, cx: &mut Context<Self>) {
        let (Some(store), Some(of)) = (self.versions.store.clone(), self.versions.of.clone()) else { return };
        if self.panel != Some(Panel::Versions) {
            return;
        }
        let read = cx.background_spawn(async move { store.under(&of) });
        self.versions._read = cx.spawn(async move |this, cx| {
            let list = read.await;
            this.update(cx, |this, cx| {
                this.versions.list = Rc::new(list);
                cx.notify();
            })
            .ok();
        });
    }

    /// Compares a version with the file as it is now.
    pub(super) fn show_version(&mut self, version: Version, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = version.path.clone() else { return };
        self.show_change(Source::Kept(Change { path, from: None, kind: Kind::Modified }, version), window, cx);
    }

    /// Makes the file what it was in the version that is shown, or one part of it.
    pub(super) fn revert_to(&mut self, part: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Compare { source: Source::Kept(change, version), sides: Some(sides), .. }) = &self.compare else { return };
        let (path, version) = (change.path.clone(), version.clone());
        let shown = sides.as_ref().ok().and_then(|[_, now]| now.clone());
        let result = self.revert(&path, &version, part.map(|part| (part, shown)), window, cx);
        match result {
            Ok(true) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.set_status(format!("Reverted {name} to {}", when((version.at / 1000) as i64)), cx);
            }
            Ok(false) => {}
            Err(error) => self.failed("The file was not reverted", &error, cx),
        }
    }

    /// `part` says which of the changes, and in which text they were counted.
    fn revert(
        &mut self,
        path: &Path,
        version: &Version,
        part: Option<(usize, Option<String>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<bool> {
        let Some(store) = &self.versions.store else { return Ok(false) };
        let old = store.bytes(version)?;
        let find = |this: &Self| this.documents.iter().position(|document| document.path == path);
        if find(self).is_some_and(|index| self.documents[index].dirty && !self.save_at(index, window, cx)) {
            return Ok(false);
        }
        let pick = |old: &str, now: &str| {
            let mut changes = local_history::changes(old, now);
            if let Some((part, shown)) = &part {
                anyhow::ensure!(shown.as_deref() == Some(now) && *part < changes.len(), "It was changed meanwhile. Try again.");
                changes = vec![changes.swap_remove(*part)];
            }
            Ok(changes)
        };
        if let Some(index) = find(self) {
            let editor = self.documents[index].editor.clone();
            let changes = pick(&document::decode(old)?.0, &editor.read(cx).value())?;
            code::change(&editor, &changes, window, cx);
            let path = path.to_path_buf();
            // The editor says after this that it has changed.
            cx.defer_in(window, move |this, window, cx| {
                if let Some(index) = this.documents.iter().position(|document| document.path == path) {
                    this.save_at(index, window, cx);
                }
            });
            return Ok(true);
        }
        let now = std::fs::read(path).ok();
        if part.is_some() {
            let (text, format, stamp) = document::load(path)?;
            let changes = pick(&document::decode(old)?.0, &text)?;
            let saved = document::save(path, &local_history::changed(&text, &changes), format, stamp)?;
            anyhow::ensure!(saved.is_some(), "Another program changed it. Try again.");
        } else {
            std::fs::create_dir_all(path.parent().unwrap_or(path))?;
            std::fs::write(path, old)?;
        }
        let sides = [now, std::fs::read(path).ok()];
        self.keep_change(path, sides, ["Before it was reverted", "Reverted"], cx);
        self.refresh(window, cx);
        self.reread_git(cx);
        Ok(true)
    }

    /// What can be done with a version, above the difference.
    pub(super) fn render_kept(&self, compare: &Compare, cx: &mut Context<Self>) -> Option<Button> {
        let (Source::Kept(..), Some(sides)) = (&compare.source, &compare.sides) else { return None };
        let (label, same) = match sides {
            Ok([_, None]) => ("Bring Back", false),
            Ok([old, now]) => ("Revert to This", old == now),
            Err(_) => ("Revert to This", false),
        };
        let button = Button::new("revert-to").small().label(label).disabled(same);
        Some(button.on_click(cx.listener(|this, _, window, cx| this.revert_to(None, window, cx))))
    }

    pub(super) fn render_versions(&self, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let Some(of) = &self.versions.of else {
            let text = "Local History in the menu of a file or folder lists its versions here";
            return div().p_3().text_sm().text_color(quiet).child(text).into_any_element();
        };
        let bar = div()
            .flex_none()
            .h(px(30.))
            .px_3()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().truncate().text_color(quiet).child(self.within(of)))
            .child(Button::new("put-label").small().label("Put Label…").on_click(
                cx.listener(|this, _, window, cx| this.ask_label(&PutLabel, window, cx)),
            ));
        let body = match self.versions.list.is_empty() {
            true => div().px_3().text_color(quiet).child("Versions are kept from the next change on").into_any_element(),
            false => self.render_version_rows(cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_sm()
            .child(bar)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_version_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let chosen = match self.compare.as_ref().map(|compare| &compare.source) {
            Some(Source::Kept(_, version)) if self.comparing() => Some(version.clone()),
            _ => None,
        };
        let (rows, of, this) = (self.versions.list.clone(), self.versions.of.clone().unwrap_or_default(), cx.entity());
        let row = move |i: usize, cx: &App| {
            let version = &rows[i];
            let line = div()
                .id(i)
                .debug_selector(|| format!("version-row-{i}"))
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.))
                .px_3()
                .whitespace_nowrap()
                .child(if version.path.is_some() { icons::HISTORY } else { icons::LABEL })
                .child(div().w(px(130.)).flex_none().text_color(quiet).child(when((version.at / 1000) as i64)))
                .child(div().flex_none().child(version.why.clone()));
            let Some(path) = &version.path else { return line.into_any_element() };
            // The name of the one file that is listed is above.
            let name = path.strip_prefix(&of).unwrap_or(path).display().to_string();
            let (this, for_menu) = (this.clone(), this.clone());
            let (to_show, to_revert) = (version.clone(), version.clone());
            line.cursor_pointer()
                .when(chosen.as_ref() == Some(version), |line| line.bg(cx.theme().list_active))
                .hover(|line| line.bg(cx.theme().list_hover))
                .child(div().min_w_0().truncate().text_color(quiet).child(name))
                .on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| this.show_version(to_show.clone(), window, cx));
                })
                .context_menu(move |menu, _, _| {
                    let item = |label, act: fn(&mut Self, Version, &mut Window, &mut Context<Self>)| {
                        let (this, version) = (for_menu.clone(), to_revert.clone());
                        PopupMenuItem::new(label).on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| act(this, version.clone(), window, cx));
                        })
                    };
                    let back = if to_revert.gone { "Bring Back" } else { "Revert to This" };
                    menu.item(item("Show Difference", Self::show_version)).item(item(back, |this, version, window, cx| {
                        let Some(path) = version.path.clone() else { return };
                        if let Err(error) = this.revert(&path, &version, None, window, cx) {
                            this.failed("The file was not reverted", &error, cx);
                        }
                    }))
                })
                .into_any_element()
        };
        uniform_list("versions", self.versions.list.len(), move |range, _, cx| range.map(|i| row(i, cx)).collect())
            .size_full()
            .into_any_element()
    }
}

/// The button beside a change that takes just this one back.
pub(super) fn revert_part(this: WeakEntity<Workspace>, part: usize) -> impl IntoElement {
    div()
        .id(("revert-part", part))
        .debug_selector(move || format!("revert-part-{part}"))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .rounded(px(3.))
        .hover(|button| button.bg(look::PRESSED.rgb()))
        .child(icons::REVERT.sized(12.))
        .on_click(move |_, window, cx| {
            this.update(cx, |this, cx| this.revert_to(Some(part), window, cx)).ok();
        })
}
