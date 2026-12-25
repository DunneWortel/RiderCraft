//! Versions of files that are kept beside the solution.

use super::*;
use crate::workspace::versions::{LocalHistory, PutLabel};

/// Opens the sample with a history, which tests otherwise go without.
fn open<'a>(sample: &Sample, cx: &'a mut TestAppContext) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let (this, cx) = sample.open(cx);
    this.update(cx, |this, cx| {
        this.versions.root = Some(sample.path("history"));
        this.load_versions(&sample.path("Sample.slnx"), cx);
    });
    cx.run_until_parked();
    (this, cx)
}

fn listed(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
    this.read_with(cx, |this, _| this.versions.list.iter().map(|version| version.why.clone()).collect())
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let at = cx.debug_bounds(selector).unwrap_or_else(|| panic!("no {selector}")).center();
    cx.simulate_click(at, Default::default());
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_saved_file_goes_back_whole_or_in_parts(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = open(&sample, cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_input("new ");
    cx.simulate_keystrokes("ctrl-end");
    cx.simulate_input("four");
    cx.simulate_keystrokes("ctrl-s");
    cx.run_until_parked();
    assert_eq!(sample.read("App/Program.cs"), "new one\ntwo\nthree\nfour");
    cx.dispatch_action(PutLabel);
    cx.run_until_parked();
    cx.simulate_input("half way");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.dispatch_action(LocalHistory);
    cx.run_until_parked();
    assert_eq!(listed(&this, cx), ["half way", "Saved", "Before it was saved"]);

    // Only the first line goes back.
    click("version-row-2", cx);
    assert!(this.read_with(cx, |this, _| this.comparing()));
    click("revert-part-0", cx);
    assert_eq!(sample.read("App/Program.cs"), "one\ntwo\nthree\nfour");
    // The rest follows, which leaves nothing to take back.
    this.update_in(cx, |this, window, cx| this.revert_to(None, window, cx));
    cx.run_until_parked();
    assert_eq!(sample.read("App/Program.cs"), "one\ntwo\nthree\n");
    assert!(cx.debug_bounds("revert-part-0").is_none());
    assert_eq!(listed(&this, cx).len(), 5);

    // In the editor it can be undone.
    open_file(&this, sample.path("App/Program.cs"), cx);
    assert!(!dirty(&this, cx));
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(text(&this, cx), "one\ntwo\nthree\nfour");
}

#[gpui_kit::test]
fn a_deleted_file_comes_back(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = open(&sample, cx);
    let models = sample.path("App/Models");
    this.update_in(cx, |this, window, cx| this.ask_delete(models.clone(), window, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Delete");
    cx.run_until_parked();
    assert!(!models.exists());

    this.update(cx, |this, cx| this.show_versions(sample.path("App"), cx));
    cx.run_until_parked();
    assert_eq!(listed(&this, cx), ["Deleted"]);
    click("version-row-0", cx);
    this.update_in(cx, |this, window, cx| this.revert_to(None, window, cx));
    cx.run_until_parked();
    assert_eq!(sample.read("App/Models/User.cs"), "class User;\n");
}

#[gpui_kit::test]
fn what_other_programs_change_is_kept(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = open(&sample, cx);
    let (old, new) = (sample.path("App/Program.cs"), sample.path("App/Main.cs"));
    open_file(&this, old.clone(), cx);
    sample.write("App/Program.cs", "theirs\n");
    switch_away_and_back(cx);
    assert_eq!(text(&this, cx), "theirs\n");
    // The history follows a new name.
    this.update_in(cx, |this, window, cx| this.relocate(&old, &new, window, cx)).unwrap();
    this.update(cx, |this, cx| this.show_versions(new.clone(), cx));
    cx.run_until_parked();
    assert_eq!(listed(&this, cx), ["Changed by another program", "Before another program changed it"]);

    // A file that is not open is written as it was.
    this.update_in(cx, |this, window, cx| this.forget(&new, window, cx));
    click("version-row-1", cx);
    this.update_in(cx, |this, window, cx| this.revert_to(Some(0), window, cx));
    cx.run_until_parked();
    assert_eq!(sample.read("App/Main.cs"), "one\ntwo\nthree\n");
    assert_eq!(listed(&this, cx)[0], "Reverted");
}
