//! How a file is indented and what is done to it when it is saved: an
//! `.editorconfig` says so first, then the file itself, then the settings.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use crate::{
    csharp::Change,
    settings::{Settings, Strip},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indent {
    pub size: usize,
    pub tabs: bool,
}

impl Default for Indent {
    fn default() -> Self {
        Self { size: 4, tabs: false }
    }
}

/// What the `.editorconfig` files around one file say about it.
#[derive(Clone, Debug, Default)]
pub struct Rules(HashMap<String, String>);

impl Rules {
    pub fn of(path: &Path) -> Self {
        let mut files = Vec::new();
        for folder in path.ancestors().skip(1) {
            let Ok(text) = std::fs::read_to_string(folder.join(".editorconfig")) else { continue };
            let name = path.strip_prefix(folder).unwrap_or(path).to_string_lossy().replace('\\', "/");
            let (top, found) = read(&text, &name);
            files.push(found);
            if top {
                break;
            }
        }
        // The closest file has the last word.
        Self(files.into_iter().rev().flatten().collect())
    }

    fn flag(&self, name: &str) -> Option<bool> {
        self.0.get(name)?.parse().ok()
    }

    fn size(&self, name: &str) -> Option<usize> {
        self.0.get(name)?.parse().ok().filter(|size| (1..=16).contains(size))
    }

    /// Whether lines end as on Windows.
    pub fn crlf(&self) -> Option<bool> {
        match self.0.get("end_of_line")?.as_str() {
            "crlf" => Some(true),
            "lf" => Some(false),
            _ => None,
        }
    }

    pub fn indent(&self, path: &Path, text: &str, settings: &Settings) -> Indent {
        let seen = if settings.detect_indent { detect(text) } else { None };
        let usual = seen.unwrap_or(Indent { size: usual(path, settings), tabs: settings.tabs });
        let tabs = match self.0.get("indent_style").map(String::as_str) {
            Some("tab") => true,
            Some("space") => false,
            _ => usual.tabs,
        };
        let size = self.size("indent_size").or_else(|| self.size("tab_width")).unwrap_or(usual.size);
        Indent { size, tabs }
    }

    /// What saving changes in the text, which was `before` when it was saved
    /// last. The line of the cursor keeps its spaces: someone may be typing
    /// there.
    pub fn on_save(&self, text: &str, before: &str, row: usize, strip: Strip, end_line: bool) -> Vec<Change> {
        let mut changes = Vec::new();
        let strip = match self.flag("trim_trailing_whitespace") {
            Some(true) => Strip::All,
            Some(false) => Strip::Never,
            None => strip,
        };
        if strip != Strip::Never {
            let known: HashSet<_> = match strip {
                Strip::Modified => before.lines().filter(|line| line.ends_with([' ', '\t'])).collect(),
                _ => HashSet::new(),
            };
            let mut start = 0;
            for (at, line) in text.split_inclusive('\n').enumerate() {
                let body = line.trim_end_matches(['\n', '\r']);
                let kept = body.trim_end_matches([' ', '\t']).len();
                if kept < body.len() && at != row && !known.contains(body) {
                    changes.push((start + kept..start + body.len(), String::new()));
                }
                start += line.len();
            }
        }
        if self.flag("insert_final_newline").unwrap_or(end_line) && !text.is_empty() && !text.ends_with('\n') {
            changes.push((text.len()..text.len(), "\n".into()));
        }
        changes
    }
}

/// Markup and data are usually less deep than code.
fn usual(path: &Path, settings: &Settings) -> usize {
    let size = settings.indent as usize;
    match crate::document::language(path) {
        "xml" | "json" => size.min(2),
        _ => size,
    }
}

/// How the lines of a text are indented, if they are.
fn detect(text: &str) -> Option<Indent> {
    let (mut tabs, mut spaces, mut steps, mut before) = (0, 0, [0; 9], 0);
    for line in text.lines().take(2000).filter(|line| !line.trim().is_empty()) {
        if line.starts_with('\t') {
            tabs += 1;
            continue;
        }
        let deep = line.len() - line.trim_start_matches(' ').len();
        // Comments between `/*` and `*/` have one space more.
        if line[deep..].starts_with('*') {
            continue;
        }
        spaces += usize::from(deep > 1);
        if deep > before && (2..=8).contains(&(deep - before)) {
            steps[deep - before] += 1;
        }
        before = deep;
    }
    if tabs > spaces {
        return Some(Indent { size: 4, tabs: true });
    }
    let (size, count) = steps.into_iter().enumerate().rev().max_by_key(|(_, count)| *count)?;
    (count > 0).then_some(Indent { size, tabs: false })
}

/// Whether it is the topmost file, and what it says about the file of that name.
fn read(text: &str, name: &str) -> (bool, HashMap<String, String>) {
    let (mut top, mut within, mut found) = (false, None, HashMap::new());
    for line in text.lines().map(|line| line.trim_start_matches('\u{feff}').trim()) {
        if line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(glob) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
            within = Some(covers(glob, name));
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim().to_lowercase(), value.trim().to_lowercase());
        match within {
            None => top |= key == "root" && value == "true",
            Some(true) => {
                found.insert(key, value);
            }
            Some(false) => {}
        }
    }
    (top, found)
}

