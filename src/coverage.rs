//! Which code runs: starts programs under Microsoft's `dotnet-coverage`, and
//! reads the report it writes.

use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    time::SystemTime,
};

use anyhow::{Context as _, Result, bail, ensure};

mod files;
mod filter;

pub use files::open;
pub use filter::{Filter, split};

use crate::tools::Tool;

pub const TOOL: Tool = Tool { package: "dotnet-coverage", version: "18.12.0", file: "dotnet-coverage.dll" };

/// Environment variables to turn on for it: it sends no usage data then.
pub const SWITCHES: [&str; 2] = ["DOTNET_COVERAGE_TELEMETRY_OPTOUT", "DOTNET_COVERAGE_NOLOGO"];

/// What of a line's code ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Covered,
    Partly,
    Uncovered,
}

/// How many statements ran, and how many there are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub covered: usize,
    pub total: usize,
}

impl Count {
    pub fn percent(self) -> usize {
        // Only what is covered to the last statement has 100.
        (self.covered * 100).checked_div(self.total).unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Solution,
    Module,
    Namespace,
    Type,
    Method,
}

/// A row of the tree. What is in it follows, one deeper.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub kind: Kind,
    pub name: String,
    /// What it is called with everything around it.
    pub key: String,
    pub count: Count,
    /// Where it starts, for methods and types. The row counts from 0.
    pub place: Option<(PathBuf, usize)>,
}

#[derive(Default)]
pub struct Report {
    pub nodes: Vec<Node>,
    /// The rows with code in each file, by `key` of its path.
    pub files: HashMap<PathBuf, Vec<(usize, State)>>,
}

/// Where the tool is, if it is installed.
pub fn installed() -> Option<PathBuf> {
    std::env::var_os("RIDERCRAFT_COVERAGE").map(PathBuf::from).or_else(|| TOOL.installed())
}

/// One spelling for each path.
pub fn key(path: &Path) -> PathBuf {
    if cfg!(windows) { path.to_string_lossy().to_lowercase().into() } else { path.to_path_buf() }
}

/// Where a run will leave its report.
pub fn place() -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("ridercraft-coverage-{}-{number}.xml", std::process::id()))
}

/// What to start `dotnet` with to run a command under `tool`. The command comes after it.
pub fn args(tool: &Path, report: &Path) -> Vec<String> {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let fixed = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    // What stands after `--` is not for the tool.
    [vec![text(tool)], fixed(&["collect", "-dco", "-f", "xml", "-o"]), vec![text(report)], fixed(&["--"])].concat()
}

/// Reads a report and removes it. Only code in one of the `roots` counts.
pub fn collect(file: &Path, roots: &[PathBuf]) -> Result<Measured> {
    let text = std::fs::read_to_string(file).context("no coverage was recorded")?;
    let _ = std::fs::remove_file(file);
    let measured = Measured::read(&text, roots, false)?;
    ensure!(!measured.is_empty(), "none of the solution's code ran");
    Ok(measured)
}

/// A statement: the file, and the lines and columns from its start to its
/// end. Columns count from 1; all of a line has 0.
type Statement = (PathBuf, (usize, usize), (usize, usize));

/// What ran of each method, by assembly, namespace, type and name.
#[derive(Clone, Default)]
pub struct Measured {
    found: BTreeMap<[String; 4], Method>,
}

#[derive(Clone, Default)]
struct Method {
    statements: BTreeMap<Statement, bool>,
}

impl Method {
    fn rows(&self) -> Option<Range<usize>> {
        let start = self.statements.keys().map(|(_, start, _)| start.0).min()?;
        Some(start..self.statements.keys().map(|(_, _, end)| end.0).max()? + 1)
    }

    /// Whether both stand in the same place.
    fn meets(&self, other: &Self) -> bool {
        let file = |method: &Self| method.statements.keys().next().map(|(path, ..)| key(path));
        let rows = self.rows().zip(other.rows());
        file(self) == file(other) && rows.is_some_and(|(a, b)| a.start < b.end && b.start < a.end)
    }

