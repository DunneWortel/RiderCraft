//! Finds text in the files of a solution.

use std::{
    io::ErrorKind,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
};

use anyhow::{Context as _, Result, anyhow, ensure};
use gpui_kit::{SharedString, component::input::Position};
use lsp_types::{Range as Place, TextEdit};
use regex::{Captures, Regex, RegexBuilder};
use ropey::Rope;

use crate::{
    csharp::{Edits, floor},
    document,
};

pub const MAX_MATCHES: usize = 5_000;
/// Files above this are data rather than something to read.
const MAX_SIZE: u64 = 20 << 20;
/// How much of a long line is shown, in bytes, and how much of that is in
/// front of the match.
const MAX_LINE: usize = 300;
const BEFORE: usize = 60;

/// A place in a file, with the line it is on.
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    pub path: PathBuf,
    /// In UTF-16 columns, as the language server counts.
    pub at: Position,
    pub line: SharedString,
    /// The bytes of `line` that matched.
    pub hit: Range<usize>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    pub text: String,
    pub case: bool,
    pub word: bool,
    pub regex: bool,
}

impl Query {
    pub fn pattern(&self) -> Result<Regex> {
        let mut pattern = if self.regex { self.text.clone() } else { regex::escape(&self.text) };
        if self.word {
            // Unlike \b, these also work next to a sign, as in `x++`.
            pattern = format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}");
        }
        RegexBuilder::new(&pattern).case_insensitive(!self.case).build().map_err(|error| {
            // The last line has the reason, those above it draw the place.
            let error = error.to_string();
            let reason = error.lines().last().unwrap_or_default();
            anyhow!("{}", reason.trim_start_matches("error: ").to_string())
        })
    }
}

#[derive(Debug, Default)]
pub struct Found {
    pub list: Vec<Match>,
    /// How many files the matches are in.
    pub files: usize,
    /// There were more than `MAX_MATCHES`.
    pub more: bool,
    /// Files that are too large or could not be read.
    pub skipped: usize,
}

/// Looks through `files` in their order. An open file comes with its text,
/// which may not be saved yet. Gives up early once `stop` is set.
pub fn find(files: &[(PathBuf, Option<Rope>)], pattern: &Regex, stop: &AtomicBool) -> Found {
    let (next, count, skipped) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let parts = Mutex::new(Vec::new());
    let work = || {
        // A copy for each thread: a shared one makes them wait for each other.
        let pattern = pattern.clone();
        while !stop.load(Relaxed) && count.load(Relaxed) <= MAX_MATCHES {
            let index = next.fetch_add(1, Relaxed);
            let Some((path, open)) = files.get(index) else { break };
            let text = match open {
                Some(text) => Ok(Some(text.to_string())),
                None => read(path),
            };
            match text {
                Ok(Some(text)) => {
                    let found = matches(path, &text, &pattern);
                    if !found.is_empty() {
                        count.fetch_add(found.len(), Relaxed);
                        parts.lock().unwrap().push((index, found));
                    }
                }
                Ok(None) => {}
                Err(()) => _ = skipped.fetch_add(1, Relaxed),
            }
        }
    };
    // Few enough to leave the computer usable.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2)).min(4);
    std::thread::scope(|scope| (0..threads).for_each(|_| _ = scope.spawn(work)));

    let mut parts = parts.into_inner().unwrap();
    parts.sort_by_key(|(index, _)| *index);
    let mut list: Vec<Match> = parts.into_iter().flat_map(|(_, found)| found).collect();
    let more = list.len() > MAX_MATCHES;
    list.truncate(MAX_MATCHES);
    let files = list.chunk_by(|a, b| a.path == b.path).count();
    Found { list, files, more, skipped: skipped.into_inner() }
}

/// What to put in place of each match.
#[derive(Clone, Debug)]
pub struct Replacement {
    pub text: String,
    /// `$1`, `${name}` and `$&` stand for what was found, as in .NET.
    pub groups: bool,
}

