//! What the version control windows need from git, asked of its command line.
//! Everything here waits for git, and so belongs in the background.

use std::{
    collections::{BTreeMap, HashMap},
    io::Write as _,
    ops::Range,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

use anyhow::{Context as _, Result, bail};

use crate::dotnet::hidden;

/// A folder under version control.
#[derive(Clone, Debug, PartialEq)]
pub struct Repo {
    pub root: PathBuf,
    /// Where git keeps its own files.
    dir: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Modified,
    Added,
    Deleted,
    Renamed,
    Conflict,
    Unversioned,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub path: PathBuf,
    /// The name it had before.
    pub from: Option<PathBuf>,
    pub kind: Kind,
}

/// What git left half done, to be finished or given up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unfinished {
    Merge,
    Rebase,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    /// None when a commit is checked out instead.
    pub branch: Option<String>,
    /// The commit that is checked out, if there is any yet.
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    /// By path.
    pub changes: Vec<Change>,
    pub unfinished: Option<Unfinished>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    Local,
    Remote,
    Tag,
}

/// A branch or a tag.
#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    pub name: String,
    pub place: Place,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub current: bool,
}

impl Branch {
    /// The name that nothing else can have.
    pub fn full(&self) -> String {
        let place = match self.place {
            Place::Local => "heads",
            Place::Remote => "remotes",
            Place::Tag => "tags",
        };
        format!("refs/{place}/{}", self.name)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    pub id: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// In seconds since 1970.
    pub time: i64,
    pub subject: String,
    /// The branches and tags at it, and whether each is checked out.
    pub refs: Vec<(Place, String, bool)>,
}

/// The commit that last changed a line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Blame {
    pub id: String,
    pub author: String,
    /// In seconds since 1970.
    pub time: i64,
    pub subject: String,
}

impl Blame {
    /// Whether the line was changed since the last commit.
    pub fn is_new(&self) -> bool {
        self.id.bytes().all(|digit| digit == b'0')
    }
}

/// How git writes a commit for `parse_commit`.
const FORMAT: &str = "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%D%x1f%s";

/// Lines that differ, in the old text and the new one.
#[derive(Clone, Debug, PartialEq)]
pub struct Hunk {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// A line in the graph beside the commits, from one lane at the top of a row to
/// one at its bottom. Without a lane it is the commit where the line ends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Link {
    pub top: Option<usize>,
    pub bottom: Option<usize>,
}

/// A row of the graph.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lanes {
    /// Where the commit is.
    pub at: usize,
    pub links: Vec<Link>,
}

impl Repo {
    /// The repository that `folder` is in.
    pub fn find(folder: &Path) -> Option<Self> {
        let out = run(folder, &["rev-parse", "--absolute-git-dir", "--show-cdup"], None).ok()?;
        let out = String::from_utf8(out).ok()?;
        let mut lines = out.lines();
        let dir = PathBuf::from(lines.next()?);
        // Counting up keeps the folder's name as it is written everywhere else.
        let up = lines.next().unwrap_or_default().matches("..").count();
        Some(Self { root: folder.ancestors().nth(up)?.to_path_buf(), dir })
    }

    /// Puts a folder under version control.
    pub fn create(folder: &Path) -> Result<Self> {
        run(folder, &["init"], None)?;
        Self::find(folder).context("git made no repository")
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        self.feed(args, None)
    }

    fn feed(&self, args: &[&str], input: Option<&[u8]>) -> Result<String> {
        Ok(String::from_utf8_lossy(&run(&self.root, args, input)?).into_owned())
    }

    fn path(&self, name: &str) -> PathBuf {
        name.split('/').fold(self.root.clone(), |path, part| path.join(part))
    }

    /// A path as git writes it.
    fn name(&self, path: &Path) -> String {
        let inside = path.strip_prefix(&self.root).unwrap_or(path);
        inside.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join("/")
    }

