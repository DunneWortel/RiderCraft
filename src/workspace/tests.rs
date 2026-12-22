//! The workspace in gpui's test platform, which has no real window.

use std::{
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
};

use gpui_kit::{Entity, SharedString, TestAppContext, VisualTestContext};

use super::Workspace;

/// A solution of one project in a folder of its own, removed at the end.
struct Sample(PathBuf);

impl Sample {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ridercraft-test-{}-{number}", std::process::id()));
        std::fs::create_dir_all(dir.join("App").join("Models")).unwrap();
        let sample = Self(dir);
        sample.write("Sample.slnx", r#"<Solution><Project Path="App/App.csproj" /></Solution>"#);
        sample.write("App/App.csproj", "<Project><OutputType>Exe</OutputType></Project>");
        sample.write("App/Program.cs", "one\ntwo\nthree\n");
        sample.write("App/Models/User.cs", "class User;\n");
        sample
    }

    fn path(&self, name: &str) -> PathBuf {
        name.split('/').fold(self.0.clone(), |path, part| path.join(part))
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    fn open<'a>(&self, cx: &'a mut TestAppContext) -> (Entity<Workspace>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::look::apply(cx);
            super::bind_keys(cx);
        });
        let target = self.path("Sample.slnx");
        let (this, cx) = cx.add_window_view(|window, cx| Workspace::new(Some(target), window, cx));
        cx.run_until_parked();
        (this, cx)
    }
}

impl Drop for Sample {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open_file(this: &Entity<Workspace>, path: PathBuf, cx: &mut VisualTestContext) {
    this.update_in(cx, |this, window, cx| this.open_file(&path, None, window, cx));
    cx.run_until_parked();
}

fn text(this: &Entity<Workspace>, cx: &VisualTestContext) -> String {
    this.read_with(cx, |this, cx| this.documents[this.active].editor.read(cx).value().to_string())
}

fn dirty(this: &Entity<Workspace>, cx: &VisualTestContext) -> bool {
    this.read_with(cx, |this, _| this.documents[this.active].dirty)
}

/// Leaves the window for another program and comes back.
fn switch_away_and_back(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
}

/// The names in the explorer, as far as it is unfolded.
fn rows(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<SharedString> {
    this.read_with(cx, |this, cx| {
        let tree = this.tree.read(cx);
        (0..).map_while(|i| tree.entry(i)).map(|entry| entry.item().label.clone()).collect()
    })
}

#[gpui_kit::test]
fn unchanged_files_follow_the_disk(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    this.update_in(cx, |this, window, cx| {
        let at = gpui_kit::component::input::Position::new(1, 2);
        this.documents[0].editor.update(cx, |editor, cx| editor.set_cursor_position(at, window, cx));
    });

    sample.write("App/Program.cs", "one\r\ntwo\r\nchanged\r\n");
    switch_away_and_back(cx);

    assert_eq!(text(&this, cx), "one\ntwo\nchanged\n");
    assert!(!dirty(&this, cx));
    this.read_with(cx, |this, cx| {
        assert!(this.documents[0].format.crlf);
        let at = this.documents[0].editor.read(cx).cursor_position();
        assert_eq!((at.line, at.character), (1, 2));
    });
}

#[gpui_kit::test]
fn a_conflict_keeps_the_version_you_choose(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_input("mine ");
    assert!(dirty(&this, cx));
    let mine = text(&this, cx);

    sample.write("App/Program.cs", "theirs\n");
    switch_away_and_back(cx);
    assert_eq!(text(&this, cx), mine, "unsaved work must survive");

    for (answer, disk, editor) in
        [("Cancel", "theirs\n", &mine[..]), ("Keep Mine", &mine, &mine)]
    {
        cx.simulate_keystrokes("secondary-s");
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        assert_eq!(sample.read("App/Program.cs"), disk, "{answer}");
        assert_eq!(text(&this, cx), editor, "{answer}");
    }
    assert!(!dirty(&this, cx));

    cx.simulate_input("more ");
    sample.write("App/Program.cs", "theirs again\n");
    cx.simulate_keystrokes("secondary-s");
    cx.simulate_prompt_answer("Load Theirs");
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "theirs again\n");
    assert_eq!(sample.read("App/Program.cs"), "theirs again\n");
    assert!(!dirty(&this, cx));
}

#[gpui_kit::test]
fn the_explorer_follows_the_disk(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    assert_eq!(rows(&this, cx), ["Sample", "App"]);
    this.update(cx, |this, cx| {
        this.tree.update(cx, |tree, cx| {
            tree.reveal_item(
                &super::id(&sample.path("App/Program.cs")),
                gpui_kit::ScrollStrategy::Top,
                cx,
            );
            tree.set_selected_index(Some(3), cx);
        });
    });
    assert_eq!(rows(&this, cx), ["Sample", "App", "Models", "Program.cs"]);

    sample.write("App/Extra.cs", "");
    switch_away_and_back(cx);
    assert_eq!(rows(&this, cx), ["Sample", "App", "Models", "Extra.cs", "Program.cs"]);
    this.read_with(cx, |this, cx| {
        assert_eq!(this.tree.read(cx).selected_item().unwrap().label, "Program.cs");
    });

    std::fs::remove_file(sample.path("App/Extra.cs")).unwrap();
    switch_away_and_back(cx);
    assert_eq!(rows(&this, cx), ["Sample", "App", "Models", "Program.cs"]);
}