/// Whether a section of an `.editorconfig` is about the file.
fn covers(glob: &str, name: &str) -> bool {
    let last = name.rsplit('/').next().unwrap_or(name);
    spread(glob).iter().any(|glob| match glob.contains('/') {
        true => fits(glob.trim_start_matches('/').as_bytes(), name.as_bytes()),
        false => fits(glob.as_bytes(), last.as_bytes()),
    })
}

/// `*.{cs,vb}` as `*.cs` and `*.vb`.
fn spread(glob: &str) -> Vec<String> {
    let Some(open) = glob.find('{') else { return vec![glob.into()] };
    let (mut deep, mut from, mut parts) = (0, open + 1, Vec::new());
    for (at, c) in glob.char_indices().skip_while(|(at, _)| *at < open) {
        match c {
            '{' => deep += 1,
            '}' if deep == 1 => {
                parts.push(&glob[from..at]);
                let whole = parts.iter().map(|part| format!("{}{part}{}", &glob[..open], &glob[at + 1..]));
                return whole.flat_map(|glob| spread(&glob)).collect();
            }
            '}' => deep -= 1,
            ',' if deep == 1 => {
                parts.push(&glob[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    vec![glob.into()]
}

fn fits(glob: &[u8], name: &[u8]) -> bool {
    match glob {
        [] => name.is_empty(),
        [b'*', b'*', rest @ ..] => {
            // `**/` can also be no folder at all.
            rest.strip_prefix(b"/").is_some_and(|rest| fits(rest, name)) || (0..=name.len()).any(|at| fits(rest, &name[at..]))
        }
        [b'*', rest @ ..] => {
            let end = name.iter().position(|c| *c == b'/').unwrap_or(name.len());
            (0..=end).any(|at| fits(rest, &name[at..]))
        }
        [b'?', rest @ ..] => name.first().is_some_and(|c| *c != b'/') && fits(rest, &name[1..]),
        [c, rest @ ..] => name.first() == Some(c) && fits(rest, &name[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_are_about_some_files() {
        for (glob, name, expected) in [
            ("*", "a/b.cs", true),
            ("*.cs", "a/b.cs", true),
            ("*.{cs,vb}", "b.vb", true),
            ("*.{cs,vb}", "b.fs", false),
            ("{*.json,*.y{a,}ml}", "x.yml", true),
            ("src/**.cs", "src/a/b.cs", true),
            ("src/*.cs", "src/a/b.cs", false),
            ("/src/**/b.cs", "src/b.cs", true),
            ("?.cs", "ab.cs", false),
        ] {
            assert_eq!(covers(glob, name), expected, "{glob} {name}");
        }
    }

    #[test]
    fn the_file_shows_how_it_is_indented() {
        assert_eq!(detect("a\n{\n  b\n  {\n    c\n  }\n}\n"), Some(Indent { size: 2, tabs: false }));
        assert_eq!(detect("a\n{\n    b\n    {\n        c\n"), Some(Indent { size: 4, tabs: false }));
        assert_eq!(detect("a\n{\n\tb\n}\n"), Some(Indent { size: 4, tabs: true }));
        assert_eq!(detect("a\n/*\n * b\n */\n"), None);
    }

    #[test]
    fn an_editorconfig_wins() {
        let dir = std::env::temp_dir().join(format!("ridercraft-indent-{}", std::process::id()));
        let inner = dir.join("src");
        std::fs::create_dir_all(&inner).unwrap();
        let outer = "root = true\n[*]\nindent_style = tab\nindent_size = 8\ninsert_final_newline = true\nend_of_line = lf\n";
        std::fs::write(dir.join(".editorconfig"), outer).unwrap();
        std::fs::write(inner.join(".editorconfig"), "[*.cs]\nindent_size = 3\ntrim_trailing_whitespace = true\n").unwrap();
        let settings = Settings::default();
        let (code, other) = (inner.join("a.cs"), inner.join("a.txt"));

        let rules = Rules::of(&code);
        assert_eq!(rules.indent(&code, "a\n  b\n", &settings), Indent { size: 3, tabs: true });
        assert_eq!(rules.crlf(), Some(false));
        let changes = rules.on_save("a  \nb  \nc", "a  \n", 1, Strip::Never, false);
        assert_eq!(changes, [(1..3, String::new()), (9..9, "\n".into())]);
        assert_eq!(Rules::of(&other).indent(&other, "", &settings), Indent { size: 8, tabs: true });
        assert_eq!(Rules::of(&other).on_save("a  \n", "", 9, Strip::Never, false), []);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lines_that_were_there_keep_their_spaces() {
        let changed = |strip| Rules::default().on_save("old \nnew \n", "old \nthis\n", 9, strip, false);
        assert_eq!(changed(Strip::Modified), [(8..9, String::new())]);
        assert_eq!(changed(Strip::All).len(), 2);
        assert_eq!(changed(Strip::Never), []);
    }
}
