//! What happens to a file as it is saved, and how deep its code is.

use std::time::Duration;

use super::*;
use crate::{
    cleanup::tidy,
    csharp,
    indent::Rules,
    inspections,
    settings::Strip,
};

impl Workspace {
    /// Has the editor indent a file as its `.editorconfig` or its text says.
    pub(super) fn indent(&mut self, index: usize, cx: &mut Context<Self>) {
        let document = &self.documents[index];
        let text = document.editor.read(cx).value();
        let indent = Rules::of(&document.path).indent(&document.path, &text, Settings::of(cx));
        document.page.indent.set(indent);
        if let Some(buffer) = &document.buffer {
            buffer.indent.set(indent);
        }
        let tab = TabSize { tab_size: indent.size, hard_tabs: indent.tabs };
        document.editor.update(cx, |editor, cx| editor.set_tab_size(tab, cx));
    }

    /// Saves a file, without the spaces that the settings do not want. False
    /// if another program changed it.
    pub(super) fn write(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> std::io::Result<bool> {
        let document = &self.documents[index];
        let changes = if document.dirty { self.strays(index, cx) } else { Vec::new() };
        if !changes.is_empty() {
            let editor = document.editor.clone();
            code::change(&editor, &changes, window, cx);
        }
        let document = &mut self.documents[index];
        let path = document.path.clone();
        let before = self.versions.store.is_some().then(|| std::fs::read(&path).ok()).flatten();
        let saved = document.save(cx)?;
        if saved && !changes.is_empty() {
            document.tidied = Some(document.editor.read(cx).text().clone());
        }
        if saved && self.versions.store.is_some() {
            let after = std::fs::read(&path).ok();
            self.keep_change(&path, [before, after], ["Before it was saved", "Saved"], cx);
        }
        Ok(saved)
    }

    fn strays(&self, index: usize, cx: &App) -> Vec<csharp::Change> {
        let document = &self.documents[index];
        let settings = Settings::of(cx);
        // Two spaces at the end of a line mean something there.
        let marked = document.path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("md"));
        let strip = if marked { Strip::Never } else { settings.strip };
        let before = match strip {
            Strip::Modified => document::load(&document.path).map(|(text, ..)| text).unwrap_or_default(),
            _ => String::new(),
        };
        let editor = document.editor.read(cx);
        let row = editor.cursor_position().line as usize;
        Rules::of(&document.path).on_save(&editor.value(), &before, row, strip, settings.end_line)
    }

    /// Saves in a while, if nothing is typed until then.
    pub(super) fn save_later(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let seconds = Settings::of(cx).idle_save;
        if seconds == 0 {
            self._saving = gpui_kit::Task::ready(());
            return;
        }
        self._saving = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(seconds.into())).await;
            this.update_in(cx, |this, window, cx| this.save_by_itself(window, cx)).ok();
        });
    }

    /// Reformats or cleans up files that were just saved, and saves them again.
    pub(super) fn finish_saving(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let settings = Settings::of(cx);
        let (format, clean, steps) = (settings.format_on_save, settings.cleanup_on_save, settings.cleanup);
        let own = settings.inspections.clone();
        if !format && !clean {
            return;
        }
        let files: Vec<_> = paths
            .into_iter()
            .filter_map(|path| {
                let document = self.documents.iter().find(|document| document.path == path)?;
                Some((path, document.buffer.clone()?, document.editor.clone()))
            })
            .collect();
        self._finishing = cx.spawn_in(window, async move |this, cx| {
            for (path, buffer, editor) in files {
                let text = editor.read_with(cx, |editor, _| editor.text().clone());
                let old = text.to_string();
                let changes = if clean && analysis::is_csharp(&path) && !inspections::generated(&old) {
                    let new = tidy(&buffer, &old, steps, &inspections::for_file(&path, &own)).await;
                    new.and_then(|new| csharp::changes(&text, &csharp::line_edits(&old, &new)))
                } else if format {
                    buffer.format(&text).await.and_then(|edits| csharp::changes(&text, &edits))
                } else {
                    continue;
                };
                let done = this.update_in(cx, |this, window, cx| {
                    let index = this.documents.iter().position(|document| document.path == path);
                    match changes {
                        Ok(changes) if changes.is_empty() || *editor.read(cx).text() != text => {}
                        Ok(changes) => {
                            code::change(&editor, &changes, window, cx);
                            if let Some(index) = index
                                && this.save_at(index, window, cx)
                            {
                                this.documents[index].tidied = Some(editor.read(cx).text().clone());
                            }
                        }
                        Err(error) => this.set_status(format!("Saved, but not reformatted: {error:#}"), cx),
                    }
                });
                if done.is_err() {
                    return;
                }
            }
        });
    }
}
