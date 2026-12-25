//! Carries out changes to several files: a rename, a fix, a replacement. They
//! are worked out first, so that they can be shown or given up.

use gpui_kit::component::diff::DiffFile;
use lsp_types::{Diagnostic, DiagnosticSeverity, TextEdit};
use ropey::Rope;

use super::{
    code::{Place, change},
    *,
};
use crate::{csharp::Edits, files};
use anyhow::Context as _;

/// More files than this are not checked for conflicts, which takes a while.
const MAX_CHECKED: usize = 40;
const PATIENCE: Duration = Duration::from_secs(10);
/// How many conflicts a question lists.
const LISTED: usize = 6;

/// A file that is not open, with its changes already worked in.
pub(super) struct Rewrite {
    path: PathBuf,
    old: String,
    text: String,
    format: Format,
    /// What was read, or `None` for a new file.
    stamp: Option<Stamp>,
}

/// Whether changes are shown before they are made.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Preview {
    #[default]
    Never,
    /// As the settings say.
    Settings,
    Always,
}

/// What the status bar says about a change, and what to look out for.
#[derive(Default)]
pub(super) struct Report {
    pub done: String,
    pub failed: &'static str,
    pub refused: String,
    /// The old and the new name, if this is a rename.
    pub renames: Option<(String, String)>,
    pub preview: Preview,
}

/// Changes that are worked out and not yet made.
pub(super) struct Plan {
    /// In editors.
    here: Vec<(PathBuf, Vec<TextEdit>)>,
    elsewhere: Vec<Rewrite>,
    moves: Vec<(PathBuf, PathBuf)>,
    gone: Vec<PathBuf>,
    /// What the open files must still be like.
    before: Vec<(PathBuf, Rope)>,
    report: Report,
    tell: Box<dyn FnOnce(Result<bool, String>)>,
}

impl Plan {
    /// How many files it is about.
    fn count(&self) -> usize {
        let changed = self.here.iter().map(|(path, _)| path).chain(self.elsewhere.iter().map(|file| &file.path));
        let moved = self.moves.iter().map(|(from, _)| from);
        changed.chain(moved).chain(&self.gone).collect::<HashSet<_>>().len()
    }

    fn before(&self, path: &Path) -> Option<&Rope> {
        self.before.iter().find(|(open, _)| open == path).map(|(_, text)| text)
    }

    /// Each changed file with both of its texts.
    fn texts(&self) -> Vec<(&Path, String, String)> {
        let here = self.here.iter().filter_map(|(path, edits)| {
            let text = self.before(path)?;
            let old = text.to_string();
            let new = csharp::apply(&old, &csharp::changes(text, edits).ok()?);
            Some((&**path, old, new))
        });
        here.chain(self.elsewhere.iter().map(|file| (&*file.path, file.old.clone(), file.text.clone()))).collect()
    }

    /// Has files that are named after the type `old` go with its new name.
    fn take_files_along(&mut self, old: &str, new: &str) {
        let declares = |before: &str, after: &str| {
            let has = |text: &str, name: &str| files::types(text).iter().any(|(found, _)| found == name);
            has(before, old) && has(after, new)
        };
        let named = self.texts().into_iter().filter_map(|(path, before, after)| {
            let to = files::follow(path, old, new).filter(|to| files::is_free(path, to))?;
            declares(&before, &after).then(|| (path.to_path_buf(), to))
        });
        let named: Vec<_> = named.collect();
        for (from, to) in named {
            if !self.moves.iter().any(|(moved, _)| *moved == from) {
                self.moves.push((from, to));
            }
        }
    }

