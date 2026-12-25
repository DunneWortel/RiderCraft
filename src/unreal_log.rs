//! The log that an Unreal editor or game writes in the project's `Saved/Logs`.

use std::{
    fs::File,
    io::{Read as _, Seek as _, SeekFrom},
    ops::Range,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;

use crate::build;

/// How much of a log that is there already is read.
const MOST: u64 = 8 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd)]
pub enum Level {
    #[default]
    Message,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    pub level: Level,
}

/// Follows a log while it is written.
/// ponytail: the first editor's or game's. A second one that runs at the same
/// time writes to `Game_2.log`, which is not read.
#[derive(Debug, Default)]
pub struct Follower {
    file: PathBuf,
    at: u64,
    /// The start of a line that is not all there yet.
    rest: Vec<u8>,
    level: Level,
}

/// What was written since.
#[derive(Debug, Default, PartialEq)]
pub struct News {
    /// Whether the log began anew.
    pub anew: bool,
    pub lines: Vec<Line>,
}

impl Follower {
    pub fn new(project: &Path) -> Self {
        let name = format!("{}.log", project.file_stem().unwrap_or_default().to_string_lossy());
        Self { file: project.with_file_name("Saved").join("Logs").join(name), ..Self::default() }
    }

    pub fn read(&mut self) -> News {
        let mut news = News::default();
        let Ok(mut file) = File::open(&self.file) else { return news };
        let length = file.metadata().map_or(0, |about| about.len());
        // Each run moves the old log away and starts another.
        if length < self.at {
            (self.at, self.level, news.anew) = (0, Level::Message, true);
            self.rest.clear();
        }
        let cut = self.at == 0 && length > MOST;
        if cut {
            self.at = length - MOST;
        }
        if file.seek(SeekFrom::Start(self.at)).is_err() {
            return news;
        }
        let read = file.take(length - self.at).read_to_end(&mut self.rest).unwrap_or(0);
        self.at += read as u64;
        let Some(end) = self.rest.iter().rposition(|byte| *byte == b'\n') else { return news };
        let left = self.rest.split_off(end + 1);
        let whole = std::mem::replace(&mut self.rest, left);
        let text = String::from_utf8_lossy(&whole);
        for text in text.trim_start_matches('\u{feff}').lines().skip(cut as usize) {
            // What goes on over more lines is of the same kind.
            self.level = level(text).unwrap_or(self.level);
            news.lines.push(Line { text: text.replace('\t', "    "), level: self.level });
        }
        news
    }
}

/// How bad a line is: `[time][frame]LogTemp: Warning: …`. None if it goes on
/// with the one before it.
fn level(line: &str) -> Option<Level> {
    static HEAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:\[[\d.:-]+\]\[[\s\d]+\])?\w+: (?:(Fatal|Error|Warning): )?").expect("a pattern")
    });
    static START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[[\d.:-]+\]\[|^Log\w+: ").expect("a pattern"));
    START.is_match(line).then(|| match HEAD.captures(line).and_then(|head| head.get(1)).map(|word| word.as_str()) {
        Some("Warning") => Level::Warning,
        Some(_) => Level::Error,
        None => Level::Message,
    })
}

/// Whether a line is shown: it has every word, and none that has a `-` before it.
pub fn fits(line: &Line, least: Level, typed: &str) -> bool {
    if line.level < least {
        return false;
    }
    if typed.is_empty() {
        return true;
    }
    let text = line.text.to_lowercase();
    typed.split_whitespace().all(|word| match word.strip_prefix('-') {
        Some("") => true,
        Some(word) => !text.contains(word),
        None => text.contains(word),
    })
}

/// What a line leads to.
#[derive(Clone, Debug, PartialEq)]
pub enum Leads {
    /// A place in a file, 1-based.
    File(PathBuf, u32, u32),
    /// An asset, which the editor opens: `/Game/Doors/BP_Door`.
    Asset(String),
}

