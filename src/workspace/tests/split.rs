//! Tabs in several panes.

use gpui_kit::{Action, Modifiers, MouseButton, point, px};

use super::*;
use crate::panes::Panes;
use crate::workspace::split::{
    ChangeSplitterOrientation, CloseOtherTabs, MoveToOppositeGroup, NextSplitter, OpenInOppositeGroup,
    PreviousSplitter, SplitAndMoveDown, SplitAndMoveRight, SplitDown, SplitRight, Unsplit, UnsplitAll,
};

/// The names of the tabs in their panes, with the ones in front marked.
fn panes(this: &Entity<Workspace>, cx: &VisualTestContext) -> String {
    fn show(this: &Workspace, panes: &Panes) -> String {
        match panes {
            Panes::One(pane) => {
                let tabs = this.tabs(*pane).map(|index| {
                    let front = if this.front(*pane) == Some(index) { "*" } else { "" };
                    let name = this.documents.get(index).map_or("change".into(), |document| document.name());
                    format!("{front}{name}")
                });
                tabs.collect::<Vec<_>>().join(" ")
            }
            Panes::Two { down, parts, .. } => {
                format!("[{} {} {}]", show(this, &parts[0]), if *down { "/" } else { "|" }, show(this, &parts[1]))
            }
        }
    }
    this.read_with(cx, |this, _| show(this, &this.split.panes))
}

/// Runs a command as a key or menu would.
fn act(action: impl Action, cx: &mut VisualTestContext) {
    cx.dispatch_action(action);
    cx.run_until_parked();
}