    /// What a comparison shows. `name` shortens a path.
    fn files(&self, name: impl Fn(&Path) -> String) -> Vec<DiffFile> {
        let name = |path: &Path| name(path).replace('\\', "/");
        let mut texts = self.texts();
        for (path, _) in &self.moves {
            if !texts.iter().any(|(changed, ..)| changed == path) {
                texts.push((path, String::new(), String::new()));
            }
        }
        texts.sort_by_key(|(path, ..)| *path);
        let mut found = Vec::new();
        for (path, old, new) in texts {
            let there = self.elsewhere.iter().all(|file| file.path != path || file.stamp.is_some());
            let mut patch = git::patch(&name(path), there.then_some(&*old), Some(&new));
            if let Some((_, to)) = self.moves.iter().find(|(from, _)| from == path) {
                let (from, to) = (name(path), name(to));
                let hunks = patch.find("@@ ").map(|at| format!("--- a/{from}\n+++ b/{to}\n{}", &patch[at..]));
                let hunks = hunks.unwrap_or_default();
                patch = format!("diff --git a/{from} b/{to}\nrename from {from}\nrename to {to}\n{hunks}");
            }
            let language = document::language(path);
            let files = DiffFile::parse(&patch).inspect_err(|error| log::warn!("showing a change: {error}"));
            found.extend(files.unwrap_or_default().into_iter().map(|file| file.with_language(language)));
        }
        for path in &self.gone {
            let text = self.before(path).map(|text| text.to_string());
            let text = text.or_else(|| Some(document::load(path).ok()?.0)).unwrap_or_default();
            found.extend(DiffFile::parse(&git::patch(&name(path), Some(&text), None)).unwrap_or_default());
        }
        found
    }

    pub fn failed(&self) -> &'static str {
        self.report.failed
    }
}

impl Workspace {
    /// Makes the changes in `answer`, unless a file changes before it is there.
    pub(super) fn carry_out(
        &mut self,
        answer: impl Future<Output = Result<Option<Edits>>> + 'static,
        report: Report,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.carry_out_and(answer, report, window, cx, |_| {});
    }

    /// The same, and tells whether something changed, or why it could not.
    pub(super) fn carry_out_and(
        &mut self,
        answer: impl Future<Output = Result<Option<Edits>>> + 'static,
        report: Report,
        window: &mut Window,
        cx: &mut Context<Self>,
        tell: impl FnOnce(Result<bool, String>) + 'static,
    ) {
        let before = self.texts(cx);
        let open: Vec<PathBuf> = before.iter().map(|(path, _)| path.clone()).collect();
        // New files end their lines like the one they come from.
        let crlf = self.documents.get(self.active).is_some_and(|document| document.format.crlf);
        self._code = cx.spawn_in(window, async move |this, cx| {
            let work = async {
                let Some(Edits { files, new, moves, gone }) = answer.await? else { return Ok(None) };
                let fixed = files.iter().find(|(path, _)| crate::unreal::is_installed(path));
                anyhow::ensure!(fixed.is_none(), "it would change files of the engine");
                let (here, elsewhere): (Vec<_>, Vec<_>) =
                    files.into_iter().partition(|(path, _)| open.contains(path));
                // All of it is worked out before anything is written.
                let elsewhere = cx.background_spawn(async move {
                    let format = Format { bom: false, crlf };
                    let rewrite = |(path, edits): (PathBuf, Vec<TextEdit>)| {
                        let new = new.contains(&path).then_some(format);
                        rewrite(&path, &edits, new).with_context(|| path.display().to_string())
                    };
                    elsewhere.into_iter().map(rewrite).collect::<Result<Vec<_>>>()
                });
                anyhow::Ok(Some((here, elsewhere.await?, moves, gone)))
            };
            let work = work.await;
            this.update_in(cx, |this, window, cx| match work {
                Ok(Some((here, elsewhere, moves, gone))) => {
                    let tell = Box::new(tell);
                    this.consider(Plan { here, elsewhere, moves, gone, before, report, tell }, window, cx);
                }
                Ok(None) => {
                    this.set_status(report.refused, cx);
                    tell(Ok(false));
                }
                Err(error) => {
                    let status = format!("{}: {error:#}", report.failed);
                    this.set_status(status.clone(), cx);
                    tell(Err(status));
                }
            })
            .ok();
        });
    }

    fn give_up(&mut self, plan: Plan, why: impl std::fmt::Display, cx: &mut Context<Self>) {
        let status = format!("{}: {why}", plan.report.failed);
        self.set_status(status.clone(), cx);
        (plan.tell)(Err(status));
    }

