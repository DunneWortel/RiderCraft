//! Lines that are marked to come back to.

use super::*;
use crate::workspace::bookmarks::{DescribeBookmark, GoToBookmark1, ShowBookmarks, ToggleBookmark1};
use std::path::Path;

/// Row and number of a file's marks.
fn marks(this: &Entity<Workspace>, path: &Path, cx: &VisualTestContext) -> Vec<(usize, Option<u8>)> {
    this.read_with(cx, |this, _| this.bookmarks.of(path).iter().map(|mark| (mark.row, mark.digit)).collect())
}

fn at(this: &Entity<Workspace>, cx: &VisualTestContext) -> (PathBuf, u32) {
    this.read_with(cx, |this, cx| {
        let document = &this.documents[this.active];
        (document.path.clone(), document.editor.read(cx).cursor_position().line)
    })
}

#[gpui_kit::test]
fn bookmarks_stay_with_their_line_and_lead_back(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let (program, user) = (sample.path("App/Program.cs"), sample.path("App/Models/User.cs"));
    open_file(&this, user.clone(), cx);
    cx.simulate_keystrokes("ctrl-k ctrl-k");
    open_file(&this, program.clone(), cx);
    cx.simulate_keystrokes("down down");
    cx.dispatch_action(ToggleBookmark1);
    assert_eq!(marks(&this, &program, cx), [(2, Some(1))]);

    // A line above moves it down.
    cx.simulate_keystrokes("up enter");
    assert_eq!(marks(&this, &program, cx), [(3, Some(1))]);
    cx.simulate_keystrokes("ctrl-k ctrl-n ctrl-k ctrl-n");
    assert_eq!(at(&this, cx), (user.clone(), 0));
    cx.dispatch_action(GoToBookmark1);
    assert_eq!(at(&this, cx), (program.clone(), 3));
    cx.simulate_keystrokes("ctrl-k ctrl-p");
    assert_eq!(at(&this, cx), (user.clone(), 0));

    // The list leads there too.
    cx.dispatch_action(ShowBookmarks);
    let row = cx.debug_bounds("bookmark-row-1").unwrap();
    cx.simulate_click(row.center(), Default::default());
    cx.run_until_parked();
    assert_eq!(at(&this, cx), (program.clone(), 3));
    cx.simulate_keystrokes("ctrl-k ctrl-k");
    assert!(marks(&this, &program, cx).is_empty());
}

#[gpui_kit::test]
fn bookmarks_follow_changes_from_outside_and_files(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let program = sample.path("App/Program.cs");
    open_file(&this, program.clone(), cx);
    cx.simulate_keystrokes("down ctrl-k ctrl-k");
    sample.write("App/Program.cs", "new\nnew\none\ntwo\n");
    switch_away_and_back(cx);
    assert_eq!(marks(&this, &program, cx), [(3, None)]);

    this.update_in(cx, |this, window, cx| this.rename_path(&program, "Main.cs", window, cx));
    cx.run_until_parked();
    let main = sample.path("App/Main.cs");
    assert_eq!(marks(&this, &main, cx), [(3, None)]);
    this.update_in(cx, |this, window, cx| this.forget(&main, window, cx));
    this.read_with(cx, |this, _| assert!(this.bookmarks.is_empty()));
}

#[gpui_kit::test]
fn a_bookmark_can_be_described(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.dispatch_action(DescribeBookmark);
    cx.simulate_input("Start here");
    cx.simulate_keystrokes("enter");
    this.read_with(cx, |this, _| {
        let (_, mark) = &this.bookmarks.list()[0];
        assert_eq!((mark.about.as_str(), mark.text.as_str()), ("Start here", "one"));
    });
}
