//! What parts of a file mean, for files that no language server knows: requests, Dockerfiles and SQL.

use std::ops::Range;

/// How a piece of a file is coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ink {
    Keyword,
    Name,
    Text,
    Number,
    Comment,
    Variable,
}

/// Pieces by the bytes they take, from the first to the last.
pub type Inks = Vec<(Range<usize>, Ink)>;

/// The lines of a text with where each starts.
pub fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut start = 0;
    text.split('\n').map(move |line| {
        let at = start;
        start += line.len() + 1;
        (at, line)
    })
}

/// The `{{…}}` of a line, with their braces.
pub fn holes(line: &str) -> Vec<Range<usize>> {
    let (mut found, mut from) = (Vec::new(), 0);
    while let Some(start) = line[from..].find("{{").map(|at| from + at) {
        let Some(end) = line[start..].find("}}").map(|at| start + at + 2) else { break };
        found.push(start..end);
        from = end;
    }
    found
}