    /// Some files only know lines. Where the statements of a line are known
    /// too, these count, and ran if the line did.
    fn settle(&mut self) {
        let whole = |at: &Statement| at.1.1 == 0;
        if !self.statements.keys().any(whole) || self.statements.keys().all(whole) {
            return;
        }
        let lines: Vec<(Statement, bool)> =
            self.statements.iter().filter(|(at, _)| whole(at)).map(|(at, ran)| (at.clone(), *ran)).collect();
        for (line, ran) in lines {
            let inside = |at: &Statement| !whole(at) && at.0 == line.0 && (at.1.0..=at.2.0).contains(&line.1.0);
            let mut known = self.statements.iter_mut().filter(|(at, _)| inside(at)).peekable();
            if known.peek().is_some() {
                known.for_each(|(_, state)| *state |= ran);
                self.statements.remove(&line);
            }
        }
    }
}

/// Puts results together, each with the time it is of. What an older one
/// says of files that changed since then does not count any more.
pub fn join(mut parts: Vec<(Measured, SystemTime)>) -> (Measured, SystemTime) {
    parts.sort_by_key(|(_, since)| *since);
    let Some((last, since)) = parts.pop() else { return (Measured::default(), SystemTime::now()) };
    let mut all = Measured::default();
    for (mut part, since) in parts {
        part.forget(since);
        all.add(part);
    }
    all.add(last);
    (all, since)
}

/// The name of a method without its parameters.
fn head(name: &str) -> &str {
    name.split(['(', '<']).next().unwrap_or(name)
}

impl Measured {
    /// Reads XML of `dotnet-coverage`, or Cobertura. Only code in one of
    /// the `roots` counts; that of another machine is looked for there.
    fn read(text: &str, roots: &[PathBuf], elsewhere: bool) -> Result<Self> {
        let document = files::parsed(text)?;
        let keys: Vec<_> = roots.iter().map(|root| key(root)).collect();
        let source = |path: &Path| {
            let inside = |path: &Path| {
                let path = key(path);
                keys.iter().any(|root| path.starts_with(root))
            };
            let path = match inside(path) {
                true => path.to_path_buf(),
                false if elsewhere => files::found(path, roots)?,
                false => return None,
            };
            // What the build writes itself is nobody's code.
            let made = |root: &PathBuf| key(&path).strip_prefix(root).is_ok_and(|path| path.components().any(|part| part.as_os_str() == "obj"));
            (!keys.iter().any(made)).then_some(path)
        };
        let mut functions: Vec<([String; 4], Method)> = Vec::new();
        let mut add = |key: [&str; 4], method| functions.push((key.map(String::from), method));
        match document.root_element().tag_name().name() {
            "results" => statements(document.root_element(), source, &mut add),
            "coverage" => files::cobertura(document.root_element(), source, &mut add),
            other => bail!("`{other}` is not coverage that can be read; Cobertura and dotnet-coverage can"),
        }
        Ok(Self { found: owned(functions) })
    }

    pub fn is_empty(&self) -> bool {
        self.found.is_empty()
    }

    /// Leaves out what a filter does not keep.
    pub fn sifted(&self, filter: &Filter) -> Self {
        let mut found = BTreeMap::new();
        for (parts, method) in &self.found {
            // Nearly always one file.
            let mut last: Option<(&Path, bool)> = None;
            let mut kept = Method::default();
            for (at, ran) in &method.statements {
                let keep = match last {
                    Some((known, keep)) if known == at.0 => keep,
                    _ => filter.keeps([&parts[0], &parts[1], &parts[2]], &at.0),
                };
                last = Some((&at.0, keep));
                if keep {
                    kept.statements.insert(at.clone(), *ran);
                }
            }
            if !kept.statements.is_empty() {
                found.insert(parts.clone(), kept);
            }
        }
        Self { found }
    }

    pub fn report(&self) -> Report {
        arrange(&self.found)
    }

    /// Forgets the files that changed after a time, or are gone.
    fn forget(&mut self, since: SystemTime) {
        let mut known: HashMap<PathBuf, bool> = HashMap::new();
        for method in self.found.values_mut() {
            method.statements.retain(|(path, ..), _| {
                *known.entry(path.clone()).or_insert_with(|| {
                    std::fs::metadata(path).and_then(|data| data.modified()).is_ok_and(|changed| changed <= since)
                })
            });
        }
        self.found.retain(|_, method| !method.statements.is_empty());
    }