    /// Looks what a rename would break, before anything is changed.
    fn consider(&mut self, mut plan: Plan, window: &mut Window, cx: &mut Context<Self>) {
        let Some((old, new)) = plan.report.renames.clone() else {
            return self.decide(plan, Vec::new(), window, cx);
        };
        if self.texts(cx) != plan.before {
            return self.give_up(plan, "a file changed in the meantime", cx);
        }
        plan.take_files_along(&old, &new);
        let found = self.conflicts(&plan, cx);
        self._code = cx.spawn_in(window, async move |this, cx| {
            let found = found.await;
            this.update_in(cx, |this, window, cx| this.decide(plan, found, window, cx)).ok();
        });
    }

    /// The errors that the plan adds to the files it changes. The server gets
    /// the new texts for a moment, and answers in the order it is asked.
    fn conflicts(&self, plan: &Plan, cx: &Context<Self>) -> impl Future<Output = Vec<String>> + use<> {
        let texts = plan.texts();
        let few = texts.len() <= MAX_CHECKED;
        let mut files = Vec::new();
        for (path, old, new) in texts.into_iter().filter(|_| few) {
            let open = self.documents.iter().find(|document| document.path == path);
            let old = Rope::from_str(&old);
            let buffer = match open {
                Some(document) => document.buffer.clone().map(|buffer| (buffer, false)),
                None => self.server_for(path).cloned().zip(lsp::uri(path).ok()).map(|(server, uri)| {
                    (Buffer::open(server, uri, &old), true)
                }),
            };
            if let Some((buffer, passing)) = buffer {
                files.push((path.to_path_buf(), buffer, passing, old, Rope::from_str(&new)));
            }
        }
        let before: Vec<_> = files.iter().map(|(_, buffer, _, old, _)| buffer.diagnostics(old)).collect();
        // All of them, as they only fit together.
        files.iter().for_each(|(_, buffer, _, _, new)| buffer.sync(new));
        let after: Vec<_> = files.iter().map(|(_, buffer, _, _, new)| buffer.diagnostics(new)).collect();
        for (_, buffer, passing, old, _) in &files {
            buffer.sync(old);
            if *passing {
                buffer.close();
            }
        }
        let names: Vec<_> = files.iter().map(|(path, ..)| path.clone()).collect();
        let timer = cx.background_executor().timer(PATIENCE);
        async move {
            let answers = async {
                let before = futures::future::join_all(before).await;
                (before, futures::future::join_all(after).await)
            };
            let (answers, timer) = (std::pin::pin!(answers), std::pin::pin!(timer));
            let either = futures::future::select(answers, timer).await;
            let futures::future::Either::Left(((before, after), _)) = either else {
                log::warn!("checking a rename took too long");
                return Vec::new();
            };
            let mut found = Vec::new();
            for ((path, before), after) in names.iter().zip(before).zip(after) {
                let (Ok(before), Ok(after)) = (before, after) else { continue };
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let list = added(&before, &after).into_iter();
                found.extend(list.map(|error| format!("{name}:{}: {}", error.range.start.line + 1, error.message)));
            }
            found
        }
    }

