//! Plugins: folders with a `plugin.json`, whose program runs beside this one
//! and talks to it in lines of JSON. `docs/plugins.md` describes both.

use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use gpui_kit::{App, Global};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{dotnet, files, snippets::Snippet};

/// The version of what is said between a plugin and this program.
pub const API: u32 = 1;
const MANIFEST: &str = "plugin.json";
/// How long a program gets to end by itself.
const PATIENCE: Duration = Duration::from_secs(2);
/// How many of the last lines of a program are kept, to tell why it failed.
const LINES: usize = 12;

/// What `plugin.json` says.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Manifest {
    api: Option<u32>,
    id: String,
    name: String,
    version: String,
    description: String,
    author: String,
    run: Option<Run>,
    commands: Vec<Verb>,
    events: Vec<Topic>,
    snippets: Vec<Snippet>,
}

/// A program with its arguments, for every system or by the name of each.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
enum Run {
    Everywhere(Vec<String>),
    By(BTreeMap<String, Vec<String>>),
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Verb {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub keys: Vec<String>,
}

/// What a plugin can ask to be told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    /// A solution was opened.
    Solution,
    /// A file came to the front.
    Opened,
    Saved,
    /// A build ended.
    Built,
}

impl Topic {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Solution => "solution",
            Self::Opened => "opened",
            Self::Saved => "saved",
            Self::Built => "built",
        }
    }
}

/// A plugin that is installed.
#[derive(Clone, Debug, PartialEq)]
pub struct Plugin {
    pub folder: PathBuf,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    /// Its program with the arguments. Some only bring templates.
    pub run: Option<Vec<String>>,
    pub commands: Vec<Verb>,
    pub events: Vec<Topic>,
    pub snippets: Vec<Snippet>,
}

impl Plugin {
    pub fn read(folder: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(folder.join(MANIFEST))
            .with_context(|| format!("{} has no {MANIFEST} that can be read", folder.display()))?;
        let manifest: Manifest = serde_json::from_str(text.trim_start_matches('\u{feff}')).context(MANIFEST)?;
        Self::of(manifest, folder).context(MANIFEST)
    }

    fn of(manifest: Manifest, folder: &Path) -> Result<Self> {
        let Manifest { api, id, name, version, description, author, run, commands, events, snippets } = manifest;
        ensure!(api.unwrap_or(API) <= API, "the plugin needs a newer version of RiderCraft");
        // It becomes the name of a folder.
        let plain = |id: &str| {
            id.starts_with(|c: char| c.is_ascii_alphanumeric())
                && id.ends_with(|c: char| c.is_ascii_alphanumeric())
                && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
        };
        ensure!(plain(&id), "“{id}” is no id: small letters, digits, - and . only");
        let mut names = HashSet::new();
        for command in &commands {
            ensure!(plain(&command.id), "“{}” is no id for a command", command.id);
            ensure!(!command.title.trim().is_empty(), "the command {} has no title", command.id);
            ensure!(names.insert(&command.id), "the command {} is there twice", command.id);
        }
        let run = match run {
            Some(Run::Everywhere(run)) => Some(run),
            Some(Run::By(mut systems)) => {
                let run = systems.remove(std::env::consts::OS);
                Some(run.with_context(|| format!("the plugin does not run on {}", std::env::consts::OS))?)
            }
            None => None,
        };
        ensure!(run.as_ref().is_none_or(|run| !run.is_empty()), "“run” is empty");
        ensure!(run.is_some() || commands.is_empty() && events.is_empty(), "commands and events need “run”");
        let name = if name.trim().is_empty() { id.clone() } else { name };
        let folder = folder.to_path_buf();
        Ok(Self { folder, id, name, version, description, author, run, commands, events, snippets })
    }

    /// What it can do once it is turned on, for the one who decides on it.
    pub fn may(&self) -> Vec<String> {
        // Its words must not look like some of ours.
        let short = |text: &str| {
            let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
            if text.chars().count() > 80 { text.chars().take(79).chain(['…']).collect() } else { text }
        };
        let list = |parts: Vec<&str>| short(&parts.join(", "));
        let mut may = Vec::new();
        match &self.run {
            Some(run) => may.push(format!(
                "Run a program as you, which can read and change all your files and use the network: {}",
                short(&run.join(" "))
            )),
            None => may.push("It has no program.".into()),
        }
        if !self.events.is_empty() {
            may.push(format!("Start with RiderCraft, and hear when {}", self.heard().join(", ")));
        }
        if !self.commands.is_empty() {
            may.push(format!("Add commands: {}", list(self.commands.iter().map(|one| one.title.as_str()).collect())));
        }
        if !self.snippets.is_empty() {
            may.push(format!("Add live templates: {}", list(self.snippets.iter().map(|one| one.name.as_str()).collect())));
        }
        may
    }