    /// Adds another result. Tools write the names of types and parameters
    /// in different ways, so a method is also known by its place.
    fn add(&mut self, other: Self) {
        let about = |[assembly, space, class, name]: &[String; 4]| {
            (assembly.clone(), format!("{space}.{class}"), head(name).to_string())
        };
        let mut known: HashMap<_, Vec<[String; 4]>> = HashMap::new();
        for parts in self.found.keys() {
            known.entry(about(parts)).or_default().push(parts.clone());
        }
        for (parts, method) in other.found {
            let same = match self.found.contains_key(&parts) {
                true => None,
                false => known.get(&about(&parts)).into_iter().flatten().find(|parts| self.found[*parts].meets(&method)),
            };
            merge(&mut self.found, same.cloned().unwrap_or(parts), method);
        }
        self.found.values_mut().for_each(Method::settle);
    }

    /// Of statements: the file, the method with everything around it, the
    /// row, and whether it ran.
    #[cfg(test)]
    pub fn of(statements: &[(&Path, [&str; 4], usize, bool)]) -> Self {
        let mut found = BTreeMap::new();
        for (path, parts, row, ran) in statements {
            let at = (path.to_path_buf(), (*row, 1), (*row, 2));
            merge(&mut found, parts.map(String::from), Method { statements: [(at, *ran)].into() });
        }
        Self { found }
    }
}

/// The method that the compiler made one for, as in `<Total>b__0`.
fn origin(name: &str) -> Option<&str> {
    name.strip_prefix('<')?.split_once('>').map(|(name, _)| name).filter(|name| !name.is_empty())
}

/// Reads the XML of `dotnet-coverage`.
fn statements(root: roxmltree::Node, own: impl Fn(&Path) -> Option<PathBuf>, add: &mut dyn FnMut([&str; 4], Method)) {
    for module in root.descendants().filter(|node| node.has_tag_name("module")) {
        let named = |name: &'static str| module.descendants().filter(move |node| node.has_tag_name(name));
        let sources: HashMap<&str, PathBuf> = named("source_file")
            .filter_map(|file| Some((file.attribute("id")?, own(Path::new(file.attribute("path")?))?)))
            .collect();
        let file = module.attribute("name").unwrap_or_default();
        let assembly = file.strip_suffix(".dll").or(file.strip_suffix(".exe")).unwrap_or(file);
        for function in named("function") {
            let mut method = Method::default();
            for range in function.descendants().filter(|node| node.has_tag_name("range")) {
                let number = |name| range.attribute(name).and_then(|text| text.parse::<usize>().ok());
                let at = |line, column| Some((number(line)?.checked_sub(1)?, number(column)?.max(1)));
                let place = at("start_line", "start_column").zip(at("end_line", "end_column"));
                let source = range.attribute("source_id").and_then(|id| sources.get(id));
                let (Some(source), Some((start, end))) = (source, place) else { continue };
                let ran = range.attribute("covered") != Some("no");
                *method.statements.entry((source.clone(), start, end)).or_default() |= ran;
            }
            let get = |name| function.attribute(name).unwrap_or_default();
            add([assembly, get("namespace"), get("type_name"), get("name")], method);
        }
    }
}

