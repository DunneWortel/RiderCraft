//! What a build says about each project: from what MSBuild prints while it
//! runs, and from its binary log for the times and the results.

use std::{
    collections::HashMap,
    io::{BufReader, Read},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use regex::Regex;

use crate::dotnet::{self, Problem, Severity};

/// One project, for one of its target frameworks if it has several.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Part {
    pub project: PathBuf,
    pub framework: Option<String>,
    pub problems: Vec<Problem>,
    /// Whether it succeeded, once that is known.
    pub done: Option<bool>,
    pub took: Option<Duration>,
}

impl Part {
    pub fn count(&self, severity: Severity) -> usize {
        self.problems.iter().filter(|problem| problem.severity == severity).count()
    }
}

/// A build as far as it came.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// What it was: "Build Shop.slnx".
    pub title: String,
    pub parts: Vec<Part>,
    /// Those that belong to no project.
    pub loose: Vec<Problem>,
    /// Whether it succeeded, once it is over.
    pub done: Option<bool>,
    pub stopped: bool,
    pub took: Option<Duration>,
    /// What the solution has.
    projects: Vec<PathBuf>,
}

impl Report {
    pub fn new(title: String, projects: Vec<PathBuf>) -> Self {
        Self { title, projects, ..Self::default() }
    }

    /// Goes on with another build, as a step of the same start.
    pub fn go_on(&mut self, title: String) {
        (self.title, self.done, self.took) = (title, None, None);
    }

    fn part(&mut self, project: &Path, framework: Option<&str>) -> &mut Part {
        let same = |part: &Part| part.project == project && part.framework.as_deref() == framework;
        let at = self.parts.iter().position(same).unwrap_or_else(|| {
            let framework = framework.map(str::to_string);
            self.parts.push(Part { project: project.to_path_buf(), framework, ..Part::default() });
            self.parts.len() - 1
        });
        &mut self.parts[at]
    }

    /// Takes over a line that MSBuild printed.
    pub fn read(&mut self, line: &str) {
        // "  Lib -> /src/Lib/bin/Debug/net10.0/Lib.dll"
        if let Some((made, _)) = line.split_once(" -> ")
            && let Some(project) = self.projects.iter().find(|path| name(path) == made.trim()).cloned()
        {
            self.part(&project, None).done = Some(true);
            return;
        }
        let game = self.unreal();
        let problem = match &game {
            Some(project) => crate::unreal::problem(line, project),
            None => dotnet::parse_problem(line),
        };
        let Some(problem) = problem else { return };
        let list = match owner(line).or(game.map(|project| (project, None))) {
            Some((project, framework)) => &mut self.part(&project, framework.as_deref()).problems,
            None => &mut self.loose,
        };
        // MSBuild repeats all of them at the end.
        if !list.contains(&problem) {
            list.push(problem);
        }
    }

    /// The Unreal project, if that is what is built. There is no log of it.
    fn unreal(&self) -> Option<PathBuf> {
        self.projects.first().filter(|path| crate::unreal::is_project(path)).cloned()
    }

    pub fn finish(&mut self, succeeded: bool, stopped: bool, took: Duration) {
        (self.done, self.stopped, self.took) = (Some(succeeded), stopped, Some(took));
        if let Some(project) = self.unreal() {
            let part = self.part(&project, None);
            (part.done, part.took) = (Some(succeeded), Some(took));
        }
        for part in &mut self.parts {
            if part.count(Severity::Error) > 0 {
                part.done = Some(false);
            }
        }
        self.sort();
    }

    fn sort(&mut self) {
        self.parts.sort_by_cached_key(|part| (name(&part.project).to_lowercase(), part.framework.clone()));
    }

    /// Takes over what the log says about each project.
    pub fn know(&mut self, built: &[Built]) {
        // The log knows the frameworks of what was one so far.
        self.parts.retain(|part| {
            let split = built.iter().any(|one| one.project == part.project && one.framework != part.framework);
            !(split && part.framework.is_none() && part.problems.is_empty())
        });
        for one in built {
            // The project as a whole only stands for its frameworks.
            let whole = one.framework.is_none();
            if whole && built.iter().any(|other| other.project == one.project && other.framework.is_some()) {
                continue;
            }
            // Without a framework in the log, it has only one.
            let part = self.part(&one.project, one.framework.as_deref());
            (part.done, part.took) = (Some(one.succeeded), Some(one.took));
        }
        self.sort();
    }

