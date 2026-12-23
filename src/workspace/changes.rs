//! What was changed in an open file since the last commit: marks beside the
//! code, and what was there before.

use gpui_kit::StyledText;
use gpui_kit::component::{highlighter::SyntaxHighlighter, input::Rope};

use super::{compare::Source, *};
use crate::git::{Change, Hunk, Kind};

/// How long typing pauses before the marks follow.
pub(super) const HUNK_DELAY: Duration = Duration::from_millis(200);

/// The change that is looked at, and where the mouse was.
pub(super) struct Peek {
    path: PathBuf,
    hunk: Hunk,
    at: Point<Pixels>,
}

/// The rows that a change covers in the new text. For lines that are gone, the row after them.
fn rows(hunk: &Hunk) -> Range<usize> {
    hunk.new.start..hunk.new.end.max(hunk.new.start + 1)
}

fn lines(text: &str, lines: Range<usize>) -> String {
    text.split_inclusive('\n').skip(lines.start).take(lines.len()).collect()
}

impl Workspace {
    /// Reads the open files as they were in the last commit.
    pub(super) fn read_bases(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.vcs.repo.clone() else {
            for document in &mut self.documents {
                document.base = None;
                document.hunks = Rc::default();
            }
            return;
        };
        let marked = |path: &PathBuf| {
            path.starts_with(&repo.root)
                && !matches!(self.vcs.kinds.get(path), Some(Kind::Unversioned | Kind::Added | Kind::Conflict))
        };
        let changes = &self.vcs.state.changes;
        let was = |path: &PathBuf| changes.iter().find(|c| c.path == *path).and_then(|c| c.from.clone());
        let open: Vec<_> = self.documents.iter().map(|d| (d.path.clone(), marked(&d.path), was(&d.path))).collect();
        let read = cx.background_spawn(async move {
            let base = |(path, marked, was): (PathBuf, bool, Option<PathBuf>)| {
                let text = marked.then(|| repo.text("HEAD", was.as_ref().unwrap_or(&path))).flatten();
                let text = text.and_then(|bytes| document::decode(bytes).ok()).map(|(text, _)| Arc::<str>::from(text));
                (path, text)
            };
            open.into_iter().map(base).collect::<Vec<_>>()
        });
        self.vcs.bases = cx.spawn(async move |this, cx| {
            let bases = read.await;
            this.update(cx, |this, cx| {
                for (path, base) in bases {
                    for index in this.all_at(&path) {
                        if this.documents[index].base != base {
                            this.documents[index].base = base.clone();
                            this.find_hunks(index, Duration::ZERO, cx);
                        }
                    }
                }
            })
            .ok();
        });
    }

