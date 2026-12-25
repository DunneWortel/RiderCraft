//! Search everywhere, with its tabs, commands and settings.

use gpui_kit::{Modifiers, TestAppContext, VisualTestContext};
use serde_json::json;

use super::{Sample, Server, open_file, text};
use crate::{
    search::Sort,
    workspace::{FindAction, GoToFile, GoToSymbol, GoToType, SearchEverywhere, Workspace},
};

fn sort(this: &gpui_kit::Entity<Workspace>, cx: &mut VisualTestContext) -> Sort {
    this.read_with(cx, |this, cx| this.searching.upgrade().expect("a search").read(cx).sort())
}

fn names(this: &gpui_kit::Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    let names = this.read_with(cx, |this, cx| this.searching.upgrade().expect("a search").read(cx).names());
    names.into_iter().map(|name| name.to_string()).collect()
}

#[gpui_kit::test]
fn commands_open_the_search_on_a_tab(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let mut check = |action: Box<dyn gpui_kit::Action>, expected: Sort| {
        cx.update(|window, cx| window.dispatch_action(action, cx));
        cx.run_until_parked();
        assert_eq!(sort(&this, cx), expected);
        cx.simulate_keystrokes("escape");
        assert!(!cx.update(|window, cx| gpui_kit::component::WindowExt::has_active_dialog(window, cx)));
    };
    check(Box::new(SearchEverywhere), Sort::All);
    check(Box::new(GoToType), Sort::Classes);
    check(Box::new(GoToFile), Sort::Files);
    check(Box::new(GoToSymbol), Sort::Symbols);
    check(Box::new(FindAction), Sort::Actions);
}

#[gpui_kit::test]
fn tabs_narrow_the_search(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Greeter.cs", "class Greeter;\n");
    let (this, cx) = sample.open(cx);
    let server = Server::connect(&this, cx);
    cx.simulate_keystrokes("secondary-t");
    cx.simulate_input("gree");
    cx.executor().advance_clock(std::time::Duration::from_millis(200));
    let uri = crate::lsp::uri(&sample.path("App/Greeter.cs")).unwrap();
    let symbol = |name: &str, kind: u8| {
        let start = json!({ "line": 0, "character": kind });
        json!({ "name": name, "kind": kind, "location": { "uri": uri, "range": { "start": start, "end": start } } })
    };
    server.answer("workspace/symbol", json!([symbol("Greeter", 5), symbol("Greet", 6)]), cx);
    assert_eq!(names(&this, cx), ["Greet", "Greeter", "Greeter.cs"]);

    cx.simulate_keystrokes("tab");
    assert_eq!((sort(&this, cx), names(&this, cx)), (Sort::Classes, vec!["Greeter".to_string()]));
    cx.simulate_keystrokes("tab");
    assert_eq!((sort(&this, cx), names(&this, cx)), (Sort::Files, vec!["Greeter.cs".to_string()]));
    let tab = cx.debug_bounds("sort-Symbols").unwrap().center();
    cx.simulate_click(tab, Modifiers::default());
    assert_eq!(sort(&this, cx), Sort::Symbols);
    assert_eq!(names(&this, cx), ["Greet", "Greeter"]);
    cx.simulate_keystrokes("shift-tab shift-tab shift-tab shift-tab");
    assert_eq!(sort(&this, cx), Sort::Actions);
    assert_eq!(names(&this, cx), [""; 0]);
}

#[gpui_kit::test]
fn a_chosen_command_runs_where_the_cursor_was(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Two.cs", "one\ntwo\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Two.cs"), cx);
    cx.simulate_keystrokes("secondary-shift-a");
    assert!(names(&this, cx).contains(&"Duplicate lines".to_string()), "{:?}", names(&this, cx));
    cx.simulate_input("duplicate lines");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "one\none\ntwo\n");
}

#[gpui_kit::test]
fn a_chosen_setting_opens_its_page(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    cx.simulate_keystrokes("secondary-t");
    cx.simulate_input("live templates");
    assert_eq!(names(&this, cx), ["Live Templates"]);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let page = this.read_with(cx, |this, cx| this.preferences.upgrade().expect("settings").read(cx).section());
    assert_eq!(page, "Live Templates");
}
