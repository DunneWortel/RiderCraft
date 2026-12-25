//! What a program has in memory, in the workspace.

use super::*;
use crate::{snapshot::sample, workspace::{Panel, TakeSnapshot}};

fn press(name: &'static str, count: usize, cx: &mut VisualTestContext) {
    let position = cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}")).center();
    let (modifiers, button) = (Default::default(), gpui_kit::MouseButton::Left);
    for click_count in 1..=count {
        cx.simulate_event(gpui_kit::MouseDownEvent { position, modifiers, button, click_count, first_mouse: false });
        cx.simulate_event(gpui_kit::MouseUpEvent { position, modifiers, button, click_count });
    }
    cx.run_until_parked();
}

#[gpui_kit::test]
fn snapshots_say_what_grew_and_what_keeps_it(cx: &mut TestAppContext) {
    let project = Sample::new();
    let (this, cx) = project.open(cx);
    this.update(cx, |this, cx| this.show_snapshot("App".into(), sample(2), cx));
    cx.run_until_parked();
    let text = |cx: &mut VisualTestContext| this.read_with(cx, |this, _| this.snapshots.text());
    assert_eq!(text(cx), ["Shop.Cache 1 +0 100 +0 110", "Shop.Customer 1 +0 50 +0 50", "Shop.Order 2 +0 20 +0 20"]);

    // The next one of the same program is compared with it.
    this.update(cx, |this, cx| {
        this.show_snapshot("App".into(), sample(30), cx);
        assert!(this.panel == Some(Panel::Profiler) && this.has_profile());
    });
    cx.run_until_parked();
    assert_eq!(text(cx)[1], "Shop.Order 30 +28 300 +280 300");

    press("snapshot-kind-1", 2, cx);
    let tree = |cx: &mut VisualTestContext| this.read_with(cx, |this, _| this.snapshots.tree());
    assert_eq!(tree(cx), ["Shop.Order", " [Local variable or register]", " Shop.Cache"]);
    press("snapshot-object-1", 1, cx);
    let whole = ["Shop.Order", " Shop.Cache", "  [Static field Shop.Program.Cache]", "  [GC handle]"];
    assert_eq!(tree(cx), whole);
    press("snapshot-line-1", 1, cx);
    assert_eq!(tree(cx), whole[..2]);
    press("snapshot-line-1", 1, cx);
    assert_eq!(tree(cx), whole);

    this.update(cx, |this, cx| this.clear_profile(cx));
    this.read_with(cx, |this, _| assert!(!this.has_profile()));
}

#[gpui_kit::test]
fn a_process_that_is_gone_has_no_snapshot(cx: &mut TestAppContext) {
    let project = Sample::new();
    let (this, cx) = project.open(cx);
    cx.executor().allow_parking();
    this.update(cx, |this, cx| this.snapshot_of("Gone".into(), u32::MAX - 1, cx));
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while this.read_with(cx, |this, _| this.has_profile()) && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(20));
        cx.run_until_parked();
    }
    this.read_with(cx, |this, _| assert!(!this.has_profile()));
    // Now it asks for a program.
    cx.dispatch_action(TakeSnapshot);
    cx.run_until_parked();
    assert!(cx.update(|window, cx| gpui_kit::component::WindowExt::has_active_dialog(window, cx)));
}
