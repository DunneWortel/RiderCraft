//! Lines that are marked to come back to: where they are, and the panel that lists them.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::component::{
    ActiveTheme as _,
    input::{EditorState, InputEditsEvent, Position, Rope, RopeExt as _},
    menu::{ContextMenuExt as _, PopupMenuItem},
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Panel, Workspace, breakpoints};
use crate::{icons, look, settings};

actions!([ToggleBookmark, NextBookmark, PreviousBookmark, DescribeBookmark, ShowBookmarks]);

/// Where they are kept between runs, by solution.
const STORE: &str = "bookmarks.json";

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Bookmark {
    /// 0-based.
    pub row: usize,
    /// The number that leads to it.
    pub digit: Option<u8>,
    /// What the user wrote about it.
    pub about: String,
    /// What the line said when it was last seen.
    pub text: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(transparent)]
pub(super) struct Bookmarks {
    files: BTreeMap<PathBuf, Vec<Bookmark>>,
}

fn line(text: &Rope, row: usize) -> String {
    text.slice_line(row).to_string().trim().to_string()
}

impl Bookmarks {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn of(&self, path: &Path) -> &[Bookmark] {
        self.files.get(path).map_or(&[], Vec::as_slice)
    }

    /// All of them, file by file from the top.
    pub fn list(&self) -> Vec<(PathBuf, Bookmark)> {
        self.files.iter().flat_map(|(path, marks)| marks.iter().map(|mark| (path.clone(), mark.clone()))).collect()
    }

    fn find(&mut self, path: &Path, row: usize) -> Option<&mut Bookmark> {
        self.files.get_mut(path)?.iter_mut().find(|mark| mark.row == row)
    }

    /// Marks a line, or takes its mark away if it has the same already.
    pub fn toggle(&mut self, path: &Path, row: usize, digit: Option<u8>, text: &Rope) {
        let there = self.find(path, row).map(|mark| mark.digit);
        // A number leads to one place.
        for mark in self.files.values_mut().flatten().filter(|mark| digit.is_some() && mark.digit == digit) {
            mark.digit = None;
        }
        match there {
            Some(old) if digit.is_none() || old == digit => self.remove(path, row),
            Some(_) => self.find(path, row).into_iter().for_each(|mark| mark.digit = digit),
            None => {
                let marks = self.files.entry(path.to_path_buf()).or_default();
                marks.push(Bookmark { row, digit, about: String::new(), text: line(text, row) });
                marks.sort_by_key(|mark| mark.row);
            }
        }
    }

    pub fn remove(&mut self, path: &Path, row: usize) {
        self.keep(path, |mark| mark.row != row);
    }

    fn keep(&mut self, path: &Path, keep: impl FnMut(&mut Bookmark) -> bool) {
        if let Some(marks) = self.files.get_mut(path) {
            marks.retain_mut(keep);
            marks.sort_by_key(|mark| mark.row);
            marks.dedup_by_key(|mark| mark.row);
        }
        self.files.retain(|_, marks| !marks.is_empty());
    }

    /// Moves a file's marks along with an edit. `text` is what it led to.
    fn follow(&mut self, path: &Path, to: impl Fn(usize) -> Option<usize>, text: &Rope) {
        self.keep(path, |mark| {
            let Some(row) = to(mark.row) else { return false };
            mark.row = row;
            mark.text = line(text, row);
            true
        });
    }


    /// Finds the marked lines in a file that may have been changed elsewhere.
    pub fn settle(&mut self, path: &Path, text: &Rope) {
        if self.of(path).is_empty() {
            return;
        }
        let lines: Vec<String> = (0..text.lines_len()).map(|row| line(text, row)).collect();
        self.keep(path, |mark| {
            if lines.get(mark.row) != Some(&mark.text) && !mark.text.is_empty() {
                let same = (0..lines.len()).filter(|row| lines[*row] == mark.text);
                mark.row = same.min_by_key(|row| row.abs_diff(mark.row)).unwrap_or(mark.row);
            }
            mark.row < lines.len()
        });
    }

    /// Has the marks follow a file or folder that got another name.
    pub fn moved(&mut self, new: impl Fn(&Path) -> Option<PathBuf>) {
        let before = std::mem::take(&mut self.files);
        self.files = before.into_iter().map(|(path, marks)| (new(&path).unwrap_or(path), marks)).collect();
    }

    /// Forgets a file, or all in a folder.
    pub fn forget(&mut self, path: &Path) {
        self.files.retain(|file, _| !file.starts_with(path));
    }

