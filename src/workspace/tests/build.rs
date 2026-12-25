//! The tree and the links of a build.

use super::*;
use super::terminal::until;
use crate::{
    dotnet::{Event, Severity},
    steps::Verb,
    workspace::{
        Doing, Panel, Position, Rc, Task,
        build::{BuildProject, CleanSolution, RebuildSolution, Row},
    },
};

fn click(name: &'static str, cx: &mut VisualTestContext) {
    let row = cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is not there"));
    let at = row.origin + gpui_kit::point(gpui_kit::px(30.), row.size.height / 2.);
    cx.simulate_click(at, Default::default());
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_build_shows_a_tree_beside_its_text(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let program = sample.path("App/Program.cs");
    let app = sample.path("App/App.csproj");
    let error = format!("{}(2,3): error CS0103: No such name [{}]", program.display(), app.display());
    this.update_in(cx, |this, window, cx| {
        this.panel = Some(Panel::Output);
        this.output = Rc::default();
        this.builds.start(Some("Build Sample.slnx".into()), false, this.scan.as_ref());
        let log = Some(sample.path("none.binlog"));
        let mut doing = Doing { task: Task::Build, label: "Build".into(), log, run: None, covers: None };
        // The summary says it again.
        let lines = [&error, "Build FAILED.", &error].map(|line| Event::Line(line.to_string()));
        this.receive(&mut doing, lines.into(), window, cx);
        assert_eq!(this.builds.rows(), [Row::Whole, Row::Part(0), Row::Problem(Some(0), 0)]);
        assert_eq!(this.builds.report.as_ref().unwrap().done, None);
        this.receive(&mut doing, vec![Event::Exited(Some(1))], window, cx);
        assert_eq!(this.builds.report.as_ref().unwrap().done, Some(false));
        // Errors bring up the problems; this looks at the output.
        this.panel = Some(Panel::Output);
    });
    cx.run_until_parked();

    let place = |cx: &mut VisualTestContext| {
        this.read_with(cx, |this, cx| {
            let document = &this.documents[this.active];
            (document.path.clone(), document.editor.read(cx).cursor_position())
        })
    };
    click("build-row-2", cx);
    assert_eq!(place(cx), (program.clone(), Position::new(1, 2)));
    this.update_in(cx, |this, window, cx| this.open_file(&app, None, window, cx));
    cx.run_until_parked();
    assert_eq!(place(cx).0, app);
    click("output-link-0", cx);
    assert_eq!(place(cx), (program, Position::new(1, 2)));
    // A click on the project hides what it has.
    click("build-row-1", cx);
    assert!(cx.debug_bounds("build-row-2").is_none());
}

#[gpui_kit::test]
#[ignore = "needs the .NET SDK"]
fn projects_are_built_rebuilt_and_cleaned(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let sample = Sample::new();
    let project = |sort: &str| format!("<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup>{sort}{TARGET}</PropertyGroup></Project>");
    sample.write("Sample.slnx", r#"<Solution><Project Path="App/App.csproj" /><Project Path="Lib/Lib.csproj" /></Solution>"#);
    sample.write("App/App.csproj", &project("<OutputType>Exe</OutputType>"));
    sample.write("App/Program.cs", "#warning Look\nmissing();\n");
    std::fs::create_dir_all(sample.path("Lib")).unwrap();
    sample.write("Lib/Lib.csproj", &project(""));
    sample.write("Lib/Good.cs", "public class Good;\n");
    let (this, cx) = sample.open(cx);

    // What the tree says: the project, whether it went well, errors, warnings, whether it has a time.
    let ended = |cx: &mut VisualTestContext| -> Vec<(String, Option<bool>, usize, usize, bool)> {
        until(cx, |cx| this.read_with(cx, |this, _| !this.busy()));
        // The log is read after the end.
        until(cx, |cx| {
            this.read_with(cx, |this, _| {
                let report = this.builds.report.as_ref().unwrap();
                !report.parts.is_empty() && report.parts.iter().all(|part| part.took.is_some())
            })
        });
        this.read_with(cx, |this, _| {
            let parts = &this.builds.report.as_ref().unwrap().parts;
            let row = |part: &crate::build::Part| {
                let count = |severity| part.count(severity);
                let name = crate::build::name(&part.project);
                (name, part.done, count(Severity::Error), count(Severity::Warning), part.took.is_some())
            };
            parts.iter().map(row).collect()
        })
    };
    let dll = sample.path("Lib/bin/Debug");
    let made = || std::fs::read_dir(&dll).into_iter().flatten().flatten().any(|dir| dir.path().join("Lib.dll").exists());

    open_file(&this, sample.path("Lib/Good.cs"), cx);
    cx.dispatch_action(BuildProject);
    assert_eq!(ended(cx), [("Lib".to_string(), Some(true), 0, 0, true)]);
    assert!(made());
    cx.dispatch_action(CleanSolution);
    ended(cx);
    assert!(!made());
    cx.dispatch_action(RebuildSolution);
    let all = [("App".to_string(), Some(false), 1, 1, true), ("Lib".to_string(), Some(true), 0, 0, true)];
    assert_eq!(ended(cx), all);
    let title = this.read_with(cx, |this, _| this.builds.report.as_ref().unwrap().title.clone());
    assert_eq!(title, format!("{} Sample.slnx", Verb::Rebuild.name()));
}
