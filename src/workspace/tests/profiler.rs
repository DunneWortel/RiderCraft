//! Where a program spent its time, in the workspace.

use gpui_kit::{point, px};

use super::*;
use crate::{
    profiler::{Method, Trace},
    workspace::Panel,
};

fn method(space: &str, name: &str) -> Method {
    Method { space: space.into(), name: name.into(), ..Default::default() }
}

fn trace() -> Trace {
    Trace {
        methods: vec![
            method("Shop.Program", "Main"),
            method("Shop.Cart", "Add"),
            method("Shop.Cart", "Pay"),
            method("System.Threading.Thread", "SleepInternal"),
        ],
        times: vec![
            (1, vec![0, 1], true, 7_000_000),
            (1, vec![0, 2], true, 3_000_000),
            (1, vec![0, 3], false, 90_000_000),
        ],
    }
}

#[gpui_kit::test]
fn time_is_listed_by_calls_and_by_methods(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    this.update(cx, |this, cx| {
        assert!(!this.has_profile());
        this.show_profile("App".into(), trace(), cx);
        assert!(this.panel == Some(Panel::Profiler) && this.has_profile());
    });
    cx.run_until_parked();
    let shown = |cx: &mut VisualTestContext| {
        this.read_with(cx, |this, _| {
            let profiler = &this.profiler;
            let nodes = if profiler.flat { &profiler.report.spots } else { &profiler.report.nodes };
            profiler.rows.iter().map(|row| nodes[row.at].name.clone()).collect::<Vec<_>>()
        })
    };
    // Open down to where the time splits up, without the waiting.
    let all = ["Main thread (1)", "Program.Main", "Cart.Add", "Cart.Pay"];
    assert_eq!(shown(cx), all);

    let row = cx.debug_bounds("profile-row-1").unwrap();
    let arrow = point(row.left() + px(12. + 12. + 8.), row.center().y);
    cx.simulate_click(arrow, Default::default());
    cx.run_until_parked();
    assert_eq!(shown(cx), all[..2]);
    cx.simulate_click(arrow, Default::default());
    cx.run_until_parked();
    assert_eq!(shown(cx), all);

    // Nothing says where its source is.
    let row = cx.debug_bounds("profile-row-2").unwrap();
    for count in [1, 2] {
        let modifiers = Default::default();
        let (position, button) = (row.center(), gpui_kit::MouseButton::Left);
        cx.simulate_event(gpui_kit::MouseDownEvent { position, modifiers, button, click_count: count, first_mouse: false });
        cx.simulate_event(gpui_kit::MouseUpEvent { position, modifiers, button, click_count: count });
    }
    cx.run_until_parked();
    assert!(status(&this, cx).contains("Cart.Add"), "{}", status(&this, cx));

    let click = |cx: &mut VisualTestContext, change: fn(&mut crate::workspace::Workspace)| {
        this.update(cx, |this, cx| {
            change(this);
            cx.notify();
        });
        cx.run_until_parked();
    };
    click(cx, |this| this.profiler.turn(true));
    assert_eq!(shown(cx), ["Cart.Add", "Cart.Pay", "Program.Main"]);
    click(cx, |this| this.profiler.count_waiting(true));
    assert_eq!(shown(cx)[0], "Thread.SleepInternal");

    this.update(cx, |this, cx| this.clear_profile(cx));
    this.read_with(cx, |this, _| assert!(!this.has_profile() && this.profiler.rows.is_empty()));
}

#[gpui_kit::test]
fn a_process_that_is_gone_is_not_measured(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    cx.executor().allow_parking();
    this.update(cx, |this, cx| {
        this.measure("Gone".into(), u32::MAX - 1, false, cx);
        assert!(this.has_profile());
    });
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while this.read_with(cx, |this, _| this.has_profile()) && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(20));
        cx.run_until_parked();
    }
    this.read_with(cx, |this, _| {
        assert!(!this.has_profile());
        assert!(!this.status.contains("was profiled"));
    });
}
