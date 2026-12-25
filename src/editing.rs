//! Changes to lines and selections that need nothing but the text.

use std::ops::Range;

use tree_sitter::{Node, Parser};

use crate::csharp::{Change, is_word, moved};

/// What is selected, and whether the cursor is at the start of it.
pub type Selected = (Range<usize>, bool);

/// The changes to a text, in its order, and what is selected after them.
#[derive(Debug, Default, PartialEq)]
pub struct Edit {
    pub changes: Vec<Change>,
    pub selected: Vec<Selected>,
}

/// How a language writes comments.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Comments {
    pub line: Option<&'static str>,
    pub block: Option<(&'static str, &'static str)>,
}

impl Comments {
    pub fn of(extension: &str) -> Option<Self> {
        let slashes = Some("//");
        let (line, block) = match extension.to_lowercase().as_str() {
            "cs" | "csx" | "js" | "ts" | "json" | "cpp" | "cc" | "cxx" | "c" | "h" | "hh" | "hpp" | "hxx" | "inl"
            | "ipp" | "usf" | "ush" => (slashes, Some(("/*", "*/"))),
            "ini" => (Some(";"), None),
            "fs" | "fsx" | "fsi" => (slashes, Some(("(*", "*)"))),
            "css" => (None, Some(("/*", "*/"))),
            "vb" => (Some("'"), None),
            "sql" => (Some("--"), Some(("/*", "*/"))),
            "cshtml" | "razor" => (None, Some(("@*", "*@"))),
            "html" | "htm" | "xml" | "xaml" | "axaml" | "csproj" | "fsproj" | "vbproj" | "props" | "targets"
            | "slnx" | "config" | "resx" | "md" => (None, Some(("<!--", "-->"))),
            "yml" | "yaml" | "toml" | "ps1" | "sh" | "py" | "editorconfig" | "gitignore" | "dockerfile" | "http" => {
                (Some("#"), None)
            }
            _ => return None,
        };
        Some(Self { line, block })
    }
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

/// Without the end of the line.
fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i)
}

/// The lines that a selection touches. One that ends at the start of a line does not touch that.
fn lines(text: &str, range: &Range<usize>) -> Range<usize> {
    let end = if range.end > range.start && text[..range.end].ends_with('\n') { range.end - 1 } else { range.end };
    line_start(text, range.start)..line_end(text, end)
}

/// The lines of all selections, in the order of the text and joined where they meet.
fn blocks(text: &str, selected: &[Selected]) -> Vec<Range<usize>> {
    let mut all: Vec<_> = selected.iter().map(|(range, _)| lines(text, range)).collect();
    all.sort_by_key(|range| range.start);
    let mut joined: Vec<Range<usize>> = Vec::new();
    for block in all {
        match joined.last_mut() {
            Some(last) if block.start <= last.end + 1 => last.end = last.end.max(block.end),
            _ => joined.push(block),
        }
    }
    joined
}

fn shift(changes: &[Change], selected: &[Selected]) -> Vec<Selected> {
    let at = |offset| moved(changes, offset);
    selected.iter().map(|(range, back)| (at(range.start)..at(range.end), *back)).collect()
}

