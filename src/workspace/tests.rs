//! The workspace in gpui's test platform, which has no real window.

use crate::workspace::{View, graph::Change, tables::{parents, sorted_modules}};
use std::{
    path::PathBuf,
    time::Duration,
    sync::atomic::{AtomicU32, Ordering},
};

use futures::FutureExt as _;
use gpui_kit::component::WindowExt as _;
use gpui_kit::{AppContext as _, Entity, SharedString, TestAppContext, VisualTestContext};

use serde_json::{Value, json};

use super::{Level, Notice, Panel, Workspace};
use crate::settings::Group;
use crate::{
    debug,
    lsp::{self, Client},
};

mod analysis;
mod build;
mod bookmarks;
mod configurations;
mod coverage;
mod database;
mod docker;
mod editing;
mod files;
mod git;
mod http;
mod hierarchy;
mod languages;
mod packages;
mod plugins;
mod profiler;
mod snapshots;
mod publish;
mod refactor;
mod search;
mod settings;
mod snippets;
mod sources;
mod split;
mod terminal;
mod testing;
mod scratches;
mod versions;

/// What a project targets that is built with the SDK that is there.
const TARGET: &str = "<TargetFramework>net$(BundledNETCoreAppTargetFrameworkVersion)</TargetFramework>";

/// A solution of one project in a folder of its own, removed at the end.
struct Sample(PathBuf);

impl Sample {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ridercraft-test-{}-{number}", std::process::id()));
        // What a program with the same id left behind.
        let _ = std::fs::remove_dir_all(&dir);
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
        self.open_as("Sample.slnx", cx)
    }

    fn open_as<'a>(
        &self,
        name: &str,
        cx: &'a mut TestAppContext,
    ) -> (Entity<Workspace>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::look::apply(cx);
        });
        let target = self.path(name);
        let opened = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| Workspace::new(Some(target), window, cx))
            })
        });
        cx.run_until_parked();
        let (window, this) = opened.now_or_never().expect("the window opened").unwrap();
        let cx = VisualTestContext::from_window(window, cx).into_mut();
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

/// What an Unreal editor says that was started with this.
fn unreal_editor(this: &Entity<Workspace>, cx: &VisualTestContext) -> std::net::TcpStream {
    let mut launch = crate::debug::Launch { native: true, ..Default::default() };
    this.read_with(cx, |this, _| super::editor::invite(this.unreal.listener.as_deref(), &mut launch));
    let port = &launch.env.iter().find(|(name, _)| name == "RIDERCRAFT_LINK").unwrap().1;
    std::net::TcpStream::connect(("127.0.0.1", port.parse().unwrap())).unwrap()
}

