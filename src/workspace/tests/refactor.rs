//! What goes with a rename, what shows before it, and what a resting cursor brings.

use super::*;
use crate::settings::Settings;

/// Has `User` in User.cs renamed to `new`, with that file open.
fn rename_user(sample: &Sample, server: &Server, new: &str, button: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("ctrl-home right right right right right right f2");
    server.answer("textDocument/prepareRename", range(0, 6, 10), cx);
    cx.simulate_input(new);
    cx.simulate_keystrokes(button);
    let edits = edits(&sample.path("App/Models/User.cs"), range(0, 6, 10), new);
    server.answer("textDocument/rename", json!({ "documentChanges": [edits] }), cx);
}

fn error(message: &str) -> Value {
    json!([{ "range": range(0, 6, 10), "severity": 1, "code": "CS0101", "message": message }])
}

#[gpui_kit::test]
fn a_file_goes_with_its_type(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    let server = Server::connect(&this, cx);
    rename_user(&sample, &server, "Person", "enter", cx);
    server.check(json!([]), cx);

    assert_eq!(status(&this, cx), "Renamed User to Person in 1 file");
    assert!(!sample.path("App/Models/User.cs").exists());
    assert_eq!(sample.read("App/Models/Person.cs"), "class Person;\n");
    this.read_with(cx, |this, _| assert_eq!(this.documents[this.active].path, sample.path("App/Models/Person.cs")));
}

#[gpui_kit::test]
fn conflicts_are_told_before_anything_changes(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    let server = Server::connect(&this, cx);
    rename_user(&sample, &server, "Person", "enter", cx);
    server.check(error("There is a Person already"), cx);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(status(&this, cx), "Nothing was renamed: there were conflicts");
    assert_eq!(text(&this, cx), "class User;\n");

    rename_user(&sample, &server, "Person", "enter", cx);
    server.check(error("There is a Person already"), cx);
    cx.simulate_prompt_answer("Refactor Anyway");
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "class Person;\n");
}

#[gpui_kit::test]
fn a_refactoring_is_shown_and_then_applied(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    cx.update(|_, cx| Settings { preview_refactorings: true, ..Settings::of(cx).clone() }.set(cx));
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    let server = Server::connect(&this, cx);
    rename_user(&sample, &server, "Person", "enter", cx);
    server.check(json!([]), cx);
    let shown = |this: &Entity<Workspace>, cx: &VisualTestContext| {
        this.read_with(cx, |this, cx| {
            let compare = this.compare.as_ref()?;
            Some(compare.state.read(cx).files().iter().map(|file| file.path().to_string()).collect::<Vec<_>>())
        })
    };
    assert!(shown(&this, cx).unwrap()[0].ends_with("Person.cs"));
    assert_eq!(sample.read("App/Models/User.cs"), "class User;\n");

    this.update_in(cx, |this, window, cx| this.close_change(window, cx));
    cx.run_until_parked();
    assert_eq!(status(&this, cx), "Nothing was renamed");

    rename_user(&sample, &server, "Person", "enter", cx);
    server.check(json!([]), cx);
    this.update_in(cx, |this, window, cx| this.apply_plan(window, cx));
    cx.run_until_parked();
    assert!(shown(&this, cx).is_none());
    assert_eq!(sample.read("App/Models/Person.cs"), "class Person;\n");
}

#[gpui_kit::test]
fn a_type_goes_with_its_file(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    let user = sample.path("App/Models/User.cs");
    let offered = this.update_in(cx, |this, window, cx| this.offer_type(&user, "Person.cs", window, cx));
    assert!(offered);
    cx.simulate_prompt_answer("Rename Both");
    let answer = json!({ "documentChanges": [edits(&user, range(0, 6, 10), "Person")] });
    let asked = server.answer("textDocument/rename", answer, cx);
    assert_eq!((&asked["newName"], &asked["position"]), (&json!("Person"), &range(0, 6, 6)["start"]));
    server.check(json!([]), cx);
    assert_eq!(sample.read("App/Models/Person.cs"), "class Person;\n");
    assert!(!user.exists());
}

#[gpui_kit::test]
fn a_fix_moves_and_deletes_files(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Old.cs", "class Old;\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    cx.simulate_keystrokes("alt-enter");
    server.answer("textDocument/codeAction", json!([fix("Move")]), cx);
    cx.simulate_keystrokes("enter");
    let uri = |name: &str| lsp::uri(&sample.path(name)).unwrap();
    let changes = json!([
        { "kind": "rename", "oldUri": uri("App/Models/User.cs"), "newUri": uri("App/Data/User.cs") },
        { "kind": "delete", "uri": uri("App/Old.cs") },
    ]);
    server.answer("codeAction/resolve", json!({ "edit": { "documentChanges": changes } }), cx);
    assert_eq!(sample.read("App/Data/User.cs"), "class User;\n");
    assert!(!sample.path("App/Models/User.cs").exists() && !sample.path("App/Old.cs").exists());
}

#[gpui_kit::test]
fn a_resting_cursor_brings_the_light_bulb_and_marks(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    cx.simulate_keystrokes("down");
    cx.executor().advance_clock(Duration::from_millis(500));
    let places = json!([{ "range": range(1, 0, 3), "kind": 3 }, { "range": range(2, 0, 5), "kind": 2 }]);
    cx.run_until_parked();
    let sent: Vec<_> = server.1.try_iter().collect();
    for (method, result) in [
        ("textDocument/documentHighlight", places),
        ("textDocument/codeAction", json!([{ "title": "Fix", "kind": "quickfix" }])),
    ] {
        let asked = sent.iter().filter(|message| message["method"] == method).last().expect(method);
        server.0.answer(&asked["id"], result);
    }
    cx.run_until_parked();
    let bulb = |this: &Entity<Workspace>, cx: &VisualTestContext| {
        this.read_with(cx, |this, _| this.bulb(&this.documents[this.active].editor).map(|(row, _)| row))
    };
    assert_eq!(bulb(&this, cx), Some(1));
    this.read_with(cx, |this, _| assert_eq!(this.rest.same, [4..7, 8..13]));
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_eq!(bulb(&this, cx), None);
    this.read_with(cx, |this, _| assert!(this.rest.same.is_empty()));
}