/// Comments the lines out, or in again if all of them are comments. A cursor that selects nothing goes
/// on to the next line, as in Rider.
pub fn toggle_line_comments(text: &str, selected: &[Selected], comments: Comments) -> Edit {
    let (open, close) = match (comments.line, comments.block) {
        (Some(open), _) => (open, ""),
        (None, Some(block)) => block,
        (None, None) => return Edit { changes: Vec::new(), selected: selected.to_vec() },
    };
    let mut rows = Vec::new();
    for block in blocks(text, selected) {
        let mut at = block.start;
        let one = !text[block.clone()].contains('\n');
        for line in text[block].split('\n') {
            if one || !line.trim().is_empty() {
                rows.push((at, line));
            }
            at += line.len() + 1;
        }
    }
    let indent = |line: &str| line.len() - line.trim_start().len();
    let is_comment = |line: &str| {
        let line = line.trim();
        line.starts_with(open) && line.len() >= open.len() + close.len() && line.ends_with(close)
    };
    let mut changes: Vec<Change> = Vec::new();
    if !rows.is_empty() && rows.iter().all(|(_, line)| is_comment(line)) {
        for (at, line) in rows {
            let from = at + indent(line);
            let inside = &line[indent(line) + open.len()..];
            let space = usize::from(inside.starts_with(' ') && inside.trim() != close);
            changes.push((from..from + open.len() + space, String::new()));
            if !close.is_empty() {
                let end = at + line.trim_end().len();
                let start = end - close.len();
                let space = usize::from(text[from + open.len() + space..start].ends_with(' '));
                changes.push((start - space..end, String::new()));
            }
        }
    } else {
        let column = rows.iter().map(|(_, line)| indent(line)).min().unwrap_or(0);
        for (at, line) in rows {
            changes.push((at + column..at + column, format!("{open} ")));
            if !close.is_empty() {
                let end = at + line.trim_end().len().max(column);
                changes.push((end..end, format!(" {close}")));
            }
        }
    }
    let mut after = shift(&changes, selected);
    if let [(range, _)] = selected
        && range.is_empty()
    {
        let end = line_end(text, range.start);
        if end < text.len() {
            let column = range.start - line_start(text, range.start);
            let next = &text[end + 1..line_end(text, end + 1)];
            let at = moved(&changes, end + 1) + crate::csharp::floor(next, column);
            after = vec![(at..at, false)];
        }
    }
    Edit { changes, selected: after }
}

/// Puts a comment around each selection, or takes away the one that is there.
pub fn toggle_block_comments(text: &str, selected: &[Selected], comments: Comments) -> Edit {
    let Some((open, close)) = comments.block else { return toggle_line_comments(text, selected, comments) };
    let mut order: Vec<usize> = (0..selected.len()).collect();
    order.sort_by_key(|i| selected[*i].0.start);
    let mut changes: Vec<Change> = Vec::new();
    let mut after = selected.to_vec();
    let mut grown = 0isize;
    for i in order {
        let (range, back) = &selected[i];
        let shifted = |at: usize| at.saturating_add_signed(grown);
        // What is around the selection, or what is selected with it.
        let around = text[..range.start].ends_with(open) && text[range.end..].starts_with(close);
        let within = &text[range.clone()];
        let with = within.len() >= open.len() + close.len() && within.starts_with(open) && within.ends_with(close);
        if around || with {
            let (a, b) = if around {
                (range.start - open.len()..range.start, range.end..range.end + close.len())
            } else {
                (range.start..range.start + open.len(), range.end - close.len()..range.end)
            };
            let start = shifted(a.start);
            after[i] = (start..start + (b.start - a.end), *back);
            changes.extend([(a, String::new()), (b, String::new())]);
            grown -= (open.len() + close.len()) as isize;
        } else {
            let start = shifted(range.start) + open.len();
            after[i] = (start..start + range.len(), *back);
            if range.is_empty() {
                changes.push((range.clone(), format!("{open}{close}")));
            } else {
                changes.push((range.start..range.start, open.into()));
                changes.push((range.end..range.end, close.into()));
            }
            grown += (open.len() + close.len()) as isize;
        }
    }
    Edit { changes, selected: after }
}

/// Repeats what is selected, or else the line. The copy is selected.
pub fn duplicate(text: &str, selected: &[Selected]) -> Edit {
    let mut order: Vec<usize> = (0..selected.len()).collect();
    order.sort_by_key(|i| (selected[*i].0.end, selected[*i].0.start));
    let (mut changes, mut after, mut grown) = (Vec::<Change>::new(), selected.to_vec(), 0);
    // Several cursors in a line repeat it once.
    let mut last = None;
    for i in order {
        let (range, back) = &selected[i];
        let (at, new) = if range.is_empty() {
            let line = lines(text, range);
            if last != Some(line.start) {
                last = Some(line.start);
                changes.push((line.end..line.end, format!("\n{}", &text[line.clone()])));
                grown += line.len() + 1;
            }
            (range.start, 0)
        } else {
            changes.push((range.end..range.end, text[range.clone()].into()));
            grown += range.len();
            (range.start, range.len())
        };
        after[i] = (at + grown..at + grown + new, *back);
    }
    Edit { changes, selected: after }
}

