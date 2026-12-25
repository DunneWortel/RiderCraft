//! Run configurations in the workspace.

use super::*;
use super::terminal::until;
use crate::{
    configuration::{Before, Configuration, Tool},
    workspace::{EditConfigurations, Task},
};

const SETTINGS: &str = r#"{ "profiles": {
    "http": { "commandName": "Project", "commandLineArgs": "--port 1" },
    "App": { "commandName": "Project" }
}}"#;

fn names(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
    this.read_with(cx, |this, _| this.configurations.all().iter().map(|one| one.name.clone()).collect())
}

#[gpui_kit::test]
fn configurations_are_edited_in_a_dialog(cx: &mut TestAppContext) {
    let sample = Sample::new();
    std::fs::create_dir_all(sample.path("App/Properties")).unwrap();
    sample.write("App/Properties/launchSettings.json", SETTINGS);
    let (this, cx) = sample.open(cx);
    assert_eq!(names(&this, cx), ["App: http", "App"]);

    let open = |cx: &mut VisualTestContext| {
        this.update_in(cx, |this, window, cx| this.edit_configurations(&EditConfigurations, window, cx));
        cx.run_until_parked();
        this.read_with(cx, |this, _| this.editing_configurations.upgrade().unwrap())
    };
    let editor = open(cx);
    editor.update_in(cx, |editor, window, cx| {
        assert_eq!(editor.profile().unwrap().args, "--port 1");
        editor.copy(window, cx);
        editor.name.update(cx, |name, cx| name.focus(window, cx));
        editor.name.update(cx, |name, cx| name.select_all(window, cx));
    });
    cx.simulate_input("App");
    cx.run_until_parked();
    editor.read_with(cx, |editor, _| {
        assert_eq!(editor.problem().unwrap(), "Two configurations are named App");
    });
    cx.simulate_input(" fast");
    editor.update_in(cx, |editor, window, cx| editor.args.update(cx, |args, cx| args.focus(window, cx)));
    cx.simulate_input("--fast");
    editor.update_in(cx, |editor, window, cx| editor.env.update(cx, |env, cx| env.focus(window, cx)));
    cx.simulate_input("A");
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| editor.update(cx, |editor, cx| editor.save(cx))));
    cx.simulate_input("=1");
    cx.run_until_parked();
    assert!(cx.update(|_, cx| editor.update(cx, |editor, cx| editor.save(cx))));
    cx.update(|window, cx| window.close_dialog(cx));
    cx.run_until_parked();
    assert_eq!(names(&this, cx), ["App: http", "App", "App fast"]);
    this.read_with(cx, |this, _| {
        let chosen = this.configurations.chosen().unwrap();
        assert_eq!((chosen.name.as_str(), chosen.args.as_str()), ("App fast", "--fast"));
        assert_eq!(chosen.env, [("A".to_string(), "1".to_string())]);
        assert_eq!(chosen.profile.as_deref(), Some("http"));
    });

    // It follows its project, and what the project's own settings say.
    sample.write("App/Properties/launchSettings.json", &SETTINGS.replace("\"http\"", "\"https\""));
    this.update_in(cx, |this, window, cx| this.rename_path(&sample.path("App"), "Main", window, cx));
    cx.run_until_parked();
    assert_eq!(names(&this, cx), ["App: https", "App", "App fast"]);
    this.read_with(cx, |this, _| {
        let chosen = this.configurations.chosen().unwrap();
        assert_eq!((chosen.name.as_str(), &chosen.project), ("App fast", &sample.path("Main/App.csproj")));
        assert!(chosen.profile().unwrap_err().to_string().contains("no profile \"http\""));
    });

    let editor = open(cx);
    editor.update_in(cx, |editor, window, cx| editor.remove(window, cx));
    assert!(cx.update(|_, cx| editor.update(cx, |editor, cx| editor.save(cx))));
    assert_eq!(names(&this, cx), ["App: https", "App"]);
}