    /// What it hears of, in words.
    pub fn heard(&self) -> Vec<&'static str> {
        let words = self.events.iter().map(|topic| match topic {
            Topic::Solution => "a solution is opened",
            Topic::Opened => "a file is opened",
            Topic::Saved => "a file is saved",
            Topic::Built => "a build ends",
        });
        words.collect()
    }

    pub fn hears(&self, topic: Topic) -> bool {
        self.events.contains(&topic)
    }
}

/// The plugins in the user's folder, whether they are on or not.
#[derive(Default)]
pub struct Installed {
    folder: Option<PathBuf>,
    pub list: Vec<Plugin>,
    /// Folders that hold no usable plugin, and why.
    pub broken: Vec<(String, String)>,
}

impl Global for Installed {}

impl Installed {
    /// Looks for them, if that was not done yet.
    pub fn start(cx: &mut App) {
        if !cx.has_global::<Self>() {
            // Tests do not depend on what the user installed.
            let home = if cfg!(test) { None } else { dirs::data_local_dir() };
            cx.set_global(Self::at(home.map(|home| home.join("RiderCraft").join("plugins"))));
        }
    }

    pub fn of(cx: &App) -> &Self {
        cx.global()
    }

    pub fn at(folder: Option<PathBuf>) -> Self {
        let mut this = Self { folder, ..Self::default() };
        this.look();
        this
    }

    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    pub fn get(&self, id: &str) -> Option<&Plugin> {
        self.list.iter().find(|plugin| plugin.id == id)
    }

    /// Reads them again.
    pub fn look(&mut self) {
        (self.list, self.broken) = Default::default();
        let entries = self.folder.as_ref().and_then(|folder| std::fs::read_dir(folder).ok());
        for folder in entries.into_iter().flatten().flatten().map(|entry| entry.path()) {
            let name = folder.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if name.starts_with('.') || !folder.is_dir() {
                continue;
            }
            match Plugin::read(&folder) {
                Ok(plugin) if self.get(&plugin.id).is_none() => self.list.push(plugin),
                Ok(plugin) => self.broken.push((name, format!("{} is there twice", plugin.id))),
                Err(error) => self.broken.push((name, format!("{error:#}"))),
            }
        }
        self.list.sort_by_key(|plugin| plugin.name.to_lowercase());
        self.broken.sort();
    }

    /// Copies a plugin into the folder, in the place of an earlier version.
    pub fn install(&mut self, from: &Path) -> Result<Plugin> {
        let home = self.folder.clone().context("no folder for application data")?;
        let plugin = Plugin::read(from)?;
        std::fs::create_dir_all(&home)?;
        let (source, target) = (from.canonicalize()?, home.canonicalize()?);
        ensure!(!source.starts_with(&target), "it is in the folder of the plugins already");
        ensure!(!target.starts_with(&source), "that folder holds the folder of the plugins");
        let new = home.join(".new");
        if new.exists() {
            std::fs::remove_dir_all(&new)?;
        }
        copy(&source, &new).context("copying the plugin")?;
        // One that was put there by hand can have another name.
        let old = self.get(&plugin.id).map(|old| old.folder.clone());
        let place = home.join(&plugin.id);
        for old in old.into_iter().chain([place.clone()]) {
            if old.exists() {
                files::delete(&old)?;
            }
        }
        std::fs::rename(&new, &place)?;
        self.look();
        Plugin::read(&place)
    }

    pub fn remove(&mut self, id: &str) -> Result<()> {
        let folder = self.get(id).map(|plugin| plugin.folder.clone()).ok_or_else(|| anyhow!("{id} is not there"))?;
        files::delete(&folder)?;
        self.look();
        Ok(())
    }
}