    /// Paths as git reads them from its input.
    fn names<'a>(&self, paths: impl IntoIterator<Item = &'a PathBuf>) -> Vec<u8> {
        paths.into_iter().flat_map(|path| (self.name(path) + "\0").into_bytes()).collect()
    }

    pub fn state(&self) -> Result<State> {
        let args = ["--no-optional-locks", "status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"];
        let mut state = self.parse_state(&self.git(&args)?);
        state.unfinished = if self.dir.join("MERGE_HEAD").exists() {
            Some(Unfinished::Merge)
        } else if self.dir.join("rebase-merge").exists() || self.dir.join("rebase-apply").exists() {
            Some(Unfinished::Rebase)
        } else {
            None
        };
        Ok(state)
    }

    fn parse_state(&self, status: &str) -> State {
        let mut state = State::default();
        let mut changes = BTreeMap::<PathBuf, Change>::new();
        let mut parts = status.split('\0');
        while let Some(part) = parts.next() {
            let Some((sort, rest)) = part.split_once(' ') else { continue };
            // The name comes after a fixed number of words, and may have spaces.
            let name = |words| rest.splitn(words + 1, ' ').nth(words);
            let (name, kind) = match sort {
                "#" => {
                    let (key, value) = rest.split_once(' ').unwrap_or((rest, ""));
                    match key {
                        "branch.oid" => state.head = (value != "(initial)").then(|| value.into()),
                        "branch.head" => state.branch = (value != "(detached)").then(|| value.into()),
                        "branch.upstream" => state.upstream = Some(value.into()),
                        "branch.ab" => {
                            let mut counts = value.split(' ').map(|n| n[1..].parse().unwrap_or(0));
                            state.ahead = counts.next().unwrap_or(0);
                            state.behind = counts.next().unwrap_or(0);
                        }
                        _ => {}
                    }
                    continue;
                }
                "1" => (name(7), if rest.starts_with('A') && !rest[..2].contains('D') || rest[1..].starts_with('A') {
                    Kind::Added
                } else if rest[..2].contains('D') {
                    Kind::Deleted
                } else {
                    Kind::Modified
                }),
                "2" => (name(8), if rest[..2].contains('D') { Kind::Deleted } else { Kind::Renamed }),
                "u" => (name(9), Kind::Conflict),
                "?" => (Some(rest), Kind::Unversioned),
                _ => continue,
            };
            let Some(path) = name.map(|name| self.path(name)) else { continue };
            let from = if sort == "2" { parts.next().map(|name| self.path(name)) } else { None };
            // A file that was deleted for git and is there again.
            let kind = if changes.contains_key(&path) { Kind::Modified } else { kind };
            changes.insert(path.clone(), Change { path, from, kind });
        }
        state.changes = changes.into_values().collect();
        state
    }

    /// A file as it is in a commit, with the line ends it has on disk.
    pub fn text(&self, commit: &str, path: &Path) -> Option<Vec<u8>> {
        let object = format!("{commit}:{}", self.name(path));
        run(&self.root, &["cat-file", "--filters", &object], None).ok()
    }

    /// Commits the changes in these files, and only those.
    pub fn commit(&self, changes: &[Change], message: &str, amend: bool) -> Result<()> {
        let names = self.names(changes.iter().flat_map(|change| change.from.iter().chain([&change.path])));
        self.feed(&["update-index", "--add", "--remove", "--replace", "-z", "--stdin"], Some(&names))?;
        let mut args = vec!["commit", "--quiet", "-m", message];
        if amend {
            args.push("--amend");
        }
        // What is merged is committed as a whole.
        if self.dir.join("MERGE_HEAD").exists() {
            return self.git(&args).map(drop);
        }
        args.push("--only");
        if names.is_empty() {
            return self.git(&args).map(drop);
        }
        args.extend(["--pathspec-from-file=-", "--pathspec-file-nul"]);
        self.feed(&args, Some(&names)).map(drop)
    }

    /// Starts to follow a file.
    pub fn add(&self, paths: &[PathBuf]) -> Result<()> {
        let args = ["add", "--intent-to-add", "--pathspec-from-file=-", "--pathspec-file-nul"];
        self.feed(&args, Some(&self.names(paths))).map(drop)
    }

    /// Takes back what was changed in these files. New ones stay, unversioned.
    pub fn rollback(&self, changes: &[Change]) -> Result<()> {
        let paths = changes.iter().flat_map(|change| change.from.iter().chain([&change.path]));
        let (mut old, mut new) = (Vec::new(), Vec::new());
        for path in paths {
            let object = format!("HEAD:{}", self.name(path));
            let known = run(&self.root, &["cat-file", "-e", &object], None).is_ok();
            if known { &mut old } else { &mut new }.push(path.clone());
        }
        let from_input = ["--pathspec-from-file=-", "--pathspec-file-nul"];
        if !old.is_empty() {
            let args = [&["restore", "--source=HEAD", "--staged", "--worktree"][..], &from_input].concat();
            self.feed(&args, Some(&self.names(&old)))?;
        }
        if !new.is_empty() {
            let args = [&["rm", "--quiet", "--cached", "--force", "--ignore-unmatch"][..], &from_input].concat();
            self.feed(&args, Some(&self.names(&new)))?;
        }
        Ok(())
    }

    pub fn branches(&self) -> Result<Vec<Branch>> {
        let format = "--format=%(refname)%00%(symref)%00%(HEAD)%00%(upstream:short)%00%(upstream:track,nobracket)";
        let out = self.git(&["for-each-ref", format, "refs/heads", "refs/remotes", "refs/tags"])?;
        let mut branches: Vec<_> = out.lines().filter_map(parse_branch).collect();
        branches.sort_by_key(|branch| (branch.place, branch.name.to_lowercase()));
        Ok(branches)
    }

    /// Checks out a branch, for a remote one the local branch that follows it.
    pub fn check_out(&self, branch: &Branch) -> Result<()> {
        match branch.place {
            Place::Local => self.git(&["switch", "--quiet", "--no-guess", &branch.name]),
            Place::Tag => self.git(&["switch", "--quiet", "--detach", &branch.full()]),
            Place::Remote => {
                let local = self.branches()?.into_iter().find(|known| {
                    known.place == Place::Local && known.upstream.as_deref() == Some(&branch.name[..])
                });
                match local {
                    Some(local) => self.git(&["switch", "--quiet", "--no-guess", &local.name]),
                    None => self.git(&["switch", "--quiet", "--track", &branch.name]),
                }
            }
        }
        .map(drop)
    }

    pub fn check_out_commit(&self, id: &str) -> Result<()> {
        self.git(&["switch", "--quiet", "--detach", id]).map(drop)
    }

    pub fn new_branch(&self, name: &str, from: &str, check_out: bool) -> Result<()> {
        // One that starts at a remote branch follows it only when asked to.
        match check_out {
            true => self.git(&["switch", "--quiet", "--no-track", "-c", name, from]),
            false => self.git(&["branch", "--no-track", "--", name, from]),
        }
        .map(drop)
    }

    pub fn new_tag(&self, name: &str, at: &str) -> Result<()> {
        self.git(&["tag", "--", name, at]).map(drop)
    }

    pub fn rename_branch(&self, old: &str, new: &str) -> Result<()> {
        self.git(&["branch", "-m", "--", old, new]).map(drop)
    }

    /// Deletes a branch or tag here. Without `force`, one with commits that are nowhere else stays.
    pub fn delete(&self, branch: &Branch, force: bool) -> Result<()> {
        match branch.place {
            Place::Tag => self.git(&["tag", "-d", "--", &branch.name]),
            _ => self.git(&["branch", if force { "-D" } else { "-d" }, "--", &branch.name]),
        }
        .map(drop)
    }

    pub fn merge(&self, from: &str) -> Result<()> {
        self.git(&["merge", "--quiet", "--no-edit", "--autostash", from]).map(drop)
    }

    pub fn rebase(&self, onto: &str) -> Result<()> {
        self.git(&["rebase", "--quiet", "--autostash", onto]).map(drop)
    }

    /// Goes on with what was left half done, or gives it up.
    pub fn finish(&self, what: Unfinished, give_up: bool) -> Result<()> {
        let command = if what == Unfinished::Merge { "merge" } else { "rebase" };
        self.git(&[command, if give_up { "--abort" } else { "--continue" }]).map(drop)
    }

    /// Takes one side of a file that both changed.
    pub fn resolve(&self, path: &Path, theirs: bool) -> Result<()> {
        let name = self.name(path);
        let side = if theirs { "--theirs" } else { "--ours" };
        // A side without the file has deleted it.
        if self.git(&["checkout", "--quiet", side, "--", &name]).is_err() {
            return self.git(&["rm", "--quiet", "--force", "--", &name]).map(drop);
        }
        self.git(&["add", "--", &name]).map(drop)
    }

    /// Ends a conflict in a file with what is in it now.
    pub fn resolved(&self, path: &Path) -> Result<()> {
        self.git(&["add", "--", &self.name(path)]).map(drop)
    }

    /// Who last changed each line of a file, given what it holds now.
    pub fn blame(&self, path: &Path, now: &[u8]) -> Result<Vec<Arc<Blame>>> {
        let name = self.name(path);
        Ok(parse_blame(&self.feed(&["blame", "--porcelain", "--contents", "-", "--", &name], Some(now))?))
    }

    /// What was put aside, the latest first.
    pub fn stashes(&self) -> Result<Vec<Commit>> {
        Ok(self.git(&["stash", "list", "-z", FORMAT])?.split('\0').filter_map(parse_commit).collect())
    }

    /// Puts changes aside, those in `only` or all of them.
    pub fn stash(&self, message: &str, only: Option<&[Change]>) -> Result<()> {
        let from_input = ["--pathspec-from-file=-", "--pathspec-file-nul"];

        let all = self.state()?.changes;
        if all.iter().any(|change| change.kind == Kind::Conflict) {
            bail!("Resolve the conflicts first");
        }
        // Git also puts aside whatever is staged, chosen or not, so nothing else may be.
        let is_chosen = |change: &Change| only.is_none_or(|only| only.iter().any(|other| other.path == change.path));
        let (chosen, others): (Vec<_>, Vec<_>) =
            all.into_iter().filter(|change| change.kind != Kind::Unversioned).partition(is_chosen);
        let paths = |change: &Change| change.from.iter().chain([&change.path]).cloned().collect::<Vec<_>>();
        if !others.is_empty() {
            let names = self.names(&others.iter().flat_map(paths).collect::<Vec<_>>());
            self.feed(&[&["reset", "--quiet"][..], &from_input].concat(), Some(&names))?;
        }
        let stashed = self.stash_only(message, only, &chosen);
        let new = others.into_iter().filter(|change| matches!(change.kind, Kind::Added | Kind::Renamed));
        let new: Vec<_> = new.map(|change| change.path).collect();
        if !new.is_empty() {
            self.add(&new)?;
        }
        stashed
    }

    fn stash_only(&self, message: &str, only: Option<&[Change]>, tracked: &[Change]) -> Result<()> {
        let from_input = ["--pathspec-from-file=-", "--pathspec-file-nul"];
        self.stage_new(tracked)?;
        let mut args = vec!["stash", "push", "--quiet", "--include-untracked"];
        if !message.is_empty() {
            args.extend(["-m", message]);
        }
        let Some(changes) = only else { return self.git(&args).map(drop) };
        args.extend(from_input);
        let paths = changes.iter().flat_map(|change| change.from.iter().chain([&change.path]));
        let names: String = paths.map(|path| format!(":(literal){}\0", self.name(path))).collect();
        self.feed(&args, Some(names.as_bytes())).map(drop)
    }

    /// Stages new files with their text, as git stashes nothing and brings
    /// nothing back while a file is only followed.
    fn stage_new(&self, changes: &[Change]) -> Result<()> {
        let new = changes.iter().filter(|change| matches!(change.kind, Kind::Added | Kind::Renamed));
        let new = self.names(new.map(|change| &change.path));
        if new.is_empty() {
            return Ok(());
        }
        self.feed(&["add", "--pathspec-from-file=-", "--pathspec-file-nul"], Some(&new)).map(drop)
    }

    /// Brings back what was put aside, and forgets it when `forget` is set.
    pub fn unstash(&self, id: &str, forget: bool) -> Result<()> {
        self.stage_new(&self.state()?.changes)?;
        self.git(&["stash", "apply", "--quiet", id])?;
        if forget { self.drop_stash(id) } else { Ok(()) }
    }

    pub fn drop_stash(&self, id: &str) -> Result<()> {
        // Only its place in the list says which one, and that may have changed.
        let at = self.stashes()?.iter().position(|stash| stash.id == id);
        let at = at.context("This stash is gone")?;
        self.git(&["stash", "drop", "--quiet", &format!("stash@{{{at}}}")]).map(drop)
    }

    /// The files that were put aside, each with the commit that holds it.
    pub fn stashed(&self, stash: &Commit) -> Result<Vec<(Commit, Change)>> {
        let mut files: Vec<_> = self.changes(stash)?.into_iter().map(|change| (stash.clone(), change)).collect();
        // Files that git did not follow are in a commit of their own.
        if let Some(id) = stash.parents.get(2) {
            let new = Commit { id: id.clone(), parents: Vec::new(), ..stash.clone() };
            files.extend(self.changes(&new)?.into_iter().map(|change| (new.clone(), change)));
        }
        files.sort_by(|a, b| a.1.path.cmp(&b.1.path));
        Ok(files)
    }

    pub fn fetch(&self) -> Result<()> {
        self.git(&["fetch", "--quiet", "--all"]).map(drop)
    }

    pub fn remotes(&self) -> Result<Vec<String>> {
        Ok(self.git(&["remote"])?.lines().map(String::from).collect())
    }

    /// Sends a branch to the one it follows, or to one of the same name.
    pub fn push(&self, branch: &str) -> Result<()> {
        let setting = |name| {
            let value = self.git(&["config", "--get", &format!("branch.{branch}.{name}")]).ok()?;
            Some(value.trim().to_string()).filter(|value| !value.is_empty() && value != ".")
        };
        let from = format!("refs/heads/{branch}");
        if let (Some(remote), Some(to)) = (setting("remote"), setting("merge")) {
            return self.git(&["push", "--quiet", "--", &remote, &format!("{from}:{to}")]).map(drop);
        }
        let remotes = self.remotes()?;
        let remote = remotes.iter().find(|remote| *remote == "origin").or(remotes.first());
        let Some(remote) = remote else { bail!("The repository has no remote to push to") };
        self.git(&["push", "--quiet", "--set-upstream", "--", remote, &from]).map(drop)
    }

    /// The commits that a push would send.
    pub fn outgoing(&self, state: &State) -> Result<Vec<Commit>> {
        if state.head.is_none() {
            return Ok(Vec::new());
        }
        match &state.upstream {
            Some(upstream) => self.commits(&["HEAD", &format!("^refs/remotes/{upstream}")]),
            None => self.commits(&["HEAD", "--not", "--remotes"]),
        }
    }

    /// The latest commits, of everything or of one branch.
    pub fn log(&self, of: Option<&str>, limit: usize) -> Result<Vec<Commit>> {
        let limit = format!("-n{limit}");
        match of {
            Some(of) => self.commits(&[&limit, of]),
            // Without a commit there is no HEAD to name.
            None if self.git(&["rev-parse", "--verify", "--quiet", "HEAD"]).is_err() => {
                self.commits(&[&limit, "--branches", "--remotes", "--tags"])
            }
            None => self.commits(&[&limit, "HEAD", "--branches", "--remotes", "--tags"]),
        }
    }

    fn commits(&self, which: &[&str]) -> Result<Vec<Commit>> {
        let mut args = vec!["log", "-z", "--date-order", "--decorate=full", FORMAT];
        args.extend(which);
        args.push("--");
        Ok(self.git(&args)?.split('\0').filter_map(parse_commit).collect())
    }

    pub fn message(&self, commit: &str) -> Result<String> {
        Ok(self.git(&["log", "-n1", "--format=%B", commit, "--"])?.trim_end().to_string())
    }

    /// What a commit changed, against its first parent.
    pub fn changes(&self, commit: &Commit) -> Result<Vec<Change>> {
        let mut args = vec!["diff-tree", "-r", "-z", "-M", "--no-commit-id", "--name-status"];
        match commit.parents.first() {
            Some(parent) => args.extend([&parent[..], &commit.id]),
            None => args.extend(["--root", &commit.id]),
        }
        let out = self.git(&args)?;
        let mut parts = out.split('\0');
        let mut changes = Vec::new();
        while let (Some(kind), Some(name)) = (parts.next().filter(|kind| !kind.is_empty()), parts.next()) {
            let renamed = kind.starts_with(['R', 'C']);
            let kind = match &kind[..1] {
                "A" => Kind::Added,
                "D" => Kind::Deleted,
                "R" => Kind::Renamed,
                "C" => Kind::Added,
                _ => Kind::Modified,
            };
            let first = self.path(name);
            changes.push(match renamed.then(|| parts.next()).flatten() {
                Some(name) => Change { path: self.path(name), from: Some(first), kind },
                None => Change { path: first, from: None, kind },
            });
        }
        Ok(changes)
    }
}