#[gpui_kit::test]
fn saving_launch_settings_changes_the_configurations(cx: &mut TestAppContext) {
    let sample = Sample::new();
    std::fs::create_dir_all(sample.path("App/Properties")).unwrap();
    sample.write("App/Properties/launchSettings.json", SETTINGS);
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Properties/launchSettings.json"), cx);
    this.update_in(cx, |this, window, cx| {
        let editor = this.documents[this.active].editor.clone();
        editor.update(cx, |editor, cx| editor.set_value(SETTINGS.replace("http", "web"), window, cx));
    });
    cx.run_until_parked();
    this.update_in(cx, |this, window, cx| this.save_at(this.active, window, cx));
    cx.run_until_parked();
    assert_eq!(names(&this, cx), ["App: web", "App"]);
}

fn choose(this: &Entity<Workspace>, name: &str, cx: &mut VisualTestContext) {
    this.update(cx, |this, _| {
        let at = this.configurations.all().iter().position(|one| one.name == name).unwrap();
        this.configurations.choose(at);
    });
}

#[gpui_kit::test]
fn compounds_and_steps_are_edited_in_the_dialog(cx: &mut TestAppContext) {
    let sample = Sample::new();
    std::fs::create_dir_all(sample.path("App/Properties")).unwrap();
    sample.write("App/Properties/launchSettings.json", SETTINGS);
    let (this, cx) = sample.open(cx);
    this.update_in(cx, |this, window, cx| this.edit_configurations(&EditConfigurations, window, cx));
    cx.run_until_parked();
    let editor = this.read_with(cx, |this, _| this.editing_configurations.upgrade().unwrap());
    let problem = |cx: &VisualTestContext| editor.read_with(cx, |editor, _| editor.problem());

    // A copy that first runs a program and another configuration.
    editor.update_in(cx, |editor, window, cx| {
        editor.copy(window, cx);
        editor.add_step(Before::Configuration("App".into()), window, cx);
        editor.add_step(Before::Tool(Tool::default()), window, cx);
    });
    cx.run_until_parked();
    assert!(problem(cx).unwrap().contains("without a name"));
    cx.simulate_input("npm");
    editor.update_in(cx, |editor, window, cx| editor.tool_args.update(cx, |args, cx| args.focus(window, cx)));
    cx.simulate_input("run build");
    cx.run_until_parked();
    assert_eq!(problem(cx), None);
    let copied = editor.read_with(cx, |editor, _| editor.drafts[2].name.clone());

    // One that starts two, and follows them to their new names.
    editor.update_in(cx, |editor, window, cx| editor.add_compound(window, cx));
    cx.run_until_parked();
    assert!(problem(cx).unwrap().contains("no configurations in it"));
    editor.update_in(cx, |editor, window, cx| {
        editor.add_part("App".into(), window, cx);
        editor.add_part(copied.clone(), window, cx);
        editor.show(2, window, cx);
        editor.name.update(cx, |name, cx| name.focus(window, cx));
        editor.name.update(cx, |name, cx| name.select_all(window, cx));
    });
    // On the way to the new name it has one that is taken.
    cx.simulate_input("App");
    cx.simulate_input(" two");
    cx.run_until_parked();
    assert_eq!(problem(cx), None);
    assert!(cx.update(|_, cx| editor.update(cx, |editor, cx| editor.save(cx))));
    this.read_with(cx, |this, _| {
        let all = this.configurations.all();
        assert_eq!(all[2].name, "App two");
        let tool = Tool { program: "npm".into(), args: "run build".into(), dir: String::new() };
        assert_eq!(all[2].before, [Before::Project, Before::Configuration("App".into()), Before::Tool(tool)]);
        assert_eq!(all[3].parts, Some(vec!["App".to_string(), "App two".to_string()]));
    });
    // What is gone is gone from the compound too.
    editor.update_in(cx, |editor, window, cx| {
        editor.show(2, window, cx);
        editor.remove(window, cx);
        assert_eq!(editor.drafts[2].parts, Some(vec!["App".to_string()]));
    });
}

