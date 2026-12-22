//! Runs tests with `dotnet test` and reads the result files it leaves.

use std::{
    path::{Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicU32, Ordering},
    },
};

use anyhow::{Context as _, Result};
use regex::Regex;

/// Windows takes command lines of up to 32,767 characters.
const MAX_FILTER: usize = 24_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed,
    Skipped,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TestResult {
    /// The path of the assembly, which differs between target frameworks.
    pub assembly: String,
    pub class: String,
    pub method: String,
    /// With the arguments, without the class.
    pub name: String,
    pub outcome: Outcome,
    pub seconds: f64,
    pub message: String,
    pub trace: String,
    pub output: String,
}

/// What `dotnet` is started with. The solution or project comes last.
pub struct TestCommand {
    pub args: Vec<String>,
    /// Where the results will be, if this way of running tests leaves any.
    pub results: Option<PathBuf>,
    /// The variable that makes test hosts wait for a debugger. Those of a run
    /// that leaves results say so in the output.
    pub wait: &'static str,
}

/// `filter` limits the run to some tests, where that is possible.
pub fn command(target: &Path, filter: Option<String>) -> TestCommand {
    if uses_testing_platform(target) {
        let kind = if crate::solution::is_project(target) { "--project" } else { "--solution" };
        return TestCommand { args: vec!["test".into(), kind.into()], results: None, wait: "TESTINGPLATFORM_WAIT_ATTACH_DEBUGGER" };
    }
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let folder = std::env::temp_dir().join(format!("ridercraft-tests-{}-{number}", std::process::id()));
    let mut args: Vec<String> = ["test", "--logger", "trx", "--results-directory"].map(String::from).into();
    args.push(folder.to_string_lossy().into_owned());
    if let Some(filter) = filter {
        args.extend(["--filter".into(), filter]);
    }
    TestCommand { args, results: Some(folder), wait: "VSTEST_HOST_DEBUG" }
}

/// Reads the line with which a test host waits for a debugger.
pub fn host(line: &str) -> Option<(u32, String)> {
    let (id, name) = line.trim().strip_prefix("Process Id: ")?.split_once(", Name: ")?;
    Some((id.parse().ok()?, name.to_string()))
}

/// Whether the nearest `global.json` picks Microsoft.Testing.Platform. That
/// runner takes other options and has no result files unless a project adds them.
fn uses_testing_platform(target: &Path) -> bool {
    let nearest = target.ancestors().skip(1).find_map(|dir| std::fs::read_to_string(dir.join("global.json")).ok());
    nearest.is_some_and(|text| text.contains("\"Microsoft.Testing.Platform\""))
}

/// The filter for these tests, or `None` if it is too long for a command line.
///
/// It has no groups: the parser refuses `()` wherever it stands, even escaped.
pub fn filter<'a>(tests: impl IntoIterator<Item = &'a TestResult>) -> Option<String> {
    let mut names: Vec<String> =
        tests.into_iter().map(|test| escape(&format!("{}.{}", test.class, test.method))).collect();
    names.sort();
    names.dedup();
    // Some frameworks have the arguments in the full name, others do not.
    let terms: Vec<String> = names
        .iter()
        .map(|name| format!("FullyQualifiedName={name}|FullyQualifiedName~{name}\\("))
        .collect();
    Some(terms.join("|")).filter(|filter| filter.len() <= MAX_FILTER)
}

fn escape(name: &str) -> String {
    let mut escaped = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '\\' | '(' | ')' | '&' | '|' | '=' | '!' | '~') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// Reads all result files in `folder` and removes it.
pub fn collect(folder: &Path) -> Result<Vec<TestResult>> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Ok(found); // Nothing ran, such as after a failed build.
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "trx") {
            let text = std::fs::read_to_string(&path)?;
            found.extend(parse(&text).with_context(|| format!("reading {}", path.display()))?);
        }
    }
    let _ = std::fs::remove_dir_all(folder);
    Ok(found)
}