    /// Compares an open file with the last commit, once typing pauses.
    pub(super) fn find_hunks(&mut self, index: usize, delay: Duration, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get_mut(index) else { return };
        let Some(base) = document.base.clone() else {
            document.hunks = Rc::default();
            return cx.notify();
        };
        let editor = document.editor.downgrade();
        document._hunks = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok(text) = editor.read_with(cx, |editor, _| editor.text().clone()) else { return };
            let work = async move { git::hunks(&base, &text.to_string()) };
            let hunks = cx.background_executor().spawn(work).await;
            this.update(cx, |this, cx| {
                let document = this.documents.iter_mut().find(|d| d.editor.downgrade() == editor);
                if let Some(document) = document {
                    document.hunks = Rc::new(hunks);
                    cx.notify();
                }
            })
            .ok();
        });
    }

    fn hunks(&self) -> &[Hunk] {
        let document = self.documents.get(self.active);
        document.map(|document| &**document.hunks).unwrap_or_default()
    }

    /// Shows what was in a row before. False if nothing changed there.
    pub(super) fn peek_at(&mut self, row: usize, at: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let hunk = self.hunks().iter().find(|hunk| rows(hunk).contains(&row)).cloned();
        let (Some(hunk), true) = (hunk, Settings::of(cx).changes) else { return false };
        self.peek = Some(Peek { path: self.documents[self.active].path.clone(), hunk, at });
        cx.notify();
        true
    }

    /// Goes to the change after or before the cursor, and from the last to the first.
    pub(super) fn go_to_hunk(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, here)) = self.here(cx) else { return };
        let (hunks, row) = (self.hunks(), here.line as usize);
        let next = match forward {
            true => hunks.iter().find(|hunk| hunk.new.start > row).or(hunks.first()),
            false => hunks.iter().rev().find(|hunk| rows(hunk).end <= row).or(hunks.last()),
        };
        match next.map(|hunk| hunk.new.start) {
            Some(row) => self.open_file(&path, Some(Position::new(row as u32, 0)), window, cx),
            None => self.set_status("Nothing has changed here since the last commit", cx),
        }
    }

    /// Puts back what a change replaced, which can be undone like typing.
    pub(super) fn undo_hunk(&mut self, hunk: &Hunk, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active) else { return };
        // The marks may be behind what was typed.
        let (Some(base), true) = (&document.base, document.hunks.contains(hunk)) else { return };
        let mut old = lines(base, hunk.old.clone());
        let text: Rope = document.editor.read(cx).text().clone();
        let start_of = |row: usize| if row < text.lines_len() { text.line_start_offset(row) } else { text.len() };
        let (mut start, end) = (start_of(hunk.new.start), start_of(hunk.new.end));
        // At the end of a file without a last line end, that comes before the line instead of after it.
        if end == text.len() && !old.is_empty() && hunk.new.is_empty() && text.len() > 0 && !text.to_string().ends_with('\n') {
            old.insert(0, '\n');
        } else if old.is_empty() && end == text.len() && !base.ends_with('\n') {
            start = start.saturating_sub(1);
        }
        let range = lsp_types::Range::new(text.offset_to_position(start), text.offset_to_position(end));
        let edits = vec![lsp_types::TextEdit { range, new_text: old }];
        document.editor.update(cx, |editor, cx| editor.apply_lsp_edits(&edits, window, cx));
    }

    pub(super) fn render_peek(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let peek = self.peek.as_ref()?;
        let document = self.documents.get(self.active).filter(|document| document.path == peek.path)?;
        let old = lines(document.base.as_ref()?, peek.hunk.old.clone());
        let (hunk, path) = (peek.hunk.clone(), peek.path.clone());
        let step = |id, icon, tooltip, forward| {
            button(id, icon, tooltip).on_click(cx.listener(move |this, _, window, cx| {
                this.peek = None;
                this.go_to_hunk(forward, window, cx);
            }))
        };
        let copied = old.clone();
        let bar = div()
            .flex()
            .gap(px(2.))
            .p(px(3.))
            .child(step("hunk-before", icons::UP, keymap::tip("Previous change", &PreviousChange, cx), false))
            .child(step("hunk-after", icons::DOWN, keymap::tip("Next change", &NextChange, cx), true))
            .child(button("hunk-undo", icons::REVERT, "Rollback lines").on_click(cx.listener(
                move |this, _, window, cx| {
                    this.peek = None;
                    this.undo_hunk(&hunk, window, cx);
                },
            )))
            .child(button("hunk-diff", icons::DIFF, "Show diff").on_click(cx.listener(move |this, _, window, cx| {
                this.peek = None;
                let changes = &this.vcs.state.changes;
                let change = changes.iter().find(|change| change.path == path).cloned();
                let change =
                    change.unwrap_or_else(|| Change { path: path.clone(), from: None, kind: Kind::Modified });
                this.show_change(Source::Now(change), window, cx);
            })))
            .when(!old.is_empty(), |bar| {
                bar.child(button("hunk-copy", icons::COPY, "Copy the old lines").on_click(cx.listener(
                    move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                        this.peek = None;
                        cx.notify();
                    },
                )))
            });
        let code = (!old.is_empty()).then(|| {
            let old = old.replace('\t', "    ").replace('\r', "");
            let mut syntax = SyntaxHighlighter::new(&document::language(&document.path));
            syntax.update(None, &Rope::from(old.as_str()), None);
            let styles = syntax.styles(&(0..old.len()), &*cx.theme().highlight_theme);
            let mut start = 0;
            let rows = old.split_terminator('\n').map(|line| {
                let end = start + line.len();
                let inside = styles.iter().filter(|(at, _)| at.start < end && at.end > start);
                let inside = inside.map(|(at, style)| (at.start.max(start) - start..at.end.min(end) - start, *style));
                let text = StyledText::new(line.to_string()).with_highlights(inside.collect::<Vec<_>>());
                start = end + 1;
                div().h(px(20.)).child(text)
            });
            look::code(div(), cx)
                .id("hunk-old")
                .max_h(px(300.))
                .max_w(px(900.))
                .overflow_scroll()
                .px(px(10.))
                .py(px(4.))
                .border_t_1()
                .border_color(look::EDGE.rgb())
                .whitespace_nowrap()
                .children(rows.collect::<Vec<_>>())
        });
        let popup = div()
            .id("hunk")
            .occlude()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .overflow_hidden()
            .bg(look::POPUP.rgb())
            .border_1()
            .border_color(look::EDGE.rgb())
            .shadow_lg()
            .text_color(cx.theme().foreground)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.peek = None;
                cx.notify();
            }))
            .child(bar)
            .children(code);
        let at = peek.at + point(px(8.), px(12.));
        Some(deferred(anchored().position(at).snap_to_window_with_margin(px(8.)).child(popup)).with_priority(1))
    }
}

#[cfg(test)]
mod tests {
    use super::lines;

    #[test]
    fn lines_keep_their_ends() {
        assert_eq!(lines("a\nb\nc", 1..3), "b\nc");
        assert_eq!(lines("a\nb\nc", 0..1), "a\n");
        assert_eq!(lines("a\n", 1..1), "");
    }
}