impl Replacement {
    fn of(&self, found: &Captures) -> String {
        let mut out = String::new();
        let mut rest = self.text.as_str();
        while let Some(at) = rest.find('$').filter(|_| self.groups) {
            out.push_str(&rest[..at]);
            rest = &rest[at + 1..];
            let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let braced = rest.strip_prefix('{').and_then(|rest| rest.split_once('}'));
            let numbered = |name: &str| name.parse().ok().filter(|index| *index < found.len());
            let (group, after) = if let Some(after) = rest.strip_prefix('$') {
                (Some("$"), after)
            } else if let Some(after) = rest.strip_prefix('&') {
                (found.get(0).map(|group| group.as_str()), after)
            } else if let Some((name, after)) = braced {
                let known = found.name(name).map(|group| group.as_str());
                (known.or_else(|| Some(found.get(numbered(name)?).map_or("", |g| g.as_str()))), after)
            } else {
                let index = numbered(&rest[..digits]);
                (index.map(|index| found.get(index).map_or("", |g| g.as_str())), &rest[digits..])
            };
            // What names no group means itself.
            match group {
                Some(group) => (out.push_str(group), rest = after).1,
                None => out.push('$'),
            }
        }
        out + rest
    }
}

/// The edits that replace exactly the matches in `list`, which `find` gave
/// for the same pattern. `open` are the texts of the open files.
pub fn replace(
    list: &[Match],
    open: &[(PathBuf, Rope)],
    pattern: &Regex,
    with: &Replacement,
) -> Result<Edits> {
    let mut edits = Edits::default();
    for listed in list.chunk_by(|a, b| a.path == b.path) {
        let path = &listed[0].path;
        let text = match open.iter().find(|(open, _)| open == path) {
            Some((_, text)) => Some(text.to_string()),
            None => read(path).ok().flatten(),
        };
        let text = text.with_context(|| format!("could not read {}", path.display()))?;
        ensure!(
            matches(path, &text, pattern) == listed,
            "{} changed after the search",
            path.file_name().unwrap_or_default().display()
        );
        let mut changes = Vec::new();
        for (number, line) in lines(&text) {
            for found in pattern.captures_iter(line) {
                let hit = found.get(0).expect("the match itself");
                let new = with.of(&found);
                if hit.is_empty() || new == hit.as_str() {
                    continue;
                }
                let at = |byte| Position::new(number, line[..byte].encode_utf16().count() as u32);
                changes.push(TextEdit::new(Place::new(at(hit.start()), at(hit.end())), new));
            }
        }
        if !changes.is_empty() {
            edits.files.push((path.clone(), changes));
        }
    }
    Ok(edits)
}

fn lines(text: &str) -> impl Iterator<Item = (u32, &str)> {
    let lines = text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line));
    (0..).zip(lines)
}