/// Swaps the selected lines with the one above or below, or nothing at the ends of the file.
pub fn move_lines(text: &str, selected: &[Selected], down: bool) -> Option<Edit> {
    let blocks = blocks(text, selected);
    let mut changes: Vec<Change> = Vec::new();
    let mut by = Vec::new();
    for block in &blocks {
        if down {
            // The empty line after the last end of a line is no line to swap with.
            let next = block.end + 1..line_end(text, (block.end + 1).min(text.len()));
            if block.end == text.len() || next.start == text.len() {
                return None;
            }
            changes.push((block.start..block.start, format!("{}\n", &text[next.clone()])));
            changes.push((block.end..next.end, String::new()));
            by.push(next.len() as isize + 1);
        } else {
            let end = block.start.checked_sub(1)?;
            let above = line_start(text, end)..end;
            changes.push((above.start..block.start, String::new()));
            changes.push((block.end..block.end, format!("\n{}", &text[above.clone()])));
            by.push(-(above.len() as isize + 1));
        }
    }
    let selected = selected.iter().map(|(range, back)| {
        let block = blocks.iter().position(|block| block.start <= range.start && range.start <= block.end);
        let by = block.map_or(0, |i| by[i]);
        // Not past the end, for a selection that has the end of the last line too.
        let at = |offset: usize| offset.saturating_add_signed(by).min(text.len());
        (at(range.start)..at(range.end), *back)
    });
    Some(Edit { selected: selected.collect(), changes })
}

/// The word that `at` touches.
fn word(text: &str, at: usize) -> Range<usize> {
    let before = text[..at].chars().rev().take_while(|c| is_word(*c)).map(char::len_utf8).sum::<usize>();
    let after = text[at..].chars().take_while(|c| is_word(*c)).map(char::len_utf8).sum::<usize>();
    at - before..at + after
}

fn whole_word(text: &str, range: &Range<usize>) -> bool {
    !text[..range.start].chars().next_back().is_some_and(is_word) && !text[range.end..].chars().next().is_some_and(is_word)
}

/// Also selects the next place with the same text, from the start again after the last. A cursor first
/// selects its word, and then only whole words are found.
pub fn select_next(text: &str, selected: &[Selected], words: &mut bool) -> Option<Vec<Selected>> {
    if selected.iter().any(|(range, _)| range.is_empty()) {
        *words = true;
        let all: Vec<_> = selected.iter().map(|(range, back)| match range.is_empty() {
            true => (word(text, range.start), false),
            false => (range.clone(), *back),
        }).collect();
        return all.iter().all(|(range, _)| !range.is_empty()).then_some(all);
    }
    // The one that was added last is the active one, which comes first.
    let from = selected.first()?.0.clone();
    let next = places(text, &text[from.clone()], *words);
    let free = |range: &&Range<usize>| !selected.iter().any(|(s, _)| s.start < range.end && range.start < s.end);
    let found = next.iter().filter(free).find(|range| range.start >= from.end).or_else(|| next.iter().find(free))?;
    let mut all = vec![(found.clone(), false)];
    all.extend_from_slice(selected);
    Some(all)
}

/// Selects every place with the same text.
pub fn select_every(text: &str, selected: &[Selected]) -> Option<Vec<Selected>> {
    let (range, _) = selected.first()?;
    let (range, words) = if range.is_empty() { (word(text, range.start), true) } else { (range.clone(), false) };
    if range.is_empty() {
        return None;
    }
    let mut all: Vec<_> = places(text, &text[range.clone()], words).into_iter().map(|r| (r, false)).collect();
    // The active one stays where the window shows it.
    let here = all.iter().position(|(r, _)| *r == range).unwrap_or(0);
    if all.is_empty() {
        return None;
    }
    all.swap(0, here);
    Some(all)
}

