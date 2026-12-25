//! What is wrong in files that are not open, and code cleanup.

use super::*;
use std::path::Path;

use crate::{inspections::Strength, settings::{Cleanup, Settings}};

fn listed(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
    this.read_with(cx, |this, _| this.problems.iter().map(|problem| problem.message.to_string()).collect())
}

fn pause(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
}

fn report(path: &Path, id: &str, messages: &[&str]) -> Value {
    let items: Vec<_> =
        messages.iter().map(|message| json!({ "range": range(0, 0, 3), "message": message, "severity": 1 })).collect();
    json!({ "kind": "full", "uri": lsp::uri(path).unwrap(), "resultId": id, "items": items })
}

#[gpui_kit::test]
fn the_server_tells_about_the_whole_solution(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let server = Server::connect(&this, cx);
    this.update(cx, |this, cx| this.analyse(cx));
    let user = sample.path("App/Models/User.cs");
    let built = sample.path("App/obj/Made.cs");
    let answer = json!({ "items": [report(&user, "1", &["Wrong"]), report(&built, "2", &["Not ours"])] });
    let asked = server.answer("workspace/diagnostic", answer, cx);
    assert_eq!(asked["previousResultIds"], json!([]));
    assert_eq!(listed(&this, cx), ["Wrong"]);

    cx.simulate_keystrokes("alt-shift-pagedown");
    cx.run_until_parked();
    assert_eq!(this.read_with(cx, |this, _| this.documents[this.active].path.clone()), user);

    pause(cx);
    let asked = server.answer("workspace/diagnostic", json!({ "items": [report(&user, "3", &[])] }), cx);
    assert_eq!(asked["previousResultIds"].as_array().unwrap().len(), 2);
    assert_eq!(listed(&this, cx), [""; 0]);
}

#[gpui_kit::test]
fn inspections_look_at_files_that_are_not_open(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Models/User.cs", "class User\n{\n    public User() { }\n}\n");
    let (this, cx) = sample.open(cx);
    let empty = |this: &Entity<Workspace>, cx: &VisualTestContext| {
        this.read_with(cx, |this, _| this.problems.iter().filter(|one| one.code == "EmptyConstructor").count())
    };
    this.update(cx, |this, cx| this.look_over(cx));
    pause(cx);
    assert_eq!(empty(&this, cx), 1);

    // As a hint it is not listed.
    cx.update(|_, cx| {
        let inspections = [("EmptyConstructor".to_string(), Strength::Hint)].into();
        Settings { inspections, ..Settings::of(cx).clone() }.set(cx);
    });
    this.update(cx, |this, cx| this.look_over(cx));
    pause(cx);
    assert_eq!(empty(&this, cx), 0);
}

#[gpui_kit::test]
fn an_open_file_has_both_kinds_of_problems(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Models/User.cs", "class User\n{\n    public User() { }\n}\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    let server = Server::connect(&this, cx);
    pause(cx);
    let wrong = json!({ "range": range(0, 0, 5), "message": "Wrong", "severity": 1 });
    server.answer("textDocument/diagnostic", json!({ "kind": "full", "items": [wrong] }), cx);
    let found = listed(&this, cx);
    assert!(found.len() == 2 && found[0] == "Wrong", "{found:?}");
}

#[gpui_kit::test]
fn a_cleanup_changes_every_file_below_a_row(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Models/User.cs", "using Zoo;\nusing System;\nclass User\n{\n    public User() { }\n}\n");
    let (this, cx) = sample.open(cx);
    cx.update(|_, cx| {
        let cleanup = Cleanup { format: false, usings: false, sort: true, redundant: true, style: false };
        Settings { cleanup, ..Settings::of(cx).clone() }.set(cx);
    });
    let server = Server::connect(&this, cx);
    this.update_in(cx, |this, window, cx| {
        let paths = this.cleanable(&super::super::files::Row::Folder(sample.path("App/Models")));
        assert_eq!(paths, [sample.path("App/Models/User.cs")]);
        this.clean_up_files(paths, window, cx)
    });
    server.answer("textDocument/diagnostic", json!({ "kind": "full", "items": [] }), cx);
    assert_eq!(status(&this, cx), "Cleaned up the code in 1 file");
    let new = sample.read("App/Models/User.cs");
    assert!(new.starts_with("using System;\nusing Zoo;\n") && !new.contains("User()"), "{new}");
}

#[gpui_kit::test]
fn a_cleanup_leaves_a_file_that_was_typed_in(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Models/User.cs", "class User\n{\n    public User() { }\n}\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    let server = Server::connect(&this, cx);
    cx.update(|_, cx| {
        let cleanup = Cleanup { format: false, usings: false, sort: false, redundant: true, style: false };
        Settings { cleanup, ..Settings::of(cx).clone() }.set(cx);
    });
    cx.simulate_keystrokes("ctrl-k ctrl-e");
    cx.run_until_parked();
    cx.simulate_input("x");
    server.answer("textDocument/diagnostic", json!({ "kind": "full", "items": [] }), cx);
    assert_eq!(status(&this, cx), "Not cleaned up: the file changed in the meantime");
    assert!(text(&this, cx).contains("User() { }"));
}
