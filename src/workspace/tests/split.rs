//! Tabs on two sides.

use super::*;
use crate::workspace::split::{SplitAndMoveRight, SplitRight, Unsplit};

/// The names of a side's tabs, with the one in front marked.
fn side(this: &Entity<Workspace>, right: bool, cx: &VisualTestContext) -> Vec<String> {
    this.read_with(cx, |this, _| {
        let tabs = (0..this.documents.len()).filter(|index| this.side(*index) == right);
        tabs.map(|index| {
            let front = if this.front(right) == Some(index) { "*" } else { "" };
            format!("{front}{}", this.documents[index].path.file_name().unwrap().to_string_lossy())
        })
        .collect()
    })
}

fn texts(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<(String, bool)> {
    this.read_with(cx, |this, cx| {
        this.documents.iter().map(|d| (d.editor.read(cx).value().to_string(), d.dirty)).collect()
    })
}

fn split(this: &Entity<Workspace>, cx: &mut VisualTestContext) {
    this.update_in(cx, |this, window, cx| this.split_right(&SplitRight, window, cx));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_file_on_both_sides_stays_the_same(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    this.update(cx, |this, cx| this.toggle_at(1, cx));
    cx.simulate_input("a");
    split(&this, cx);
    assert_eq!((side(&this, false, cx), side(&this, true, cx)), (vec!["*Program.cs".into()], vec!["*Program.cs".into()]));
    assert_eq!(texts(&this, cx), [("aone\ntwo\nthree\n".to_string(), true), ("aone\ntwo\nthree\n".to_string(), true)]);

    // The new side has the cursor, where it was.
    cx.simulate_input("b\n");
    let same = "ab\none\ntwo\nthree\n".to_string();
    assert_eq!(texts(&this, cx), [(same.clone(), true), (same.clone(), true)]);
    this.read_with(cx, |this, cx| {
        assert_eq!(this.active, 1);
        // The other side's cursor stays with its text.
        assert_eq!(this.documents[0].editor.read(cx).cursor(), 3);
        let marks = this.debugger.marks.borrow();
        assert_eq!(marks.files[&sample.path("App/Program.cs")][0].row, 2);
    });
    this.update_in(cx, |this, window, cx| this.save_at(this.active, window, cx));
    cx.run_until_parked();
    assert_eq!(texts(&this, cx), [(same.clone(), false), (same.clone(), false)]);
    assert_eq!(sample.read("App/Program.cs"), same);

    // Changed by another program.
    sample.write("App/Program.cs", "new\n");
    switch_away_and_back(cx);
    assert_eq!(texts(&this, cx), [("new\n".to_string(), false), ("new\n".to_string(), false)]);
}

#[gpui_kit::test]
fn undoing_on_one_side_undoes_on_the_other(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    split(&this, cx);
    cx.simulate_input("x");
    cx.simulate_keystrokes("ctrl-z");
    cx.run_until_parked();
    assert_eq!(texts(&this, cx).iter().map(|(text, _)| text.as_str()).collect::<Vec<_>>(), ["one\ntwo\nthree\n"; 2]);
}

#[gpui_kit::test]
fn closing_the_last_tab_of_a_side_ends_the_split(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    cx.simulate_input("x");
    split(&this, cx);
    assert_eq!(side(&this, false, cx), ["Program.cs", "*User.cs"]);
    // It is unsaved, but still open on the other side.
    this.update_in(cx, |this, window, cx| this.close(1, window, cx));
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!((side(&this, false, cx), side(&this, true, cx)), (vec!["*Program.cs".into()], vec!["*User.cs".into()]));
    // The right side becomes the only one.
    this.update_in(cx, |this, window, cx| this.close(0, window, cx));
    assert_eq!(side(&this, false, cx), ["*User.cs"]);
    this.read_with(cx, |this, _| assert!(!this.is_split()));
    assert_eq!(text(&this, cx), "xclass User;\n");
}

#[gpui_kit::test]
fn tabs_move_over_and_come_together_again(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let go = |this: &Entity<Workspace>, cx: &mut VisualTestContext| {
        this.update_in(cx, |this, window, cx| this.split_and_move(&SplitAndMoveRight, window, cx));
        cx.run_until_parked();
    };
    // Nothing would be left on its side.
    go(&this, cx);
    assert_eq!(side(&this, false, cx), ["*Program.cs"]);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    go(&this, cx);
    assert_eq!((side(&this, false, cx), side(&this, true, cx)), (vec!["*Program.cs".into()], vec!["*User.cs".into()]));

    // Files open on the side of the cursor, and where they are if they are open.
    open_file(&this, sample.path("App/App.csproj"), cx);
    assert_eq!(side(&this, true, cx), ["User.cs", "*App.csproj"]);
    open_file(&this, sample.path("App/Program.cs"), cx);
    assert_eq!((side(&this, false, cx), side(&this, true, cx)), (vec!["*Program.cs".into()], vec!["User.cs".into(), "*App.csproj".into()]));

    split(&this, cx);
    assert_eq!(side(&this, true, cx).len(), 3);
    this.update_in(cx, |this, window, cx| this.unsplit(&Unsplit, window, cx));
    cx.run_until_parked();
    assert_eq!(side(&this, false, cx), ["User.cs", "App.csproj", "*Program.cs"]);
}

#[gpui_kit::test]
fn a_renamed_file_stays_on_its_sides(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    split(&this, cx);
    this.update_in(cx, |this, window, cx| this.rename_path(&sample.path("App/Models/User.cs"), "Person.cs", window, cx));
    cx.run_until_parked();
    assert_eq!((side(&this, false, cx), side(&this, true, cx)), (vec!["Program.cs".into(), "*Person.cs".into()], vec!["*Person.cs".into()]));
    cx.simulate_input("x");
    let texts = texts(&this, cx);
    assert_eq!(texts[1], texts[2]);
    assert!(texts[1].0.starts_with('x'));
}

#[gpui_kit::test]
fn the_server_hears_of_a_file_once(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let (client, sent) = Client::fake();
    this.update(cx, |this, cx| {
        this.server = Some(client);
        this.connect(0, cx);
    });
    split(&this, cx);
    this.update_in(cx, |this, window, cx| this.remove(0, window, cx));
    this.update_in(cx, |this, window, cx| this.remove(0, window, cx));
    cx.run_until_parked();
    let mut told = Vec::new();
    while let Ok(message) = sent.try_recv() {
        let method = message["method"].as_str().unwrap_or_default().to_string();
        if method.starts_with("textDocument/did") {
            told.push(method);
        }
    }
    assert_eq!(told, ["textDocument/didOpen", "textDocument/didClose"]);
}