fn parse(text: &str) -> Result<Vec<TestResult>> {
    let document = roxmltree::Document::parse(text.trim_start_matches('\u{feff}'))?;
    let named = |name: &'static str| document.descendants().filter(move |n| n.tag_name().name() == name);
    let methods: std::collections::HashMap<&str, _> = named("UnitTest")
        .filter_map(|test| {
            let method = test.children().find(|n| n.tag_name().name() == "TestMethod")?;
            Some((test.attribute("id")?, (test.attribute("storage").unwrap_or_default(), method)))
        })
        .collect();
    let mut results = Vec::new();
    for result in named("UnitTestResult") {
        let get = |name| result.attribute(name).unwrap_or_default();
        let Some((assembly, method)) = methods.get(get("testId")) else { continue };
        // Older adapters write `Class, Assembly`.
        let class = method.attribute("className").unwrap_or_default();
        let class = class.split(", ").next().unwrap_or_default().to_string();
        let name = get("testName");
        let name = name.strip_prefix(&class).and_then(|rest| rest.strip_prefix('.')).unwrap_or(name);
        let method = method.attribute("name").unwrap_or(name);
        let part = |name: &str| {
            let found = result.descendants().find(|n| n.tag_name().name() == name);
            found.and_then(|n| n.text()).unwrap_or_default().replace("\r\n", "\n").trim_end().to_string()
        };
        results.push(TestResult {
            assembly: assembly.to_string(),
            method: method.split('(').next().unwrap_or_default().to_string(),
            name: name.to_string(),
            outcome: match get("outcome") {
                "Passed" | "PassedButRunAborted" | "Warning" => Outcome::Passed,
                "NotExecuted" | "NotRunnable" | "Inconclusive" | "Pending" => Outcome::Skipped,
                _ => Outcome::Failed,
            },
            seconds: seconds(get("duration")),
            message: part("Message"),
            trace: part("StackTrace"),
            output: part("StdOut"),
            class,
        });
    }
    Ok(results)
}

/// Reads `hh:mm:ss.fffffff`.
fn seconds(duration: &str) -> f64 {
    duration.split(':').fold(0., |sum, part| sum * 60. + part.parse::<f64>().unwrap_or(0.))
}