/// Waits for what comes from outside.
fn wait_for(this: &Entity<Workspace>, cx: &mut VisualTestContext, done: impl Fn(&Workspace) -> bool) {
    for _ in 0..200 {
        cx.run_until_parked();
        if this.read_with(cx, |this, _| done(this)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("it did not come: {}", this.read_with(cx, |this, _| this.status.clone()));
}

#[gpui_kit::test]
fn an_unreal_editor_is_linked(cx: &mut TestAppContext) {
    use std::io::{BufRead as _, BufReader, Write as _};
    cx.executor().allow_parking();
    let sample = Sample::new();
    std::fs::create_dir_all(sample.path("Source/Game")).unwrap();
    std::fs::create_dir_all(sample.path("Saved/Logs")).unwrap();
    sample.write("Game.uproject", r#"{"EngineAssociation": "0.1", "Modules": [{"Name": "Game"}]}"#);
    sample.write("Source/Game/Door.h", "\nclass ADoor : public AActor\n{\n};\n");
    sample.write("Saved/Logs/Game.log", "LogInit: hello\nLogTemp: Error: bad\nmore of it\n");
    let (this, cx) = sample.open_as("Game.uproject", cx);

    this.update_in(cx, |this, window, cx| this.play_game(&super::PlayGame, window, cx));
    this.read_with(cx, |this, _| assert!(this.status.contains("No Unreal editor is linked")));
    let mut editor = unreal_editor(&this, cx);
    wait_for(&this, cx, |this| this.unreal.link.is_some());
    let mut lines = BufReader::new(editor.try_clone().unwrap()).lines();
    let mut asked = || lines.next().unwrap().unwrap();

    this.update_in(cx, |this, window, cx| this.play_game(&super::PlayGame, window, cx));
    assert_eq!(asked(), r#"{"id":1,"do":"play"}"#);
    editor.write_all(b"{\"playing\": true, \"paused\": false}\n").unwrap();
    wait_for(&this, cx, |this| this.unreal.playing);
    this.update_in(cx, |this, window, cx| this.pause_game(&super::PauseGame, window, cx));
    assert_eq!(asked(), r#"{"on":true,"id":2,"do":"pause"}"#);
    this.update_in(cx, |this, window, cx| this.play_game(&super::PlayGame, window, cx));
    assert_eq!(asked(), r#"{"id":3,"do":"stop"}"#);
    editor.write_all(b"{\"id\": 3, \"error\": \"not now\"}\n").unwrap();
    wait_for(&this, cx, |this| this.status.contains("not now"));

    editor.write_all(b"{\"show\": \"Door\"}\n").unwrap();
    wait_for(&this, cx, |this| this.documents.iter().any(|document| document.path.ends_with("Door.h")));

    this.update_in(cx, |this, window, cx| this.show_unreal(&super::ShowUnreal, window, cx));
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert_eq!(this.unreal_lines().len(), 3));
    let errors = cx.debug_bounds("unreal-Errors").unwrap();
    cx.simulate_click(errors.center(), Default::default());
    this.read_with(cx, |this, _| assert_eq!(this.unreal_lines(), ["LogTemp: Error: bad", "more of it"]));

    editor.shutdown(std::net::Shutdown::Both).unwrap();
    wait_for(&this, cx, |this| this.unreal.link.is_none() && !this.unreal.playing);
}

#[gpui_kit::test]
fn opens_an_unreal_project(cx: &mut TestAppContext) {
    let sample = Sample::new();
    std::fs::create_dir_all(sample.path("Source/Game")).unwrap();
    sample.write("Game.uproject", r#"{"EngineAssociation": "0.1", "Modules": [{"Name": "Game"}]}"#);
    sample.write("Source/GameEditor.Target.cs", "Type = TargetType.Editor;");
    sample.write("Source/Game/Game.cpp", "int x;\n");
    let (this, cx) = sample.open_as("Game.uproject", cx);
    this.read_with(cx, |this, _| {
        let scan = this.scan.as_ref().unwrap();
        assert!(scan.solution.is_unreal() && this.server_status.is_empty());
        let mut names: Vec<_> = this.configurations.all().iter().map(|one| one.name.clone()).collect();
        names.sort();
        assert_eq!(names.len(), 2, "{names:?}");
    });
    for (task, said) in [(super::Task::Debug, "0.1 was not found"), (super::Task::Test, "can't be run"), (super::Task::Build, "0.1 was not found")] {
        this.update_in(cx, |this, window, cx| this.start(task, window, cx));
        cx.run_until_parked();
        this.read_with(cx, |this, _| {
            assert!(!this.busy());
            assert!(this.status.contains(said), "{}", this.status);
        });
    }
}

#[gpui_kit::test]
fn the_explorer_shows_the_files_of_the_engine(cx: &mut TestAppContext) {
    let sample = Sample::new();
    for name in [
        "Engine/Build/BatchFiles/Build.bat", "Engine/Build/BatchFiles/Linux/Build.sh", "Engine/Build/BatchFiles/Mac/Build.sh",
        "Engine/Build/InstalledBuild.txt", "Engine/Content/a.txt", "Engine/Source/Core/Core.h", "Game/Game.uproject",
    ] {
        std::fs::create_dir_all(sample.path(name).parent().unwrap()).unwrap();
        sample.write(name, "{}");
    }
    sample.write("Engine/Build/Build.version", r#"{"MajorVersion": 5, "MinorVersion": 9, "PatchVersion": 1}"#);
    let (this, cx) = sample.open_as("Game/Game.uproject", cx);
    assert_eq!(rows(&this, cx), ["Game", "Engine", "UE5", "Games", "Game"]);

    let tree = this.read_with(cx, |this, _| this.tree.clone());
    for (row, after) in [
        (2, &["Game", "Engine", "UE5", "Source", "Games", "Game"][..]),
        (3, &["Game", "Engine", "UE5", "Source", "Core", "Games", "Game"]),
    ] {
        tree.update_in(cx, |tree, window, cx| {
            tree.set_selected_index(Some(row), cx);
            tree.focus(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(rows(&this, cx), after);
    }

    let header = sample.path("Engine/Source/Core/Core.h");
    open_file(&this, header.clone(), cx);
    this.read_with(cx, |this, _| {
        assert!(this.documents[0].generated());
        assert_eq!(this.breadcrumb(), ["Game", "UE5", "Source", "Core", "Core.h"]);
    });
    cx.simulate_input("x");
    assert_eq!(text(&this, cx), "{}");
    // Neither goes away, though the row is chosen.
    tree.update(cx, |tree, cx| tree.set_selected_index(Some(4), cx));
    this.update_in(cx, |this, window, cx| this.delete_chosen(&super::DeleteFile, window, cx));
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt() && !cx.update(|window, cx| window.has_active_dialog(cx)) && header.exists());
}

/// The names in the explorer, as far as it is unfolded.
fn rows(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<SharedString> {
    this.read_with(cx, |this, cx| {
        let tree = this.tree.read(cx);
        (0..).map_while(|i| tree.entry(i)).map(|entry| entry.item().label.clone()).collect()
    })
}

#[gpui_kit::test]
fn the_files_tab_reads_folders_as_they_open(cx: &mut TestAppContext) {
    let sample = Sample::new();
    std::fs::create_dir_all(sample.path(".git")).unwrap();
    std::fs::create_dir_all(sample.path("App/bin/Debug")).unwrap();
    let (this, cx) = sample.open(cx);
    let rows = |cx: &mut VisualTestContext| -> Vec<SharedString> {
        this.read_with(cx, |this, cx| {
            let tree = this.disk.tree.read(cx);
            (1..).map_while(|i| tree.entry(i)).map(|entry| entry.item().label.clone()).collect()
        })
    };
    assert_eq!(rows(cx), [".git", "App", "Sample.slnx"]);

    this.update(cx, |this, cx| {
        this.disk.shown = true;
        cx.notify();
    });
    cx.run_until_parked();
    let tree = this.read_with(cx, |this, _| this.disk.tree.clone());
    tree.update_in(cx, |tree, window, cx| {
        tree.set_selected_index(Some(2), cx);
        tree.focus(window, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    let inside = [".git", "App", "bin", "Models", "App.csproj", "Program.cs", "Sample.slnx"];
    assert_eq!(rows(cx), inside);

    sample.write("App/notes.md", "");
    std::fs::remove_dir_all(sample.path("App/bin")).unwrap();
    switch_away_and_back(cx);
    assert_eq!(rows(cx), [".git", "App", "Models", "App.csproj", "notes.md", "Program.cs", "Sample.slnx"]);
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
            tree.set_selected_index(Some(4), cx);
        });
    });
    assert_eq!(rows(&this, cx), ["Sample", "App", "Dependencies", "Models", "Program.cs"]);

    sample.write("App/Extra.cs", "");
    switch_away_and_back(cx);
    assert_eq!(rows(&this, cx), ["Sample", "App", "Dependencies", "Models", "Extra.cs", "Program.cs"]);
    this.read_with(cx, |this, cx| {
        assert_eq!(this.tree.read(cx).selected_item().unwrap().label, "Program.cs");
    });

    std::fs::remove_file(sample.path("App/Extra.cs")).unwrap();
    switch_away_and_back(cx);
    assert_eq!(rows(&this, cx), ["Sample", "App", "Dependencies", "Models", "Program.cs"]);
}

#[gpui_kit::test]
fn search_opens_the_file_you_choose(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Models/UserStore.cs", "class UserStore;\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);

    cx.simulate_keystrokes("secondary-t");
    assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
    cx.simulate_input("user");
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();

    assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    assert_eq!(text(&this, cx), "class UserStore;\n");
    // Typing goes to the file now, and none of it went to the other one.
    cx.simulate_input("x");
    assert_eq!(text(&this, cx), "xclass UserStore;\n");
    this.read_with(cx, |this, _| assert!(!this.documents[0].dirty));
}

/// The language server, played by the test.
struct Server(Client, std::sync::mpsc::Receiver<Value>);

impl Server {
    fn connect(this: &Entity<Workspace>, cx: &mut VisualTestContext) -> Self {
        let (client, sent) = Client::fake();
        this.update(cx, |this, cx| {
            this.server = Some(client.clone());
            (0..this.documents.len()).for_each(|index| this.connect(index, cx));
        });
        Self(client, sent)
    }

    /// Answers the question that was just asked with `method`.
    fn answer(&self, method: &str, result: Value, cx: &mut VisualTestContext) -> Value {
        cx.run_until_parked();
        let asked = self.1.try_iter().filter(|message| message["method"] == method).last();
        let asked = asked.unwrap_or_else(|| panic!("nobody asked for {method}"));
        self.0.answer(&asked["id"], result);
        cx.run_until_parked();
        asked["params"].clone()
    }

    /// Answers the questions about errors before and after a rename.
    fn check(&self, after: Value, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        let asked: Vec<_> = self.1.try_iter().filter(|m| m["method"] == "textDocument/diagnostic").collect();
        assert!(!asked.is_empty() && asked.len() % 2 == 0);
        let half = asked.len() / 2;
        for (index, asked) in asked.iter().enumerate() {
            let items = if index < half { json!([]) } else { after.clone() };
            self.0.answer(&asked["id"], json!({ "kind": "full", "items": items }));
        }
        cx.run_until_parked();
    }
}

fn range(line: u32, from: u32, to: u32) -> Value {
    json!({ "start": { "line": line, "character": from }, "end": { "line": line, "character": to } })
}

fn status(this: &Entity<Workspace>, cx: &VisualTestContext) -> String {
    this.read_with(cx, |this, _| this.status.to_string())
}

/// `one` is renamed to `first` in Program.cs, which is open, and `User` in
/// User.cs, which is not.
fn rename_answer(sample: &Sample) -> Value {
    let change = |name, range, new| {
        json!({ "textDocument": { "uri": lsp::uri(&sample.path(name)).unwrap() },
            "edits": [{ "range": range, "newText": new }] })
    };
    json!({ "documentChanges": [
        change("App/Program.cs", range(0, 0, 3), "first"),
        change("App/Models/User.cs", range(1, 6, 10), "first"),
    ] })
}

#[gpui_kit::test]
fn renaming_changes_open_and_closed_files(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Models/User.cs", "\r\nclass User;\r\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);

    cx.simulate_keystrokes("f2");
    server.answer("textDocument/prepareRename", range(0, 0, 3), cx);
    assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
    // The old name is selected, so typing replaces it.
    cx.simulate_input("first");
    cx.simulate_keystrokes("enter");
    let asked = server.answer("textDocument/rename", rename_answer(&sample), cx);
    server.check(json!([]), cx);

    assert_eq!(asked["newName"], "first");
    assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    assert_eq!(status(&this, cx), "Renamed one to first in 2 files");
    assert_eq!(text(&this, cx), "first\ntwo\nthree\n");
    assert!(!dirty(&this, cx));
    assert_eq!(sample.read("App/Program.cs"), "first\ntwo\nthree\n");
    assert_eq!(sample.read("App/Models/User.cs"), "\r\nclass first;\r\n");

    cx.simulate_keystrokes("secondary-z");
    assert_eq!(text(&this, cx), "one\ntwo\nthree\n");
    assert!(dirty(&this, cx));
}

#[gpui_kit::test]
fn renaming_leaves_unsaved_text_unsaved(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    cx.simulate_keystrokes("ctrl-end");
    cx.simulate_input("mine");
    cx.simulate_keystrokes("ctrl-home f2");
    server.answer("textDocument/prepareRename", range(0, 0, 3), cx);
    cx.simulate_input("first");
    cx.simulate_keystrokes("enter");
    server.answer("textDocument/rename", rename_answer(&sample), cx);
    server.check(json!([]), cx);

    assert_eq!(text(&this, cx), "first\ntwo\nthree\nmine");
    assert!(dirty(&this, cx));
    assert_eq!(sample.read("App/Program.cs"), "one\ntwo\nthree\n");
}

#[gpui_kit::test]
fn renaming_stops_if_a_file_changes_meanwhile(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    cx.simulate_keystrokes("f2");
    server.answer("textDocument/prepareRename", range(0, 0, 3), cx);
    cx.simulate_input("first");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("x");
    server.answer("textDocument/rename", rename_answer(&sample), cx);

    assert_eq!(status(&this, cx), "Nothing was renamed: a file changed in the meantime");
    assert_eq!(text(&this, cx), "xone\ntwo\nthree\n");
    assert_eq!(sample.read("App/Models/User.cs"), "class User;\n");
}

#[gpui_kit::test]
fn usages_are_listed_with_their_lines(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    cx.simulate_input("  ");
    cx.simulate_keystrokes("shift-f12");
    let place = |name, range| json!({ "uri": lsp::uri(&sample.path(name)).unwrap(), "range": range });
    let user = place("App/Models/User.cs", range(0, 6, 10));
    let found = json!([place("App/Program.cs", range(0, 2, 5)), user, user]);
    server.answer("textDocument/references", found, cx);

    assert_eq!(status(&this, cx), "2 usages of one");
    this.read_with(cx, |this, _| {
        assert!(this.panel == Some(Panel::Usages));
        let list = &this.usages.as_ref().unwrap().list;
        let shown: Vec<_> = list.iter().map(|u| (&*u.line, &u.line[u.hit.clone()])).collect();
        assert_eq!(shown, [("class User;", "User"), ("one", "one")]);
    });
}

#[gpui_kit::test]
fn usages_are_grouped_by_what_they_do(cx: &mut TestAppContext) {
    use crate::usages::Row;
    let sample = Sample::new();
    sample.write("App/Program.cs", "class A\n{\n    int one;\n    int M() => one;\n    void N() => one = 2;\n    int O() => one;\n}\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    this.update_in(cx, |this, window, cx| {
        this.open_file(&sample.path("App/Program.cs"), Some(gpui_kit::component::input::Position::new(2, 9)), window, cx);
    });
    cx.simulate_keystrokes("shift-f12");
    let uri = lsp::uri(&sample.path("App/Program.cs")).unwrap();
    let places = [(3, 15), (4, 16), (5, 15)].map(|(line, at)| json!({ "uri": uri, "range": range(line, at, at + 3) }));
    server.answer("textDocument/references", json!(places), cx);
    let shown = |cx: &VisualTestContext| {
        let show = |row: &Row| match row {
            Row::Group { path, count, .. } => format!("{} {count}", path.last().unwrap().title()),
            Row::Usage { index, .. } => index.to_string(),
        };
        this.read_with(cx, |this, _| this.usages.as_ref().unwrap().rows.iter().map(show).collect::<Vec<_>>())
    };
    let whole = [
        "Write accesses 1", "App 1", "Program.cs 1", "1", "Read accesses 2", "App 2", "Program.cs 2", "0", "2",
    ];
    assert_eq!(shown(cx), whole);

    let mut click = |what: &'static str| {
        let at = cx.debug_bounds(what).unwrap_or_else(|| panic!("no {what}")).center();
        cx.simulate_click(at, Default::default());
        cx.run_until_parked();
    };
    click("by-project");
    click("usages-Write accesses");
    assert_eq!(shown(cx), ["Write accesses 1", "Read accesses 2", "Program.cs 2", "0", "2"]);
    let mut click = |what: &'static str| {
        let at = cx.debug_bounds(what).unwrap_or_else(|| panic!("no {what}")).center();
        cx.simulate_click(at, Default::default());
        cx.run_until_parked();
    };
    click("by-kind");
    click("by-file");
    assert_eq!(shown(cx), ["0", "1", "2"]);
}

#[gpui_kit::test]
fn implementations_open_or_are_listed(cx: &mut TestAppContext) {
    const ASK: &str = "textDocument/implementation";
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    let place = |name, line, column| {
        json!({ "uri": lsp::uri(&sample.path(name)).unwrap(), "range": range(line, column, column) })
    };
    let (itself, two) = (place("App/Program.cs", 0, 0), place("App/Program.cs", 1, 0));
    let user = place("App/Models/User.cs", 0, 6);

    cx.simulate_keystrokes("end ctrl-f12");
    server.answer(ASK, json!([itself]), cx);
    assert_eq!(status(&this, cx), "one has no other implementations");

    cx.simulate_keystrokes("ctrl-f12");
    server.answer(ASK, json!([itself, two, user]), cx);
    assert_eq!(status(&this, cx), "2 implementations of one");
    this.read_with(cx, |this, _| {
        let found = this.usages.as_ref().unwrap();
        let shown: Vec<_> = found.list.iter().map(|u| &u.line[u.hit.clone()]).collect();
        assert_eq!((found.title.as_ref(), shown), ("Implementations of one", vec!["User", "two"]));
    });

    cx.simulate_keystrokes("ctrl-f12");
    server.answer(ASK, json!([itself, user]), cx);
    assert_eq!(text(&this, cx), "class User;\n");
    cx.simulate_input("x");
    assert_eq!(text(&this, cx), "class xUser;\n");
}

#[gpui_kit::test]
fn members_of_a_file_are_searched(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    let symbol = |name, kind, line, children: Value| {
        json!({ "name": name, "kind": kind, "children": children,
            "range": range(line, 0, 5), "selectionRange": range(line, 1, 3) })
    };
    let (two, three) = (symbol("Two() : one", 6, 1, json!([])), symbol("three : int", 8, 2, json!([])));
    let one = symbol("One", 5, 0, json!([two, three]));
    let answer = json!([symbol("N", 3, 0, json!([one]))]);

    // Enter takes what is around the cursor.
    cx.simulate_keystrokes("down down alt-\\");
    assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
    server.answer("textDocument/documentSymbol", answer.clone(), cx);
    cx.simulate_keystrokes("up enter");
    cx.run_until_parked();
    assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    cx.simulate_input("x");
    assert_eq!(text(&this, cx), "one\ntxwo\nthree\n");

    // The type of `Two` is not its name. Typed before the answer.
    cx.simulate_keystrokes("alt-\\");
    cx.simulate_input("one");
    server.answer("textDocument/documentSymbol", answer, cx);
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    cx.simulate_input("y");
    assert_eq!(text(&this, cx), "oyne\ntxwo\nthree\n");
}

#[gpui_kit::test]
fn formatting_is_one_step_to_undo(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    cx.simulate_keystrokes("ctrl-k ctrl-d");
    let edits = json!([
        { "range": range(0, 0, 0), "newText": "    " },
        { "range": range(1, 3, 3), "newText": "\r\n" },
    ]);
    server.answer("textDocument/formatting", edits, cx);
    assert_eq!(text(&this, cx), "    one\ntwo\n\nthree\n");
    assert!(dirty(&this, cx));
    cx.simulate_keystrokes("secondary-z");
    assert_eq!(text(&this, cx), "one\ntwo\nthree\n");
}

fn signatures(labels: &[&str], parameter: u32) -> Value {
    let list = labels.iter().map(|label| {
        let names = label.split(['(', ',', ')']).skip(1).filter_map(|part| part.split(' ').next_back());
        let names: Vec<_> = names.filter(|n| !n.is_empty()).map(|n| json!({ "label": n })).collect();
        json!({ "label": label, "parameters": names })
    });
    json!({ "signatures": list.collect::<Vec<_>>(), "activeSignature": 0, "activeParameter": parameter })
}

/// The chosen signature and the name of the marked parameter.
fn hint(this: &Entity<Workspace>, cx: &VisualTestContext) -> Option<(String, String)> {
    this.read_with(cx, |this, _| {
        let shown = this.hint.as_ref()?.shown.clone()?;
        let signature = &shown.list[shown.selected];
        let name = signature.parameter(shown.parameter).map(|p| signature.label[p.range.clone()].into());
        Some((signature.label.clone(), name.unwrap_or_default()))
    })
}

#[gpui_kit::test]
fn parameter_info_follows_the_call(cx: &mut TestAppContext) {
    const HELP: &str = "textDocument/signatureHelp";
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    let some = |label: &str, name: &str| Some((label.to_string(), name.to_string()));
    let both = ["void C.F(int a)", "void C.F(int a, T b)"];

    cx.simulate_keystrokes("down down end");
    cx.simulate_input("(");
    let asked = server.answer(HELP, signatures(&both, 0), cx);
    assert_eq!(asked["position"], json!({ "line": 2, "character": 6 }));
    assert_eq!(hint(&this, cx), some(both[0], "a"));
    let popup = cx.debug_bounds("hint").expect("it is drawn");
    let line = this.read_with(cx, |this, cx| {
        this.documents[0].editor.read(cx).range_to_bounds(&(14..14)).unwrap()
    });
    let apart = popup.bottom() <= line.top() || popup.top() >= line.bottom();
    assert!(apart, "{popup:?} covers the line at {line:?}");

    // The user's choice stays while typing on.
    cx.simulate_keystrokes("down");
    assert_eq!(hint(&this, cx), some(both[1], "a"));
    cx.simulate_input("1,");
    server.answer(HELP, signatures(&both, 1), cx);
    assert_eq!(hint(&this, cx), some(both[1], "b"));
    cx.simulate_keystrokes("up");
    assert_eq!(hint(&this, cx), some(both[0], ""));

    // Another call inside, whose only signature leaves the arrow keys alone.
    cx.simulate_input("(");
    server.answer(HELP, signatures(&["int C.G(int b)"], 0), cx);
    assert_eq!(hint(&this, cx), some("int C.G(int b)", "b"));
    cx.simulate_keystrokes("up");
    let asked = server.answer(HELP, Value::Null, cx);
    assert_eq!(asked["position"]["line"], 1);
    assert_eq!(hint(&this, cx), None);

    cx.simulate_keystrokes("secondary-p");
    server.answer(HELP, Value::Null, cx);
    assert_eq!(status(&this, cx), "There is no call around the cursor");
    cx.simulate_keystrokes("secondary-p");
    server.answer(HELP, signatures(&both, 0), cx);
    assert!(hint(&this, cx).is_some());
    cx.simulate_keystrokes("escape");
    assert_eq!(hint(&this, cx), None);
    assert_eq!(cx.debug_bounds("hint"), None);
}

fn fix(title: &str) -> Value {
    json!({ "title": title, "data": { "CodeActionPath": [title] } })
}

fn edits(path: &std::path::Path, range: Value, new: &str) -> Value {
    json!({ "textDocument": { "uri": lsp::uri(path).unwrap() },
        "edits": [{ "range": range, "newText": new }] })
}

#[test]
fn menus_of_fixes_are_equally_wide() {
    let long = "x".repeat(50);
    let items = super::code::menu_items(vec![fix("Short"), fix("Not so short"), fix(&long)]);
    let titles: Vec<_> = items.iter().map(|fix| &*fix.title).collect();
    assert_eq!(titles[0].chars().count(), 44);
    assert_eq!((titles[0].trim_end(), titles[1]), ("Short", "Not so short"));
    assert_eq!(titles[2], format!("{}…", "x".repeat(43)));
    assert_eq!(super::code::menu_items(vec![fix("Short")])[0].title.chars().count(), 44);
}

#[gpui_kit::test]
fn escape_closes_a_search_with_text(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let _server = Server::connect(&this, cx);

    cx.simulate_keystrokes("alt-\\");
    cx.simulate_input("one");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    cx.simulate_input("x");
    assert_eq!(text(&this, cx), "xone\ntwo\nthree\n");
}

#[gpui_kit::test]
fn a_fix_is_like_typing(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);

    cx.simulate_keystrokes("alt-enter");
    let asked = server.answer("textDocument/codeAction", json!([fix("First"), fix("Second")]), cx);
    assert_eq!(asked["range"], range(0, 0, 0));
    cx.simulate_keystrokes("down enter");
    // As the server ends lines, with the last half already in the file.
    let changes = [edits(&sample.path("App/Program.cs"), range(0, 3, 3), "\r\nmore\r")];
    let asked = server.answer("codeAction/resolve", json!({ "edit": { "documentChanges": changes } }), cx);

    assert_eq!(asked["title"], "Second");
    assert_eq!(status(&this, cx), "Applied “Second” in 1 file");
    assert_eq!(text(&this, cx), "one\nmore\ntwo\nthree\n");
    assert!(dirty(&this, cx));
    cx.simulate_keystrokes("secondary-z");
    assert_eq!(text(&this, cx), "one\ntwo\nthree\n");
    cx.simulate_input("x");
    assert_eq!(text(&this, cx), "xone\ntwo\nthree\n");
}

#[gpui_kit::test]
fn a_fix_can_ask_where(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);

    let mut all = fix("Fix All");
    all["command"] = json!({ "command": "roslyn.client.fixAllCodeAction",
        "arguments": [{ "FixAllFlavors": ["Document", "Solution"] }] });
    cx.simulate_keystrokes("alt-enter");
    server.answer("textDocument/codeAction", json!([all]), cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.simulate_keystrokes("down enter");
    let changes = [
        edits(&sample.path("App/Program.cs"), range(0, 0, 3), "1"),
        edits(&sample.path("App/Models/User.cs"), range(0, 6, 10), "Person"),
    ];
    let answer = json!({ "edit": { "documentChanges": changes } });
    let asked = server.answer("codeAction/resolveFixAll", answer, cx);

    assert_eq!(asked["scope"], "Solution");
    assert_eq!(asked["data"], all["data"]);
    // Several files are saved together.
    assert_eq!(sample.read("App/Program.cs"), "1\ntwo\nthree\n");
    assert_eq!(sample.read("App/Models/User.cs"), "class Person;\n");
    assert!(!dirty(&this, cx));
}

#[gpui_kit::test]
fn a_fix_can_make_a_file(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Program.cs", "one\r\ntwo\r\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    let new = sample.path("App/Two.cs");
    let changes = json!([
        { "kind": "create", "uri": lsp::uri(&new).unwrap() },
        edits(&new, range(0, 0, 0), "a\r\ntwo\n"),
        edits(&sample.path("App/Program.cs"), range(1, 0, 3), ""),
    ]);
    let answer = json!({ "edit": { "documentChanges": changes } });
    let apply = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("alt-enter");
        server.answer("textDocument/codeAction", json!([fix("Move")]), cx);
        cx.simulate_keystrokes("enter");
        server.answer("codeAction/resolve", answer.clone(), cx);
    };
    apply(cx);
    assert_eq!(status(&this, cx), "Applied “Move” in 2 files");
    assert_eq!(sample.read("App/Two.cs"), "a\r\ntwo\r\n");
    assert_eq!(sample.read("App/Program.cs"), "one\r\n\r\n");
    this.read_with(cx, |this, _| {
        let files = crate::search::paths(this.scan.as_ref().unwrap());
        assert!(files.contains(&new), "the explorer knows the new file");
    });

    // What is there already is never written over.
    sample.write("App/Two.cs", "theirs");
    cx.simulate_keystrokes("secondary-z");
    apply(cx);
    assert!(status(&this, cx).starts_with("Nothing was changed: could not create"), "{}", status(&this, cx));
    assert_eq!(sample.read("App/Two.cs"), "theirs");
    assert_eq!(text(&this, cx), "one\ntwo\n", "the type must not vanish");
}

#[gpui_kit::test]
fn a_late_answer_shows_no_menu(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    cx.simulate_keystrokes("alt-enter");
    cx.simulate_input("x");
    server.answer("textDocument/codeAction", json!([fix("First")]), cx);
    cx.simulate_keystrokes("enter");
    assert_eq!(text(&this, cx), "x\none\ntwo\nthree\n");

    cx.simulate_keystrokes("alt-enter");
    server.answer("textDocument/codeAction", json!([]), cx);
    assert_eq!(status(&this, cx), "Nothing to fix or refactor here");
}

/// Lets the pause after typing pass, and the search after it.
fn wait_for_matches(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
}

fn matches(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
    let place = |found: &crate::find::Match| {
        let file = found.path.file_name().unwrap().to_string_lossy();
        format!("{file}:{} {}", found.at.line + 1, found.line)
    };
    this.read_with(cx, |this, _| this.find.list.iter().map(place).collect())
}

#[gpui_kit::test]
fn text_is_found_in_all_files(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Models/User.cs", "class User;\n// two of them\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    // Not saved, but found.
    cx.simulate_input("Two ");
    cx.simulate_keystrokes("secondary-shift-f");
    cx.simulate_input("two");
    wait_for_matches(cx);
    let all = ["User.cs:2 // two of them", "Program.cs:1 Two one", "Program.cs:2 two"];
    assert_eq!(matches(&this, cx), all);
    this.read_with(cx, |this, _| assert_eq!(&*this.find.summary, "3 matches in 2 files"));

    cx.simulate_keystrokes("down down down up enter");
    cx.run_until_parked();
    // Typing goes to the file now, in front of the second match.
    cx.simulate_input("x");
    assert_eq!(text(&this, cx), "xTwo one\ntwo\nthree\n");
}

#[gpui_kit::test]
fn a_mask_and_a_scope_narrow_the_search(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Models/User.cs", "// two\n");
    sample.write("App/Models/User.g.cs", "// two\n");
    sample.write("App/Notes.md", "two\n");
    let (this, cx) = sample.open(cx);
    cx.simulate_keystrokes("secondary-shift-f");
    cx.simulate_input("two");
    wait_for_matches(cx);
    let files = |cx: &VisualTestContext| {
        matches(&this, cx).iter().map(|found| found.split(':').next().unwrap().to_string()).collect::<Vec<_>>()
    };
    let all = files(cx);
    assert!(all.contains(&"Notes.md".to_string()) && all.contains(&"Program.cs".to_string()), "{all:?}");

    this.update_in(cx, |this, window, cx| this.find.set_mask("*.cs, !*.g.cs", window, cx));
    wait_for_matches(cx);
    assert_eq!(files(cx), ["User.cs", "Program.cs"]);
    this.update_in(cx, |this, window, cx| this.find_in(crate::workspace::find::Scope::Folder(sample.path("App/Models")), window, cx));
    wait_for_matches(cx);
    assert_eq!(files(cx), ["User.cs"]);
    this.update_in(cx, |this, window, cx| this.find_in(crate::workspace::find::Scope::Project(sample.path("App/App.csproj")), window, cx));
    wait_for_matches(cx);
    assert_eq!(files(cx), ["User.cs", "Program.cs"]);
}

#[gpui_kit::test]
fn matches_are_replaced_in_all_files(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Models/User.cs", "class User;\r\n// 😀 two of two\r\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_keystrokes("secondary-shift-h");
    cx.simulate_input("t(w)o");
    this.update_in(cx, |this, window, cx| {
        this.find.set_regex();
        this.find.set_replacement("$1$1", window, cx);
    });
    cx.simulate_input(" ?");
    wait_for_matches(cx);
    assert_eq!(matches(&this, cx).len(), 3);

    // Another program is first: what is replaced has to be what is listed.
    sample.write("App/Models/User.cs", "class User;\r\n// two\r\n");
    cx.simulate_keystrokes("alt-a");
    cx.simulate_prompt_answer("Replace");
    cx.run_until_parked();
    assert_eq!(status(&this, cx), "Nothing was replaced: User.cs changed after the search");
    assert_eq!(text(&this, cx), "one\ntwo\nthree\n");

    sample.write("App/Models/User.cs", "class User;\r\n// 😀 two of two\r\n");
    cx.simulate_keystrokes("secondary-shift-h");
    wait_for_matches(cx);
    cx.simulate_keystrokes("alt-a");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "one\ntwo\nthree\n");
    cx.simulate_keystrokes("alt-a");
    cx.simulate_prompt_answer("Replace");
    wait_for_matches(cx);
    assert_eq!(status(&this, cx), "Replaced 3 matches in 2 files");
    assert_eq!(sample.read("App/Models/User.cs"), "class User;\r\n// 😀 wwof ww\r\n");
    assert_eq!(sample.read("App/Program.cs"), "one\nww\nthree\n");
    // The list is searched again.
    assert_eq!(matches(&this, cx), Vec::<String>::new());
}

#[gpui_kit::test]
fn enter_waits_for_the_search(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_keystrokes("secondary-shift-f");
    cx.simulate_input("class");
    cx.simulate_keystrokes("enter");
    wait_for_matches(cx);
    assert_eq!(text(&this, cx), "class User;\n");
}

#[gpui_kit::test]
fn a_selection_is_what_to_find(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_keystrokes("shift-right shift-right shift-right secondary-shift-f");
    wait_for_matches(cx);
    assert_eq!(matches(&this, cx), ["Program.cs:1 one"]);
    // Escape goes back to the file, where the word is still selected.
    cx.simulate_keystrokes("escape");
    cx.simulate_input("1");
    assert_eq!(text(&this, cx), "1\ntwo\nthree\n");
}

/// Finishes a run of tests that left these results: class, name, outcome, trace.
fn finish_run(
    this: &Entity<Workspace>,
    sample: &Sample,
    some: bool,
    results: &[(&str, &str, &str, &str)],
    cx: &mut VisualTestContext,
) {
    let (mut found, mut tests) = (String::new(), String::new());
    for (i, (class, name, outcome, trace)) in results.iter().enumerate() {
        found += &format!(
            r#"<UnitTestResult testId="{i}" testName="{class}.{name}" outcome="{outcome}"><Output><ErrorInfo><Message>why</Message><StackTrace>{trace}</StackTrace></ErrorInfo></Output></UnitTestResult>"#
        );
        let method = name.split('(').next().unwrap();
        tests += &format!(
            r#"<UnitTest id="{i}" storage="a.dll"><TestMethod className="{class}" name="{method}" /></UnitTest>"#
        );
    }
    let folder = sample.path("results");
    if !results.is_empty() {
        std::fs::create_dir_all(&folder).unwrap();
        sample.write("results/a.trx", &format!("<TestRun>{found}{tests}</TestRun>"));
    }
    let run = super::TestRun { folder: folder.clone(), some, solution: sample.path("Sample.slnx") };
    let failed = results.is_empty() || results.iter().any(|(_, _, outcome, _)| *outcome == "Failed");
    // A run opens its output.
    this.update(cx, |this, _| this.panel = Some(super::Panel::Output));
    this.update_in(cx, |this, _, cx| this.show_results(run, failed, "Test failed".into(), cx));
    cx.run_until_parked();
    assert!(!folder.exists());
}

fn test_rows(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
    this.read_with(cx, |this, _| this.tests.rows.iter().map(|row| row.text()).collect())
}

#[gpui_kit::test]
fn test_results_are_listed_and_lead_to_the_failure(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let trace = format!("at X.Y()\n   at N.B.Bad() in {}:line 3", sample.path("App/Program.cs").display());
    finish_run(
        &this,
        &sample,
        false,
        &[
            ("N.A", "Good", "Passed", ""),
            ("N.B", "Many(a: 1)", "Passed", ""),
            ("N.B", "Many(a: 2)", "Failed", ""),
            ("N.B", "Bad", "Failed", &trace),
            ("N.C", "Later", "NotExecuted", ""),
        ],
        cx,
    );
    assert_eq!(status(&this, cx), "2 failed, 2 passed, 1 skipped");
    assert!(this.read_with(cx, |this, _| this.panel == Some(Panel::Tests)));
    assert_eq!(
        test_rows(&this, cx),
        [
            "N.B: 2 failed, 1 passed",
            "Bad: why",
            "Many(a: 1): 0 ms",
            "Many(a: 2): why",
            "N.A: 1 passed",
            "Good: 0 ms",
            "N.C: 1 skipped",
            "Later: why",
        ]
    );

    // A double click on the failed test opens the line that failed.
    let click = |row: &'static str, count, cx: &mut VisualTestContext| {
        let at = cx.debug_bounds(row).unwrap().center();
        cx.simulate_event(gpui_kit::MouseDownEvent {
            position: at,
            click_count: count,
            ..Default::default()
        });
        cx.simulate_event(gpui_kit::MouseUpEvent {
            position: at,
            click_count: count,
            ..Default::default()
        });
        cx.run_until_parked();
    };
    click("test-row-1", 2, cx);
    this.read_with(cx, |this, cx| {
        let document = &this.documents[this.active];
        assert_eq!(document.path, sample.path("App/Program.cs"));
        assert_eq!(document.editor.read(cx).cursor_position().line, 2);
    });

    // Some tests again: theirs are replaced, the others stay.
    finish_run(
        &this,
        &sample,
        true,
        &[("N.B", "Many(a: 1)", "Passed", ""), ("N.B", "Many(a: 3)", "Passed", ""), ("N.B", "Bad", "Passed", "")],
        cx,
    );
    assert_eq!(status(&this, cx), "3 passed");
    assert_eq!(
        test_rows(&this, cx)[..5],
        ["N.A: 1 passed", "Good: 0 ms", "N.B: 3 passed", "Bad: 0 ms", "Many(a: 1): 0 ms"]
    );
    click("test-row-0", 1, cx);
    assert_eq!(test_rows(&this, cx)[..2], ["N.A: 1 passed", "N.B: 3 passed"]);

    // A run that got nowhere leaves the results as they are.
    finish_run(&this, &sample, false, &[], cx);
    assert_eq!(status(&this, cx), "Test failed");
    assert_eq!(test_rows(&this, cx).len(), 7);
}

