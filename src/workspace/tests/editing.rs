//! Changing lines and selections with the keyboard.

use super::*;

fn select(this: &Entity<Workspace>, range: std::ops::Range<usize>, cx: &mut VisualTestContext) {
    this.update(cx, |this, cx| {
        this.documents[this.active].editor.update(cx, |editor, cx| editor.set_selected_range(range, cx))
    });
}

fn selected(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<std::ops::Range<usize>> {
    this.read_with(cx, |this, cx| {
        this.documents[this.active].editor.read(cx).selections().into_iter().map(|(range, _)| range).collect()
    })
}

#[gpui_kit::test]
fn lines_change_with_the_keyboard(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    select(&this, 1..1, cx);
    cx.simulate_keystrokes("ctrl-/");
    assert_eq!(text(&this, cx), "// one\ntwo\nthree\n");
    assert_eq!(selected(&this, cx), [8..8]);
    cx.simulate_keystrokes("alt-up");
    assert_eq!(text(&this, cx), "two\n// one\nthree\n");
    cx.simulate_keystrokes("ctrl-d");
    assert_eq!(text(&this, cx), "two\ntwo\n// one\nthree\n");
    // Each is one step to undo.
    for before in ["two\n// one\nthree\n", "// one\ntwo\nthree\n", "one\ntwo\nthree\n"] {
        cx.simulate_keystrokes("ctrl-z");
        assert_eq!(text(&this, cx), before);
    }
}

#[gpui_kit::test]
fn several_places_are_typed_in_at_once(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Program.cs", "cat cats cat\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    select(&this, 1..1, cx);
    cx.simulate_keystrokes("alt-> alt->");
    assert_eq!(selected(&this, cx), [9..12, 0..3]);
    cx.simulate_input("dog");
    assert_eq!(text(&this, cx), "dog cats dog\n");
}

#[gpui_kit::test]
fn a_selection_grows_and_shrinks_again(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Program.cs", "F(a + b);\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    select(&this, 2..2, cx);
    cx.simulate_keystrokes("alt-+ alt-+");
    assert_eq!(selected(&this, cx), [2..7]);
    cx.simulate_keystrokes("alt-_");
    assert_eq!(selected(&this, cx), [2..3]);
    cx.simulate_keystrokes("alt-_ alt-_");
    assert_eq!(selected(&this, cx), [2..2]);
}