    /// The one after a place or before it, going on at the other end.
    fn beside(&self, path: &Path, row: usize, forward: bool) -> Option<(PathBuf, usize)> {
        let all: Vec<_> = self.list().into_iter().map(|(path, mark)| (path, mark.row)).collect();
        let here = (path.to_path_buf(), row);
        let found = match forward {
            true => all.iter().find(|place| **place > here).or(all.first()),
            false => all.iter().rfind(|place| **place < here).or(all.last()),
        };
        found.cloned()
    }

    fn numbered(&self, digit: u8) -> Option<(PathBuf, usize)> {
        let mut all = self.list().into_iter();
        all.find(|(_, mark)| mark.digit == Some(digit)).map(|(path, mark)| (path, mark.row))
    }
}

/// A command for each number: one that marks and one that goes there.
macro_rules! numbered {
    ($($digit:literal $toggle:ident $toggle_keys:literal $go:ident $go_keys:literal),* $(,)?) => {
        actions!([$($toggle, $go),*]);

        /// The commands with their keys.
        pub(super) fn numbered() -> Vec<(Box<dyn Action>, &'static str)> {
            vec![$((Box::new($toggle), $toggle_keys)),*, $((Box::new($go), $go_keys)),*]
        }

        /// Has an element take these commands.
        pub(super) fn listen<E: InteractiveElement>(element: E, cx: &mut Context<Workspace>) -> E {
            element
                $(.on_action(cx.listener(|this, _: &$toggle, _, cx| this.mark_line(Some($digit), cx)))
                .on_action(cx.listener(|this, _: &$go, window, cx| this.go_to_numbered($digit, window, cx))))*
        }
    };
}

// The first keys are Ctrl+Shift and the digit.
numbered! {
    1 ToggleBookmark1 "ctrl-!" GoToBookmark1 "ctrl-1",
    2 ToggleBookmark2 "ctrl-@" GoToBookmark2 "ctrl-2",
    3 ToggleBookmark3 "ctrl-#" GoToBookmark3 "ctrl-3",
    4 ToggleBookmark4 "ctrl-$" GoToBookmark4 "ctrl-4",
    5 ToggleBookmark5 "ctrl-%" GoToBookmark5 "ctrl-5",
    6 ToggleBookmark6 "ctrl-^" GoToBookmark6 "ctrl-6",
    7 ToggleBookmark7 "ctrl-&" GoToBookmark7 "ctrl-7",
    8 ToggleBookmark8 "ctrl-*" GoToBookmark8 "ctrl-8",
    9 ToggleBookmark9 "ctrl-(" GoToBookmark9 "ctrl-9",
    0 ToggleBookmark0 "ctrl-)" GoToBookmark0 "ctrl-0",
}

impl Workspace {
    pub(super) fn load_bookmarks(&mut self, solution: &Path) {
        let mut all: BTreeMap<PathBuf, Bookmarks> = settings::read(STORE).unwrap_or_default();
        self.bookmarks = all.remove(solution).unwrap_or_default();
    }

    pub(super) fn save_bookmarks(&self) {
        let Some(scan) = &self.scan else { return };
        // Other windows write here too.
        let mut all: BTreeMap<PathBuf, Value> = settings::read(STORE).unwrap_or_default();
        match serde_json::to_value(&self.bookmarks) {
            Ok(own) if !self.bookmarks.files.is_empty() => drop(all.insert(scan.solution.path.clone(), own)),
            _ => drop(all.remove(&scan.solution.path)),
        }
        settings::write(STORE, &all);
    }

    pub(super) fn bookmarks_changed(&mut self, cx: &mut Context<Self>) {
        self.save_bookmarks();
        self.redraw(cx);
    }

    /// Keeps a file's marks with their lines.
    pub(super) fn follow_bookmarks(&mut self, editor: &Entity<EditorState>, event: &InputEditsEvent) {
        let Some(document) = self.documents.iter().find(|document| document.editor == *editor) else { return };
        // The file's other tab changes in the same way.
        if self.documents.iter().find(|other| other.path == document.path).is_some_and(|first| first.editor != *editor) {
            return;
        }
        for (edit, text) in event.edits() {
            self.bookmarks.follow(&document.path, |row| breakpoints::moved(row, edit, text), text);
        }
    }

    pub(super) fn toggle_bookmark(&mut self, _: &ToggleBookmark, _: &mut Window, cx: &mut Context<Self>) {
        self.mark_line(None, cx);
    }

