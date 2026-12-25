//! Code cleanup, of the open file or of everything below a row of the explorer.

use std::path::{Path, PathBuf};

use gpui_kit::{Context, Window, actions};
use ropey::Rope;

use super::{Workspace, analysis, files::Row, refactor::{Preview, Report}};
use crate::{
    cleanup::tidy,
    csharp::{self, Buffer, Edits},
    document, indent::Rules, inspections, lsp,
    settings::{Cleanup, Settings},
};

actions!([CleanUp]);

impl Workspace {
    pub(super) fn clean_up(&mut self, _: &CleanUp, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active) else { return };
        self.clean_up_files(vec![document.path.clone()], window, cx);
    }

    /// The files of C# that a row of the explorer stands for.
    pub(super) fn cleanable(&self, row: &Row) -> Vec<PathBuf> {
        let Some(scan) = &self.scan else { return Vec::new() };
        let mut paths = crate::search::paths(scan);
        let projects = &scan.solution.projects;
        paths.retain(|path| {
            analysis::is_csharp(path)
                && match row {
                    Row::Solution => true,
                    Row::Project(project) => project.parent().is_some_and(|dir| path.starts_with(dir)),
                    Row::Group(group) => projects.iter().any(|project| {
                        let folder = project.folders.join("/");
                        let within = folder.strip_prefix(&**group).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
                        within && path.starts_with(project.dir())
                    }),
                    Row::Folder(dir) => path.starts_with(dir),
                    Row::File(file) => path == file,
                    Row::Need { .. } | Row::Scratches => false,
                }
        });
        paths
    }

    pub(super) fn clean_up_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let paths: Vec<_> = paths.into_iter().filter(|path| analysis::is_csharp(path)).collect();
        let settings = Settings::of(cx);
        let (steps, own, usual) = (settings.cleanup, settings.inspections.clone(), settings.clone());
        if paths.is_empty() {
            return self.set_status("Only C# can be cleaned up", cx);
        }
        if steps == (Cleanup { format: false, usings: false, sort: false, redundant: false, style: false }) {
            return self.set_status("The settings leave nothing for a code cleanup to do", cx);
        }
        let Some(client) = self.server.clone() else {
            return self.set_status("The C# language server is not running", cx);
        };
        self.analysis._cleaning = Some(cx.spawn_in(window, async move |this, cx| {
            let count = paths.len();
            let (mut files, mut failed) = (Vec::new(), None);
            for (at, path) in paths.into_iter().enumerate() {
                let open = this.update(cx, |this, cx| {
                    this.set_status(format!("Cleaning up {}… ({} of {count})", name(&path), at + 1), cx);
                    let open = this.documents.iter().find(|document| document.path == path)?;
                    Some((open.buffer.clone()?, open.editor.read(cx).text().to_string()))
                });
                let Ok(open) = open else { return };
                let passing = open.is_none();
                let (buffer, old) = match open {
                    Some(open) => open,
                    None => {
                        let Ok((text, ..)) = document::load(&path) else { continue };
                        let Ok(uri) = lsp::uri(&path) else { continue };
                        let buffer = Buffer::open(client.clone(), uri, &Rope::from_str(&text));
                        buffer.indent.set(Rules::of(&path).indent(&path, &text, &usual));
                        (buffer, text)
                    }
                };
                if !inspections::generated(&old) {
                    match tidy(&buffer, &old, steps, &inspections::for_file(&path, &own)).await {
                        Ok(new) if new != old => files.push((path, old, new)),
                        Ok(_) => {}
                        Err(error) => failed = Some(format!("{}: {error:#}", name(&path))),
                    }
                }
                if passing {
                    buffer.close();
                }
            }
            this.update_in(cx, |this, window, cx| this.put_clean(files, failed, window, cx)).ok();
        }));
    }

    /// Changes the files that are still as they were.
    fn put_clean(
        &mut self,
        files: Vec<(PathBuf, String, String)>,
        failed: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.texts(cx);
        let same = |path: &Path, old: &str| match open.iter().find(|(other, _)| other == path) {
            Some((_, text)) => *text == *old,
            None => document::load(path).is_ok_and(|(text, ..)| text == old),
        };
        let all = files.len();
        let files: Vec<_> = files
            .into_iter()
            .filter(|(path, old, _)| same(path, old))
            .map(|(path, old, new)| (path, csharp::line_edits(&old, &new)))
            .collect();
        if files.is_empty() {
            let status = match failed {
                Some(error) => format!("Could not clean up: {error}"),
                None if all > 0 => "Not cleaned up: the file changed in the meantime".into(),
                None => "Nothing to clean up".into(),
            };
            return self.set_status(status, cx);
        }
        let done = match failed {
            Some(error) => format!("Could not clean up {error}. Cleaned up the code"),
            None => "Cleaned up the code".into(),
        };
        let report = Report { done, failed: "Could not clean up", preview: Preview::Never, ..Default::default() };
        let edits = Edits { files, new: Vec::new(), moves: Vec::new(), gone: Vec::new() };
        self.carry_out(async { Ok(Some(edits)) }, report, window, cx);
    }
}

fn name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into()
}