fn run(folder: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    // Nothing may wait for an answer on a console that nobody sees.
    command
        .args(["-c", "core.fsmonitor=false", "-c", "core.quotePath=false"])
        .args(args)
        .current_dir(folder)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        // Stashing leaves new files behind if patterns don't work, as it uses one itself.
        .env("GIT_LITERAL_PATHSPECS", if args.first() == Some(&"stash") { "0" } else { "1" })
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = hidden(&mut command).spawn().context("git could not be started")?;
    let writing = child.stdin.take().zip(input.map(<[u8]>::to_vec)).map(|(mut stdin, input)| {
        // Apart, as git may write a lot before it has read everything.
        std::thread::spawn(move || stdin.write_all(&input).ok())
    });
    let output = child.wait_with_output()?;
    if let Some(writing) = writing {
        writing.join().ok();
    }
    if output.status.success() {
        return Ok(output.stdout);
    }
    let said = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
    let (errors, out) = (said(&output.stderr), said(&output.stdout));
    match (errors.is_empty(), out.is_empty()) {
        (false, _) => bail!(errors),
        (_, false) => bail!(out),
        _ => bail!("git {} failed", args.first().unwrap_or(&"")),
    }
}

fn parse_branch(line: &str) -> Option<Branch> {
    let mut parts = line.split('\0');
    let full = parts.next()?;
    // A remote's HEAD is only another name for one of its branches.
    if !parts.next()?.is_empty() {
        return None;
    }
    let current = parts.next()? == "*";
    let upstream = Some(parts.next()?.to_string()).filter(|name| !name.is_empty());
    let track = parts.next()?;
    let count = |word: &str| {
        let count = track.split(", ").find_map(|part| part.strip_prefix(word))?;
        count.trim().parse().ok()
    };
    let (ahead, behind) = (count("ahead").unwrap_or(0), count("behind").unwrap_or(0));
    let (place, name) = parse_ref(full)?;
    Some(Branch { name, place, upstream, ahead, behind, current })
}

