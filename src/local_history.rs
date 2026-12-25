//! Versions of files, kept outside the solution so that what was lost can be
//! had back. A log says when each was kept and why; the texts lie beside it.

use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash as _, Hasher as _},
    io::Write as _,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::{files::moved, git};

/// How long versions are kept.
const KEPT: Duration = Duration::from_secs(5 * 24 * 60 * 60);
/// Larger files are left out.
const LARGEST: u64 = 4 << 20;
/// As many files of a folder are kept before it is deleted.
const MOST: usize = 5000;
/// Folders that are made by tools.
const MADE: [&str; 6] = ["bin", "obj", "node_modules", ".git", ".vs", ".idea"];

/// What a line of the log says.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    /// The file had this content.
    Kept { path: PathBuf, text: String },
    /// The file was deleted, with this content.
    Gone { path: PathBuf, text: String },
    /// A file or folder got another path.
    Moved { from: PathBuf, to: PathBuf },
    /// Something happened that is worth finding again, such as a build.
    Label,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    /// In milliseconds since 1970.
    at: u64,
    why: String,
    event: Event,
}

/// One version of a file, or a label between them.
#[derive(Clone, Debug, PartialEq)]
pub struct Version {
    pub at: u64,
    pub why: String,
    /// Where the file is now, which a label has not.
    pub path: Option<PathBuf>,
    pub gone: bool,
    text: String,
}

/// The versions of one solution's files.
#[derive(Clone)]
pub struct History {
    folder: PathBuf,
    /// Only one at a time writes.
    writes: Arc<Mutex<()>>,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn name_for(bytes: &[u8]) -> String {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:016x}-{:x}", hasher.finish(), bytes.len())
}

/// What to change in `now` to have `old` again: bytes of it, and what goes there.
pub fn changes(old: &str, now: &str) -> Vec<(Range<usize>, String)> {
    // Where each line starts, and the last one ends.
    let starts = |text: &str| {
        let ends = text.split_inclusive('\n').scan(0, |at, line| {
            *at += line.len();
            Some(*at)
        });
        std::iter::once(0).chain(ends).collect::<Vec<_>>()
    };
    let (olds, nows) = (starts(old), starts(now));
    let change = |hunk: git::Hunk| {
        let text = &old[olds[hunk.old.start]..olds[hunk.old.end]];
        (nows[hunk.new.start]..nows[hunk.new.end], text.to_string())
    };
    git::hunks(old, now).into_iter().map(change).collect()
}

pub fn changed(text: &str, changes: &[(Range<usize>, String)]) -> String {
    let mut text = text.to_string();
    changes.iter().rev().for_each(|(range, new)| text.replace_range(range.clone(), new));
    text
}

fn lines(entries: &[Entry]) -> Result<String> {
    entries.iter().map(|entry| Ok(serde_json::to_string(entry)? + "\n")).collect()
}

impl History {
    /// `root` has a folder for each solution.
    pub fn of(root: &Path, solution: &Path) -> Self {
        let name = solution.file_stem().unwrap_or_default().to_string_lossy();
        let id = name_for(solution.to_string_lossy().to_lowercase().as_bytes());
        Self { folder: root.join(format!("{name}-{id}")), writes: Arc::default() }
    }

    fn log(&self) -> PathBuf {
        self.folder.join("log.jsonl")
    }

    fn entries(&self) -> Vec<Entry> {
        let text = std::fs::read_to_string(self.log()).unwrap_or_default();
        // The end of a line may be missing if the app was ended as it wrote.
        let mut entries: Vec<Entry> = text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        entries.sort_by_key(|entry| entry.at);
        entries
    }

    fn write(&self, entries: &[Entry]) -> Result<()> {
        std::fs::create_dir_all(&self.folder)?;
        let lines = lines(entries)?;
        let mut log = std::fs::OpenOptions::new().create(true).append(true).open(self.log())?;
        Ok(log.write_all(lines.as_bytes())?)
    }

    fn put(&self, bytes: &[u8]) -> Result<String> {
        let (folder, name) = (self.folder.join("texts"), name_for(bytes));
        std::fs::create_dir_all(&folder)?;
        // Written even if it is there, so that it counts as new when old ones are deleted.
        std::fs::write(folder.join(&name), bytes)?;
        Ok(name)
    }

    /// Keeps versions, given with when they were, unless they are the same as the last one.
    pub fn keep(&self, path: &Path, versions: &[(u64, &str, Vec<u8>)]) -> Result<()> {
        let _one = self.writes.lock();
        let mut last = self.last();
        let mut new = Vec::new();
        for (at, why, bytes) in versions {
            new.extend(self.add(&mut last, path, *at, why, bytes)?);
        }
        if new.is_empty() { Ok(()) } else { self.write(&new) }
    }