#[gpui_kit::test]
fn backspace_keeps_completing(cx: &mut TestAppContext) {
    const ASK: &str = "textDocument/completion";
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    let offered = |this: &Entity<Workspace>, cx: &VisualTestContext| {
        this.read_with(cx, |this, cx| {
            let menu = this.documents[0].editor.read(cx).completion_menu_state();
            if menu.open { menu.items.len() } else { 0 }
        })
    };
    let list = || json!({ "isIncomplete": false, "items": [{ "label": "abc" }, { "label": "abd" }, { "label": "ax" }] });

    cx.simulate_input("ab");
    server.answer(ASK, list(), cx);
    assert_eq!(offered(&this, cx), 2);
    cx.simulate_keystrokes("backspace");
    server.answer(ASK, list(), cx);
    assert_eq!(offered(&this, cx), 3);
    // The word is gone, and so is the menu.
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    assert_eq!(offered(&this, cx), 0);

    // Without a menu, backspace opens none. The list is known by now.
    cx.simulate_input("ab");
    cx.run_until_parked();
    assert_eq!(offered(&this, cx), 2);
    cx.simulate_keystrokes("escape backspace");
    cx.run_until_parked();
    assert!(server.1.try_iter().all(|message| message["method"] != ASK));
    assert_eq!(offered(&this, cx), 0);
}