fn places(text: &str, what: &str, words: bool) -> Vec<Range<usize>> {
    let all = text.match_indices(what).map(|(at, _)| at..at + what.len());
    all.filter(|range| !words || whole_word(text, range)).collect()
}

/// The next larger piece of syntax around each selection.
pub fn extend(text: &str, selected: &[Selected], csharp: bool) -> Vec<Selected> {
    let tree = csharp.then(|| {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_c_sharp::LANGUAGE.into()).ok()?;
        parser.parse(text, None)
    });
    let root = tree.as_ref().and_then(|tree| tree.as_ref()).map(|tree| tree.root_node());
    selected.iter().map(|(range, back)| (larger(text, range, root), *back)).collect()
}

fn larger(text: &str, range: &Range<usize>, root: Option<Node>) -> Range<usize> {
    let grows = |new: &Range<usize>| new.start <= range.start && range.end <= new.end && new.len() > range.len();
    let mut all = Vec::new();
    if range.is_empty() || whole_word(text, &word(text, range.start)) {
        all.push(word(text, range.start));
    }
    let mut node = root.and_then(|root| root.descendant_for_byte_range(range.start, range.end));
    while let Some(at) = node {
        let whole = at.byte_range();
        // What is between brackets or quotes comes before they do.
        let (first, last) = (at.child(0), at.child(at.child_count().saturating_sub(1) as _));
        if let (Some(first), Some(last)) = (first, last)
            && matches!(first.kind(), "{" | "(" | "[" | "<" | "\"")
            && first.end_byte() <= last.start_byte()
        {
            let inside = &text[first.end_byte()..last.start_byte()];
            let start = first.end_byte() + inside.len() - inside.trim_start().len();
            all.push(start..start + inside.trim().len());
        }
        all.push(whole);
        node = at.parent();
    }
    if root.is_none() {
        let line = lines(text, range);
        let start = line.start + text[line.clone()].len() - text[line.clone()].trim_start().len();
        all.extend([start..line.end.max(start), line]);
    }
    all.push(0..text.len());
    all.into_iter().filter(grows).min_by_key(|range| range.len()).unwrap_or_else(|| range.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::csharp::apply;

    /// `|` is a cursor, `[` and `]` are around what is selected.
    fn read(marked: &str) -> (String, Vec<Selected>) {
        let (mut text, mut selected, mut open) = (String::new(), Vec::new(), 0);
        for c in marked.chars() {
            match c {
                '|' => selected.push((text.len()..text.len(), false)),
                '[' => open = text.len(),
                ']' => selected.push((open..text.len(), false)),
                c => text.push(c),
            }
        }
        (text, selected)
    }

    fn show(text: &str, selected: &[Selected]) -> String {
        let mut marks: Vec<(usize, char)> = Vec::new();
        for (range, _) in selected {
            match range.is_empty() {
                true => marks.push((range.start, '|')),
                false => marks.extend([(range.start, '['), (range.end, ']')]),
            }
        }
        marks.sort_by_key(|mark| mark.0);
        let mut out = text.to_string();
        for (at, mark) in marks.into_iter().rev() {
            out.insert(at, mark);
        }
        out
    }

    #[track_caller]
    fn check(from: &str, to: &str, edit: impl Fn(&str, &[Selected]) -> Edit) {
        let (text, selected) = read(from);
        let edit = edit(&text, &selected);
        assert!(edit.changes.is_sorted_by_key(|(range, _)| range.start));
        assert_eq!(show(&apply(&text, &edit.changes), &edit.selected), to);
    }

    #[test]
    fn lines_become_comments_and_back() {
        let cs = Comments::of("cs").unwrap();
        let toggle = |text: &str, selected: &[Selected]| toggle_line_comments(text, selected, cs);
        check("  a|b\n  cd\n", "  // ab\n  c|d\n", toggle);
        check("  // a|b\ncd", "  ab\ncd|", toggle);
        check("  [a\n\n    b]\n", "  // [a\n\n  //   b]\n", toggle);
        check("//a|", "a|", toggle);
        // Half of the lines being comments makes the others so too.
        check("[// a\nb]", "// [// a\n// b]", toggle);
        // The line where a selection only ends is left alone.
        check("[a\n]b", "// [a\n]b", toggle);
        check("a|", "// a|", toggle);
    }

    #[test]
    fn languages_without_line_comments_use_blocks() {
        let xml = Comments::of("csproj").unwrap();
        let toggle = |text: &str, selected: &[Selected]| toggle_line_comments(text, selected, xml);
        check(" <a/>|", " <!-- <a/> -->|", toggle);
        let (text, selected) = read(" <!-- <a/> -->|");
        assert_eq!(apply(&text, &toggle(&text, &selected).changes), " <a/>");
    }

    #[test]
    fn blocks_become_comments_and_back() {
        let cs = Comments::of("cs").unwrap();
        let toggle = |text: &str, selected: &[Selected]| toggle_block_comments(text, selected, cs);
        check("f([a], [b])", "f(/*[a]*/, /*[b]*/)", toggle);
        check("f(/*[a]*/, /*[b]*/)", "f([a], [b])", toggle);
        check("f([/*a*/])", "f([a])", toggle);
        check("a|b", "a/*|*/b", toggle);
    }

    #[test]
    fn lines_and_selections_repeat() {
        check("a|b\nc", "ab\na|b\nc", duplicate);
        check("a|b", "ab\na|b", duplicate);
        check("x[ab]y", "xab[ab]y", duplicate);
        check("a|\nb|", "a\na|\nb\nb|", duplicate);
    }

    #[test]
    fn lines_move() {
        let down = |text: &str, selected: &[Selected]| move_lines(text, selected, true).unwrap();
        let up = |text: &str, selected: &[Selected]| move_lines(text, selected, false).unwrap();
        check("a|\nbb\nc", "bb\na|\nc", down);
        check("a\nb|", "b|\na", up);
        check("a\n[b\nc]\nd", "[b\nc]\na\nd", up);
        check("[a\nb]\nc\n", "c\n[a\nb]\n", down);
        for (marked, is_down) in [("a|\nb", false), ("a\nb|", true), ("a|\n", true)] {
            let (text, selected) = read(marked);
            assert_eq!(move_lines(&text, &selected, is_down), None);
        }
    }

    #[test]
    fn the_same_text_is_selected_one_after_another() {
        let (text, mut selected) = read("cat cats ca|t cat");
        let mut words = false;
        for expected in ["cat cats [cat] cat", "cat cats [cat] [cat]", "[cat] cats [cat] [cat]"] {
            selected = select_next(&text, &selected, &mut words).unwrap();
            assert_eq!(show(&text, &selected), expected);
        }
        assert_eq!(select_next(&text, &selected, &mut words), None);

        let (text, selected) = read("[cat] cats");
        let all = select_every(&text, &selected).unwrap();
        assert_eq!(show(&text, &all), "[cat] [cat]s");
        let (text, selected) = read("ca|t cats cat");
        assert_eq!(show(&text, &select_every(&text, &selected).unwrap()), "[cat] cats [cat]");
    }

    #[test]
    fn selections_grow_by_syntax() {
        let (text, mut selected) = read("class A { void M() { F(a + b|c); } }");
        let steps = [
            "class A { void M() { F(a + [bc]); } }",
            "class A { void M() { F([a + bc]); } }",
            "class A { void M() { F[(a + bc)]; } }",
            "class A { void M() { [F(a + bc)]; } }",
            "class A { void M() { [F(a + bc);] } }",
            "class A { void M() [{ F(a + bc); }] }",
            "class A { [void M() { F(a + bc); }] }",
            "class A [{ void M() { F(a + bc); } }]",
            "[class A { void M() { F(a + bc); } }]",
        ];
        for step in steps {
            selected = extend(&text, &selected, true);
            assert_eq!(show(&text, &selected), step);
        }
        assert_eq!(extend(&text, &selected, true), selected);
        let (text, selected) = read("  one t|wo");
        let word = extend(&text, &selected, false);
        assert_eq!(show(&text, &word), "  one [two]");
        assert_eq!(show(&text, &extend(&text, &word, false)), "  [one two]");
    }
}