/// A program that says something and ends with a code.
fn says(text: &str, code: i32) -> Before {
    let (program, flag) = if cfg!(windows) { ("cmd", "/c") } else { ("sh", "-c") };
    let between = if cfg!(windows) { "&" } else { ";" };
    let args = format!("{flag} \"echo {text}{between}exit {code}\"");
    Before::Tool(Tool { program: program.into(), args, dir: "App".into() })
}

#[gpui_kit::test]
fn a_step_that_fails_ends_the_start(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    this.update(cx, |this, _| {
        let project = this.configurations.all()[0].project.clone();
        let before = vec![says("first", 0), says("second", 3), says("third", 0)];
        let one = Configuration { name: "Steps".into(), project, before, ..Default::default() };
        this.configurations.set(vec![one], 0);
    });
    choose(&this, "Steps", cx);
    this.update_in(cx, |this, window, cx| {
        this.start(Task::Run, window, cx);
        assert!(this.busy());
    });
    until(cx, |cx| this.read_with(cx, |this, _| !this.busy()));
    this.read_with(cx, |this, _| {
        let said = this.output.join("\n");
        assert!(said.contains("\nfirst\n") && said.contains("\nsecond"), "{said}");
        assert!(!said.contains("third"));
        assert!(this.runs.list.is_empty() && this.job.is_none());
    });
    assert!(status(&this, cx).contains("failed (exit code 3)"), "{}", status(&this, cx));
}

#[gpui_kit::test]
#[ignore = "needs the .NET SDK"]
fn a_compound_starts_its_parts(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let sample = Sample::new();
    sample.write("App/App.csproj", &format!("<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType>{TARGET}</PropertyGroup></Project>"));
    sample.write("App/Program.cs", "System.Console.WriteLine($\"I am {args[0]}\"); return args[0] == \"bad\" ? 4 : 0;");
    let (this, cx) = sample.open(cx);
    this.update(cx, |this, _| {
        let project = this.configurations.all()[0].project.clone();
        let one = |name: &str, before: &[&str]| {
            let steps = before.iter().map(|name| Before::Configuration(name.to_string()));
            let before = [Before::Project].into_iter().chain(steps).collect();
            Configuration { name: name.into(), project: project.clone(), args: name.into(), before, ..Default::default() }
        };
        let both = |name: &str, parts: [&str; 2]| {
            let parts = Some(parts.map(String::from).to_vec());
            Configuration { name: name.into(), before: vec![], parts, ..Default::default() }
        };
        let all = vec![
            one("first", &[]),
            one("bad", &[]),
            one("good", &["first"]),
            one("never", &["bad"]),
            both("Both", ["good", "bad"]),
            both("Neither", ["good", "never"]),
        ];
        this.configurations.set(all, 0);
    });
    let texts = |cx: &mut VisualTestContext| -> Vec<String> {
        this.read_with(cx, |this, cx| {
            this.runs.list.iter().map(|one| format!("{}: {}", one.name, one.view.read(cx).text().replace('\n', " "))).collect()
        })
    };
    let run = |name: &str, cx: &mut VisualTestContext| {
        choose(&this, name, cx);
        this.update_in(cx, |this, window, cx| this.start(Task::Run, window, cx));
        until(cx, |cx| {
            this.read_with(cx, |this, _| !this.busy() && !this.runs.is_starting() && this.runs.live().next().is_none())
        });
        texts(cx)
    };
    let ran = run("Both", cx);
    let ended = |name: &str, code| format!("{name}:  I am {name}  Process finished with exit code {code}.");
    assert_eq!(ran, [ended("first", 0), ended("good", 0), ended("bad", 4)]);
    this.update(cx, |this, _| this.runs.list.clear());
    // What has to run before one of them fails: nothing starts.
    let ran = run("Neither", cx);
    assert_eq!(ran, [ended("first", 0), ended("bad", 4)]);
}