fn parse_blame(out: &str) -> Vec<Arc<Blame>> {
    let mut known = HashMap::<String, Arc<Blame>>::new();
    let mut lines = out.lines();
    let mut rows = Vec::new();
    while let Some(id) = lines.next().and_then(|line| line.split(' ').next()) {
        let mut blame = Blame { id: id.into(), ..Blame::default() };
        // What is known of a commit is only said the first time.
        for line in lines.by_ref().take_while(|line| !line.starts_with('\t')) {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "author" => blame.author = value.into(),
                "author-time" => blame.time = value.parse().unwrap_or(0),
                "summary" => blame.subject = value.into(),
                _ => {}
            }
        }
        rows.push(known.entry(id.into()).or_insert_with(|| Arc::new(blame)).clone());
    }
    rows
}

fn parse_ref(full: &str) -> Option<(Place, String)> {
    let places = [("refs/heads/", Place::Local), ("refs/remotes/", Place::Remote), ("refs/tags/", Place::Tag)];
    places.iter().find_map(|(prefix, place)| Some((*place, full.strip_prefix(prefix)?.to_string())))
}

fn parse_commit(line: &str) -> Option<Commit> {
    let mut parts = line.splitn(7, '\x1f');
    let mut next = || parts.next().map(str::to_string);
    let (id, parents, author, email, time, refs, subject) =
        (next()?, next()?, next()?, next()?, next()?, next()?, next()?);
    let refs = refs.split(", ").filter_map(|name| {
        let (name, current) = match name.strip_prefix("HEAD -> ") {
            Some(name) => (name, true),
            None => (name.strip_prefix("tag: ").unwrap_or(name), false),
        };
        let (place, name) = parse_ref(name).filter(|(_, name)| !name.ends_with("/HEAD"))?;
        Some((place, name, current))
    });
    Some(Commit {
        refs: refs.collect(),
        parents: parents.split_whitespace().map(String::from).collect(),
        time: time.parse().ok()?,
        id,
        author,
        email,
        subject,
    })
}