    pub fn count(&self, severity: Severity) -> usize {
        let loose = self.loose.iter().filter(|problem| problem.severity == severity).count();
        loose + self.parts.iter().map(|part| part.count(severity)).sum::<usize>()
    }
}

/// A project's file without its extension.
pub fn name(project: &Path) -> String {
    project.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

/// "3 errors, 1 warning".
pub fn counts(errors: usize, warnings: usize) -> String {
    let count = |number: usize, what: &str| match number {
        0 => None,
        1 => Some(format!("1 {what}")),
        _ => Some(format!("{number} {what}s")),
    };
    [count(errors, "error"), count(warnings, "warning")].into_iter().flatten().collect::<Vec<_>>().join(", ")
}

/// "850 ms", "3.2 s", "2 min 5 s".
pub fn time(took: Duration) -> String {
    match took.as_millis() {
        ms @ 0..1_000 => format!("{ms} ms"),
        ms @ 1_000..60_000 => format!("{:.1} s", ms as f64 / 1000.),
        ms => format!("{} min {} s", ms / 60_000, ms % 60_000 / 1000),
    }
}

/// The project at the end of a diagnostic: `[path::TargetFramework=net10.0]`.
pub fn owner(line: &str) -> Option<(PathBuf, Option<String>)> {
    let inside = line.trim_end().strip_suffix(']')?;
    let inside = &inside[inside.rfind(" [")? + 2..];
    let (path, more) = inside.split_once("::").unwrap_or((inside, ""));
    let framework = more.split([',', ':']).find_map(|one| one.trim().strip_prefix("TargetFramework="));
    crate::solution::is_project(Path::new(path)).then(|| (path.into(), framework.map(str::to_string)))
}

/// A place in a file that a line of output names.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    /// The bytes of the line it covers.
    pub range: Range<usize>,
    pub path: PathBuf,
    /// 1-based, as they are printed.
    pub line: u32,
    pub column: u32,
}

/// The places a line names: `path(3,9)`, `path:line 3` and `[project]`.
pub fn links(line: &str) -> Vec<Link> {
    static PLACE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\((\d+)(?:,(\d+))?(?:[,-]\d+)*\)|:line (\d+)").expect("a pattern"));
    static ROOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?:^|[\s"'\[(])([A-Za-z]:[\\/]|/)"#).expect("a pattern"));
    let mut found: Vec<Link> = Vec::new();
    for place in PLACE.captures_iter(line) {
        let whole = place.get(0).expect("the match");
        let from = found.last().map_or(0, |last| last.range.end);
        let before = &line[from..whole.start()];
        // From the start of a full path, which may have spaces in it, or else
        // the last word.
        let start = match ROOT.captures_iter(before).last() {
            Some(root) => root.get(1).expect("a root").start(),
            None => before.rfind(|c: char| c.is_whitespace() || "\"'[".contains(c)).map_or(0, |at| at + 1),
        };
        let path = Path::new(&before[start..]);
        if path.extension().is_none_or(|kind| kind.is_empty() || kind.to_string_lossy().contains(' ')) {
            continue;
        }
        let number = |at: usize| place.get(at).and_then(|number| number.as_str().parse().ok());
        let line = number(1).or(number(3)).unwrap_or(1).max(1);
        let column = number(2).unwrap_or(1).max(1);
        found.push(Link { range: from + start..whole.end(), path: path.to_path_buf(), line, column });
    }
    if let Some((path, _)) = owner(line)
        && let Some(at) = line.rfind(" [")
    {
        let length = path.as_os_str().len();
        found.push(Link { range: at + 2..at + 2 + length, path, line: 1, column: 1 });
    }
    found
}

// The binary log

/// What the log knows about a project.
#[derive(Clone, Debug, PartialEq)]
pub struct Built {
    pub project: PathBuf,
    pub framework: Option<String>,
    pub succeeded: bool,
    /// From its start to its end, with what it waited for.
    pub took: Duration,
}

/// The first version that says how long each record is, so that unknown ones
/// can be left out. .NET 8's later SDKs write it.
const OLDEST: i32 = 18;

// The records that are read.
const PROJECT_STARTED: u32 = 3;
const PROJECT_FINISHED: u32 = 4;
const LIST: u32 = 23;
const TEXT: u32 = 24;

/// Texts and lists are named by their place, after these few numbers.
const FIRST: usize = 10;

/// No record that matters is longer than this.
const LONGEST: u32 = 64 << 20;

/// Where a build will leave its log. It may hold what the environment has, so
/// it is removed once it is read.
pub fn place() -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("ridercraft-build-{}-{number}.binlog", std::process::id()))
}

