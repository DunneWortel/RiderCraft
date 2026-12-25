//! Files in other languages than C#.

use super::*;
use crate::lsp::Language;

/// Connects a server for F# that is answered by hand.
fn connect_fsharp(this: &Entity<Workspace>, cx: &mut VisualTestContext) -> Server {
    connect(Language::FSharp, this, cx)
}

fn connect(language: Language, this: &Entity<Workspace>, cx: &mut VisualTestContext) -> Server {
    let (client, sent) = Client::fake_for(language);
    this.update(cx, |this, cx| {
        this.set_server(language, Some(client.clone()));
        (0..this.documents.len()).for_each(|index| this.connect(index, cx));
    });
    Server(client, sent)
}

fn problems(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
    this.read_with(cx, |this, _| this.checked.values().flatten().map(|problem| problem.message.to_string()).collect())
}

fn pause(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn each_language_has_its_server(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Calc.fs", "module Calc\nlet one = 1\n");
    sample.write("App/Page.razor", "<h1>Hi</h1>\n");
    let (this, cx) = sample.open(cx);
    for name in ["App/Program.cs", "App/Calc.fs", "App/Page.razor"] {
        open_file(&this, sample.path(name), cx);
    }
    let opened = |server: &Server| -> Vec<String> {
        let opened = server.1.try_iter().filter(|message| message["method"] == "textDocument/didOpen");
        opened.map(|message| message["params"]["textDocument"]["languageId"].as_str().unwrap().into()).collect()
    };
    let csharp = Server::connect(&this, cx);
    assert_eq!(opened(&csharp), ["csharp", "aspnetcorerazor"]);
    let fsharp = connect_fsharp(&this, cx);
    assert_eq!(opened(&fsharp), ["fsharp"]);
}

#[gpui_kit::test]
fn fsharp_is_fixed_with_what_it_told(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Calc.fs", "module Calc\nlet one = 1\n");
    let (this, cx) = sample.open(cx);
    let path = sample.path("App/Calc.fs");
    open_file(&this, path.clone(), cx);
    let server = connect_fsharp(&this, cx);
    let wrong = json!({ "range": range(0, 0, 6), "message": "Wrong", "severity": 1 });
    let elsewhere = json!({ "range": range(1, 4, 7), "message": "Elsewhere", "severity": 2 });
    server.0.tell(json!({ "method": "textDocument/publishDiagnostics",
        "params": { "uri": lsp::uri(&path).unwrap(), "diagnostics": [wrong, elsewhere] } }));
    this.update(cx, |this, cx| this.check(0, Duration::ZERO, cx));
    pause(cx);
    assert_eq!(problems(&this, cx), ["Wrong", "Elsewhere"]);

    cx.simulate_keystrokes("alt-enter");
    let mut fix = fix("Rename it");
    fix["edit"] = json!({ "documentChanges": [edits(&path, range(0, 7, 11), "Sum")] });
    let asked = server.answer("textDocument/codeAction", json!([fix]), cx);
    assert_eq!(asked["context"]["diagnostics"], json!([wrong]));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "module Sum\nlet one = 1\n");
}

#[gpui_kit::test]
fn cpp_is_completed_renamed_and_fixed(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/A.cpp", "a->\nint one;\n");
    let (this, cx) = sample.open(cx);
    let path = sample.path("App/A.cpp");
    open_file(&this, path.clone(), cx);
    let server = connect(Language::Cpp, &this, cx);
    cx.simulate_keystrokes("end backspace");
    cx.simulate_input(">");
    let asked = server.answer("textDocument/completion", json!({ "isIncomplete": true, "items": [
        { "label": " Bar", "filterText": "Bar", "kind": 2, "textEdit": { "range": range(0, 3, 3), "newText": "Bar" } },
    ] }), cx);
    assert_eq!(asked["context"], json!({ "triggerKind": 2, "triggerCharacter": ">" }));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "a->Bar\nint one;\n");

    // A fix that is a command changes what the server asks for meanwhile.
    cx.simulate_keystrokes("alt-enter");
    let command = json!({ "command": "clangd.applyTweak", "arguments": [1] });
    server.answer("textDocument/codeAction", json!([{ "title": "Tweak", "command": command }]), cx);
    cx.simulate_keystrokes("enter");
    let uri = lsp::uri(&path).unwrap();
    server.0.tell(json!({ "id": 9, "method": "workspace/applyEdit",
        "params": { "edit": { "changes": { uri: [{ "range": range(0, 3, 6), "newText": "Baz" }] } } } }));
    assert_eq!(server.answer("workspace/executeCommand", "done".into(), cx), command);
    assert_eq!(text(&this, cx), "a->Baz\nint one;\n");

    // Nor is a rename done while files are missing.
    let progress = |kind: &str| json!({ "method": "$/progress",
        "params": { "token": "backgroundIndexProgress", "value": { "kind": kind } } });
    server.0.tell(progress("begin"));
    let buffer = this.read_with(cx, |this, _| this.documents[0].buffer.clone().unwrap());
    for (kind, works) in [("begin", false), ("end", true)] {
        server.0.tell(progress(kind));
        let answer = buffer.rename(&ropey::Rope::from_str("a->Baz\nint one;\n"), 11, "two");
        let made = sample.path("App/Intermediate/A.gen.cpp");
        let edit = json!({ "documentChanges": [edits(&path, range(1, 4, 7), "two"), edits(&made, range(1, 4, 7), "two")] });
        server.answer("textDocument/rename", edit, cx);
        let done = futures::executor::block_on(answer);
        assert_eq!(done.is_ok(), works);
        assert!(!works || done.unwrap().unwrap().files.len() == 1);
    }
}

#[gpui_kit::test]
fn xml_is_checked_and_completed(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    sample.write("App/App.csproj", "<Project>\n</Project>\n");
    open_file(&this, sample.path("App/App.csproj"), cx);
    pause(cx);
    assert!(problems(&this, cx).is_empty());

    cx.simulate_keystrokes("end");
    cx.simulate_input("<ItemGroup>");
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "<Project><ItemGroup></ItemGroup>\n</Project>\n");
    cx.simulate_input("<Pack");
    pause(cx);
    assert_eq!(problems(&this, cx).len(), 1);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.simulate_input(" Inc");
    pause(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let written = text(&this, cx);
    assert!(written.contains("<ItemGroup><PackageReference Include=\"\""), "{written}");
    cx.simulate_input("Serilog");
    assert!(text(&this, cx).contains("Include=\"Serilog\""), "the first place is selected");
}

#[gpui_kit::test]
fn tags_end_in_razor_but_types_do_not(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Page.razor", "\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Page.razor"), cx);
    let mut typed = |keys: &str| {
        cx.simulate_keystrokes("secondary-a");
        cx.simulate_input(keys);
        cx.run_until_parked();
        text(&this, cx)
    };
    assert_eq!(typed("<p>"), "<p></p>");
    assert_eq!(typed("<br>"), "<br>");
    assert_eq!(typed("@code { List<int>"), "@code { List<int>}");
}