    fn mark_line(&mut self, digit: Option<u8>, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active) else { return };
        let editor = document.editor.read(cx);
        let row = editor.cursor_position().line as usize;
        self.bookmarks.toggle(&document.path, row, digit, editor.text());
        self.bookmarks_changed(cx);
    }

    fn go_to_numbered(&mut self, digit: u8, window: &mut Window, cx: &mut Context<Self>) {
        match self.bookmarks.numbered(digit) {
            Some(place) => self.go_to_bookmark(place, window, cx),
            None => self.set_status(format!("There is no bookmark {digit}"), cx),
        }
    }

    pub(super) fn next_bookmark(&mut self, _: &NextBookmark, window: &mut Window, cx: &mut Context<Self>) {
        self.step_bookmark(true, window, cx);
    }

    pub(super) fn previous_bookmark(&mut self, _: &PreviousBookmark, window: &mut Window, cx: &mut Context<Self>) {
        self.step_bookmark(false, window, cx);
    }

    fn step_bookmark(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.documents.get(self.active).map(|document| {
            (document.path.clone(), document.editor.read(cx).cursor_position().line as usize)
        });
        let (path, row) = here.unwrap_or_default();
        match self.bookmarks.beside(&path, row, forward) {
            Some(place) => self.go_to_bookmark(place, window, cx),
            None => self.set_status("There are no bookmarks", cx),
        }
    }

    fn go_to_bookmark(&mut self, (path, row): (PathBuf, usize), window: &mut Window, cx: &mut Context<Self>) {
        self.open_file(&path, Some(Position::new(row as u32, 0)), window, cx);
    }

    /// Asks what to call the mark at the cursor, and makes one if there is none.
    pub(super) fn describe_bookmark(&mut self, _: &DescribeBookmark, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(self.active) else { return };
        let path = document.path.clone();
        let row = document.editor.read(cx).cursor_position().line as usize;
        if self.bookmarks.find(&path, row).is_none() {
            self.mark_line(None, cx);
        }
        self.ask_about(path, row, window, cx);
    }

    fn ask_about(&mut self, path: PathBuf, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.bookmarks.find(&path, row).map(|mark| mark.about.clone()).unwrap_or_default();
        self.ask("Describe Bookmark", "Save", old, window, cx, move |this, about, _, cx| {
            if let Some(mark) = this.bookmarks.find(&path, row) {
                mark.about = about.trim().to_string();
                this.bookmarks_changed(cx);
            }
        });
    }

    pub(super) fn show_bookmarks(&mut self, _: &ShowBookmarks, _: &mut Window, cx: &mut Context<Self>) {
        self.show_panel(Panel::Bookmarks, cx);
    }

    pub(super) fn render_bookmarks(&self, cx: &Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let rows: Rc<[_]> = self.bookmarks.list().into();
        if rows.is_empty() {
            let text = "Lines that you mark with Toggle Bookmark appear here";
            return div().p_3().text_sm().text_color(quiet).child(text).into_any_element();
        }
        let this = cx.entity();
        let row = move |i: usize, cx: &App| {
            let (path, mark) = &rows[i];
            let place = (path.clone(), mark.row);
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let title = if mark.about.is_empty() { &mark.text } else { &mark.about };
            let (for_menu, this) = (this.clone(), this.clone());
            let to = place.clone();
            div()
                .id(i)
                .w_full()
                .debug_selector(|| format!("bookmark-row-{i}"))
                .flex()
                .items_center()
                .gap(px(6.))
                .px_3()
                .whitespace_nowrap()
                .cursor_pointer()
                .hover(|line| line.bg(cx.theme().list_hover))
                .child(icons::BOOKMARK)
                .child(div().w(px(10.)).flex_none().children(mark.digit.map(|digit| digit.to_string())))
                .child(div().min_w_0().truncate().child(title.clone()))
                .child(div().flex_none().text_color(quiet).child(format!("{name}:{}", mark.row + 1)))
                .on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| this.go_to_bookmark(to.clone(), window, cx));
                })
                .context_menu(move |menu, _, _| {
                    let item = |label, act: fn(&mut Self, (PathBuf, usize), &mut Window, &mut Context<Self>)| {
                        let (this, place) = (for_menu.clone(), place.clone());
                        PopupMenuItem::new(label).on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| act(this, place.clone(), window, cx));
                        })
                    };
                    menu.item(item("Go to Line", Self::go_to_bookmark))
                        .item(item("Describe…", |this, (path, row), window, cx| this.ask_about(path, row, window, cx)))
                        .separator()
                        .item(item("Delete", |this, (path, row), _, cx| {
                            this.bookmarks.remove(&path, row);
                            this.bookmarks_changed(cx);
                        }))
                        .item(item("Delete All", |this, _, _, cx| {
                            this.bookmarks = Bookmarks::default();
                            this.bookmarks_changed(cx);
                        }))
                })
                .into_any_element()
        };
        let count = self.bookmarks.files.values().map(Vec::len).sum();
        uniform_list("bookmarks", count, move |range, _, cx| range.map(|i| row(i, cx)).collect())
            .size_full()
            .text_sm()
            .into_any_element()
    }
}