#[gpui_kit::test]
fn completion_tells_kinds_apart(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Program.cs", "class A { void M(int count) {  } }\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);
    this.update_in(cx, |this, window, cx| {
        this.documents[0].editor.update(cx, |editor, cx| editor.set_cursor_position(lsp_types::Position::new(0, 30), window, cx));
    });
    cx.simulate_input("c");
    let item = |label: &str, kind: u32| json!({ "label": label, "kind": kind });
    let items = [item("copy", 6), item("count", 6), item("class", 14)];
    server.answer("textDocument/completion", json!({ "isIncomplete": false, "items": items }), cx);
    let drawn: Vec<_> = this.read_with(cx, |this, cx| {
        let menu = this.documents[0].editor.read(cx).completion_menu_state();
        assert!(menu.open);
        menu.items.iter().map(|item| crate::kinds::offered(item.kind)).collect()
    });
    assert_eq!(drawn, [crate::icons::LOCAL, crate::icons::PARAMETER, crate::icons::KEYWORD, crate::icons::SNIPPET]);
}

#[gpui_kit::test]
fn an_override_is_written_out(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let server = Server::connect(&this, cx);

    cx.simulate_input("To");
    // The server repeats what was typed when there is more to do than that.
    let list = json!({ "isIncomplete": false, "items": [{ "label": "ToString()", "textEditText": "To" }] });
    server.answer("textDocument/completion", list, cx);
    let edit = json!({ "range": range(0, 0, 2), "newText": "public\r\nToString;" });
    let item = json!({ "label": "ToString()", "command": { "arguments": [null, edit] } });
    server.answer("completionItem/resolve", item, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "public\nToString;one\ntwo\nthree\n");
}