/// What has MSBuild write its log there, without the files it read.
pub fn switch(log: &Path) -> String {
    format!("-bl:LogFile={};ProjectImports=None", log.display())
}

/// Reads which projects were built from a file that `-bl` made.
pub fn read_log(file: &Path) -> Result<Vec<Built>> {
    let file = std::fs::File::open(file).context("opening the build's log")?;
    read_records(BufReader::new(flate2::read::GzDecoder::new(BufReader::new(file))))
}

struct Started {
    project: PathBuf,
    framework: Option<String>,
    at: i64,
}

fn read_records(mut from: impl Read) -> Result<Vec<Built>> {
    let mut version = [0; 8];
    from.read_exact(&mut version).context("the build's log is empty")?;
    let version = i32::from_le_bytes(version[..4].try_into().expect("four bytes"));
    ensure!(version >= OLDEST, "version {version} of the build's log is too old");
    let (mut texts, mut lists) = (Vec::<String>::new(), Vec::<Option<String>>::new());
    let mut started = HashMap::new();
    let mut found: Vec<Built> = Vec::new();
    loop {
        // A build that was stopped leaves a log without an end.
        let Ok(kind @ 1..) = stream_number(&mut from) else { break };
        let Ok(length) = stream_number(&mut from) else { break };
        if !matches!(kind, PROJECT_STARTED | PROJECT_FINISHED | LIST | TEXT) {
            if std::io::copy(&mut from.by_ref().take(length.into()), &mut std::io::sink())? < length.into() {
                break;
            }
            continue;
        }
        ensure!(length <= LONGEST, "the build's log is damaged");
        let mut record = vec![0; length as usize];
        if from.read_exact(&mut record).is_err() {
            break;
        }
        let mut record = Record(&record);
        match kind {
            TEXT => texts.push(String::from_utf8_lossy(record.0).into_owned()),
            LIST => lists.push(record.framework(&texts)?),
            PROJECT_STARTED => {
                let (id, at) = record.head()?;
                if record.bytes(1)? != [0] {
                    record.context()?;
                }
                let project = record.text(&texts)?.unwrap_or_default().into();
                record.number()?;
                (record.number()?, record.number()?); // The targets, and which tools.
                let list = record.number()? as usize;
                let framework = list.checked_sub(FIRST).and_then(|at| lists.get(at)?.clone());
                started.insert(id, Started { project, framework: framework.filter(|name| !name.is_empty()), at });
            }
            PROJECT_FINISHED => {
                let (id, at) = record.head()?;
                record.number()?;
                let succeeded = record.bytes(1)? != [0];
                if let Some(start) = started.remove(&id) {
                    add(&mut found, start, at, succeeded);
                }
            }
            _ => {}
        }
    }
    // The solution, and what MSBuild makes of it, is none.
    found.retain(|one| crate::solution::is_project(&one.project));
    Ok(found)
}

/// A project is asked for several things. The longest is the build itself.
fn add(found: &mut Vec<Built>, start: Started, end: i64, succeeded: bool) {
    // These are tenths of a microsecond.
    let took = Duration::from_micros((end - start.at).max(0) as u64 / 10);
    let Started { project, framework, .. } = start;
    match found.iter_mut().find(|one| one.project == project && one.framework == framework) {
        Some(one) => {
            one.succeeded &= succeeded;
            one.took = one.took.max(took);
        }
        None => found.push(Built { project, framework, succeeded, took }),
    }
}