/// Draws the number on a mark.
pub(super) fn paint(window: &mut Window, at: Point<Pixels>, digit: u8, font: Font, cx: &mut App) {
    let run = TextRun {
        len: 1,
        font,
        color: look::ON_MARK.rgb().into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window.text_system().shape_line(digit.to_string().into(), px(9.), &[run], None);
    let origin = point(at.x - shaped.width / 2., at.y - px(7.));
    shaped.paint(origin, px(12.), TextAlign::Left, None, window, cx).ok();
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use gpui_kit::component::input::Rope;

    use super::Bookmarks;

    fn rows(marks: &Bookmarks, path: &str) -> Vec<(usize, Option<u8>)> {
        marks.of(Path::new(path)).iter().map(|mark| (mark.row, mark.digit)).collect()
    }

    #[test]
    fn a_number_leads_to_one_line() {
        let text = Rope::from("zero\none\ntwo\nthree");
        let mut marks = Bookmarks::default();
        let (a, b) = (Path::new("a.cs"), Path::new("b.cs"));
        marks.toggle(a, 2, Some(1), &text);
        marks.toggle(a, 0, None, &text);
        assert_eq!(rows(&marks, "a.cs"), [(0, None), (2, Some(1))]);
        marks.toggle(b, 3, Some(1), &text);
        assert_eq!(rows(&marks, "a.cs"), [(0, None), (2, None)]);
        assert_eq!(marks.numbered(1), Some((b.into(), 3)));
        // Another number for the same line, and then the same number again.
        marks.toggle(b, 3, Some(2), &text);
        assert_eq!(rows(&marks, "b.cs"), [(3, Some(2))]);
        marks.toggle(b, 3, Some(2), &text);
        assert!(marks.of(b).is_empty());
        marks.toggle(a, 0, None, &text);
        assert_eq!(rows(&marks, "a.cs"), [(2, None)]);
    }

    #[test]
    fn goes_round() {
        let text = Rope::from("zero\none\ntwo\nthree");
        let mut marks = Bookmarks::default();
        for (path, row) in [("a.cs", 1), ("a.cs", 3), ("c.cs", 0)] {
            marks.toggle(Path::new(path), row, None, &text);
        }
        let step = |path: &str, row, forward| {
            let (path, row) = marks.beside(Path::new(path), row, forward).unwrap();
            (path.display().to_string(), row)
        };
        assert_eq!(step("a.cs", 1, true), ("a.cs".into(), 3));
        assert_eq!(step("a.cs", 3, true), ("c.cs".into(), 0));
        assert_eq!(step("c.cs", 5, true), ("a.cs".into(), 1));
        assert_eq!(step("b.cs", 0, false), ("a.cs".into(), 3));
        assert_eq!(step("a.cs", 1, false), ("c.cs".into(), 0));
        assert_eq!(Bookmarks::default().beside(Path::new(""), 0, true), None);
    }

    #[test]
    fn finds_lines_again() {
        let path = Path::new("a.cs");
        let mut marks = Bookmarks::default();
        let text = Rope::from("zero\none\ntwo\nthree");
        for row in [1, 2, 3] {
            marks.toggle(path, row, None, &text);
        }
        // `one` went down, `two` is no more, and the file ends before where `three` was.
        marks.settle(path, &Rope::from("new\nnew\n  one"));
        assert_eq!(rows(&marks, "a.cs"), [(2, None)]);

        marks.moved(|path| Some(PathBuf::from("dir").join(path)));
        assert_eq!(rows(&marks, "dir/a.cs"), [(2, None)]);
        let kept = serde_json::to_value(&marks).unwrap();
        let again: Bookmarks = serde_json::from_value(kept).unwrap();
        assert_eq!(again.list(), marks.list());
        marks.forget(Path::new("dir"));
        assert!(marks.list().is_empty());
    }
}