/// Answers what the workspace asks a debugger, until it asks nothing more.
/// Returns the commands.
fn serve(
    client: &debug::Client,
    sent: &std::sync::mpsc::Receiver<Value>,
    program: &std::path::Path,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    let mut commands = Vec::new();
    loop {
        cx.run_until_parked();
        let asked: Vec<Value> = sent.try_iter().collect();
        if asked.is_empty() {
            return commands;
        }
        for ask in asked {
            let arguments = &ask["arguments"];
            let variable = |name: &str, value: &str, reference: i64| {
                json!({ "name": name, "value": value, "type": "T", "evaluateName": name, "variablesReference": reference, "namedVariables": reference })
            };
            let body = match ask["command"].as_str().unwrap() {
                "setBreakpoints" => {
                    let points = arguments["breakpoints"].as_array().unwrap();
                    let id = |point: &Value| json!({ "id": 100 + point["line"].as_i64().unwrap(), "verified": false });
                    json!({ "breakpoints": points.iter().map(id).collect::<Vec<_>>() })
                }
                "stackTrace" => json!({ "stackFrames": [
                    { "id": 1, "name": "Lib.Hidden()", "line": 0 },
                    { "id": 2, "name": "Main()", "line": 2, "source": { "path": program } },
                ] }),
                "threads" => json!({ "threads": [{ "id": 7, "name": "Main" }, { "id": 8, "name": "Pool" }] }),
                "modules" => json!({ "modules": [
                    { "id": 1, "assembly": "App", "path": "App.dll", "symbolFilePath": "App.pdb", "version": "1.0.0.0", "loadOrder": 2, "appDomain": "clrhost" },
                    { "id": 2, "assembly": "Lib", "path": "Lib.dll", "symbolFilePath": null, "version": "2.1.0.0", "loadOrder": 1, "appDomain": "clrhost" },
                ] }),
                "tasks" => json!({ "tasks": [
                    { "id": 4, "address": "0x10", "status": "Running", "threadId": 8, "name": "Work()", "line": 0, "parent": "0x20", "next": ["0x20"],
                      "frames": [{ "name": "Lib.Hidden()", "line": 0 }, { "name": "Work()", "line": 2, "source": { "path": program } }] },
                    { "id": null, "address": "0x20", "status": "Awaiting", "threadId": 0, "name": "Outer()", "line": 3, "parent": null, "next": [],
                      "frames": [{ "name": "Outer()", "line": 3, "source": { "path": program } }] },
                ] }),
                "heapClasses" => json!({ "classes": [
                    { "id": "1:0", "name": "Point", "count": 1, "bytes": 24 },
                    { "id": "2:0", "name": "System.String", "count": 9, "bytes": 400 },
                ] }),
                "heapObjects" => json!({ "variables": [variable("@0x10", "{Point}", 11)] }),
                "readMemory" => json!({ "address": arguments["memoryReference"], "data": "AQID" }),
                "scopes" => json!({ "scopes": [{ "name": "Locals", "variablesReference": 10 }] }),
                "variables" if arguments["variablesReference"] == 10 => {
                    json!({ "variables": [variable("point", "{Point}", 11), variable("sum", "3", 0)] })
                }
                "variables" => json!({ "variables": [variable("X", "5", 0)] }),
                "evaluate" => json!({ "result": "6", "type": "int", "variablesReference": 0, "memoryReference": "0x2000" }),
                _ => json!({}),
            };
            let arguments = match &arguments["breakpoints"] {
                Value::Array(points) => {
                    points.iter().map(|point| format!(" {}{}", point["line"], point["condition"].as_str().unwrap_or_default())).collect()
                }
                _ => String::new(),
            };
            // How large the screen is changes with the window only.
            if ask["command"] != "resize" {
                commands.push(format!("{}{arguments}", ask["command"].as_str().unwrap()));
            }
            client.answer(&ask, body);
        }
    }
}

