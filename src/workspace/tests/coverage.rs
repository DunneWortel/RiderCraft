//! What ran, in the workspace.

use std::{
    path::Path,
    time::{Duration, SystemTime},
};

use gpui_kit::{point, px};

use super::*;
use crate::coverage::Measured;

const ADD: [&str; 4] = ["App", "Shop", "Cart", "Add()"];

fn measured(file: &Path) -> Measured {
    Measured::of(&[(file, ADD, 0, true), (file, ADD, 2, true), (file, ADD, 3, false)])
}

fn total(this: &Entity<Workspace>, cx: &VisualTestContext) -> Option<(usize, usize)> {
    this.read_with(cx, |this, _| this.coverage.rows.first().map(|node| (node.count.covered, node.count.total)))
}

#[gpui_kit::test]
fn what_ran_is_listed_and_marked(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Cart.cs", "a\nb\nc\nd\n");
    sample.write("App/Later.cs", "a\n");
    let (this, cx) = sample.open(cx);
    let file = sample.path("App/Cart.cs");
    let marks = |cx: &mut VisualTestContext| {
        this.read_with(cx, |this, _| this.documents[0].page.covered().iter().map(|(row, _)| *row).collect::<Vec<_>>())
    };
    open_file(&this, file.clone(), cx);
    this.update(cx, |this, cx| {
        this.show_coverage(measured(&file), SystemTime::now(), cx);
        assert!(this.panel == Some(Panel::Coverage));
    });
    cx.run_until_parked();
    assert_eq!(marks(cx), [0, 2, 3]);

    // Types come folded, and open with a click on their arrow.
    assert!(cx.debug_bounds("coverage-row-3").is_some());
    assert!(cx.debug_bounds("coverage-row-4").is_none());
    let row = cx.debug_bounds("coverage-row-3").unwrap();
    let arrow = point(row.left() + px(12. + 18. * 3. + 8.), row.center().y);
    cx.simulate_click(arrow, Default::default());
    cx.run_until_parked();
    let method = cx.debug_bounds("coverage-row-4").expect("the method shows");
    cx.simulate_click(method.center(), Default::default());
    cx.run_until_parked();
    this.read_with(cx, |this, cx| {
        assert_eq!(this.documents[0].editor.read(cx).cursor_position().line, 0);
    });

    // The marks stay with their lines.
    cx.simulate_keystrokes("enter");
    assert_eq!(marks(cx), [1, 3, 4]);

    // What the file became since was not measured.
    this.update(cx, |this, _| this.mark_coverage(0));
    assert_eq!(marks(cx), [0; 0]);

    this.update(cx, |this, cx| this.clear_coverage(cx));
    this.read_with(cx, |this, _| assert!(this.coverage.rows.is_empty()));
}

#[gpui_kit::test]
fn patterns_say_what_counts(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Cart.cs", "a\nb\nc\nd\n");
    let (this, cx) = sample.open(cx);
    let file = sample.path("App/Cart.cs");
    open_file(&this, file.clone(), cx);
    let other = ["App", "Shop.Data", "Table", "Read()"];
    let all = [(&*file, ADD, 0, true), (&*file, ADD, 2, false), (&*file, other, 3, true)];
    this.update(cx, |this, cx| this.show_coverage(Measured::of(&all), SystemTime::now(), cx));
    cx.run_until_parked();
    assert_eq!(total(&this, cx), Some((2, 3)));

    // Typed in the settings.
    this.update_in(cx, |this, window, cx| this.show_settings_page(crate::workspace::preferences::COVERAGE, window, cx));
    cx.run_until_parked();
    let page = this.read_with(cx, |this, _| this.preferences.upgrade().unwrap());
    page.update_in(cx, |page, window, cx| {
        assert_eq!(page.section(), "Code Coverage");
        page.type_text(1, "namespace:Shop.Data", window, cx);
    });
    cx.run_until_parked();
    page.update_in(cx, |page, window, cx| page.save(window, cx));
    cx.run_until_parked();
    assert_eq!(total(&this, cx), Some((1, 2)));
    let marks = |cx: &VisualTestContext| this.read_with(cx, |this, _| this.documents[0].page.covered().len());
    assert_eq!(marks(cx), 2);

    // The menu takes a pattern away, and adds one.
    this.update(cx, |this, cx| {
        this.filter_coverage(false, "namespace:Shop.Data", cx);
        this.filter_coverage(true, "type:Shop.Data.Table", cx);
    });
    assert_eq!(total(&this, cx), Some((1, 1)));
    this.read_with(cx, |_, cx| {
        let settings = crate::settings::Settings::of(cx);
        assert_eq!((&*settings.coverage_only, &*settings.coverage_leave), ("type:Shop.Data.Table", ""));
    });
    this.update(cx, |this, cx| this.filter_coverage(true, "Nothing", cx));
    this.update(cx, |this, cx| this.filter_coverage(true, "type:Shop.Data.Table", cx));
    assert_eq!(total(&this, cx), None);
}

#[gpui_kit::test]
fn results_are_exported_opened_and_merged(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Cart.cs", "a\nb\nc\nd\n");
    let (this, cx) = sample.open(cx);
    cx.executor().allow_parking();
    let file = sample.path("App/Cart.cs");
    let export = |cx: &mut VisualTestContext, page: bool, name: &str| {
        let path = sample.path(name);
        match page {
            true => cx.dispatch_action(crate::workspace::ExportCoveragePage),
            false => cx.dispatch_action(crate::workspace::ExportCobertura),
        }
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(path));
        cx.run_until_parked();
        std::fs::read_to_string(sample.path(name)).unwrap()
    };
    let open = |cx: &mut VisualTestContext, names: &[&str]| {
        let paths = names.iter().map(|name| sample.path(name)).collect();
        cx.dispatch_action(crate::workspace::OpenCoverage);
        cx.run_until_parked();
        cx.simulate_path_prompt_response(|options| {
            assert!(options.multiple);
            Some(paths)
        });
        cx.run_until_parked();
    };
    cx.dispatch_action(crate::workspace::ExportCobertura);
    assert_eq!(status(&this, cx), "There is no coverage to export");

    let now = SystemTime::now() + Duration::from_secs(60);
    this.update(cx, |this, cx| this.show_coverage(measured(&file), now, cx));
    assert!(export(cx, false, "one.xml").contains(r#"<line number="4" hits="0""#));
    assert!(export(cx, true, "one.html").contains(r#"class="u"><s>    4</s> d"#));
    // Another run, of the last line and of one more.
    let two = Measured::of(&[(&file, ADD, 3, true), (&file, ADD, 1, false)]);
    this.update(cx, |this, cx| this.show_coverage(two, now, cx));
    export(cx, false, "two.xml");
    sample.write("bad.xml", "nothing");

    // Each replaces what there was, but those opened at once come together.
    open(cx, &["one.xml"]);
    assert_eq!(total(&this, cx), Some((2, 3)));
    open(cx, &["one.xml", "two.xml", "bad.xml"]);
    assert_eq!(total(&this, cx), Some((3, 4)));
    assert_eq!(status(&this, cx), "2 of 3 files with coverage opened");
    this.read_with(cx, |this, _| assert_eq!(this.notices.list[0].title, "No coverage"));

    // Unless they are to be added.
    open(cx, &["one.xml"]);
    let merge = cx.debug_bounds("cover-merge").unwrap().center();
    cx.simulate_click(merge, Default::default());
    open(cx, &["two.xml"]);
    assert_eq!(total(&this, cx), Some((3, 4)));
}
