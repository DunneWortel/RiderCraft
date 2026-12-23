//! What ran, in the workspace.

use std::{collections::HashMap, path::Path, time::SystemTime};

use gpui_kit::{point, px};

use super::*;
use crate::coverage::{Count, Kind, Node, Report, State, key};

fn report(file: &Path) -> Report {
    let node = |kind, name: &str, covered, total, row: Option<usize>| Node {
        kind,
        name: name.into(),
        key: format!("{}/{name}", kind as usize),
        count: Count { covered, total },
        place: row.map(|row| (file.to_path_buf(), row)),
    };
    Report {
        nodes: vec![
            node(Kind::Solution, "Total", 1, 4, None),
            node(Kind::Module, "App", 1, 4, None),
            node(Kind::Namespace, "Shop", 1, 4, None),
            node(Kind::Type, "Cart", 1, 4, Some(0)),
            node(Kind::Method, "Add()", 1, 4, Some(2)),
        ],
        files: HashMap::from([(key(file), vec![(0, State::Covered), (2, State::Partly), (3, State::Uncovered)])]),
    }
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
        this.coverage.began = Some(SystemTime::now());
        this.show_coverage(report(&file), cx);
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
        assert_eq!(this.documents[0].editor.read(cx).cursor_position().line, 2);
    });

    // The marks stay with their lines.
    cx.simulate_keystrokes("enter");
    assert_eq!(marks(cx), [0, 3, 4]);

    // What the file became since was not measured.
    this.update(cx, |this, _| this.mark_coverage(0));
    assert_eq!(marks(cx), [0; 0]);

    this.update(cx, |this, cx| this.clear_coverage(cx));
    this.read_with(cx, |this, _| assert!(this.coverage.rows.is_empty()));
}
