//! Breakpoints: where they are, how they follow edits, and how the editor shows them.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEdit, LineDecoration, LineDecorationProvider, Rope, RopeExt as _};
use gpui_kit::*;
use serde_json::{Value, json};

use crate::{
    debug::{After, Rule},
    look,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Breakpoint {
    /// 0-based.
    pub row: usize,
    pub rule: Rule,
    /// What the debugger calls it, and whether it found code there.
    pub id: i64,
    pub bound: bool,
}

#[derive(Default)]
pub(super) struct Marks {
    pub files: BTreeMap<PathBuf, Vec<Breakpoint>>,
    /// Where the program stands, and whether that is the innermost frame.
    pub at: Option<(PathBuf, usize, bool)>,
    /// Whether a debugger knows the breakpoints.
    pub live: bool,
}

/// Shared with the editors, which ask while they are drawn.
pub(super) type SharedMarks = Rc<RefCell<Marks>>;

impl Marks {
    pub fn toggle(&mut self, path: &Path, row: usize) {
        let points = self.files.entry(path.to_path_buf()).or_default();
        match points.iter().position(|point| point.row == row) {
            Some(index) => drop(points.remove(index)),
            None => self.set(path, row, Rule::default()),
        }
        self.tidy();
    }

    /// Takes away the one that the debugger calls `id`, and says where it was.
    pub fn remove(&mut self, id: i64) -> Option<PathBuf> {
        let mut files = self.files.iter();
        let (path, index) = files.find_map(|(path, points)| {
            Some((path.clone(), points.iter().position(|point| point.id == id)?))
        })?;
        self.files.get_mut(&path)?.remove(index);
        self.tidy();
        Some(path)
    }

    /// Drops files without breakpoints, and the wait for breakpoints that are gone.
    fn tidy(&mut self) {
        self.files.retain(|_, points| !points.is_empty());
        let there: HashSet<(PathBuf, usize)> = self.places().collect();
        for point in self.files.values_mut().flatten() {
            point.rule.after.take_if(|after| !there.contains(&(after.path.clone(), after.row)));
        }
    }

    fn places(&self) -> impl Iterator<Item = (PathBuf, usize)> {
        self.files.iter().flat_map(|(path, points)| points.iter().map(|point| (path.clone(), point.row)))
    }

    /// The breakpoints that the one there can wait for: those that do not wait for it.
    pub fn masters(&self, path: &Path, row: usize) -> Vec<(PathBuf, usize)> {
        let waits = |place: &(PathBuf, usize)| {
            let mut next = Some(place.clone());
            // A chain is no longer than there are breakpoints.
            for _ in 0..=self.places().count() {
                let Some((file, line)) = next else { return false };
                if file == path && line == row {
                    return true;
                }
                let after = self.rule(&file, line).and_then(|rule| rule.after.clone());
                next = after.map(|after| (after.path, after.row));
            }
            true
        };
        self.places().filter(|place| !waits(place)).collect()
    }

    /// Puts a breakpoint there, or changes what it does.
    pub fn set(&mut self, path: &Path, row: usize, rule: Rule) {
        let points = self.files.entry(path.to_path_buf()).or_default();
        points.retain(|point| point.row != row);
        points.push(Breakpoint { row, rule, ..Breakpoint::default() });
        points.sort_by_key(|point| point.row);
    }

    pub fn rule(&self, path: &Path, row: usize) -> Option<&Rule> {
        Some(&self.files.get(path)?.iter().find(|point| point.row == row)?.rule)
    }

    /// Moves a file's breakpoints along with an edit. `text` is what it led to.
    pub fn follow(&mut self, path: &Path, edit: &InputEdit, text: &Rope) {
        if let Some(points) = self.files.get_mut(path) {
            points.retain_mut(|point| match moved(point.row, edit, text) {
                Some(row) => {
                    point.row = row;
                    true
                }
                None => false,
            });
            points.dedup_by_key(|point| point.row);
        }
        for point in self.files.values_mut().flatten() {
            let after = &mut point.rule.after;
            if let Some(master) = after.as_mut().filter(|after| after.path == path) {
                match moved(master.row, edit, text) {
                    Some(row) => master.row = row,
                    None => *after = None,
                }
            }
        }
        self.tidy();
    }

    /// Drops what lies beyond the end of a file that was read again.
    pub fn clip(&mut self, path: &Path, lines: usize) {
        if let Some(points) = self.files.get_mut(path) {
            points.retain(|point| point.row < lines);
        }
        self.tidy();
    }

    pub fn save(&self) -> Value {
        let point = |point: &Breakpoint| {
            let Rule { condition, hits, log, off, once, after } = &point.rule;
            let after = after.as_ref().map(|After { path, row, again }| {
                json!({ "path": path, "row": row, "again": again })
            });
            json!({
                "row": point.row, "condition": condition, "hits": hits, "log": log,
                "off": off, "once": once, "after": after,
            })
        };
        let file = |(path, points): (&PathBuf, &Vec<Breakpoint>)| {
            json!({ "path": path, "points": points.iter().map(point).collect::<Vec<_>>() })
        };
        self.files.iter().map(file).collect()
    }

    pub fn load(&mut self, saved: &Value) {
        self.files.clear();
        for file in saved.as_array().into_iter().flatten() {
            let Some(path) = file["path"].as_str() else { continue };
            for point in file["points"].as_array().into_iter().flatten() {
                let Some(row) = point["row"].as_u64() else { continue };
                let text = |name: &str| point[name].as_str().map(Into::into);
                let after = &point["after"];
                let after = after["path"].as_str().zip(after["row"].as_u64()).map(|(path, row)| After {
                    path: path.into(),
                    row: row as usize,
                    again: after["again"] == true,
                });
                let rule = Rule {
                    condition: text("condition"),
                    hits: text("hits"),
                    log: text("log"),
                    off: point["off"] == true,
                    once: point["once"] == true,
                    after,
                };
                self.set(Path::new(path), row as usize, rule);
            }
        }
        self.tidy();
    }
}

/// The row that a line has after an edit, or `None` if the edit deleted it.
fn moved(row: usize, edit: &InputEdit, text: &Rope) -> Option<usize> {
    let (start, old, new) = (edit.start_position, edit.old_end_position, edit.new_end_position);
    if row < start.row {
        return Some(row);
    }
    if row > old.row {
        return Some(row - old.row + new.row);
    }
    let blank = |line: &str| line.trim().is_empty();
    let first = text.slice_line(start.row).to_string();
    if row == start.row && !blank(first.get(..start.column).unwrap_or(&first)) {
        return Some(row);
    }
    if row == old.row {
        let last = text.slice_line(new.row).to_string();
        // Something of the line is still there, or it never held anything else.
        if start.row == old.row || !blank(last.get(new.column..).unwrap_or_default()) {
            return Some(new.row);
        }
    }
    // Text that replaces lines, as formatting does, takes their place.
    (edit.new_end_byte > edit.start_byte).then(|| row.min(new.row))
}

/// Draws one file's breakpoints, and the line where the program stands.
pub(super) struct Gutter {
    pub path: PathBuf,
    pub marks: SharedMarks,
}

impl LineDecorationProvider for Gutter {
    fn line_decorations(&self, rows: Range<usize>, _: &App) -> Vec<LineDecoration> {
        let marks = self.marks.borrow();
        let at = marks.at.as_ref().filter(|(path, ..)| *path == self.path);
        let mut found = Vec::new();
        for point in marks.files.get(&self.path).into_iter().flatten() {
            if !rows.contains(&point.row) {
                continue;
            }
            let rule = &point.rule;
            let icon = match () {
                () if rule.off || marks.live && !point.bound => look::BREAKPOINT_UNBOUND,
                () if *rule != Rule::default() => look::BREAKPOINT_CONDITION,
                () => look::BREAKPOINT,
            };
            // One that only prints does not stop.
            let color = if rule.log.is_some() { look::AT } else { look::STOP };
            let mut line = LineDecoration::new(point.row).with_gutter_icon(icon, rgb(color).into());
            if !rule.off
                && rule.log.is_none()
                && at.is_none_or(|(_, row, _)| *row != point.row) {
                line = line.with_background(rgb(look::STOP_LINE).into());
            }
            found.push(line);
        }
        if let Some((_, row, innermost)) = at
            && rows.contains(row)
        {
            let color = if *innermost { look::AT_LINE } else { look::CALLER_LINE };
            let mut line = LineDecoration::new(*row).with_background(rgb(color).into());
            if !found.iter().any(|point| point.row() == *row) {
                line = line.with_gutter_icon(IconName::ArrowRight.path(), rgb(look::AT).into());
            }
            found.push(line);
        }
        found
    }

    fn has_gutter_icons(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use std::{ops::Range, path::Path};

    use gpui_kit::component::input::{InputEdit, Point, Rope};

    use super::{After, Marks, Rule, moved};

    fn edited(text: &str, range: Range<usize>, new: &str) -> (InputEdit, Rope) {
        let point = |text: &str, offset: usize| {
            let before = &text[..offset];
            let line = before.rfind('\n').map_or(0, |at| at + 1);
            Point::new(before.matches('\n').count(), offset - line)
        };
        let changed = format!("{}{new}{}", &text[..range.start], &text[range.end..]);
        let edit = InputEdit {
            start_byte: range.start,
            old_end_byte: range.end,
            new_end_byte: range.start + new.len(),
            start_position: point(text, range.start),
            old_end_position: point(text, range.end),
            new_end_position: point(&changed, range.start + new.len()),
        };
        (edit, Rope::from(changed.as_str()))
    }

    /// Replaces a range of `text` and says where its lines went.
    fn after(text: &str, range: Range<usize>, new: &str) -> Vec<Option<usize>> {
        let (edit, changed) = edited(text, range, new);
        (0..text.matches('\n').count()).map(|row| moved(row, &edit, &changed)).collect()
    }

    #[test]
    fn breakpoints_follow_their_lines() {
        let text = "a;\n  b;\nc;\n";
        // Typing in a line, and a new line at its end, before it, and within.
        assert_eq!(after(text, 5..5, "x"), [Some(0), Some(1), Some(2)]);
        assert_eq!(after(text, 7..7, "\n"), [Some(0), Some(1), Some(3)]);
        assert_eq!(after(text, 3..3, "\n"), [Some(0), Some(2), Some(3)]);
        assert_eq!(after(text, 5..5, "\n  "), [Some(0), Some(2), Some(3)]);
        assert_eq!(after(text, 6..6, "\n"), [Some(0), Some(1), Some(3)]);
        // Deleting a line takes its breakpoint, from either end of it.
        assert_eq!(after(text, 3..8, ""), [Some(0), None, Some(1)]);
        assert_eq!(after(text, 2..7, ""), [Some(0), None, Some(1)]);
        // Joining lines keeps both, on the one line.
        assert_eq!(after(text, 2..5, " "), [Some(0), Some(0), Some(1)]);
        // Replacing everything leaves them where they were, if there is room.
        assert_eq!(after(text, 0..11, "x\ny\n"), [Some(0), Some(1), Some(2)]);
        assert_eq!(after(text, 0..11, "x"), [Some(0), Some(0), Some(0)]);
    }

    #[test]
    fn saved_breakpoints_come_back() {
        let mut marks = Marks::default();
        let (a, b) = (Path::new("a.cs"), Path::new("b.cs"));
        marks.toggle(a, 4);
        marks.toggle(a, 2);
        marks.toggle(b, 1);
        marks.toggle(b, 1);
        let rule = Rule {
            condition: Some("x > 1".into()),
            hits: Some("% 2".into()),
            log: None,
            off: true,
            once: true,
            after: Some(After { path: a.into(), row: 2, again: true }),
        };
        marks.set(a, 4, rule.clone());
        let mut again = Marks::default();
        again.load(&marks.save());
        assert_eq!(again.files, marks.files);
        assert_eq!(again.files.len(), 1);
        assert_eq!((again.rule(a, 4), again.rule(a, 2)), (Some(&rule), Some(&Rule::default())));
    }

    #[test]
    fn breakpoints_know_what_they_wait_for() {
        let mut marks = Marks::default();
        let (a, b) = (Path::new("a.cs"), Path::new("b.cs"));
        let wait = |path: &Path, row| Rule {
            after: Some(After { path: path.into(), row, again: false }),
            ..Rule::default()
        };
        marks.toggle(a, 1);
        marks.set(b, 5, wait(a, 1));
        marks.set(b, 7, wait(b, 5));
        // Two cannot wait for each other, also not by way of a third.
        assert_eq!(marks.masters(a, 1), []);
        assert_eq!(marks.masters(b, 5), [(a.into(), 1)]);
        assert_eq!(marks.masters(b, 7), [(a.into(), 1), (b.into(), 5)]);
        // They follow what they wait for, in other files too, until it is gone.
        let (edit, text) = edited("a;\nb;\n", 0..0, "x;\n");
        marks.follow(a, &edit, &text);
        assert_eq!(marks.rule(b, 5), Some(&wait(a, 2)));
        marks.files.get_mut(a).unwrap()[0].id = 9;
        assert_eq!(marks.remove(9).as_deref(), Some(a));
        assert_eq!(marks.rule(b, 5), Some(&Rule::default()));
        assert_eq!(marks.rule(b, 7), Some(&wait(b, 5)));
        assert_eq!(marks.remove(9), None);
    }
}