fn texts(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<(String, bool)> {
    this.read_with(cx, |this, cx| {
        this.documents.iter().map(|d| (d.editor.read(cx).value().to_string(), d.dirty)).collect()
    })
}

#[gpui_kit::test]
fn a_file_on_both_sides_stays_the_same(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    this.update(cx, |this, cx| this.toggle_at(1, cx));
    cx.simulate_input("a");
    act(SplitRight, cx);
    assert_eq!(panes(&this, cx), "[*Program.cs | *Program.cs]");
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
    act(SplitRight, cx);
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
    act(SplitRight, cx);
    assert_eq!(panes(&this, cx), "[Program.cs *User.cs | *User.cs]");
    // It is unsaved, but still open on the other side.
    this.update_in(cx, |this, window, cx| this.close(1, window, cx));
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!(panes(&this, cx), "[*Program.cs | *User.cs]");
    // The right side becomes the only one.
    this.update_in(cx, |this, window, cx| this.close(0, window, cx));
    assert_eq!(panes(&this, cx), "*User.cs");
    assert_eq!(text(&this, cx), "xclass User;\n");
}

#[gpui_kit::test]
fn tabs_move_over_and_come_together_again(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    // Nothing would be left on its side.
    act(SplitAndMoveRight, cx);
    assert_eq!(panes(&this, cx), "*Program.cs");
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    act(SplitAndMoveRight, cx);
    assert_eq!(panes(&this, cx), "[*Program.cs | *User.cs]");

    // Files open on the side of the cursor, and where they are if they are open.
    open_file(&this, sample.path("App/App.csproj"), cx);
    assert_eq!(panes(&this, cx), "[*Program.cs | User.cs *App.csproj]");
    open_file(&this, sample.path("App/Program.cs"), cx);
    assert_eq!(panes(&this, cx), "[*Program.cs | User.cs *App.csproj]");

    act(OpenInOppositeGroup, cx);
    assert_eq!(panes(&this, cx), "[*Program.cs | User.cs App.csproj *Program.cs]");
    act(Unsplit, cx);
    assert_eq!(panes(&this, cx), "User.cs App.csproj *Program.cs");
}

#[gpui_kit::test]
fn a_renamed_file_stays_on_its_sides(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    act(SplitRight, cx);
    this.update_in(cx, |this, window, cx| this.rename_path(&sample.path("App/Models/User.cs"), "Person.cs", window, cx));
    cx.run_until_parked();
    assert_eq!(panes(&this, cx), "[Program.cs *Person.cs | *Person.cs]");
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
    act(SplitRight, cx);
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

#[gpui_kit::test]
fn splits_go_inside_splits(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    act(SplitRight, cx);
    act(SplitDown, cx);
    assert_eq!(panes(&this, cx), "[Program.cs *User.cs | [*User.cs / *User.cs]]");
    // What is typed in one is in all.
    cx.simulate_input("x");
    assert!(texts(&this, cx)[1..].iter().all(|(text, _)| text == "xclass User;\n"));
    open_file(&this, sample.path("App/App.csproj"), cx);
    act(SplitAndMoveDown, cx);
    assert_eq!(panes(&this, cx), "[Program.cs *User.cs | [*User.cs / [*User.cs / *App.csproj]]]");

    // The cursor goes round.
    let name = |cx: &VisualTestContext| {
        this.read_with(cx, |this, _| (this.documents[this.active].name(), this.pane(this.active)))
    };
    let start = name(cx);
    let mut seen = vec![start.1];
    for _ in 0..3 {
        act(NextSplitter, cx);
        seen.push(name(cx).1);
    }
    assert_eq!(seen, [3, 0, 1, 2]);
    act(NextSplitter, cx);
    assert_eq!(name(cx), start);
    act(PreviousSplitter, cx);
    assert_eq!(name(cx).1, 2);

    act(ChangeSplitterOrientation, cx);
    assert_eq!(panes(&this, cx), "[Program.cs *User.cs | [*User.cs / [*User.cs | *App.csproj]]]");
    act(MoveToOppositeGroup, cx);
    assert_eq!(panes(&this, cx), "[Program.cs *User.cs | [*User.cs / App.csproj *User.cs]]");
    act(Unsplit, cx);
    assert_eq!(panes(&this, cx), "[Program.cs *User.cs | App.csproj *User.cs]");
    act(CloseOtherTabs, cx);
    assert_eq!(panes(&this, cx), "[Program.cs *User.cs | *User.cs]");
    act(SplitDown, cx);
    act(UnsplitAll, cx);
    assert_eq!(panes(&this, cx), "Program.cs *User.cs");
}

/// Takes a tab with the mouse and lets it go somewhere: at a part of what is
/// there by then.
fn drag(tab: &'static str, to: &'static str, part: f32, cx: &mut VisualTestContext) {
    let none = Modifiers::default();
    let from = cx.debug_bounds(tab).unwrap_or_else(|| panic!("no {tab}")).center();
    cx.simulate_mouse_down(from, MouseButton::Left, none);
    cx.simulate_mouse_move(from + point(px(6.), px(0.)), MouseButton::Left, none);
    cx.run_until_parked();
    let bounds = cx.debug_bounds(to).unwrap_or_else(|| panic!("no {to}"));
    let there = point(bounds.left() + bounds.size.width * part, bounds.center().y);
    cx.simulate_mouse_move(there, MouseButton::Left, none);
    cx.simulate_mouse_up(there, MouseButton::Left, none);
    cx.run_until_parked();
}

#[gpui_kit::test]
fn tabs_are_dragged(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    for file in ["App/Program.cs", "App/Models/User.cs", "App/App.csproj"] {
        open_file(&this, sample.path(file), cx);
    }
    assert!(cx.debug_bounds("zone-0-Right").is_none(), "nothing is dragged yet");

    // Among the others.
    drag("tab-2", "tab-0", 0.2, cx);
    assert_eq!(panes(&this, cx), "*App.csproj Program.cs User.cs");
    drag("tab-0", "tab-1", 0.8, cx);
    assert_eq!(panes(&this, cx), "Program.cs *App.csproj User.cs");
    drag("tab-1", "tab-1", 0.8, cx);
    assert_eq!(panes(&this, cx), "Program.cs *App.csproj User.cs");

    // To the edges of an editor.
    drag("tab-2", "zone-0-Right", 0.5, cx);
    assert_eq!(panes(&this, cx), "[Program.cs *App.csproj | *User.cs]");
    assert!(cx.debug_bounds("zone-0-Right").is_none(), "the places are gone again");
    drag("tab-0", "zone-1-Top", 0.5, cx);
    assert_eq!(panes(&this, cx), "[*App.csproj | [*Program.cs / *User.cs]]");
    this.read_with(cx, |this, _| assert_eq!(this.documents[this.active].name(), "Program.cs"));

    // Into another pane, whose own goes away once it is empty.
    let at = |name: &str, cx: &VisualTestContext| {
        this.read_with(cx, |this, _| this.documents.iter().position(|d| d.name() == name).unwrap())
    };
    let tabs = ["tab-0", "tab-1", "tab-2"];
    drag(tabs[at("Program.cs", cx)], "zone-1-Middle", 0.5, cx);
    assert_eq!(panes(&this, cx), "[*App.csproj | User.cs *Program.cs]");
    drag(tabs[at("App.csproj", cx)], tabs[at("User.cs", cx)], 0.2, cx);
    assert_eq!(panes(&this, cx), "*App.csproj User.cs Program.cs");

    // The only tab of a pane has nothing to leave beside it.
    act(CloseOtherTabs, cx);
    drag("tab-0", "zone-1-Left", 0.5, cx);
    assert_eq!(panes(&this, cx), "*App.csproj");
}