/// The file and 1-based line at the end of a line of a stack trace.
pub fn place(frame: &str) -> Option<(PathBuf, u32)> {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r" in (.+):line (\d+)$").unwrap());
    let found = PLACE.captures(frame.trim_end())?;
    Some((found[1].into(), found[2].parse().ok()?))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn result(class: &str, name: &str, outcome: Outcome) -> TestResult {
        TestResult {
            assembly: "a.dll".into(),
            class: class.into(),
            method: name.split('(').next().unwrap().into(),
            name: name.into(),
            outcome,
            seconds: 0.,
            message: String::new(),
            trace: String::new(),
            output: String::new(),
        }
    }

    #[test]
    fn waiting_hosts_are_recognized() {
        assert_eq!(host("Process Id: 495648, Name: testhost"), Some((495648, "testhost".into())));
        assert_eq!(host("Process Id: x, Name: testhost"), None);
    }

    #[test]
    fn reads_a_result_file() {
        let text = "\u{feff}<?xml version=\"1.0\"?>
<TestRun xmlns=\"http://microsoft.com/schemas/VisualStudio/TeamTest/2010\"><Results>
<UnitTestResult testId=\"1\" testName=\"N.C+I.Many(a: &quot;x.y(&quot;)\" duration=\"00:01:02.5000000\" outcome=\"Failed\">
<Output><StdOut>a &lt; b</StdOut><ErrorInfo><Message>one&#xD;
two</Message><StackTrace>   at N.C.Many() in C:\\a b\\C.cs:line 4&#xD;
   at System.X()</StackTrace></ErrorInfo></Output></UnitTestResult>
<UnitTestResult testId=\"2\" testName=\"Two(1)\" duration=\"\" outcome=\"NotExecuted\" />
</Results><TestDefinitions>
<UnitTest id=\"1\" storage=\"a.dll\"><TestMethod className=\"N.C+I\" name=\"Many\" /></UnitTest>
<UnitTest id=\"2\" storage=\"a.dll\"><TestMethod className=\"N.D, Assembly\" name=\"Two(1)\" /></UnitTest>
</TestDefinitions><ResultSummary><Output><StdOut>all</StdOut></Output></ResultSummary></TestRun>";
        let first = TestResult {
            seconds: 62.5,
            message: "one\ntwo".into(),
            trace: "   at N.C.Many() in C:\\a b\\C.cs:line 4\n   at System.X()".into(),
            output: "a < b".into(),
            ..result("N.C+I", "Many(a: \"x.y(\")", Outcome::Failed)
        };
        assert_eq!(parse(text).unwrap(), [first, result("N.D", "Two(1)", Outcome::Skipped)]);
        assert_eq!(place("   at N.C.Many() in C:\\a b\\C.cs:line 4"), Some(("C:\\a b\\C.cs".into(), 4)));
        assert_eq!(place("   at System.X()"), None);
    }

    #[test]
    fn a_filter_names_each_method_once() {
        let tests = [result("N.C", "M(1)", Outcome::Failed), result("N.C", "M(2)", Outcome::Failed)];
        assert_eq!(filter(&tests).unwrap(), r"FullyQualifiedName=N.C.M|FullyQualifiedName~N.C.M\(");
        assert_eq!(escape("A(1).B"), r"A\(1\).B");
        let many: Vec<_> = (0..1000).map(|i| result("Name.Class", &format!("M{i}"), Outcome::Failed)).collect();
        assert_eq!(filter(&many), None);
    }

    /// Runs `dotnet test` on a real project; the first time it needs the network.
    #[test]
    #[ignore]
    fn runs_real_tests_and_then_one_of_them() {
        use crate::dotnet::{Event, Job};
        let dir = std::env::temp_dir().join(format!("ridercraft-dotnet-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let project = dir.join("T.csproj");
        let text = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup>
            <TargetFramework>net11.0</TargetFramework></PropertyGroup><ItemGroup>
            <PackageReference Include="Microsoft.NET.Test.Sdk" Version="17.14.1" />
            <PackageReference Include="xunit" Version="2.9.3" />
            <PackageReference Include="xunit.runner.visualstudio" Version="3.1.5" />
            </ItemGroup></Project>"#;
        std::fs::write(&project, text).unwrap();
        let code = "using Xunit;\nnamespace N;\npublic class C {\n  [Fact] public void Bad() => Assert.Equal(1, 2);\n  [Fact] public void Badly() { }\n  public class I { [Theory, InlineData(1), InlineData(2)] public void Many(int a) => Assert.True(a > 0); }\n}\n";
        std::fs::write(dir.join("C.cs"), code).unwrap();
        let run = |filter| {
            let command = command(&project, filter);
            let (_job, events) = Job::start(&command.args, &project, &dir, None).unwrap();
            let lines: Vec<Event> = futures::executor::block_on_stream(events).collect();
            let folder = command.results.unwrap();
            let mut found = collect(&folder).unwrap();
            assert!(!folder.exists());
            assert!(!found.is_empty(), "{lines:?}");
            found.sort_by(|a, b| a.name.cmp(&b.name));
            found
        };
        let all = run(None);
        let one = run(filter([&all[0]]));
        let many = run(filter([&all[2]]));
        let _ = std::fs::remove_dir_all(&dir);
        let names = |list: &[TestResult]| list.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&all), ["Bad", "Badly", "Many(a: 1)", "Many(a: 2)"]);
        assert_eq!((all[0].outcome, all[1].outcome), (Outcome::Failed, Outcome::Passed));
        let (path, line) = all[0].trace.lines().find_map(place).unwrap();
        assert_eq!((path.file_name().unwrap().to_str().unwrap(), line), ("C.cs", 4));
        assert_eq!(names(&one), ["Bad"]);
        assert_eq!(names(&many), ["Many(a: 1)", "Many(a: 2)"]);
    }
}