#[gpui_kit::test]
fn debugging_shows_where_the_program_stands(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let program = sample.path("App/Program.cs");
    open_file(&this, program.clone(), cx);
    this.update(cx, |this, cx| {
        this.toggle_at(1, cx);
        this.toggle_at(2, cx);
        this.toggle_at(2, cx);
        this.debugger.marks.borrow_mut().set(
            &program,
            0,
            debug::Rule { condition: Some("a".into()), ..Default::default() },
        );
    });
    // They follow an edit, in the editor itself too.
    this.update_in(cx, |this, window, cx| {
        this.documents[0].editor.update(cx, |editor, cx| editor.insert("zero\n", window, cx));
    });
    cx.run_until_parked();
    let points = |this: &Entity<Workspace>, cx: &VisualTestContext| -> Vec<(usize, bool)> {
        this.read_with(cx, |this, _| {
            let marks = this.debugger.marks.borrow();
            marks.files[&program].iter().map(|point| (point.row, point.bound)).collect()
        })
    };
    assert_eq!(points(&this, cx), [(1, false), (2, false)]);

    let (client, sent) = debug::Client::fake();
    let (events, received) = futures::channel::mpsc::unbounded();
    this.update_in(cx, |this, window, cx| {
        this.debugger.session = Some(Default::default());
        this.converse(client.clone(), received, debug::Target::Program(Default::default()), window, cx);
    });
    assert!(serve(&client, &sent, &program, cx).iter().any(|command| command == "launch"));
    let send = |event| events.unbounded_send(event).unwrap();
    send(debug::Event::Ready);
    let commands = serve(&client, &sent, &program, cx);
    assert_eq!(commands[0], "setBreakpoints 2a 3");
    assert_eq!(commands.last().unwrap(), "configurationDone");
    send(debug::Event::Breakpoint { id: 103, verified: true });
    send(debug::Event::Output("half".into()));
    send(debug::Event::Output(" a line\nnext\n".into()));
    send(debug::Event::Terminal("hello".into()));
    send(debug::Event::Log("Sales: ".into()));
    send(debug::Event::Log("3\n".into()));
    let stop = |reason: &str| debug::Event::Stopped { thread: 7, reason: reason.into(), text: String::new() };
    send(stop("breakpoint"));
    serve(&client, &sent, &program, cx);
    assert_eq!(points(&this, cx), [(1, false), (2, true)]);

    let values = |this: &Entity<Workspace>, cx: &VisualTestContext| -> Vec<String> {
        this.read_with(cx, |this, _| {
            this.debugger.session.as_ref().unwrap().rows.iter().map(|row| row.text()).collect()
        })
    };
    this.read_with(cx, |this, _| {
        assert!(this.panel == Some(Panel::Debug));
        assert!(this.debugger.view == View::Frames);
        assert_eq!(*this.debugger.log.lines, ["half a line", "next", "Sales: 3"]);
        // The innermost frame has no source, so its caller is shown.
        assert_eq!(this.debugger.marks.borrow().at, Some((program.clone(), 1, false)));
        assert_eq!(&*this.status, "");
    });
    assert_eq!(values(&this, cx), ["point = {Point}", "sum = 3"]);
    this.update(cx, |this, cx| {
        this.unfold(0, cx);
        this.watch("sum * 2".into(), cx);
    });
    serve(&client, &sent, &program, cx);
    assert_eq!(values(&this, cx), ["sum * 2 = 6", "point = {Point}", "  X = 5", "sum = 3"]);

    // The other views ask for what they show, each time the program stops.
    let show = |view, cx: &mut VisualTestContext| {
        this.update(cx, |this, cx| this.show_view(view, cx));
        serve(&client, &sent, &program, cx)
    };
    assert_eq!(show(View::Modules, cx), ["modules"]);
    this.update(cx, |this, cx| {
        this.load_symbols(2, cx);
        // Once is enough.
        this.load_symbols(2, cx);
    });
    assert_eq!(serve(&client, &sent, &program, cx), ["loadSymbols", "modules"]);
    this.read_with(cx, |this, _| assert_eq!(&*this.status, "Loaded the symbols of Lib"));
    assert_eq!(show(View::Tasks, cx), ["tasks"]);
    this.update(cx, |this, cx| {
        this.debugger.task_graph = true;
        cx.notify();
    });
    cx.run_until_parked();
    this.update(cx, |this, cx| {
        // It all fits, so it cannot get smaller, only twice as big.
        let zoom = &mut this.debugger.task_zoom;
        zoom.change(Change::By(0.5, None));
        assert_eq!(zoom.scale, 1.);
        zoom.change(Change::By(9., None));
        assert_eq!(zoom.scale, 2.);
        cx.notify();
    });
    cx.run_until_parked();
    this.update(cx, |this, cx| {
        this.debugger.task_zoom.change(Change::Active);
        assert_eq!(this.debugger.task_zoom.scale, 1.);
        cx.notify();
    });
    assert_eq!(show(View::Stacks, cx), ["threads", "stackTrace", "stackTrace"]);
    let place = this.read_with(cx, |this, _| this.debugger.place.clone());
    place.update_in(cx, |place, window, cx| place.set_value("point", window, cx));
    assert_eq!(show(View::Bytes, cx), ["evaluate", "readMemory"]);
    this.update(cx, |this, cx| this.turn_pages(Some(1), cx));
    assert_eq!(serve(&client, &sent, &program, cx), ["evaluate", "readMemory"]);
    this.read_with(cx, |this, _| {
        let session = this.debugger.session.as_ref().unwrap();
        let found = &session.found;
        let modules = sorted_modules(&found.modules, "", this.debugger.module_sort);
        assert_eq!((modules, &*found.modules[0].version, found.modules[1].symbols.is_none()), (vec![1, 0], "1.0.0.0", true));
        assert_eq!((found.tasks[0].thread, parents(&found.tasks)), (8, vec![Some(1), None]));
        // The task goes on in the one that waits for it.
        let names: Vec<_> = found.ways[0].frames.iter().map(|frame| &*frame.name).collect();
        assert_eq!((found.ways.len(), names), (1, vec!["Outer()", "Work()", "Lib.Hidden()"]));
        // Both threads stand at the same place.
        assert_eq!((found.stacks.len(), found.stacks[0].threads.len(), found.stacks[0].frames.len()), (1, 2, 2));
        assert_eq!((found.memory.start, &*found.memory.bytes), (0x3000, &[1, 2, 3][..]));
    });
    // Objects are only counted on demand.
    assert!(show(View::Memory, cx).is_empty());
    this.update(cx, |this, cx| this.load_classes(cx));
    assert_eq!(serve(&client, &sent, &program, cx), ["heapClasses"]);
    this.update(cx, |this, cx| this.open_class_named("Point", cx));
    assert_eq!(serve(&client, &sent, &program, cx), ["heapObjects"]);
    this.update(cx, |this, cx| this.unfold_object(0, cx));
    assert_eq!(serve(&client, &sent, &program, cx), ["variables"]);
    this.read_with(cx, |this, _| {
        let heap = &this.debugger.session.as_ref().unwrap().heap;
        assert_eq!(heap.text(), "System.String 9 +0, Point 1 +0");
        assert_eq!(heap.objects(), ["@0x10 = {Point}", "  X = 5"]);
    });
    this.update(cx, |this, cx| this.write_bytes(0x2000, "0f 10", cx));
    assert_eq!(serve(&client, &sent, &program, cx)[0], "writeMemory");
    this.update_in(cx, |this, window, cx| this.look_at_frame(8, (0, "Lib.Hidden()".into()), window, cx));
    serve(&client, &sent, &program, cx);
    this.read_with(cx, |this, _| {
        let session = this.debugger.session.as_ref().unwrap();
        assert_eq!((session.thread, session.frame), (8, 0));
    });
    this.update_in(cx, |this, window, cx| this.look_at_thread(7, window, cx));
    serve(&client, &sent, &program, cx);
    show(View::Frames, cx);

    // What was unfolded stays so after a step, and nothing flickers in between.
    cx.simulate_keystrokes("f10");
    assert_eq!(serve(&client, &sent, &program, cx), ["next"]);
    assert_eq!(values(&this, cx).len(), 4);
    // What was counted is from before, though.
    this.read_with(cx, |this, _| {
        let heap = &this.debugger.session.as_ref().unwrap().heap;
        assert!(heap.text().is_empty() && heap.objects().is_empty());
    });
    send(stop("step"));
    serve(&client, &sent, &program, cx);
    assert_eq!(values(&this, cx).len(), 4);
    // To the cursor, where the program stops only once.
    this.update_in(cx, |this, window, cx| {
        let editor = this.documents[0].editor.clone();
        editor.update(cx, |editor, cx| editor.set_cursor_position(gpui_kit::component::input::Position::new(0, 0), window, cx));
    });
    cx.simulate_keystrokes("ctrl-f10");
    assert_eq!(serve(&client, &sent, &program, cx), ["setBreakpoints 2a 3 1", "continue"]);
    send(stop("breakpoint"));
    assert!(serve(&client, &sent, &program, cx).contains(&"setBreakpoints 2a 3".into()));
    cx.simulate_keystrokes("ctrl-shift-f10");
    assert_eq!(serve(&client, &sent, &program, cx), ["gotoTargets", "goto"]);
    this.update(cx, |this, cx| {
        let mut off = this.debugger.marks.borrow().rule(&program, 1).unwrap().clone();
        off.off = true;
        this.debugger.marks.borrow_mut().set(&program, 1, off);
        this.breakpoints_changed(&program, cx);
    });
    assert_eq!(serve(&client, &sent, &program, cx), ["setBreakpoints 3"]);
    cx.simulate_keystrokes("f5");
    assert_eq!(serve(&client, &sent, &program, cx), ["continue"]);
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert!(values(&this, cx).is_empty());

    send(debug::Event::Exited(3));
    assert_eq!(serve(&client, &sent, &program, cx), ["disconnect"]);
    send(debug::Event::Output("last".into()));
    send(debug::Event::Ended);
    cx.run_until_parked();
    this.read_with(cx, |this, _| {
        assert!(this.debugger.session.is_none() && !this.debugger.marks.borrow().live);
        assert!(this.status.ends_with("exited with code 3"), "{}", this.status);
        assert_eq!(this.debugger.log.lines.last().unwrap(), "last");
    });
}