/// Copies files and folders, but neither links nor Git's own folder.
fn copy(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (kind, to) = (entry.file_type()?, to.join(entry.file_name()));
        if kind.is_dir() && entry.file_name() != ".git" {
            copy(&entry.path(), &to)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
pub enum Event {
    Message(Value),
    /// With the exit code, and the last that it printed besides messages.
    Exited(Option<i32>, String),
}

/// Says things to a plugin, also after it ended: then nobody hears them.
#[derive(Clone)]
pub struct Line(mpsc::Sender<Value>);

impl Line {
    pub fn tell(&self, method: &str, params: Value) {
        self.send(json!({ "method": method, "params": params }));
    }

    fn send(&self, mut message: Value) {
        message["jsonrpc"] = "2.0".into();
        let _ = self.0.send(message);
    }
}

/// An answer that a plugin waits for. Without one it gets `null`.
pub struct Reply {
    line: Line,
    /// Nothing if the plugin did not ask for an answer.
    id: Option<Value>,
}

impl Reply {
    pub fn new(line: &Line, message: &Value) -> Self {
        Self { line: line.clone(), id: message.get("id").filter(|id| !id.is_null()).cloned() }
    }

    pub fn give(mut self, result: Result<Value>) {
        if let Some(id) = self.id.take() {
            self.line.send(match result {
                Ok(result) => json!({ "id": id, "result": result }),
                Err(error) => json!({ "id": id, "error": { "code": -32000, "message": format!("{error:#}") } }),
            });
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.line.send(json!({ "id": id, "result": null }));
        }
    }
}

/// The running program of a plugin. Dropping it asks the program to end, by
/// closing its input, and ends it if it does not.
pub struct Program {
    out: Option<mpsc::Sender<Value>>,
    child: Option<Arc<Mutex<Child>>>,
}

impl Program {
    pub fn start(plugin: &Plugin) -> Result<(Self, UnboundedReceiver<Event>)> {
        let (program, args) = plugin.run.as_ref().and_then(|run| run.split_first()).context("it has no program")?;
        // One of its own files, or a program of the system.
        let own = plugin.folder.join(program);
        let mut command = if own.is_file() { Command::new(own) } else { Command::new(program) };
        command
            .args(args)
            .current_dir(&plugin.folder)
            // Python would write in the system's old encoding, and late.
            .env("PYTHONUTF8", "1")
            .env("PYTHONUNBUFFERED", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = dotnet::hidden(&mut command).spawn().with_context(|| format!("starting {program}"))?;
        let mut input = child.stdin.take().context("no stdin")?;
        let output = child.stdout.take().context("no stdout")?;
        let errors = child.stderr.take().context("no stderr")?;
        let child = Arc::new(Mutex::new(child));

        // Writes happen on a thread so a full pipe never blocks the window.
        let (out, messages) = mpsc::channel::<Value>();
        thread::spawn(move || {
            for message in messages {
                if writeln!(input, "{message}").and_then(|()| input.flush()).is_err() {
                    break;
                }
            }
        });
        let said = Arc::new(Mutex::new(VecDeque::new()));
        let told = said.clone();
        let listening = thread::spawn(move || lines(errors, |line| keep(&told, line)));
        let (events, received) = unbounded();
        let ended = child.clone();
        thread::spawn(move || {
            lines(output, |line| match serde_json::from_str::<Value>(&line) {
                Ok(message) if message.is_object() => drop(events.unbounded_send(Event::Message(message))),
                // Something that it prints for people.
                _ => keep(&said, line),
            });
            // Without an output it is of no use any more.
            let code = finish(&ended);
            // What it started may hold on to its errors.
            let wait = Instant::now();
            while !listening.is_finished() && wait.elapsed() < Duration::from_millis(300) {
                thread::sleep(Duration::from_millis(10));
            }
            let said = said.lock().unwrap().make_contiguous().join("\n");
            let _ = events.unbounded_send(Event::Exited(code, said));
        });
        Ok((Self { out: Some(out), child: Some(child) }, received))
    }

    pub fn line(&self) -> Line {
        Line(self.out.clone().expect("there until it is dropped"))
    }

    /// Ends it now, such as to delete its files.
    pub fn end(mut self) {
        self.out = None;
        if let Some(child) = self.child.take() {
            let mut child = child.lock().unwrap();
            dotnet::end(&mut child);
            let _ = child.wait();
        }
    }

    /// For tests that take the program's place.
    #[cfg(test)]
    pub fn fake() -> (Self, mpsc::Receiver<Value>) {
        let (out, sent) = mpsc::channel();
        (Self { out: Some(out), child: None }, sent)
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.out = None;
        if let Some(child) = self.child.take() {
            thread::spawn(move || finish(&child));
        }
    }
}

/// Waits a while for a program to end, and then ends it.
fn finish(child: &Mutex<Child>) -> Option<i32> {
    let began = Instant::now();
    while began.elapsed() < PATIENCE {
        if let Ok(Some(status)) = child.lock().unwrap().try_wait() {
            return status.code();
        }
        thread::sleep(Duration::from_millis(10));
    }
    let mut child = child.lock().unwrap();
    dotnet::end(&mut child);
    let _ = child.wait();
    None
}

fn lines(from: impl Read, mut each: impl FnMut(String)) {
    let (mut reader, mut buffer) = (BufReader::new(from), Vec::new());
    while matches!(reader.read_until(b'\n', &mut buffer), Ok(count) if count > 0) {
        let line = String::from_utf8_lossy(&buffer).trim_end().to_string();
        buffer.clear();
        if !line.is_empty() {
            each(line);
        }
    }
}

fn keep(said: &Mutex<VecDeque<String>>, line: String) {
    log::info!("plugin: {line}");
    let mut said = said.lock().unwrap();
    if said.len() == LINES {
        said.pop_front();
    }
    said.push_back(line);
}

/// A place in a file as plugins write it: lines and columns from 1, in characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct Place {
    pub line: usize,
    #[serde(default = "first")]
    pub column: usize,
}

fn first() -> usize {
    1
}

/// A row in the panel.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Row {
    pub text: String,
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

/// New text for a file: some places in it, or all of it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Change {
    pub file: PathBuf,
    #[serde(default)]
    pub edits: Vec<Edit>,
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Edit {
    pub start: Place,
    pub end: Place,
    pub text: String,
}

/// How a notification of a plugin looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    #[default]
    Info,
    Success,
    Warning,
    Error,
}

/// What a plugin asks of this program.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Request {
    Notify {
        title: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        level: Level,
    },
    Status {
        text: String,
    },
    /// Fills a page of the panel.
    Show {
        title: String,
        #[serde(default)]
        rows: Vec<Row>,
        #[serde(default)]
        text: String,
        /// Leaves the panel closed if it is.
        #[serde(default)]
        quiet: bool,
    },
    Open {
        file: PathBuf,
        #[serde(flatten)]
        at: Option<Place>,
    },
    /// The text of a file, with what is not saved yet.
    Read {
        file: PathBuf,
    },
    Edit(Change),
    /// The files of the solution.
    Files {},
    /// Asks the user for a line of text.
    Ask {
        title: String,
        #[serde(default)]
        value: String,
    },
    /// Asks the user yes or no.
    Confirm {
        title: String,
        #[serde(default)]
        text: String,
    },
    Build {},
}

