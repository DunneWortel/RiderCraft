//! Who calls what, in the workspace.

use super::*;
use crate::{hierarchy::Way, workspace::{CallHierarchy, TypeHierarchy}};

/// What the server says about a member whose name starts at `line`.
fn member(sample: &Sample, name: &str, file: &str, line: u32) -> Value {
    let uri = lsp::uri(&sample.path(file)).unwrap();
    json!({ "name": name, "kind": 6, "uri": uri, "range": range(line, 0, 3), "selectionRange": range(line, 0, 3) })
}

/// The names that show, with a space for each step down.
fn names(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
    this.read_with(cx, |this, _| {
        let tree = &this.hierarchy.as_ref().unwrap().tree;
        tree.rows().iter().map(|(index, depth)| format!("{}{}", " ".repeat(*depth), tree.nodes[*index].name)).collect()
    })
}

fn click(name: &'static str, cx: &mut VisualTestContext) {
    let place = cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} does not show"));
    cx.simulate_click(place.center(), Default::default());
    cx.run_until_parked();
}

#[gpui_kit::test]
fn callers_open_one_by_one(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);

    cx.simulate_keystrokes("ctrl-k ctrl-t");
    let asked = server.answer("textDocument/prepareCallHierarchy", json!([member(&sample, "one", "App/Program.cs", 0)]), cx);
    assert_eq!(asked["position"], json!({ "line": 0, "character": 0 }));
    let calls = json!([{ "from": member(&sample, "two", "App/Program.cs", 1), "fromRanges": [range(2, 1, 4)] }]);
    let asked = server.answer("callHierarchy/incomingCalls", calls, cx);
    assert_eq!(asked["item"]["name"], "one");
    assert_eq!(names(&this, cx), ["one", " two"]);

    // The next level is only asked for when it is opened.
    click("hierarchy-fold-1", cx);
    let calls = json!([{ "from": member(&sample, "User", "App/Models/User.cs", 0), "fromRanges": [range(0, 6, 10)] }]);
    let asked = server.answer("callHierarchy/incomingCalls", calls, cx);
    assert_eq!(asked["item"]["name"], "two");
    assert_eq!(names(&this, cx), ["one", " two", "  User"]);

    // A row leads to the call, not to what calls.
    click("hierarchy-row-1", cx);
    let at = this.read_with(cx, |this, cx| this.documents[this.active].editor.read(cx).cursor_position());
    assert_eq!((at.line, at.character), (2, 1));
    click("hierarchy-row-2", cx);
    this.read_with(cx, |this, _| assert_eq!(this.documents[this.active].path, sample.path("App/Models/User.cs")));

    click("hierarchy-fold-0", cx);
    assert_eq!(names(&this, cx), ["one"]);
    this.update(cx, |this, cx| this.turn_hierarchy(Way::Callees, cx));
    let calls = json!([{ "to": member(&sample, "three", "App/Program.cs", 2), "fromRanges": [range(0, 1, 2)] }]);
    server.answer("callHierarchy/outgoingCalls", calls, cx);
    assert_eq!(names(&this, cx), ["one", " three"]);
}

#[gpui_kit::test]
fn types_go_both_ways(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);

    cx.dispatch_action(TypeHierarchy);
    server.answer("textDocument/prepareTypeHierarchy", json!([member(&sample, "one", "App/Program.cs", 0)]), cx);
    server.answer("typeHierarchy/subtypes", json!([member(&sample, "User", "App/Models/User.cs", 0)]), cx);
    assert_eq!(names(&this, cx), ["one", " User"]);
    this.update(cx, |this, cx| this.turn_hierarchy(Way::Bases, cx));
    server.answer("typeHierarchy/supertypes", json!([]), cx);
    assert_eq!(names(&this, cx), ["one"]);
    this.update(cx, |this, cx| this.turn_hierarchy(Way::Derived, cx));
    server.answer("typeHierarchy/subtypes", json!([member(&sample, "User", "App/Models/User.cs", 0)]), cx);
    click("hierarchy-row-1", cx);
    this.read_with(cx, |this, _| assert_eq!(this.documents[this.active].path, sample.path("App/Models/User.cs")));

    // Calls are asked for again after types.
    cx.dispatch_action(CallHierarchy);
    server.answer("textDocument/prepareCallHierarchy", Value::Null, cx);
}

#[gpui_kit::test]
fn says_when_nothing_can_call(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    cx.simulate_keystrokes("ctrl-k ctrl-t");
    server.answer("textDocument/prepareCallHierarchy", Value::Null, cx);
    assert_eq!(status(&this, cx), "one is no method or property");
    this.read_with(cx, |this, _| assert!(this.hierarchy.is_none() && this.panel != Some(Panel::Hierarchy)));
}