#[gpui_kit::test]
fn an_attached_program_is_let_go_and_a_test_host_is_not(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let program = sample.path("App/Program.cs");
    for (greets, asks, leaves) in [(false, json!(false), "which runs on"), (true, json!(true), "")] {
        let (client, sent) = debug::Client::fake();
        let (events, received) = futures::channel::mpsc::unbounded();
        this.update_in(cx, |this, window, cx| {
            this.debugger.session = Some(Default::default());
            this.converse(client.clone(), received, debug::Target::Process { id: 5, greets, native: false }, window, cx);
        });
        assert!(serve(&client, &sent, &program, cx).contains(&"attach".into()));
        events.unbounded_send(debug::Event::Ready).unwrap();
        serve(&client, &sent, &program, cx);
        this.update(cx, |this, cx| this.stop_debugging(cx));
        cx.run_until_parked();
        let last = sent.try_iter().last().unwrap();
        assert_eq!((&last["command"], &last["arguments"]["terminateDebuggee"]), (&json!("disconnect"), &asks));
        client.answer(&last, json!({}));
        events.unbounded_send(debug::Event::Ended).unwrap();
        cx.run_until_parked();
        this.read_with(cx, |this, _| {
            assert!(this.debugger.session.is_none());
            assert!(this.status.contains(leaves), "{}", this.status);
        });
    }
}