impl Request {
    /// Nothing for the answer to a question, as nothing is asked of plugins.
    pub fn read(message: &Value) -> Option<Result<Self>> {
        let method = message.get("method")?;
        let params = message.get("params").filter(|params| !params.is_null()).cloned().unwrap_or_else(|| json!({}));
        let read = serde_json::from_value(json!({ "method": method, "params": params }));
        Some(read.map_err(|error| anyhow!("{method}: {error}")))
    }
}

/// Turns places as plugins write them into those that edits have.
pub fn place(text: &ropey::Rope, at: Place) -> Result<lsp_types::Position> {
    use gpui_kit::component::RopeExt as _;
    if at.line == 0 || at.column == 0 {
        bail!("lines and columns count from 1");
    }
    let row = at.line - 1;
    ensure!(row < text.lines_len(), "there is no line {}", at.line);
    let line = text.slice_line(row).to_string();
    let line = line.trim_end_matches(['\r', '\n']);
    ensure!(at.column <= line.chars().count() + 1, "line {} has no column {}", at.line, at.column);
    let before: usize = line.chars().take(at.column - 1).map(char::len_utf16).sum();
    Ok(lsp_types::Position::new(row as u32, before as u32))
}

#[cfg(test)]
mod tests {
    use futures::StreamExt as _;

    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("ridercraft-plugins-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn plugin(&self, name: &str, manifest: Value) -> PathBuf {
            let folder = self.0.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(MANIFEST), manifest.to_string()).unwrap();
            folder
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn why(manifest: Value) -> String {
        let manifest = serde_json::from_value(manifest).unwrap();
        format!("{:#}", Plugin::of(manifest, Path::new("x")).unwrap_err())
    }

    #[test]
    fn a_manifest_says_what_is_wrong() {
        let id = |id: &str| json!({ "id": id, "name": "A" });
        for bad in ["", "..", "a/b", "A", "a b", ".a"] {
            assert!(why(id(bad)).contains("is no id"), "{bad}");
        }
        assert!(why(json!({ "id": "a", "name": "A", "api": 2 })).contains("newer version"));
        assert!(why(json!({ "id": "a", "name": "A", "events": ["saved"] })).contains("need “run”"));
        assert!(why(json!({ "id": "a", "name": "A", "run": [] })).contains("is empty"));
        assert!(why(json!({ "id": "a", "name": "A", "run": { "dos": ["a"] } })).contains("does not run on"));
        let twice = json!([{ "id": "c", "title": "C" }, { "id": "c", "title": "D" }]);
        assert!(why(json!({ "id": "a", "name": "A", "run": ["a"], "commands": twice })).contains("twice"));
    }

