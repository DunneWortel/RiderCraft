use gpui_kit::component::input::Position;

use super::*;
use crate::{settings::Settings, workspace::preferences::ShowSettings};

const METHOD: &str = "class A\n{\n    void B()\n    {\n        \n    }\n}\n";

fn cursor_at(this: &Entity<Workspace>, line: u32, column: u32, cx: &mut VisualTestContext) {
    let editor = this.read_with(cx, |this, _| this.documents[0].editor.clone());
    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| editor.set_cursor_position(Position::new(line, column), window, cx));
    });
}

fn body(this: &Entity<Workspace>, cx: &VisualTestContext) -> String {
    let text = text(this, cx);
    let start = text.find("    {\n").unwrap() + 6;
    text[start..text.rfind("\n    }\n}\n").unwrap()].to_string()
}

#[gpui_kit::test]
fn tab_writes_a_template(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Program.cs", METHOD);
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cursor_at(&this, 4, 8, cx);
    cx.simulate_input("for");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    // All three change together.
    cx.simulate_input("at");
    cx.simulate_keystrokes("tab");
    cx.simulate_input("9");
    cx.simulate_keystrokes("shift-tab");
    cx.simulate_input("n");
    cx.simulate_keystrokes("tab enter");
    cx.run_until_parked();
    cx.simulate_input("x;");
    let written = "        for (int n = 0; n < 9; n++)\n        {\n            x;\n        }";
    assert_eq!(body(&this, cx), written);
    // The template is done, so these are for the editor again.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(body(&this, cx), written.replace("x;", "x;\n            "));
}

#[gpui_kit::test]
fn tab_is_for_the_editor_elsewhere(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Program.cs", METHOD);
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cursor_at(&this, 4, 8, cx);
    // A property is no statement.
    cx.simulate_input("prop");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(body(&this, cx).trim_end(), "        prop");
    assert!(body(&this, cx).len() > 12);
}

#[gpui_kit::test]
fn templates_are_in_the_menu(cx: &mut TestAppContext) {
    for key in ["enter", "tab"] {
        let sample = Sample::new();
        sample.write("App/Program.cs", METHOD);
        let (this, cx) = sample.open(cx);
        open_file(&this, sample.path("App/Program.cs"), cx);
        let server = Server::connect(&this, cx);
        cursor_at(&this, 4, 8, cx);
        cx.simulate_input("cw");
        server.answer("textDocument/completion", json!({ "isIncomplete": false, "items": [] }), cx);
        this.read_with(cx, |this, cx| {
            let menu = this.documents[0].editor.read(cx).completion_menu_state();
            assert_eq!(crate::kinds::offered(menu.items[0].kind), crate::icons::SNIPPET);
        });
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        cx.simulate_input("1");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("//");
        assert_eq!(body(&this, cx), "        Console.WriteLine(1);//", "{key}");
    }
}

#[gpui_kit::test]
fn own_templates_are_made_in_the_settings(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Program.cs", METHOD);
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.dispatch_action(ShowSettings);
    cx.run_until_parked();
    let templates = this.read_with(cx, |this, cx| this.preferences.upgrade().unwrap().read(cx).templates.clone());
    cx.update(|window, cx| {
        templates.update(cx, |templates, cx| {
            templates.add(window, cx);
            templates.name.update(cx, |input, cx| input.replace("hey", window, cx));
            templates.body.update(cx, |input, cx| input.replace("Hey($1);", window, cx));
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(Settings::of(cx).snippets.len(), 1));
    cursor_at(&this, 4, 8, cx);
    cx.simulate_input("hey");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    cx.simulate_input("1");
    assert_eq!(body(&this, cx), "        Hey(1);");
}
