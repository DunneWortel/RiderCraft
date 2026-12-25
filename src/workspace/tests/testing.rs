//! Tests that are found in the code.

use super::*;

const CODE: &str = "namespace N;\nclass A\n{\n    [Fact]\n    void One() { }\n\n    [Theory]\n    void Two(int a) { }\n    class I { [Fact] void Three() { } }\n}\n";

#[gpui_kit::test]
fn tests_are_listed_before_they_run(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Tests.cs", CODE);
    let (this, cx) = sample.open(cx);
    let all = ["N.A: 2 not run", "One: ", "Two: ", "N.A+I: 1 not run", "Three: "];
    assert_eq!(test_rows(&this, cx), all);

    // A class that is chosen has those that ran and those that did not.
    this.update(cx, |this, _| {
        let key = this.tests.rows[0].key.clone();
        this.tests.select(key);
    });
    let results = [("N.A", "Two(a: 1)", "Passed", ""), ("N.A", "Two(a: 2)", "Passed", "")];
    finish_run(&this, &sample, true, &results, cx);
    let rows = ["N.A: 2 passed, 1 not run", "One: ", "Two(a: 1): 0 ms", "Two(a: 2): 0 ms", "N.A+I: 1 not run", "Three: "];
    assert_eq!(test_rows(&this, cx), rows);
    let chosen = this.read_with(cx, |this, _| this.tests.chosen());
    assert!(chosen.contains(&("N.A".into(), "One".into())) && chosen.contains(&("N.A".into(), "Two".into())));

    // Going to a test that did not run opens the code.
    this.update_in(cx, |this, window, cx| {
        let key = this.tests.rows[1].key.clone();
        this.tests.select(key);
        this.open_failure(window, cx);
    });
    cx.run_until_parked();
    this.read_with(cx, |this, cx| {
        let document = &this.documents[this.active];
        assert_eq!(document.path, sample.path("App/Tests.cs"));
        assert_eq!(document.editor.read(cx).cursor_position().line, 4);
    });
}

#[gpui_kit::test]
fn tests_are_known_beside_the_code(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Tests.cs", CODE);
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Tests.cs"), cx);
    let at = |row, named, cx: &VisualTestContext| {
        let tests = this.read_with(cx, |this, _| this.tests_at(row, named));
        tests.into_iter().map(|(class, method)| format!("{class}.{method}")).collect::<Vec<_>>()
    };
    let all = ["N.A.One", "N.A.Two", "N.A+I.Three"];
    assert_eq!(at(1, true, cx), all);
    assert_eq!(at(4, true, cx), ["N.A.One"]);
    assert!(at(3, true, cx).is_empty());
    assert_eq!(at(3, false, cx), ["N.A.One"]);
    assert_eq!(at(5, false, cx), all);
    assert!(at(0, false, cx).is_empty());

    // What is typed counts at once, before it is saved.
    this.update_in(cx, |this, window, cx| {
        let new = CODE.replace("    [Theory]\n    void Two(int a) { }\n", "    [Test]\n    void New() { }\n    [Test]\n    void Newer() { }\n");
        this.documents[this.active].editor.update(cx, |editor, cx| editor.replace_all(new, window, cx));
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(at(9, true, cx), ["N.A.Newer"]);
    assert_eq!(test_rows(&this, cx)[0], "N.A: 3 not run");

    // And what another program writes, once the window is used again.
    sample.write("App/More.cs", "class More { [Test] void Some() { } }\n");
    switch_away_and_back(cx);
    assert!(test_rows(&this, cx).contains(&"More: 1 not run".to_string()));
}
