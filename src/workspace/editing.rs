//! The commands that change lines and selections.

use super::*;
use crate::{
    csharp,
    editing::{self, Comments, Edit, Selected},
};

actions!([
    CommentLines, CommentBlock, DuplicateLines, MoveLinesUp, MoveLinesDown, SelectNextOccurrence,
    SelectAllOccurrences, ExtendSelection, ShrinkSelection,
]);

/// What the commands remember from one time to the next.
#[derive(Default)]
pub(super) struct Selecting {
    /// Whether only whole words are the same, because a cursor started it.
    words: bool,
    /// What the last search for the same text selected.
    found: Vec<Selected>,
    /// What was selected before each time that it grew, and after it.
    grown: Vec<(Vec<Selected>, Vec<Selected>)>,
}

impl Workspace {
    fn edit_lines(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&str, &[Selected], &Path) -> Option<Edit>,
    ) {
        let Some(document) = self.documents.get(self.active) else { return };
        if !document.editor.read(cx).is_editable() || document.generated() {
            return self.set_status("This file cannot be changed", cx);
        }
        let path = document.path.clone();
        document.editor.clone().update(cx, |editor, cx| {
            let text = editor.text().to_string();
            let Some(Edit { changes, selected }) = edit(&text, &editor.selections(), &path) else { return };
            let edits = csharp::to_editor(editor.text(), &changes).into_iter().rev().collect();
            editor.begin_undo_group();
            editor.apply_lsp_edits(&edits, window, cx);
            editor.set_selections(selected, cx);
            editor.end_undo_group();
            editor.refresh(cx);
        });
    }

    fn comment(&mut self, block: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut known = true;
        self.edit_lines(window, cx, |text, selected, path| {
            // Such as Dockerfile, which is all name.
            let kind = path.extension().or(path.file_name())?.to_string_lossy();
            let comments = Comments::of(kind.trim_start_matches('.'));
            known = comments.is_some();
            let toggle = if block { editing::toggle_block_comments } else { editing::toggle_line_comments };
            Some(toggle(text, selected, comments?))
        });
        if !known {
            self.set_status("RiderCraft does not know how this file has comments", cx);
        }
    }

    pub(super) fn comment_lines(&mut self, _: &CommentLines, window: &mut Window, cx: &mut Context<Self>) {
        self.comment(false, window, cx);
    }

    pub(super) fn comment_block(&mut self, _: &CommentBlock, window: &mut Window, cx: &mut Context<Self>) {
        self.comment(true, window, cx);
    }

    pub(super) fn duplicate_lines(&mut self, _: &DuplicateLines, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_lines(window, cx, |text, selected, _| Some(editing::duplicate(text, selected)));
    }

    pub(super) fn move_lines_up(&mut self, _: &MoveLinesUp, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_lines(window, cx, |text, selected, _| editing::move_lines(text, selected, false));
    }

    pub(super) fn move_lines_down(&mut self, _: &MoveLinesDown, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_lines(window, cx, |text, selected, _| editing::move_lines(text, selected, true));
    }

    fn select(
        &mut self,
        cx: &mut Context<Self>,
        choose: impl FnOnce(&str, &[Selected], &Path, &mut Selecting) -> Option<Vec<Selected>>,
    ) {
        let Some(document) = self.documents.get(self.active) else { return };
        let (path, selecting) = (document.path.clone(), &mut self.selecting);
        document.editor.clone().update(cx, |editor, cx| {
            let text = editor.text().to_string();
            if let Some(selected) = choose(&text, &editor.selections(), &path, selecting) {
                editor.set_selections(selected, cx);
                cx.notify();
            }
        });
    }

    pub(super) fn select_next(&mut self, _: &SelectNextOccurrence, _: &mut Window, cx: &mut Context<Self>) {
        self.select(cx, |text, selected, _, selecting| {
            selecting.words &= selecting.found == selected;
            let all = editing::select_next(text, selected, &mut selecting.words)?;
            selecting.found.clone_from(&all);
            Some(all)
        });
    }

    pub(super) fn select_every(&mut self, _: &SelectAllOccurrences, _: &mut Window, cx: &mut Context<Self>) {
        self.select(cx, |text, selected, _, _| editing::select_every(text, selected));
    }

    pub(super) fn extend_selection(&mut self, _: &ExtendSelection, _: &mut Window, cx: &mut Context<Self>) {
        self.select(cx, |text, selected, path, selecting| {
            let csharp = document::language(path) == "csharp";
            let more = editing::extend(text, selected, csharp);
            if more == selected {
                return None;
            }
            if selecting.grown.last().is_none_or(|(_, now)| now != selected) {
                selecting.grown.clear();
            }
            selecting.grown.push((selected.to_vec(), more.clone()));
            Some(more)
        });
    }

    pub(super) fn shrink_selection(&mut self, _: &ShrinkSelection, _: &mut Window, cx: &mut Context<Self>) {
        self.select(cx, |_, selected, _, selecting| {
            let (before, now) = selecting.grown.pop()?;
            if now != selected {
                selecting.grown.clear();
                return None;
            }
            Some(before)
        });
    }
}