/// Seven bits in each byte, the lowest first.
fn stream_number(from: &mut impl Read) -> Result<u32> {
    let mut value = 0u32;
    for shift in (0..35).step_by(7) {
        let mut byte = [0];
        from.read_exact(&mut byte)?;
        value |= u32::from(byte[0] & 0x7f).wrapping_shl(shift);
        if byte[0] & 0x80 == 0 {
            return Ok(value);
        }
    }
    bail!("a number is too long")
}

/// What is left of a record.
struct Record<'a>(&'a [u8]);

impl<'a> Record<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count).context("a record is too short")?;
        self.0 = rest;
        Ok(taken)
    }

    fn number(&mut self) -> Result<u32> {
        stream_number(&mut self.0)
    }

    fn text<'t>(&mut self, texts: &'t [String]) -> Result<Option<&'t str>> {
        let at = (self.number()? as usize).checked_sub(FIRST);
        Ok(at.and_then(|at| texts.get(at)).map(String::as_str))
    }

    /// The target framework in a list of names and values.
    fn framework(&mut self, texts: &[String]) -> Result<Option<String>> {
        let mut found = None;
        for _ in 0..self.number()? {
            let (name, value) = (self.text(texts)?, self.text(texts)?);
            if name.is_some_and(|name| name.eq_ignore_ascii_case("TargetFramework")) {
                found = value.map(str::to_string);
            }
        }
        Ok(found)
    }

    /// Where something happened; the second number names the project's run.
    fn context(&mut self) -> Result<u32> {
        let mut numbers = [0; 7];
        for number in &mut numbers {
            *number = self.number()?;
        }
        Ok(numbers[1])
    }

    /// What all records start with, as the first number says. Returns whose
    /// it is, and when it was.
    fn head(&mut self) -> Result<(u32, i64)> {
        const CONTEXT: u32 = 1 << 0;
        const HELP: u32 = 1 << 1;
        const MESSAGE: u32 = 1 << 2;
        const SENDER: u32 = 1 << 3;
        const THREAD: u32 = 1 << 4;
        const TIME: u32 = 1 << 5;
        let has = self.number()?;
        ensure!(has & !(CONTEXT | HELP | MESSAGE | SENDER | THREAD | TIME) == 0, "a record is not as expected");
        let (mut id, mut at) = (0, 0);
        if has & MESSAGE != 0 {
            self.number()?;
        }
        if has & CONTEXT != 0 {
            id = self.context()?;
        }
        for one in [THREAD, HELP, SENDER] {
            if has & one != 0 {
                self.number()?;
            }
        }
        if has & TIME != 0 {
            at = i64::from_le_bytes(self.bytes(8)?.try_into().expect("eight bytes"));
            self.number()?;
        }
        Ok((id, at))
    }
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Duration};

    use super::{Built, Link, Report, counts, links, owner, read_records, time};
    use crate::dotnet::Severity;

    /// A log with one project of two frameworks.
    fn log() -> Vec<u8> {
        fn number(mut value: u32, to: &mut Vec<u8>) {
            while value >= 0x80 {
                to.push(value as u8 | 0x80);
                value >>= 7;
            }
            to.push(value as u8);
        }
        fn record(kind: u32, body: &[u8], to: &mut Vec<u8>) {
            number(kind, to);
            number(body.len() as u32, to);
            to.extend(body);
        }
        let head = |id: u8, at: i64| {
            let mut body = vec![0b10_0101, 0, 1, id, 1, 1, 1, 1, 1];
            body.extend((at * 10_000).to_le_bytes());
            body.push(1);
            body
        };
        let mut log = [28i32.to_le_bytes(), 18i32.to_le_bytes()].concat();
        for text in ["src/Lib.csproj", "TargetFramework", "net11.0", "net10.0", "All.slnx"] {
            record(24, text.as_bytes(), &mut log);
        }
        record(23, &[1, 11, 12], &mut log);
        record(23, &[1, 11, 13], &mut log);
        record(9, b"an error that is left out", &mut log);
        let start = |id: u8, at: i64, file: u8, list: u8| [head(id, at), vec![0, file, 1, 0, 0, list]].concat();
        let end = |id: u8, at: i64, file: u8, good: u8| [head(id, at), vec![file, good]].concat();
        record(3, &start(1, 0, 14, 0), &mut log);
        record(3, &start(2, 100, 10, 0), &mut log);
        record(3, &start(3, 200, 10, 10), &mut log);
        record(3, &start(4, 300, 10, 11), &mut log);
        record(4, &end(3, 700, 10, 1), &mut log);
        record(4, &end(4, 1800, 10, 0), &mut log);
        record(4, &end(2, 1900, 10, 0), &mut log);
        record(4, &end(1, 2000, 14, 0), &mut log);
        log.push(0);
        log
    }

    fn built(framework: Option<&str>, succeeded: bool, took: u64) -> Built {
        let framework = framework.map(str::to_string);
        Built { project: "src/Lib.csproj".into(), framework, succeeded, took: Duration::from_millis(took) }
    }

    #[test]
    fn a_log_tells_how_long_each_project_took() {
        let all = [built(Some("net11.0"), true, 500), built(Some("net10.0"), false, 1500), built(None, false, 1800)];
        assert_eq!(read_records(&log()[..]).unwrap(), all);
        // What a stopped build leaves counts as far as it goes.
        let cut = log().len() - 60;
        assert_eq!(read_records(&log()[..cut]).unwrap(), all[..1]);
        assert!(read_records(&[17, 0, 0, 0, 17, 0, 0, 0][..]).unwrap_err().to_string().contains("too old"));
    }

    #[test]
    fn a_report_puts_problems_under_their_projects() {
        let mut report = Report::new("Build All.slnx".into(), vec!["src/Lib.csproj".into(), "src/Tool.csproj".into()]);
        let unused = "/src/L.cs(1,46): warning CS0168: Never used [src/Lib.csproj::TargetFramework=net10.0]";
        for line in [
            "  Determining projects to restore...",
            "  Lib -> /src/bin/Debug/net11.0/Lib.dll",
            "  Tool -> /src/bin/Debug/net11.0/Tool.dll",
            "  Other -> /src/bin/Debug/net11.0/Other.dll",
            unused,
            "/src/P.cs(1,34): error CS0103: No nope [src/App.csproj]",
            "CSC : error CS5001: No Main [src/App.csproj]",
            unused,
        ] {
            report.read(line);
        }
        report.finish(false, false, Duration::from_secs(3));
        report.know(&read_records(&log()[..]).unwrap());
        let told: Vec<_> = report.parts.iter().map(|part| {
            let framework = part.framework.as_deref().unwrap_or_default();
            (super::name(&part.project), framework, part.problems.len(), part.done, part.took.map(|took| took.as_millis()))
        }).collect();
        assert_eq!(told, [
            ("App".into(), "", 2, Some(false), None),
            ("Lib".into(), "net10.0", 1, Some(false), Some(1500)),
            ("Lib".into(), "net11.0", 0, Some(true), Some(500)),
            ("Tool".into(), "", 0, Some(true), None),
        ]);
        assert_eq!((report.count(Severity::Error), report.count(Severity::Warning)), (2, 1));
    }

    #[test]
    fn places_in_the_output_are_links() {
        let link = |range, path: &str, line, column| Link { range, path: path.into(), line, column };
        let text = r"C:\a b\P.cs(3,9): error CS1: x(1) [C:\a b\A.csproj::TargetFramework=net8.0]";
        assert_eq!(links(text), [link(0..16, r"C:\a b\P.cs", 3, 9), link(35..50, r"C:\a b\A.csproj", 1, 1)]);
        assert_eq!(links("   at A.B() in /src/P.cs:line 12"), [link(15..32, "/src/P.cs", 12, 1)]);
        assert_eq!(links("see src/P.cs(4) and Q.cs(5,1,5,9)"), [link(4..15, "src/P.cs", 4, 1), link(20..33, "Q.cs", 5, 1)]);
        assert_eq!(links("Restored App (in 69 ms). f(2) 1.5 (3)"), []);
    }

    #[test]
    fn small_things_read_well() {
        assert_eq!(counts(1, 2), "1 error, 2 warnings");
        assert_eq!(counts(0, 0), "");
        let times = [850, 3_249, 125_000].map(|ms| time(Duration::from_millis(ms)));
        assert_eq!(times, ["850 ms", "3.2 s", "2 min 5 s"]);
        assert_eq!(owner("x: error A1: y [a.csproj]"), Some((PathBuf::from("a.csproj"), None)));
        assert_eq!(owner("a list [of things]"), None);
    }
}
