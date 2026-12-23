//! Run configurations in the workspace.

use super::*;
use crate::workspace::EditConfigurations;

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