    /// Keeps files as they are on disk.
    pub fn keep_files(&self, paths: &[PathBuf], why: &str) -> Result<()> {
        let _one = self.writes.lock();
        let (mut last, mut new, at) = (self.last(), Vec::new(), now());
        for path in paths {
            if std::fs::metadata(path).is_ok_and(|about| about.is_file() && about.len() <= LARGEST) {
                // One that cannot be read does not keep the others from being kept.
                let Ok(bytes) = std::fs::read(path) else { continue };
                new.extend(self.add(&mut last, path, at, why, &bytes)?);
            }
        }
        if new.is_empty() { Ok(()) } else { self.write(&new) }
    }

    /// The last text of each file.
    fn last(&self) -> HashMap<PathBuf, String> {
        let mut last = HashMap::new();
        for entry in self.entries() {
            match entry.event {
                Event::Kept { path, text } => drop(last.insert(path, text)),
                Event::Gone { path, .. } => drop(last.remove(&path)),
                Event::Moved { from, to } => last.retain(|path, _| !path.starts_with(&from) && !path.starts_with(&to)),
                Event::Label => {}
            }
        }
        last
    }

    fn add(&self, last: &mut HashMap<PathBuf, String>, path: &Path, at: u64, why: &str, bytes: &[u8]) -> Result<Option<Entry>> {
        if bytes.len() as u64 > LARGEST || last.get(path) == Some(&name_for(bytes)) {
            return Ok(None);
        }
        let text = self.put(bytes)?;
        last.insert(path.to_path_buf(), text.clone());
        Ok(Some(Entry { at, why: why.into(), event: Event::Kept { path: path.to_path_buf(), text } }))
    }

    /// Keeps a file, or all in a folder, that is about to be deleted.
    pub fn keep_deleted(&self, path: &Path) -> Result<()> {
        let mut files = Vec::new();
        collect(path, true, &mut files);
        let _one = self.writes.lock();
        let (at, mut new) = (now(), Vec::new());
        for path in files {
            // One that cannot be read does not keep the others from being kept.
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let text = self.put(&bytes)?;
            new.push(Entry { at, why: "Deleted".into(), event: Event::Gone { path, text } });
        }
        if new.is_empty() { Ok(()) } else { self.write(&new) }
    }

    pub fn moved(&self, from: &Path, to: &Path, at: u64) -> Result<()> {
        let _one = self.writes.lock();
        let event = Event::Moved { from: from.to_path_buf(), to: to.to_path_buf() };
        self.write(&[Entry { at, why: "Renamed".into(), event }])
    }

    pub fn label(&self, why: &str, at: u64) -> Result<()> {
        let _one = self.writes.lock();
        self.write(&[Entry { at, why: why.into(), event: Event::Label }])
    }

    /// The versions of a file or of all files in a folder, the newest first.
    pub fn under(&self, path: &Path) -> Vec<Version> {
        let mut all: Vec<Version> = Vec::new();
        for Entry { at, why, event } in self.entries() {
            match event {
                Event::Kept { path, text } => all.push(Version { at, why, path: Some(path), gone: false, text }),
                Event::Gone { path, text } => all.push(Version { at, why, path: Some(path), gone: true, text }),
                Event::Label => all.push(Version { at, why, path: None, gone: false, text: String::new() }),
                Event::Moved { from, to } => {
                    for old in all.iter_mut().filter_map(|version| version.path.as_mut()) {
                        if let Some(new) = moved(old, &from, &to) {
                            *old = new;
                        }
                    }
                }
            }
        }
        all.retain(|version| version.path.as_ref().is_none_or(|file| file.starts_with(path)));
        // Labels from before the first version tell nothing.
        let first = all.iter().position(|version| version.path.is_some()).unwrap_or(all.len());
        all.drain(..first);
        all.reverse();
        all
    }

    pub fn bytes(&self, version: &Version) -> Result<Vec<u8>> {
        std::fs::read(self.folder.join("texts").join(&version.text)).context("The version is no longer there")
    }