/// Lays out the graph for commits that come before their parents.
pub fn lanes(commits: &[Commit]) -> Vec<Lanes> {
    // The commit that each lane leads to.
    let mut open: Vec<Option<&str>> = Vec::new();
    let mut rows = Vec::with_capacity(commits.len());
    for commit in commits {
        let before = open.clone();
        let mine = |lane: &Option<&str>| *lane == Some(&commit.id[..]);
        let free = |open: &[Option<&str>]| open.iter().position(Option::is_none).unwrap_or(open.len());
        let at = before.iter().position(mine).unwrap_or_else(|| free(&before));
        for lane in open.iter_mut().filter(|lane| mine(lane)) {
            *lane = None;
        }
        let mut links = Vec::new();
        for (lane, _) in before.iter().enumerate().filter(|(_, id)| mine(id)) {
            links.push(Link { top: Some(lane), bottom: None });
        }
        for (lane, _) in open.iter().enumerate().filter(|(_, id)| id.is_some()) {
            links.push(Link { top: Some(lane), bottom: Some(lane) });
        }
        for (nth, parent) in commit.parents.iter().enumerate() {
            let known = open.iter().position(|lane| *lane == Some(parent));
            let lane = known.unwrap_or_else(|| if nth == 0 { at } else { free(&open) });
            if lane >= open.len() {
                open.resize(lane + 1, None);
            }
            open[lane] = Some(parent);
            links.push(Link { top: None, bottom: Some(lane) });
        }
        while open.last() == Some(&None) {
            open.pop();
        }
        rows.push(Lanes { at, links });
    }
    rows
}