/// Gives what the compiler made to the methods it was made for.
fn owned(functions: Vec<([String; 4], Method)>) -> BTreeMap<[String; 4], Method> {
    let mut found: BTreeMap<[String; 4], Method> = BTreeMap::new();
    let mut made: Vec<([String; 4], Method)> = Vec::new();
    for ([assembly, space, class, name], method) in functions {
        if method.statements.is_empty() {
            continue;
        }
        // Lambdas and what awaits have types of their own in the one they stand in.
        let (outer, inner) = class.split_once(".<").map_or((&*class, ""), |(outer, _)| (outer, &class[outer.len() + 1..]));
        let key = |name: &str| [&assembly, &space, outer, name].map(String::from);
        match origin(&name).or(origin(inner)) {
            Some(of) => made.push((key(of), method)),
            None => merge(&mut found, key(&name), method),
        }
    }
    for (key, method) in made {
        // Of overloads it belongs to the one it stands in.
        let owner = found.range([key[0].clone(), key[1].clone(), key[2].clone(), String::new()]..);
        let owner = owner
            .take_while(|(other, _)| other[..3] == key[..3])
            .filter(|(other, _)| head(&other[3]) == key[3])
            .filter_map(|(other, body)| Some((body.rows()?.start, other)))
            .filter(|(start, _)| method.rows().is_some_and(|rows| *start <= rows.start))
            .max()
            .map(|(_, owner)| owner.clone());
        merge(&mut found, owner.unwrap_or(key), method);
    }
    found
}

fn merge(found: &mut BTreeMap<[String; 4], Method>, key: [String; 4], method: Method) {
    let into = &mut found.entry(key).or_default().statements;
    for (at, ran) in method.statements {
        *into.entry(at).or_default() |= ran;
    }
}

/// `get_Total()` as it is written: `Total.get`.
fn shown(name: &str) -> String {
    for (prefix, end) in [("get_", "get"), ("set_", "set"), ("add_", "add"), ("remove_", "remove")] {
        if let Some(rest) = name.strip_prefix(prefix) {
            return format!("{}.{end}", rest.split('(').next().unwrap_or(rest));
        }
    }
    name.to_string()
}