/// `None` for what is not text or no longer there.
fn read(path: &Path) -> Result<Option<String>, ()> {
    let bytes = std::fs::metadata(path).and_then(|about| {
        if about.len() > MAX_SIZE { Err(ErrorKind::FileTooLarge.into()) } else { std::fs::read(path) }
    });
    match bytes {
        Ok(bytes) => Ok(document::decode(bytes).ok().map(|(text, _)| text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

fn matches(path: &Path, text: &str, pattern: &Regex) -> Vec<Match> {
    let mut found = Vec::new();
    for (number, line) in lines(text) {
        // A pattern like `x*` also matches nothing at all, everywhere.
        for hit in pattern.find_iter(line).filter(|hit| !hit.is_empty()) {
            let column = line[..hit.start()].encode_utf16().count();
            let (line, hit) = shown(line, hit.range());
            found.push(Match {
                path: path.to_path_buf(),
                at: Position::new(number, column as u32),
                line: line.into(),
                hit,
            });
            if found.len() > MAX_MATCHES {
                return found;
            }
        }
    }
    found
}

/// A line as it is listed: without the space around it, and only the part
/// around `hit` if it is long.
pub fn shown(line: &str, hit: Range<usize>) -> (String, Range<usize>) {
    let cut = line.len() - line.trim_start().len();
    let line = line.trim();
    let inside = |at: usize| at.saturating_sub(cut).min(line.len());
    let hit = inside(hit.start)..inside(hit.end);
    if line.len() <= MAX_LINE {
        return (line.to_string(), hit);
    }
    let from = floor(line, hit.start.saturating_sub(BEFORE));
    let to = floor(line, from + MAX_LINE);
    let dots = |cut: bool| if cut { "…" } else { "" };
    let before = dots(from > 0);
    let place = |at: usize| at.clamp(from, to) - from + before.len();
    let part = format!("{before}{}{}", &line[from..to], dots(to < line.len()));
    (part, place(hit.start)..place(hit.end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(query: &Query, text: &str) -> Vec<(u32, u32, String)> {
        let found = matches(Path::new("a.cs"), text, &query.pattern().unwrap());
        found.into_iter().map(|m| (m.at.line, m.at.character, m.line[m.hit].to_string())).collect()
    }

    fn query(text: &str) -> Query {
        Query { text: text.into(), ..Default::default() }
    }

    #[test]
    fn groups_are_filled_in_like_in_dotnet() {
        let replaced = |pattern: &str, with: &str, groups| {
            let pattern = Regex::new(pattern).unwrap();
            Replacement { text: with.into(), groups }.of(&pattern.captures("ab").unwrap())
        };
        assert_eq!(replaced("(a)(b)", "$2$1x$&", true), "baxab");
        assert_eq!(replaced("(?<first>a)(b)", "${first}1${2}2", true), "a1b2");
        assert_eq!(replaced("(a)(x)?", "[$2]$$1", true), "[]$1");
        assert_eq!(replaced("(a)", "$7 ${no} $ $x", true), "$7 ${no} $ $x");
        assert_eq!(replaced("(a)", "$1", false), "$1");
    }

    #[test]
    fn options_narrow_the_search() {
        let text = "Name name\r\n\t😀 rename(x++);\n";
        let hit = |line, column, text: &str| (line, column, text.to_string());
        let all = [hit(0, 0, "Name"), hit(0, 5, "name"), hit(1, 6, "name")];
        assert_eq!(hits(&query("name"), text), all);
        assert_eq!(hits(&Query { case: true, ..query("name") }, text), all[1..]);
        assert_eq!(hits(&Query { word: true, ..query("name") }, text), all[..2]);
        assert_eq!(hits(&Query { word: true, ..query("x++") }, text), [hit(1, 11, "x++")]);
        // Signs mean themselves unless a pattern is asked for.
        assert_eq!(hits(&query("n.me"), text), []);
        assert_eq!(hits(&Query { regex: true, ..query("^n.me") }, text), [hit(0, 0, "Name")]);
        assert_eq!(hits(&Query { regex: true, ..query("e$") }, text), [hit(0, 8, "e")]);
        assert_eq!(hits(&Query { regex: true, ..query("z*") }, text), []);
    }

    #[test]
    fn a_wrong_pattern_says_why() {
        let error = Query { regex: true, ..query("(a") }.pattern().unwrap_err();
        assert_eq!(error.to_string(), "unclosed group");
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let line = format!("  {}needle{}", "é".repeat(400), "é".repeat(400));
        let start = line.find("needle").unwrap();
        let (part, hit) = shown(&line, start..start + 6);
        assert_eq!(&part[hit], "needle");
        assert!(part.len() < 310 && part.starts_with("…é") && part.ends_with("é…"));
        // A match longer than what is shown still fits in it.
        let (part, hit) = shown(&line, 2..line.len());
        assert!(part.get(hit).is_some());
    }

    #[test]
    fn files_keep_their_order_and_unsaved_text_counts() {
        let dir = std::env::temp_dir().join(format!("ridercraft-find-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, bytes: &[u8]| {
            std::fs::write(dir.join(name), bytes).unwrap();
            (dir.join(name), None)
        };
        let mut files = vec![file("b", b"x"), file("binary", b"x\xff\x00"), file("a", b"x\nx")];
        files.push((dir.join("gone"), None));
        files.push((dir.join("open"), Some(Rope::from_str("x"))));
        files.push(file("many", "x".repeat(MAX_MATCHES).as_bytes()));
        let pattern = query("x").pattern().unwrap();

        let found = find(&files[..5], &pattern, &AtomicBool::new(false));
        let names: Vec<_> = found.list.iter().map(|m| m.path.file_name().unwrap()).collect();
        assert_eq!(names, ["b", "a", "a", "open"]);
        assert_eq!((found.files, found.more, found.skipped), (3, false, 0));

        let found = find(&files, &pattern, &AtomicBool::new(false));
        assert_eq!((found.list.len(), found.more), (MAX_MATCHES, true));
        assert!(find(&files, &pattern, &AtomicBool::new(true)).list.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