    /// Deletes what is older than it is kept for.
    pub fn clean(&self, now: u64) -> Result<()> {
        let _one = self.writes.lock();
        if !self.log().exists() {
            return Ok(());
        }
        let oldest = now.saturating_sub(KEPT.as_millis() as u64);
        let entries = self.entries();
        let kept: Vec<Entry> = entries.iter().filter(|entry| entry.at >= oldest).cloned().collect();
        if kept.len() < entries.len() {
            let new = self.folder.join("log.new");
            std::fs::write(&new, lines(&kept)?)?;
            std::fs::rename(&new, self.log())?;
        }
        let used: HashSet<&String> = kept
            .iter()
            .filter_map(|entry| match &entry.event {
                Event::Kept { text, .. } | Event::Gone { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        for file in std::fs::read_dir(self.folder.join("texts")).into_iter().flatten().flatten() {
            // Another window may be about to name a new one in the log.
            let written = file.metadata().and_then(|about| about.modified()).ok();
            let written = written.and_then(|at| at.duration_since(UNIX_EPOCH).ok()).map_or(0, |at| at.as_millis() as u64);
            if written < oldest && !used.contains(&file.file_name().to_string_lossy().into_owned()) {
                std::fs::remove_file(file.path())?;
            }
        }
        Ok(())
    }
}

/// The files that are worth keeping. What was asked for by name always is.
fn collect(path: &Path, asked: bool, files: &mut Vec<PathBuf>) {
    let Ok(about) = std::fs::symlink_metadata(path) else { return };
    if about.is_file() && about.len() <= LARGEST && files.len() < MOST {
        files.push(path.to_path_buf());
    }
    let made = path.file_name().is_some_and(|name| MADE.iter().any(|made| name.eq_ignore_ascii_case(made)));
    if about.is_dir() && (asked || !made) {
        for inside in std::fs::read_dir(path).into_iter().flatten().flatten() {
            collect(&inside.path(), false, files);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{History, KEPT, Version, changed, changes, now};

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("ridercraft-history-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("app/bin")).unwrap();
            Self(path)
        }

        fn history(&self) -> History {
            History::of(&self.0.join("kept"), &self.0.join("app/App.sln"))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn texts(history: &History, path: &Path) -> Vec<String> {
        let text = |version: &Version| match version.path {
            Some(_) => String::from_utf8(history.bytes(version).unwrap()).unwrap(),
            None => format!("[{}]", version.why),
        };
        history.under(path).iter().map(text).collect()
    }

    #[test]
    fn keeps_what_changed() {
        let folder = Folder::new("keeps");
        let (history, file) = (folder.history(), folder.0.join("app/A.cs"));
        history.label("too early", now()).unwrap();
        let at = now();
        history.keep(&file, &[(at, "Before", b"one".to_vec()), (at, "Saved", b"two".to_vec())]).unwrap();
        history.label("Build succeeded", now()).unwrap();
        history.keep(&file, &[(now(), "Before", b"two".to_vec()), (now(), "Saved", b"three".to_vec())]).unwrap();
        history.keep(&folder.0.join("app/B.cs"), &[(now(), "Saved", b"other".to_vec())]).unwrap();
        assert_eq!(texts(&history, &file), ["three", "[Build succeeded]", "two", "one"]);
        assert_eq!(texts(&folder.history(), &folder.0.join("app")).len(), 5);
        assert!(texts(&history, &folder.0.join("none")).is_empty());
    }

    #[test]
    fn takes_changes_back() {
        for (old, now, count) in [
            ("a\nb\nc\nd\n", "a\nB\nc\nd\nnew\n", 2),
            ("a\nb", "a", 1),
            ("ä\n", "", 1),
            ("", "x\ny", 1),
            ("a\nb\nc", "b\nc\n", 2),
            ("same", "same", 0),
        ] {
            let all = changes(old, now);
            assert_eq!(all.len(), count, "{old:?} {now:?}");
            assert_eq!(changed(now, &all), old);
        }
        let all = changes("a\nb\nc\nd\n", "a\nB\nc\nd\nnew\n");
        assert_eq!(changed("a\nB\nc\nd\nnew\n", &all[..1]), "a\nb\nc\nd\nnew\n");
    }

    #[test]
    fn follows_new_names() {
        let folder = Folder::new("names");
        let (history, old, new) = (folder.history(), folder.0.join("app"), folder.0.join("web"));
        history.keep(&old.join("A.cs"), &[(now(), "Saved", b"one".to_vec())]).unwrap();
        history.moved(&old, &new, now()).unwrap();
        history.keep(&old.join("A.cs"), &[(now(), "Saved", b"one".to_vec())]).unwrap();
        history.keep(&new.join("A.cs"), &[(now(), "Saved", b"two".to_vec())]).unwrap();
        assert_eq!(texts(&history, &new.join("A.cs")), ["two", "one"]);
        assert_eq!(texts(&history, &old.join("A.cs")), ["one"]);
    }

    #[test]
    fn keeps_folders_before_they_go() {
        let folder = Folder::new("folders");
        let (history, app) = (folder.history(), folder.0.join("app"));
        std::fs::write(app.join("A.cs"), "one").unwrap();
        std::fs::write(app.join("bin/A.dll"), "built").unwrap();
        history.keep_deleted(&app).unwrap();
        std::fs::remove_dir_all(&app).unwrap();
        let versions = history.under(&app);
        assert_eq!(versions.len(), 1);
        assert!(versions[0].gone);
        assert_eq!(history.bytes(&versions[0]).unwrap(), b"one");
    }

    #[test]
    fn forgets_what_is_old() {
        let folder = Folder::new("old");
        let (history, file) = (folder.history(), folder.0.join("app/A.cs"));
        let long_ago = now() - KEPT.as_millis() as u64 - 1000;
        history.clean(now()).unwrap();
        history.keep(&file, &[(long_ago, "Before", b"one".to_vec()), (now(), "Saved", b"two".to_vec())]).unwrap();
        history.clean(now()).unwrap();
        assert_eq!(texts(&history, &file), ["two"]);
        // Two texts lie there until that of the first is old as well.
        let count = || std::fs::read_dir(history.folder.join("texts")).unwrap().count();
        assert_eq!(count(), 2);
        history.clean(now() + 2 * KEPT.as_millis() as u64).unwrap();
        assert_eq!((texts(&history, &file).len(), count()), (0, 0));
    }
}
