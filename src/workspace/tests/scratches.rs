//! Scratch files, kept in a folder of the test's own.

use gpui_kit::{KeyDownEvent, KeyUpEvent, Keystroke};

use super::terminal::{screen, until};
use super::*;
use crate::workspace::{
    files::Row,
    scratches::{NewScratch, RunScratch},
};

fn open<'a>(sample: &Sample, cx: &'a mut TestAppContext) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let (this, cx) = sample.open(cx);
    this.update(cx, |this, cx| {
        this.scratches.root = Some(sample.path("scratches"));
        this.list_scratches(cx);
    });
    cx.run_until_parked();
    (this, cx)
}

/// Opens or closes what is in the explorer's row with that name.
fn unfold(this: &Entity<Workspace>, name: &str, cx: &mut VisualTestContext) {
    let at = rows(this, cx).iter().position(|row| row == name).unwrap_or_else(|| panic!("no {name}"));
    this.update_in(cx, |this, window, cx| {
        this.tree.update(cx, |tree, cx| {
            tree.set_selected_index(Some(at), cx);
            tree.focus(window, cx);
        })
    });
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
}

#[gpui_kit::test]
fn scratches_are_made_renamed_and_deleted(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = open(&sample, cx);
    // Without a choice it is C#.
    cx.dispatch_action(NewScratch);
    cx.run_until_parked();
    // The first button has the focus, and buttons wait for the key to come up.
    let keystroke = Keystroke::parse("enter").unwrap();
    cx.simulate_event(KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false });
    cx.simulate_event(KeyUpEvent { keystroke });
    cx.run_until_parked();
    assert!(sample.path("scratches/scratch.cs").is_file());

    let file = sample.path("App/Program.cs");
    open_file(&this, file, cx);
    cx.simulate_keystrokes("secondary-a secondary-alt-shift-insert");
    cx.run_until_parked();
    let at = cx.debug_bounds("scratch-json").unwrap().center();
    cx.simulate_click(at, Default::default());
    cx.run_until_parked();
    let made = sample.path("scratches/scratch.json");
    assert_eq!(this.read_with(cx, |this, _| this.documents[this.active].path.clone()), made);
    let text = std::fs::read_to_string(&made).unwrap();
    assert_eq!(text.replace("\r\n", "\n"), "one\ntwo\nthree\n");

    unfold(&this, "Scratches and Consoles", cx);
    let all = rows(&this, cx);
    assert_eq!(all[all.len() - 3..], ["Scratches and Consoles", "scratch.cs", "scratch.json"]);

    // Once unfolded they stay so.
    this.update_in(cx, |this, window, cx| this.rename_path(&made, "try.json", window, cx));
    cx.run_until_parked();
    assert_eq!(rows(&this, cx).last().unwrap(), "try.json");
    assert!(this.read_with(cx, |this, _| this.documents.iter().any(|d| d.path == sample.path("scratches/try.json"))));
    this.update_in(cx, |this, window, cx| this.delete_path(sample.path("scratches/try.json"), window, cx));
    cx.run_until_parked();
    assert_eq!(rows(&this, cx).last().unwrap(), "scratch.cs");
    assert!(this.read_with(cx, |this, _| this.row("scratches", true)) == Some(Row::Scratches));
}

#[gpui_kit::test]
fn only_scratches_of_code_run(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = open(&sample, cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.dispatch_action(RunScratch);
    assert_eq!(status(&this, cx), "Only scratch files of C# and F# can be run");
    this.read_with(cx, |this, _| {
        assert!(this.is_scratch_to_run(&sample.path("scratches/a.cs")));
        assert!(!this.is_scratch_to_run(&sample.path("scratches/a.json")));
    });
}

/// Needs the .NET SDK, 10 or later.
#[gpui_kit::test]
#[ignore]
fn a_scratch_of_csharp_runs(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let sample = Sample::new();
    let (this, cx) = open(&sample, cx);
    this.update_in(cx, |this, window, cx| this.new_scratch("cs", window, cx));
    cx.simulate_input("System.Console.WriteLine(6 * 7);");
    cx.dispatch_action(RunScratch);
    let view = this.read_with(cx, |this, _| this.runs.list[0].view.clone());
    // What was typed is saved first.
    until(cx, |cx| !this.read_with(cx, |this, _| this.runs.list[0].live));
    let shown = screen(&view, cx);
    assert!(shown.contains("42") && shown.contains("exit code 0"), "{shown}");
    // Its tab runs it again, not the configuration that is chosen.
    this.update_in(cx, |this, window, cx| this.run_again(window, cx));
    until(cx, |cx| !this.read_with(cx, |this, _| this.runs.list[0].live));
    let again = this.read_with(cx, |this, _| this.runs.list[0].view.clone());
    assert!(again != view && screen(&again, cx).contains("42"));
    assert_eq!(this.read_with(cx, |this, _| this.runs.list.len()), 1);
}