    fn decide(&mut self, plan: Plan, conflicts: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.texts(cx) != plan.before {
            return self.give_up(plan, "a file changed in the meantime", cx);
        }
        let show = match plan.report.preview {
            Preview::Never => false,
            Preview::Settings => Settings::of(cx).preview_refactorings,
            Preview::Always => true,
        };
        if conflicts.is_empty() {
            return if show { self.show_plan(plan, window, cx) } else { self.carry(plan, window, cx) };
        }
        let mut question = conflicts.iter().take(LISTED).cloned().collect::<Vec<_>>().join("\n");
        if conflicts.len() > LISTED {
            question += &format!("\n…and {} more", conflicts.len() - LISTED);
        }
        let answers = ["Refactor Anyway", "Show Changes", "Cancel"];
        let answer = self.prompt(PromptLevel::Warning, "Conflicts Detected", Some(&question), &answers, window, cx);
        self._code = cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(0) => this.carry(plan, window, cx),
                Ok(1) => this.show_plan(plan, window, cx),
                _ => this.give_up(plan, "there were conflicts", cx),
            })
            .ok();
        });
    }

    fn show_plan(&mut self, plan: Plan, window: &mut Window, cx: &mut Context<Self>) {
        let count = plan.count();
        let title = plan.report.done.clone();
        let files = plan.files(|path| self.within(path));
        self.set_status(format!("Nothing has changed yet: Apply changes {count} file{}", plural(count)), cx);
        self.compare_plan(plan, title, files, window, cx);
    }

    /// Makes the changes, if they still fit.
    pub(super) fn carry(&mut self, mut plan: Plan, window: &mut Window, cx: &mut Context<Self>) {
        if self.texts(cx) != plan.before {
            return self.give_up(plan, "a file changed in the meantime", cx);
        }
        let count = plan.count();
        plan.report.done += &format!(" in {count} file{}", plural(count));
        match self.change_files(&mut plan, window, cx) {
            Ok(()) => (plan.tell)(Ok(true)),
            Err(error) => self.give_up(plan, format!("{error:#}"), cx),
        }
    }

    pub(super) fn texts(&self, cx: &App) -> Vec<(PathBuf, Rope)> {
        self.documents.iter().map(|d| (d.path.clone(), d.editor.read(cx).text().clone())).collect()
    }

    /// Changes open files in their editors, where it can be undone, and the
    /// others on disk. Several files are saved together, so that the project
    /// fits together on disk; a change to one open file is like typing.
    fn change_files(&mut self, plan: &mut Plan, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        let several = plan.count() > 1;
        let mut open = Vec::new();
        for (path, edits) in &plan.here {
            let index = self.documents.iter().position(|d| d.path == *path).context("a file was closed")?;
            open.push((index, csharp::changes(self.documents[index].editor.read(cx).text(), edits)?));
        }
        // Paths that become free at the same time do not count.
        for (from, to) in &plan.moves {
            let freed = plan.gone.contains(to) || plan.moves.iter().any(|(other, _)| other == to && other != from);
            anyhow::ensure!(freed || files::is_free(from, to), "{} is there already", to.display());
        }
        let rewritten: Vec<_> = plan.elsewhere.iter().map(|file| file.path.clone()).collect();
        let keep = |this: &Self, why: &str| {
            if let Some(Err(error)) = this.versions.store.as_ref().map(|store| store.keep_files(&rewritten, why)) {
                log::warn!("local history: {error:#}");
            }
        };
        keep(self, "Before the refactoring");
        // New files first: what moves there must not vanish if that fails.
        let mut listed = !plan.moves.is_empty() || !plan.gone.is_empty();
        for file in plan.elsewhere.iter().filter(|file| file.stamp.is_none()) {
            document::create(&file.path, &file.text, file.format)
                .with_context(|| format!("could not create {}", file.path.display()))?;
            listed = true;
        }
        let mut failed = Vec::new();
        for Rewrite { path, text, format, stamp, .. } in &plan.elsewhere {
            let Some(stamp) = *stamp else { continue };
            match document::save(path, text, *format, stamp) {
                Ok(Some(_)) => {}
                Ok(None) => failed.push(format!("{} (another program changed it)", path.display())),
                Err(error) => failed.push(format!("{} ({error})", path.display())),
            }
        }
        keep(self, "Refactored");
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
        let (moves, gone) = (std::mem::take(&mut plan.moves), std::mem::take(&mut plan.gone));
        let done = plan.report.done.clone();
        // The editors announce their changes after this, which marks the
        // files as unsaved.
        cx.defer_in(window, move |this, window, cx| {
            for path in save {
                let index = this.documents.iter().position(|d| d.path == path);
                if index.is_some_and(|index| !this.save_at(index, window, cx)) {
                    return;
                }
            }
            for path in gone {
                if let Some(Err(error)) = this.versions.store.as_ref().map(|store| store.keep_deleted(&path)) {
                    log::warn!("local history: {error:#}");
                }
                match files::delete(&path) {
                    Ok(()) => this.forget(&path, window, cx),
                    Err(error) => failed.push(format!("{} ({error:#})", path.display())),
                }
            }
            for (from, to) in moves {
                match this.relocate(&from, &to, window, cx) {
                    Ok(true) => {}
                    Ok(false) => failed.push(format!("{} (it is not saved)", from.display())),
                    Err(error) => failed.push(format!("{} ({error:#})", from.display())),
                }
            }
            let failed = failed.join(", ");
            let status = if failed.is_empty() { done } else { format!("Could not change {failed}") };
            this.set_status(status, cx);
            this.find_again(window, cx);
            if listed {
                this.refresh(window, cx);
            }
        });
        Ok(())
    }

    /// Renames the type that a file is named after, and the file with it.
    /// Tells whether there is one to ask about.
    pub(super) fn offer_type(&mut self, path: &Path, name: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let open = self.documents.iter().find(|document| document.path == *path);
        let text = match open {
            Some(document) => document.editor.read(cx).text().clone(),
            None => match document::load(path) {
                Ok((text, ..)) => Rope::from_str(&text),
                Err(_) => return false,
            },
        };
        let Some((old, at, new)) = files::renamed_type(path, name, &text.to_string()) else { return false };
        if open.map_or(self.server_for(path).is_none(), |document| document.buffer.is_none()) {
            return false;
        }
        let question = format!("The file is named after its type {old}. Rename that to {new} too?");
        let answers = ["Rename Both", "Only the File", "Cancel"];
        let answer = self.prompt(PromptLevel::Info, "Rename Type", Some(&question), &answers, window, cx);
        let (path, name) = (path.to_path_buf(), name.to_string());
        self._code = cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(0) => this.rename_type(&path, &text, at.start, (old, new), window, cx),
                Ok(1) => this.rename_path(&path, &name, window, cx),
                _ => {}
            })
            .ok();
        });
        true
    }

    fn rename_type(
        &mut self,
        path: &Path,
        text: &Rope,
        offset: usize,
        (old, new): (String, String),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.documents.iter().find(|document| document.path == *path);
        if open.is_some_and(|document| document.editor.read(cx).text() != text) {
            return self.set_status("Nothing was renamed: the file changed in the meantime", cx);
        }
        for document in &self.documents {
            if let Some(buffer) = &document.buffer {
                buffer.sync(document.editor.read(cx).text());
            }
        }
        let buffer = match open {
            Some(document) => document.buffer.clone(),
            None => {
                let server = self.server_for(path).cloned().zip(lsp::uri(path).ok());
                server.map(|(server, uri)| Buffer::open(server, uri, text))
            }
        };
        let Some(buffer) = buffer else { return self.set_status("This needs C# support", cx) };
        let answer = buffer.rename(text, offset, &new);
        if open.is_none() {
            buffer.close();
        }
        self.set_status(format!("Renaming {old} to {new}…"), cx);
        self.carry_out(answer, Report::rename(old, new, Preview::Settings), window, cx);
    }

    pub(super) fn rename_to(
        &mut self,
        place: &Place,
        old: &SharedString,
        new: String,
        preview: bool,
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
        let preview = if preview { Preview::Always } else { Preview::Settings };
        self.carry_out(answer, Report::rename(old.to_string(), new, preview), window, cx);
    }
}