fn compare<'a>(old: &'a str, new: &'a str) -> similar::TextDiff<'a, 'a, 'a, str> {
    similar::TextDiff::configure().timeout(std::time::Duration::from_secs(1)).diff_lines(old, new)
}

/// Where two texts differ.
pub fn hunks(old: &str, new: &str) -> Vec<Hunk> {
    let mut hunks: Vec<Hunk> = Vec::new();
    for op in compare(old, new).ops().iter().filter(|op| op.tag() != similar::DiffTag::Equal) {
        match hunks.last_mut() {
            Some(last) if last.old.end == op.old_range().start && last.new.end == op.new_range().start => {
                last.old.end = op.old_range().end;
                last.new.end = op.new_range().end;
            }
            _ => hunks.push(Hunk { old: op.old_range(), new: op.new_range() }),
        }
    }
    hunks
}

/// The difference between two texts as a patch that has every line.
pub fn patch(name: &str, old: Option<&str>, new: Option<&str>) -> String {
    let header = |side, text: Option<&str>| match text {
        Some(_) => format!("{side}/{name}"),
        None => "/dev/null".to_string(),
    };
    let diff = compare(old.unwrap_or_default(), new.unwrap_or_default());
    diff.unified_diff().context_radius(usize::MAX / 4).header(&header("a", old), &header("b", new)).to_string()
}