fn arrange(found: &BTreeMap<[String; 4], Method>) -> Report {
    let mut statements: BTreeMap<&Statement, bool> = BTreeMap::new();
    for (at, ran) in found.values().flat_map(|method| &method.statements) {
        *statements.entry(at).or_default() |= ran;
    }
    let mut rows: BTreeMap<(PathBuf, usize), State> = BTreeMap::new();
    for ((path, start, end), ran) in statements {
        let new = if ran { State::Covered } else { State::Uncovered };
        for row in start.0..=end.0 {
            let state = rows.entry((key(path), row)).or_insert(new);
            if *state != new {
                *state = State::Partly;
            }
        }
    }
    let mut files: HashMap<PathBuf, Vec<(usize, State)>> = HashMap::new();
    for ((path, row), state) in rows {
        files.entry(path).or_default().push((row, state));
    }

    let mut nodes: Vec<Node> = Vec::new();
    // What the next method is in: the kind, the key and where the node is.
    let mut around: Vec<(String, usize)> = Vec::new();
    for (parts, method) in found {
        let mut path = String::new();
        let kinds = [Kind::Solution, Kind::Module, Kind::Namespace, Kind::Type, Kind::Method];
        let names = std::iter::once("Total").chain(parts.iter().map(|part| &**part));
        let ran = method.statements.values().filter(|ran| **ran).count();
        let place = method.statements.keys().next().map(|(path, start, _)| (path.clone(), start.0));
        for (depth, (kind, name)) in kinds.into_iter().zip(names).enumerate() {
            path = format!("{path}/{name}");
            if around.get(depth).is_none_or(|(key, _)| *key != path) {
                around.truncate(depth);
                around.push((path.clone(), nodes.len()));
                let name = match kind {
                    Kind::Namespace if name.is_empty() => "<global namespace>".into(),
                    Kind::Method => shown(name),
                    _ => name.to_string(),
                };
                nodes.push(Node { kind, name, key: path.clone(), count: Count::default(), place: None });
            }
            let node = &mut nodes[around[depth].1];
            node.count.covered += ran;
            node.count.total += method.statements.len();
            if matches!(kind, Kind::Type | Kind::Method) && node.place.as_ref().is_none_or(|old| place.as_ref() < Some(old)) {
                node.place = place.clone();
            }
        }
    }
    Report { nodes, files }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn function(name: &str, class: &str, ranges: &[(usize, usize, usize, &str)]) -> String {
        let ranges = ranges.iter().map(|(source, line, column, covered)| {
            format!(
                r#"<range source_id="{source}" start_line="{line}" end_line="{line}" start_column="{column}" end_column="{}" covered="{covered}" />"#,
                column + 1
            )
        });
        let name = name.replace('<', "&lt;").replace('>', "&gt;");
        let class = class.replace('<', "&lt;").replace('>', "&gt;");
        let ranges: String = ranges.collect();
        format!(r#"<function name="{name}" namespace="Shop" type_name="{class}"><ranges>{ranges}</ranges></function>"#)
    }

    #[test]
    fn a_report_is_read() {
        let functions = [
            function("Add(int)", "Cart", &[(0, 3, 9, "yes"), (0, 3, 20, "no"), (0, 4, 9, "no")]),
            function("Add(string)", "Cart", &[(0, 8, 9, "yes")]),
            // A lambda in the second one.
            function("<Add>b__2_0(int)", "Cart.<>c", &[(0, 9, 9, "no")]),
            function("get_Total()", "Cart", &[(0, 12, 9, "yes")]),
            function("MoveNext()", "Cart.<Pay>d__3", &[(0, 20, 9, "yes")]),
            function("Made()", "Cart", &[(1, 1, 1, "no")]),
            function("Theirs()", "Other", &[(2, 1, 1, "no")]),
        ]
        .concat();
        let root = std::env::temp_dir().join("Shop");
        let path = |name: &str| root.join(name).display().to_string();
        let sources = [path("Cart.cs"), path("obj/Made.cs"), std::env::temp_dir().join("Other.cs").display().to_string()];
        let sources = sources.iter().enumerate();
        let sources: String = sources.map(|(id, path)| format!(r#"<source_file id="{id}" path="{path}" />"#)).collect();
        let module = |functions: &str| {
            format!(
                r#"<module name="Shop.dll"><functions>{functions}</functions><source_files>{sources}</source_files></module>"#
            )
        };
        // Another process ran the same code.
        let again = function("Add(int)", "Cart", &[(0, 3, 9, "no"), (0, 3, 20, "no"), (0, 4, 9, "yes")]);
        let text = format!("\u{feff}<results><modules>{}{}</modules></results>", module(&functions), module(&again));
        let report = Measured::read(&text, &[root.clone()], false).unwrap().report();
        let rows: Vec<_> =
            report.nodes.iter().map(|node| (&*node.name, node.count.covered, node.count.total)).collect();
        assert_eq!(
            rows,
            [
                ("Total", 5, 7),
                ("Shop", 5, 7),
                ("Shop", 5, 7),
                ("Cart", 5, 7),
                ("Add(int)", 2, 3),
                ("Add(string)", 1, 2),
                ("Pay", 1, 1),
                ("Total.get", 1, 1),
            ]
        );
        assert_eq!(report.nodes[3].place, Some((root.join("Cart.cs"), 2)));
        assert_eq!(report.nodes[3].count.percent(), 71);
        use State::*;
        let lines = [(2, Partly), (3, Covered), (7, Covered), (8, Uncovered), (11, Covered), (19, Covered)];
        assert_eq!(report.files, HashMap::from([(key(&root.join("Cart.cs")), lines.to_vec())]));
    }

    #[test]
    fn results_are_put_together_and_filtered() {
        let dir = std::env::temp_dir().join(format!("ridercraft-join-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (cart, later) = (dir.join("Cart.cs"), dir.join("Later.cs"));
        std::fs::write(&cart, "").unwrap();
        std::fs::write(&later, "").unwrap();
        let hour = std::time::Duration::from_secs(3600);
        let now = SystemTime::now() + hour;
        let add = ["Shop", "Shop", "Cart", "Add(int)"];
        let old = Measured::of(&[
            (&cart, add, 1, true),
            (&cart, add, 2, false),
            (&later, ["Shop", "Shop", "Later", "Go()"], 1, true),
        ]);
        let new = Measured::of(&[(&cart, add, 1, false), (&cart, add, 2, true), (&cart, add, 3, false)]);
        let total = |measured: &Measured| measured.report().nodes.first().map(|node| (node.count.covered, node.count.total));
        // The order they come in does not matter.
        let (both, since) = join(vec![(new.clone(), now + hour), (old.clone(), now)]);
        assert_eq!((total(&both), since), (Some((3, 4)), now + hour));
        // The files are newer than the old one.
        let (both, _) = join(vec![(old, now - hour * 3), (new.clone(), now)]);
        assert_eq!(total(&both), Some((1, 3)));

        // Another tool only knows the lines, and writes the name its own way.
        let line = |row: usize, ran| ((cart.clone(), (row, 0), (row, 0)), ran);
        let lines = Method { statements: [line(1, true), line(2, true), line(9, false)].into() };
        let parts = ["Shop", "Shop", "Cart", "Add(System.Int32)"].map(String::from);
        let lines = Measured { found: [(parts, lines)].into() };
        let (both, _) = join(vec![(new, now), (lines, now + hour)]);
        assert_eq!(total(&both), Some((2, 4)));
        assert_eq!(both.report().nodes.last().unwrap().name, "Add(int)");

        assert_eq!(total(&both.sifted(&Filter::new("Other", ""))), None);
        assert_eq!(total(&both.sifted(&Filter::new("Shop", "file:Later.cs"))), Some((2, 4)));
        assert_eq!(total(&both.sifted(&Filter::new("", "type:Shop.Cart"))), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Runs a program that asks for a name and a key, and types that.
    #[test]
    #[ignore = "needs the .NET SDK and dotnet-coverage"]
    fn a_program_that_reads_and_one_that_is_stopped_leave_a_report() {
        use std::{io::Read as _, sync::mpsc, time::Duration};

        use debugger::pty::{Pty, Size, Start};

        let dir = std::env::temp_dir().join(format!("ridercraft-coverage-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let framework = "<PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net11.0</TargetFramework></PropertyGroup>";
        std::fs::write(dir.join("Talk.csproj"), format!(r#"<Project Sdk="Microsoft.NET.Sdk">{framework}</Project>"#)).unwrap();
        let code = "System.Console.Write(\"name?\");\nvar name = System.Console.ReadLine();\nSystem.Console.Write(name + \" key?\");\nSystem.Console.WriteLine(System.Console.ReadKey(true).Key);\nreturn 3;\n";
        std::fs::write(dir.join("Program.cs"), code).unwrap();
        let built = std::process::Command::new("dotnet").arg("build").current_dir(&dir).output().unwrap();
        assert!(built.status.success());
        let program = dir.join(format!("bin/Debug/net11.0/Talk{}", std::env::consts::EXE_SUFFIX));
        let env: Vec<_> = SWITCHES.iter().map(|name| (name.to_string(), Some("1".to_string()))).collect();
        for stops in [false, true] {
            let file = place();
            let args = [args(&installed().unwrap(), &file), vec![program.display().to_string()]].concat();
            let start =
                Start { program: "dotnet".as_ref(), args: &args, dir: Some(&dir), env: &env, size: Size::default(), held: false };
            let (pty, mut output) = Pty::start(&start).unwrap();
            let (sender, texts) = mpsc::channel();
            std::thread::spawn(move || {
                let mut buffer = [0; 4096];
                while let Ok(count @ 1..) = output.read(&mut buffer) {
                    let _ = sender.send(buffer[..count].to_vec());
                }
            });
            let waiter = pty.clone();
            let waiting = std::thread::spawn(move || waiter.wait());
            let (mut all, mut typed) = (Vec::new(), 0);
            while let Ok(bytes) = texts.recv_timeout(Duration::from_secs(20)) {
                if bytes.windows(4).any(|part| part == b"\x1b[6n") {
                    pty.write(b"\x1b[1;1R");
                }
                all.extend(bytes);
                let text = String::from_utf8_lossy(&all);
                if typed == 0 && text.contains("name?") {
                    typed = 1;
                    if stops { pty.end_inner() } else { pty.write(b"Ada\r") }
                } else if typed == 1 && text.contains("Ada key?") {
                    typed = 2;
                    pty.write(b"x");
                }
            }
            let code = waiting.join().unwrap();
            println!("{code} {}", String::from_utf8_lossy(&all));
            let report = collect(&file, &[dir.clone()]).unwrap().report();
            let count = report.nodes[0].count;
            println!("{count:?}");
            assert_eq!(count.covered == count.total, !stops);
            assert!(stops || code == 3);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