impl Report {
    pub(super) fn rename(old: String, new: String, preview: Preview) -> Self {
        Self {
            done: format!("Renamed {old} to {new}"),
            failed: "Nothing was renamed",
            refused: format!("{old} cannot be renamed to {new}"),
            renames: Some((old, new)),
            preview,
        }
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// The errors of kinds that became more, without those that were there.
fn added<'a>(before: &[Diagnostic], after: &'a [Diagnostic]) -> Vec<&'a Diagnostic> {
    let error = |found: &&Diagnostic| found.severity == Some(DiagnosticSeverity::ERROR);
    let count = |list: &[Diagnostic], code| list.iter().filter(error).filter(|found| found.code == code).count();
    let more = |found: &&Diagnostic| count(after, found.code.clone()) > count(before, found.code.clone());
    let known = |found: &&Diagnostic| before.iter().any(|old| old.message == found.message);
    after.iter().filter(error).filter(more).filter(|found| !known(found)).collect()
}

/// `new` is the format for a file that is still to be made.
fn rewrite(path: &Path, edits: &[TextEdit], new: Option<Format>) -> Result<Rewrite> {
    let (old, format, stamp) = match new {
        Some(format) => (String::new(), format, None),
        None => document::load(path).map(|(text, format, stamp)| (text, format, Some(stamp)))?,
    };
    let changes = csharp::changes(&Rope::from_str(&old), edits)?;
    let text = csharp::apply(&old, &changes);
    Ok(Rewrite { path: path.into(), old, text, format, stamp })
}