    #[test]
    fn the_example_can_be_read() {
        let plugin = Plugin::read(Path::new("examples/plugins/todo")).unwrap();
        assert_eq!((plugin.id.as_str(), plugin.commands.len(), plugin.snippets.len()), ("todo", 2, 1));
        assert!(plugin.hears(Topic::Saved) && !plugin.hears(Topic::Built));
    }

    #[test]
    fn plugins_come_and_go() {
        let folder = Folder::new("install");
        let source = folder.plugin("source", json!({ "id": "a", "name": "A", "version": "1" }));
        std::fs::create_dir_all(source.join("sub")).unwrap();
        std::fs::write(source.join("sub").join("old.txt"), "x").unwrap();
        let home = folder.0.join("home");
        let mut installed = Installed::at(Some(home.clone()));
        assert!(installed.list.is_empty());
        installed.install(&source).unwrap();
        assert!(home.join("a").join("sub").join("old.txt").is_file());

        // A new version leaves nothing of the old one.
        std::fs::remove_dir_all(source.join("sub")).unwrap();
        folder.plugin("source", json!({ "id": "a", "name": "A", "version": "2" }));
        assert_eq!(installed.install(&source).unwrap().version, "2");
        assert_eq!(installed.list.len(), 1);
        assert!(!home.join("a").join("sub").exists());

        assert!(installed.install(&home.join("a")).is_err(), "it would delete itself");
        folder.plugin("home/bad", json!({ "id": "B" }));
        installed.look();
        assert_eq!((installed.list.len(), installed.broken.len()), (1, 1));

        installed.remove("a").unwrap();
        assert!(installed.list.is_empty() && !home.join("a").exists());
    }

    #[test]
    fn places_count_characters() {
        let text = ropey::Rope::from_str("a😀b\r\nc");
        let at = |line, column| place(&text, Place { line, column }).ok().map(|at| (at.line, at.character));
        assert_eq!(at(1, 3), Some((0, 3)));
        assert_eq!(at(1, 4), Some((0, 4)));
        assert_eq!(at(2, 2), Some((1, 1)));
        assert_eq!([at(1, 5), at(3, 1), at(0, 1), at(1, 0)], [None; 4]);
    }

    #[test]
    fn requests_are_read() {
        let read = |message| Request::read(&message);
        assert!(read(json!({ "id": 1, "result": 2 })).is_none());
        assert!(matches!(read(json!({ "method": "files" })), Some(Ok(Request::Files {}))));
        assert!(matches!(read(json!({ "method": "open", "params": { "file": "a" } })), Some(Ok(Request::Open { at: None, .. }))));
        let at = json!({ "method": "open", "params": { "file": "a", "line": 3 } });
        assert!(matches!(read(at), Some(Ok(Request::Open { at: Some(Place { line: 3, column: 1 }), .. }))));
        let error = read(json!({ "method": "fly" })).unwrap().unwrap_err().to_string();
        assert!(error.contains("fly"), "{error}");
    }

    #[test]
    fn a_program_talks_and_ends() {
        let folder = Folder::new("program");
        let run = json!({ "windows": ["run.cmd"], "linux": ["sh", "run.sh"], "macos": ["sh", "run.sh"] });
        let dir = folder.plugin("p", json!({ "id": "p", "name": "P", "run": run }));
        let windows = "@echo {\"method\":\"files\"}\r\n@set /p said=\r\n@echo a note\r\n@echo it broke>&2\r\n@exit 3\r\n";
        std::fs::write(dir.join("run.cmd"), windows).unwrap();
        std::fs::write(dir.join("run.sh"), "echo '{\"method\":\"files\"}'\nread said\necho a note\necho it broke >&2\nexit 3\n").unwrap();
        let (program, mut events) = Program::start(&Plugin::read(&dir).unwrap()).unwrap();
        let mut next = || futures::executor::block_on(events.next());
        assert_eq!(next(), Some(Event::Message(json!({ "method": "files" }))));
        // It waits for a line before it goes on.
        program.line().tell("start", json!({}));
        let Some(Event::Exited(Some(3), said)) = next() else { panic!("it did not end by itself") };
        assert!(said.contains("a note") && said.contains("it broke"), "{said}");
        assert_eq!(next(), None);
    }
}