#[cfg(test)]
pub mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// Makes a folder a repository, with everything in it committed.
    pub fn start(folder: &Path) -> Repo {
        run(folder, &["init", "-b", "main"], None).unwrap();
        for (name, value) in [("user.name", "Test"), ("user.email", "test@example.com"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")] {
            run(folder, &["config", name, value], None).unwrap();
        }
        run(folder, &["add", "-A"], None).unwrap();
        run(folder, &["commit", "--allow-empty", "-m", "First"], None).unwrap();
        Repo::find(folder).unwrap()
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let folder = std::env::temp_dir().join(format!("ridercraft-git-{}-{number}", std::process::id()));
            std::fs::create_dir_all(folder.join("work").join("sub dir")).unwrap();
            Self(folder)
        }

        fn work(&self) -> PathBuf {
            self.0.join("work")
        }

        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.work().join(name);
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn kinds(repo: &Repo) -> Vec<(String, Kind)> {
        let changes = repo.state().unwrap().changes;
        changes.iter().map(|change| (repo.name(&change.path), change.kind)).collect()
    }

    fn subjects(repo: &Repo) -> Vec<String> {
        repo.log(None, 100).unwrap().into_iter().map(|commit| commit.subject).collect()
    }

    #[test]
    fn commits_only_what_was_chosen() {
        let folder = Folder::new();
        folder.write("a.cs", "a\n");
        folder.write("b.cs", "b\n");
        folder.write("gone.cs", "a file that is long enough\n");
        let repo = start(&folder.work());
        assert_eq!(repo.root, folder.work());
        assert_eq!(Repo::find(&folder.work().join("sub dir")).unwrap(), repo);

        folder.write("a.cs", "changed\n");
        folder.write("b.cs", "changed\n");
        folder.write("sub dir/new ü.cs", "new\n");
        // Deleted for git as well, like `git rm` does.
        run(&repo.root, &["rm", "gone.cs"], None).unwrap();
        let all = [
            ("a.cs".into(), Kind::Modified),
            ("b.cs".into(), Kind::Modified),
            ("gone.cs".into(), Kind::Deleted),
            ("sub dir/new ü.cs".into(), Kind::Unversioned),
        ];
        assert_eq!(kinds(&repo), all);

        let mut chosen = repo.state().unwrap().changes;
        chosen.remove(1);
        repo.commit(&chosen, "Second\n\nWith a body", false).unwrap();
        assert_eq!(kinds(&repo), [("b.cs".into(), Kind::Modified)]);
        let last = repo.log(None, 1).unwrap().remove(0);
        assert_eq!((&last.subject[..], &last.author[..], last.parents.len()), ("Second", "Test", 1));
        assert_eq!(repo.message(&last.id).unwrap(), "Second\n\nWith a body");
        assert_eq!(last.refs, [(Place::Local, "main".into(), true)]);
        let changed: Vec<_> = repo.changes(&last).unwrap().into_iter().map(|change| change.kind).collect();
        assert_eq!(changed, [Kind::Modified, Kind::Deleted, Kind::Added]);

        // Another message alone leaves the open change.
        repo.commit(&[], "Renamed", true).unwrap();
        assert_eq!(subjects(&repo), ["Renamed", "First"]);
        assert_eq!(kinds(&repo), [("b.cs".into(), Kind::Modified)]);
        assert_eq!(repo.text("HEAD", &repo.path("b.cs")).unwrap(), b"b\n");
        assert_eq!(repo.text("HEAD", &repo.path("no.cs")), None);
    }

    #[test]
    fn rollback_takes_back_changes_and_keeps_new_files() {
        let folder = Folder::new();
        folder.write("a.cs", "a\n");
        folder.write("old.cs", "a file that is long enough\n");
        let repo = start(&folder.work());
        folder.write("a.cs", "changed\n");
        let new = folder.write("new.cs", "new\n");
        repo.add(&[new.clone()]).unwrap();
        run(&repo.root, &["mv", "old.cs", "moved.cs"], None).unwrap();
        let changes = repo.state().unwrap().changes;
        let found: Vec<_> = changes.iter().map(|change| change.kind).collect();
        assert_eq!(found, [Kind::Modified, Kind::Renamed, Kind::Added]);

        repo.rollback(&changes).unwrap();
        assert_eq!(std::fs::read(repo.path("a.cs")).unwrap(), b"a\n");
        assert!(repo.path("old.cs").exists());
        assert_eq!(std::fs::read(new).unwrap(), b"new\n");
        // What a file was renamed to is new as well.
        let left = [("moved.cs".into(), Kind::Unversioned), ("new.cs".into(), Kind::Unversioned)];
        assert_eq!(kinds(&repo), left);
    }

    #[test]
    fn the_first_commit_needs_no_other() {
        let folder = Folder::new();
        folder.write("a.cs", "a\n");
        assert!(Repo::find(&folder.work()).is_none());
        let repo = Repo::create(&folder.work()).unwrap();
        for (name, value) in [("user.name", "Test"), ("user.email", "test@example.com"), ("commit.gpgsign", "false")] {
            repo.git(&["config", name, value]).unwrap();
        }
        let state = repo.state().unwrap();
        assert_eq!((state.head, state.changes.len()), (None, 1));
        assert!(repo.log(None, 10).unwrap().is_empty());
        repo.commit(&state.changes, "First", false).unwrap();
        assert_eq!(subjects(&repo), ["First"]);
        assert_eq!(repo.changes(&repo.log(None, 1).unwrap()[0]).unwrap().len(), 1);
    }

    #[test]
    fn branches_are_made_merged_pushed_and_deleted() {
        let folder = Folder::new();
        folder.write("a.cs", "a\n");
        let repo = start(&folder.work());
        let find = |name: &str| repo.branches().unwrap().into_iter().find(|branch| branch.name == name);
        assert!(repo.push("main").unwrap_err().to_string().contains("no remote"));
        run(&folder.0, &["init", "--bare", "-b", "main", "far.git"], None).unwrap();
        repo.git(&["remote", "add", "origin", &folder.0.join("far.git").to_string_lossy()]).unwrap();
        repo.push("main").unwrap();
        assert_eq!(repo.state().unwrap().upstream.as_deref(), Some("origin/main"));

        repo.new_branch("work/one", "HEAD", true).unwrap();
        folder.write("b.cs", "b\n");
        repo.commit(&repo.state().unwrap().changes, "On the branch", false).unwrap();
        repo.new_tag("v1", "HEAD").unwrap();
        repo.check_out(&find("main").unwrap()).unwrap();
        assert!(!repo.path("b.cs").exists());
        assert!(repo.delete(&find("work/one").unwrap(), false).is_err(), "it has a commit of its own");
        folder.write("a.cs", "on main\n");
        repo.commit(&repo.state().unwrap().changes, "On main", false).unwrap();
        repo.merge("work/one").unwrap();
        repo.delete(&find("work/one").unwrap(), false).unwrap();

        let state = repo.state().unwrap();
        assert_eq!((state.ahead, state.behind, state.changes.len()), (3, 0, 0));
        assert_eq!(repo.outgoing(&state).unwrap().len(), 3);
        let main = find("main").unwrap();
        assert_eq!((main.ahead, main.current, main.upstream.as_deref()), (3, true, Some("origin/main")));
        repo.push("main").unwrap();
        repo.fetch().unwrap();
        assert_eq!(repo.state().unwrap().ahead, 0);
        assert_eq!(repo.log(None, 1).unwrap()[0].subject, "Merge branch 'work/one'");
        repo.check_out(&find("v1").unwrap()).unwrap();
        assert_eq!(repo.state().unwrap().branch, None);
        repo.check_out(&find("origin/main").unwrap()).unwrap();
        assert_eq!(repo.state().unwrap().branch.as_deref(), Some("main"));
    }

    #[test]
    fn conflicts_are_resolved_or_given_up() {
        let folder = Folder::new();
        let path = folder.write("a.cs", "a\n");
        let repo = start(&folder.work());
        repo.new_branch("other", "HEAD", true).unwrap();
        folder.write("a.cs", "theirs\n");
        repo.commit(&repo.state().unwrap().changes, "Theirs", false).unwrap();
        repo.git(&["switch", "main"]).unwrap();
        folder.write("a.cs", "ours\n");
        repo.commit(&repo.state().unwrap().changes, "Ours", false).unwrap();

        assert!(repo.merge("other").unwrap_err().to_string().contains("a.cs"));
        assert_eq!(repo.state().unwrap().unfinished, Some(Unfinished::Merge));
        assert_eq!(kinds(&repo), [("a.cs".into(), Kind::Conflict)]);
        repo.finish(Unfinished::Merge, true).unwrap();
        assert_eq!((repo.state().unwrap().unfinished, kinds(&repo).len()), (None, 0));

        repo.merge("other").unwrap_err();
        repo.resolve(&path, true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs\n");
        repo.commit(&repo.state().unwrap().changes, "Merged", false).unwrap();
        assert_eq!(repo.log(None, 1).unwrap()[0].parents.len(), 2);
        assert_eq!(repo.state().unwrap().unfinished, None);
    }

    #[test]
    fn blame_names_the_commit_of_each_line() {
        let folder = Folder::new();
        let path = folder.write("a.cs", "one\ntwo\n");
        let repo = start(&folder.work());
        folder.write("a.cs", "one\nTWO\n");
        repo.commit(&repo.state().unwrap().changes, "Louder", false).unwrap();
        let blame = repo.blame(&path, b"zero\none\nTWO\none more\n").unwrap();
        let said: Vec<_> = blame.iter().map(|line| (line.is_new(), &line.subject[..])).collect();
        assert_eq!([said[1], said[2]], [(false, "First"), (false, "Louder")]);
        assert!(said[0].0 && said[3].0 && said.len() == 4);
        assert_eq!((&blame[1].author[..], blame[1].time > 0), ("Test", true));
        assert!(repo.blame(&folder.work().join("none.cs"), b"").is_err());
    }

    #[test]
    fn changes_are_put_aside_and_brought_back() {
        let folder = Folder::new();
        folder.write("a.cs", "a\n");
        folder.write("b.cs", "b\n");
        let repo = start(&folder.work());
        assert_eq!(repo.stashes().unwrap(), []);
        folder.write("a.cs", "changed\n");
        folder.write("b.cs", "changed\n");
        folder.write("new[1].cs", "new\n");
        let added = folder.write("added.cs", "added\n");
        repo.add(&[added]).unwrap();
        let changes = repo.state().unwrap().changes;

        // Only one of them.
        repo.stash("Just b", Some(&changes[2..3])).unwrap();
        repo.stash("New", Some(&changes[3..4])).unwrap();
        assert_eq!(kinds(&repo).len(), 2);
        repo.unstash(&repo.stashes().unwrap()[0].id, true).unwrap();
        assert_eq!(kinds(&repo).len(), 3);
        repo.stash("", None).unwrap();
        assert_eq!(kinds(&repo), []);
        let stashes = repo.stashes().unwrap();
        assert_eq!(stashes[1].subject, "On main: Just b");
        let files = repo.stashed(&stashes[0]).unwrap();
        let names: Vec<_> = files.iter().map(|(_, change)| (repo.name(&change.path), change.kind)).collect();
        let all = [("a.cs", Kind::Modified), ("added.cs", Kind::Added), ("new[1].cs", Kind::Added)];
        assert_eq!(names, all.map(|(name, kind)| (name.to_string(), kind)));
        assert_eq!(repo.text(&files[2].0.id, &files[2].1.path).unwrap(), b"new\n");

        repo.unstash(&stashes[1].id, true).unwrap();
        assert_eq!(kinds(&repo), [("b.cs".into(), Kind::Modified)]);
        repo.unstash(&stashes[0].id, false).unwrap();
        assert_eq!((kinds(&repo).len(), repo.stashes().unwrap().len()), (4, 1));
        repo.drop_stash(&stashes[0].id).unwrap();
        assert!(repo.drop_stash(&stashes[0].id).is_err());
        assert_eq!(repo.stashes().unwrap(), []);
    }

    #[test]
    fn hunks_are_where_texts_differ() {
        let hunk = |old, new| Hunk { old, new };
        assert_eq!(hunks("a\nb\nc\n", "a\nB\nc\nd\n"), [hunk(1..2, 1..2), hunk(3..3, 3..4)]);
        assert_eq!(hunks("a\nb\nc\n", "a\nc\n"), [hunk(1..2, 1..1)]);
        assert_eq!(hunks("a\n", "a\n"), []);
        assert!(patch("a.cs", None, Some("x\n")).starts_with("--- /dev/null\n+++ b/a.cs\n"));
    }

    #[test]
    fn the_graph_leads_from_commits_to_their_parents() {
        let commit = |id: &str, parents: &[&str]| Commit {
            id: id.into(),
            parents: parents.iter().map(|id| id.to_string()).collect(),
            author: String::new(),
            email: String::new(),
            time: 0,
            subject: String::new(),
            refs: Vec::new(),
        };
        let link = |top: Option<usize>, bottom: Option<usize>| Link { top, bottom };
        // `m` merges `b` into `a`, which both come from `r`.
        let rows = lanes(&[commit("m", &["a", "b"]), commit("b", &["r"]), commit("a", &["r"]), commit("r", &[])]);
        assert_eq!(rows[0], Lanes { at: 0, links: vec![link(None, Some(0)), link(None, Some(1))] });
        assert_eq!(rows[1], Lanes { at: 1, links: vec![link(Some(1), None), link(Some(0), Some(0)), link(None, Some(1))] });
        assert_eq!(rows[2], Lanes { at: 0, links: vec![link(Some(0), None), link(Some(1), Some(1)), link(None, Some(1))] });
        assert_eq!(rows[3], Lanes { at: 1, links: vec![link(Some(1), None)] });
    }
}