#[gpui_kit::test]
fn running_programs_are_listed_and_narrowed(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let process = |id, name: &str, command: &str| crate::processes::Process {
        id,
        name: name.into(),
        command: command.into(),
        runtime: "10.0.1".into(),
    };
    let programs = this.update_in(cx, |_, window, cx| {
        cx.new(|cx| super::attach::Programs::new(None, false, "Attach", window, cx))
    });
    let shown = |cx: &mut VisualTestContext| -> Vec<u32> {
        programs.read_with(cx, |programs, _| programs.shown.iter().map(|process| process.id).collect())
    };
    programs.update(cx, |programs, cx| {
        let found = vec![process(1, "Other", "Other.exe"), process(2, "MSBuild", "MSBuild.dll"), process(3, "App", "C:\\Work\\App.exe --slow")];
        programs.take(found, Some(std::path::Path::new("c:/work")), cx);
    });
    // The solution's own come first, and tools are left out.
    assert_eq!(shown(cx), [3, 1]);
    programs.update(cx, |programs, cx| programs.narrow("app slow", cx));
    assert_eq!(shown(cx), [3]);
    programs.update(cx, |programs, cx| programs.narrow("1", cx));
    assert_eq!(shown(cx), [1]);
}

#[gpui_kit::test]
fn notifications_appear_and_are_listed(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let count = |this: &Workspace| (this.notices.list.len(), this.notices.balloons.len(), this.notices.unread);
    this.update(cx, |this, cx| this.notify(Notice::new(Group::Git, Level::Info, "One").text("a\nb"), cx));
    cx.run_until_parked();
    assert_eq!(this.read_with(cx, |this, _| count(this)), (1, 1, true));
    cx.executor().advance_clock(Duration::from_secs(11));
    cx.run_until_parked();
    assert_eq!(this.read_with(cx, |this, _| count(this)), (1, 0, true));
    this.update(cx, |this, cx| this.toggle_notices(cx));
    this.update(cx, |this, cx| this.notify(Notice::new(Group::Git, Level::Error, "Two"), cx));
    cx.run_until_parked();
    assert_eq!(this.read_with(cx, |this, _| count(this)), (2, 0, false));
    this.read_with(cx, |this, _| assert_eq!(this.notices.list[0].title, "Two"));
}

#[gpui_kit::test]
fn recent_files_start_at_the_one_before(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    for name in ["App/App.csproj", "App/Program.cs", "App/Models/User.cs"] {
        open_file(&this, sample.path(name), cx);
    }
    let active = |cx: &mut VisualTestContext| this.read_with(cx, |this, _| this.documents[this.active].path.clone());
    cx.simulate_keystrokes("ctrl-e enter");
    cx.run_until_parked();
    assert_eq!(active(cx), sample.path("App/Program.cs"));
    // And back again.
    cx.simulate_keystrokes("ctrl-e enter");
    cx.run_until_parked();
    assert_eq!(active(cx), sample.path("App/Models/User.cs"));
    cx.simulate_keystrokes("ctrl-e");
    cx.run_until_parked();
    cx.simulate_input("app.c");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(active(cx), sample.path("App/App.csproj"));
}