pub fn links(line: &str) -> Vec<(Range<usize>, Leads)> {
    // `[C:\Game\Door.cpp:12]` of a call stack, `[File:C:\Game\Door.cpp] [Line: 12]` of a check.
    static CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\[(?:File: ?)?((?:[A-Za-z]:[\\/]|/)[^\[\]:]+)(?::|\] ?\[Line: ?)(\d+)\]").expect("a pattern")
    });
    static ASSET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/Game/[\w/-]*\w").expect("a pattern"));
    let mut found: Vec<_> = build::links(line)
        .into_iter()
        .map(|link| (link.range, Leads::File(link.path, link.line, link.column)))
        .collect();
    let mut add = |range: Range<usize>, leads| {
        if found.iter().all(|(other, _): &(Range<usize>, _)| other.end <= range.start || range.end <= other.start) {
            found.push((range, leads));
        }
    };
    for code in CODE.captures_iter(line) {
        let (whole, path) = (code.get(0).expect("the match"), &code[1]);
        add(whole.range(), Leads::File(path.into(), code[2].parse().unwrap_or(1).max(1), 1));
    }
    for asset in ASSET.find_iter(line) {
        add(asset.range(), Leads::Asset(asset.as_str().into()));
    }
    found.sort_by_key(|(range, _)| range.start);
    found
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    #[test]
    fn a_log_is_followed_into_the_next_run() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(folder.path().join("Saved/Logs")).unwrap();
        let path = folder.path().join("Saved/Logs/My.Game.log");
        let mut log = Follower::new(&folder.path().join("My.Game.uproject"));
        assert_eq!(log.read(), News::default());

        let mut file = File::create(&path).unwrap();
        file.write_all("\u{feff}LogInit: Display: hello\r\n[2026.12.25-13.04.31:484][137]LogTemp: Error: bad\r\nand mo".as_bytes()).unwrap();
        let told = |news: News| news.lines.into_iter().map(|line| (line.text, line.level)).collect::<Vec<_>>();
        let line = |text: &str, level| (text.to_string(), level);
        assert_eq!(told(log.read()), [
            line("LogInit: Display: hello", Level::Message),
            line("[2026.12.25-13.04.31:484][137]LogTemp: Error: bad", Level::Error),
        ]);
        file.write_all(b"re\n[2026.12.25-13.04.31:484][  0]LogTemp: Warning: hm\n").unwrap();
        let news = log.read();
        assert!(!news.anew);
        assert_eq!(told(news)[0], line("and more", Level::Error));
        assert_eq!(log.read(), News::default());

        std::fs::write(&path, "LogInit: again\n").unwrap();
        let news = log.read();
        assert!(news.anew);
        assert_eq!(told(news), [line("LogInit: again", Level::Message)]);
    }

    #[test]
    fn lines_are_filtered() {
        let line = Line { text: "LogTemp: Warning: The door".into(), level: Level::Warning };
        assert!(fits(&line, Level::Warning, "door logtemp") && !fits(&line, Level::Error, ""));
        assert!(!fits(&line, Level::Message, "door -logtemp") && fits(&line, Level::Message, "- -logai"));
    }

    #[test]
    fn lines_lead_to_code_and_assets() {
        let leads = |line| links(line).into_iter().map(|(range, leads)| (line[range].to_string(), leads)).collect::<Vec<_>>();
        let file = |path: &str, line| Leads::File(path.into(), line, 1);
        assert_eq!(
            leads(r"[Callstack] 0x00007ff A.dll!Door::Open() [C:\My Game\Door.cpp:12]"),
            [(r"[C:\My Game\Door.cpp:12]".into(), file(r"C:\My Game\Door.cpp", 12))]
        );
        let check = leads(r"Assertion failed: bOpen [File:C:\Game\Door.cpp] [Line: 7] ");
        assert_eq!(check, [(r"[File:C:\Game\Door.cpp] [Line: 7]".into(), file(r"C:\Game\Door.cpp", 7))]);
        assert_eq!(leads(r"C:\Game\Door.cpp(3): error C2065: x")[0].1, file(r"C:\Game\Door.cpp", 3));
        let asset = leads("Warning: /Game/Doors/BP_Door.BP_Door_C is broken");
        assert_eq!(asset, [("/Game/Doors/BP_Door".into(), Leads::Asset("/Game/Doors/BP_Door".into()))]);
        assert_eq!(leads("LogInit: nothing"), []);
    }
}
