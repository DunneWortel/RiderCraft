//! What the explorer does with files.

use super::*;
use crate::{files::Kind, workspace::files::Row};

#[gpui_kit::test]
fn a_new_class_opens_with_the_cursor_inside(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let dir = sample.path("App/Models");
    this.update_in(cx, |this, window, cx| this.create(Kind::Class, "Data/Order", &dir, window, cx));
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "namespace App.Models.Data;\n\npublic class Order\n{\n}\n");
    cx.simulate_input("x");
    assert_eq!(text(&this, cx), "namespace App.Models.Data;\n\npublic class Order\n{x\n}\n");
    assert!(sample.path("App/Models/Data/Order.cs").exists());

    // A second one of that name would replace it.
    this.update_in(cx, |this, window, cx| this.create(Kind::Class, "Order.cs", &dir.join("Data"), window, cx));
    this.read_with(cx, |this, _| assert_eq!(this.notices.list[0].title, "No class was added"));
}

#[gpui_kit::test]
fn tabs_and_breakpoints_follow_a_renamed_folder(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    this.update_in(cx, |this, window, cx| this.activate(0, window, cx));
    cx.simulate_input("// ");
    this.update(cx, |this, cx| this.toggle_at(0, cx));
    this.update_in(cx, |this, window, cx| this.rename_path(&sample.path("App/Models"), "Data", window, cx));
    cx.run_until_parked();

    let new = sample.path("App/Data/User.cs");
    assert_eq!(sample.read("App/Data/User.cs"), "// class User;\n");
    assert!(!sample.path("App/Models").exists());
    this.read_with(cx, |this, _| {
        let open: Vec<_> = this.documents.iter().map(|d| d.path.clone()).collect();
        assert_eq!(open, [new.clone(), sample.path("App/Program.cs")]);
        assert_eq!(this.active, 0);
        assert_eq!(this.debugger.marks.borrow().files[&new].len(), 1);
    });
}

#[gpui_kit::test]
fn the_solution_follows_a_renamed_project(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    this.update_in(cx, |this, window, cx| this.rename_path(&sample.path("App/App.csproj"), "Shop.csproj", window, cx));
    cx.run_until_parked();
    assert_eq!(sample.read("Sample.slnx"), r#"<Solution><Project Path="App/Shop.csproj" /></Solution>"#);
    assert_eq!(rows(&this, cx), ["Sample", "Shop"]);
    this.update_in(cx, |this, window, cx| this.rename_path(&sample.path("App"), "Main", window, cx));
    cx.run_until_parked();
    assert_eq!(sample.read("Sample.slnx"), r#"<Solution><Project Path="Main/Shop.csproj" /></Solution>"#);
    this.read_with(cx, |this, _| {
        assert_eq!(this.scan.as_ref().unwrap().runnable[this.startup].path, sample.path("Main/Shop.csproj"));
    });
}

#[gpui_kit::test]
fn deleting_closes_the_tabs(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    let tree = this.read_with(cx, |this, _| this.tree.clone());
    tree.update_in(cx, |tree, window, cx| {
        tree.set_selected_index(Some(1), cx);
        tree.focus(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("right down down down enter");
    cx.run_until_parked();
    assert_eq!(text(&this, cx), sample.read("App/Program.cs"));
    tree.update_in(cx, |tree, window, cx| tree.focus(window, cx));
    cx.simulate_keystrokes("up delete");
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(sample.path("App/Models").exists());

    cx.simulate_keystrokes("delete");
    cx.simulate_prompt_answer("Delete");
    cx.run_until_parked();
    assert!(!sample.path("App/Models").exists());
    this.read_with(cx, |this, _| assert_eq!(this.documents.len(), 1));
    assert_eq!(rows(&this, cx), ["Sample", "App", "Dependencies", "Program.cs"]);
}

#[gpui_kit::test]
fn rows_are_told_apart(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let project = sample.path("App/App.csproj");
    this.read_with(cx, |this, _| {
        let need = this.row(&format!("project:{}:Core", project.display()), false);
        let (kind, name) = ("project".into(), Some("Core".into()));
        assert_eq!(need, Some(Row::Need { kind, project: project.clone(), name }));
        assert_eq!(this.row("folder:src/tools/", true), Some(Row::Group("src/tools".into())));
        assert_eq!(this.row(&project.to_string_lossy(), true), Some(Row::Project(project.clone())));
        // In the Files tab it is a file.
        assert_eq!(this.row(&project.to_string_lossy(), false), Some(Row::File(project.clone())));
    });
}
