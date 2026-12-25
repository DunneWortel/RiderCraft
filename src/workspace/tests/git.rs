//! Version control in the workspace, with real repositories.

use super::*;
use crate::{
    git::{self, Change, Hunk, Kind, Place, Repo},
    workspace::{Left, compare::Source, vcs},
};

fn put(this: &Entity<Workspace>, text: &str, cx: &mut VisualTestContext) {
    this.update_in(cx, |this, window, cx| {
        let message = this.committing.message.clone();
        message.update(cx, |message, cx| message.set_value(text.to_string(), window, cx));
    });
}

fn commit(this: &Entity<Workspace>, cx: &mut VisualTestContext) {
    this.update_in(cx, |this, window, cx| this.commit(false, window, cx));
    cx.run_until_parked();
}

fn kinds(this: &Entity<Workspace>, sample: &Sample, cx: &VisualTestContext) -> Vec<(String, Kind)> {
    this.read_with(cx, |this, _| {
        let name = |path: &PathBuf| path.strip_prefix(&sample.0).unwrap().to_string_lossy().replace('\\', "/");
        this.vcs.state.changes.iter().map(|change| (name(&change.path), change.kind)).collect()
    })
}

fn titles(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
    this.read_with(cx, |this, _| this.notices.list.iter().map(|notice| notice.title.to_string()).collect())
}

fn subjects(repo: &Repo) -> Vec<String> {
    repo.log(None, 10).unwrap().into_iter().map(|commit| commit.subject).collect()
}

#[gpui_kit::test]
fn chosen_files_are_committed(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let repo = git::tests::start(&sample.0);
    let (this, cx) = sample.open(cx);
    this.read_with(cx, |this, _| assert_eq!(this.vcs.place(), "main"));
    assert_eq!(kinds(&this, &sample, cx), []);

    // Saving a file changes it, and a new one is only taken when chosen.
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_input("zero ");
    this.update_in(cx, |this, window, cx| this.save_at(0, window, cx));
    sample.write("App/New.cs", "class New;\n");
    sample.write("App/Models/User.cs", "class Person;\n");
    switch_away_and_back(cx);
    let changed = |name: &str, kind| (name.to_string(), kind);
    let mut seen = kinds(&this, &sample, cx);
    seen.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        seen,
        [
            changed("App/Models/User.cs", Kind::Modified),
            changed("App/New.cs", Kind::Unversioned),
            changed("App/Program.cs", Kind::Modified),
        ]
    );

    this.update_in(cx, |this, window, cx| this.show_commit(&crate::workspace::ShowCommit, window, cx));
    cx.run_until_parked();
    this.read_with(cx, |this, _| {
        assert_eq!(this.left, Some(Left::Commit));
        assert_eq!(this.committing.chosen.len(), 2);
    });
    commit(&this, cx);
    assert_eq!(titles(&this, cx), ["Write a commit message first"]);
    this.update(cx, |this, _| this.committing.chosen.remove(&sample.path("App/Models/User.cs")));
    put(&this, "Second\n\nWith more", cx);
    commit(&this, cx);
    assert_eq!(titles(&this, cx)[0], "1 file committed");
    assert_eq!(subjects(&repo), ["Second", "First"]);
    assert_eq!(kinds(&this, &sample, cx).len(), 2);

    // The next one replaces the last.
    this.update_in(cx, |this, window, cx| this.set_amend(true, window, cx));
    cx.run_until_parked();
    let message = this.read_with(cx, |this, cx| this.committing.message.read(cx).value().to_string());
    assert_eq!(message, "Second\n\nWith more");
    this.update(cx, |this, _| this.committing.chosen.insert(sample.path("App/New.cs")));
    put(&this, "Both", cx);
    commit(&this, cx);
    assert_eq!(subjects(&repo), ["Both", "First"]);
    assert_eq!(kinds(&this, &sample, cx), [changed("App/Models/User.cs", Kind::Modified)]);

    // What is left goes back, once that is sure.
    let changes = this.read_with(cx, |this, _| this.vcs.state.changes.clone());
    this.update_in(cx, |this, window, cx| this.rollback(changes, window, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Rollback");
    cx.run_until_parked();
    assert_eq!(sample.read("App/Models/User.cs"), "class User;\n");
    assert_eq!(kinds(&this, &sample, cx), []);
}

#[gpui_kit::test]
fn changed_lines_are_marked_and_can_go_back(cx: &mut TestAppContext) {
    let sample = Sample::new();
    git::tests::start(&sample.0);
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let hunks = |cx: &VisualTestContext| this.read_with(cx, |this, _| this.documents[0].hunks.to_vec());
    assert_eq!(hunks(cx), []);
    let set = |text: &str, cx: &mut VisualTestContext| {
        this.update_in(cx, |this, window, cx| {
            let all = this.documents[0].editor.read(cx).text().len();
            let editor = this.documents[0].editor.clone();
            editor.update(cx, |editor, cx| {
                editor.set_selected_range(0..all, cx);
                editor.replace(text.to_string(), window, cx);
            });
        });
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
    };
    let undo = |cx: &mut VisualTestContext| {
        let hunk = hunks(cx)[0].clone();
        this.update_in(cx, |this, window, cx| this.undo_hunk(&hunk, window, cx));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(hunks(cx), []);
        assert_eq!(text(&this, cx), "one\ntwo\nthree\n");
    };
    for (changed, old, new) in [
        ("one\n2\nthree\n", 1..2, 1..2),
        ("one\ntwo\nmore\nthree\n", 2..2, 2..3),
        ("one\nthree\n", 1..2, 1..1),
        ("one\ntwo\n", 2..3, 2..2),
        ("one\ntwo\nthree\nfour\n", 3..3, 3..4),
        ("one\ntwo\nthree\nfour", 3..3, 3..4),
        ("one\n", 1..3, 1..1),
        ("", 0..3, 0..0),
    ] {
        set(changed, cx);
        assert_eq!(hunks(cx), [Hunk { old, new }], "{changed:?}");
        undo(cx);
    }

    // F7 goes around.
    set("1\ntwo\n3\n", cx);
    let row = |cx: &VisualTestContext| {
        this.read_with(cx, |this, cx| this.documents[0].editor.read(cx).cursor_position().line)
    };
    this.update_in(cx, |this, window, cx| {
        let editor = this.documents[0].editor.clone();
        editor.update(cx, |editor, cx| editor.set_selected_range(0..0, cx));
        this.go_to_hunk(true, window, cx);
    });
    assert_eq!(row(cx), 2);
    this.update_in(cx, |this, window, cx| this.go_to_hunk(true, window, cx));
    assert_eq!(row(cx), 0);
    this.update_in(cx, |this, window, cx| this.go_to_hunk(false, window, cx));
    assert_eq!(row(cx), 2);
}

#[gpui_kit::test]
fn a_change_has_a_tab(cx: &mut TestAppContext) {
    let sample = Sample::new();
    git::tests::start(&sample.0);
    sample.write("App/Program.cs", "one\n2\nthree\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    let change = this.read_with(cx, |this, _| this.vcs.state.changes[0].clone());
    this.update_in(cx, |this, window, cx| this.show_change(Source::Now(change), window, cx));
    cx.run_until_parked();
    let counts = |cx: &VisualTestContext| {
        this.read_with(cx, |this, cx| {
            let files = this.compare.as_ref().unwrap().state.read(cx).files();
            files.iter().map(|file| (file.additions(), file.deletions())).collect::<Vec<_>>()
        })
    };
    assert!(this.read_with(cx, |this, _| this.comparing()));
    assert_eq!(counts(cx), [(1, 1)]);
    // It follows the file.
    sample.write("App/Program.cs", "one\n2\nthree\nfour\n");
    switch_away_and_back(cx);
    assert_eq!(counts(cx), [(2, 1)]);
    // Closing a file before it keeps it in front.
    this.update_in(cx, |this, window, cx| this.close(0, window, cx));
    cx.run_until_parked();
    assert!(this.read_with(cx, |this, _| this.comparing()));
    cx.simulate_keystrokes("ctrl-w");
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert!(this.compare.is_none()));
}

#[gpui_kit::test]
fn branches_are_made_pushed_and_updated(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let repo = git::tests::start(&sample.0);
    let remote = Sample::new();
    let there = remote.path("there.git");
    let git = |folder: &std::path::Path, args: &[&str]| {
        let done = std::process::Command::new("git").arg("-C").arg(folder).args(args).output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    };
    git(&remote.0, &["init", "--bare", "-b", "main", "there.git"]);
    git(&sample.0, &["remote", "add", "origin", there.to_str().unwrap()]);
    let (this, cx) = sample.open(cx);

    this.update_in(cx, |this, window, cx| this.push(&vcs::Push, window, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Push");
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert_eq!(this.vcs.state.upstream.as_deref(), Some("origin/main")));
    assert_eq!(titles(&this, cx).len(), 1);

    // Someone else adds a commit.
    git(&remote.0, &["clone", "-q", "there.git", "other"]);
    let other = remote.path("other");
    std::fs::write(other.join("App").join("Program.cs"), "theirs\n").unwrap();
    git(&other, &["-c", "user.name=O", "-c", "user.email=o@example.com", "commit", "-qam", "Theirs"]);
    git(&other, &["push", "-q"]);
    open_file(&this, sample.path("App/Program.cs"), cx);
    this.update_in(cx, |this, window, cx| this.update_project(&vcs::UpdateProject, window, cx));
    cx.run_until_parked();
    assert_eq!(subjects(&repo), ["Theirs", "First"]);
    assert_eq!(text(&this, cx).trim(), "theirs");

    this.update_in(cx, |this, window, cx| this.branch_from("HEAD".into(), "main", window, cx));
    cx.run_until_parked();
    cx.simulate_input("new thing");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert_eq!(this.vcs.place(), "new-thing"));
    let main = this.read_with(cx, |this, _| {
        this.vcs.branches.iter().find(|b| b.place == Place::Local && b.name == "main").unwrap().clone()
    });
    this.update_in(cx, |this, window, cx| this.check_out(main, window, cx));
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert_eq!(this.vcs.place(), "main"));
}

#[gpui_kit::test]
fn the_log_shows_what_commits_changed(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let repo = git::tests::start(&sample.0);
    sample.write("App/Program.cs", "one\n");
    let program = Change { path: sample.path("App/Program.cs"), from: None, kind: Kind::Modified };
    repo.commit(&[program.clone()], "Second\n\nIn full", false).unwrap();
    let (this, cx) = sample.open(cx);
    cx.simulate_keystrokes("alt-9");
    cx.run_until_parked();
    let first = this.read_with(cx, |this, _| {
        assert_eq!(this.log.commits.iter().map(|c| &*c.subject).collect::<Vec<_>>(), ["Second", "First"]);
        this.log.commits[0].clone()
    });
    this.update(cx, |this, cx| this.select_commit(first.clone(), cx));
    cx.run_until_parked();
    this.read_with(cx, |this, _| {
        let (changes, message) = this.log.detail.as_ref().unwrap();
        assert_eq!(changes, &[program.clone()]);
        assert_eq!(message.trim(), "Second\n\nIn full");
    });
    this.update_in(cx, |this, window, cx| this.show_change(Source::Then(first, program), window, cx));
    cx.run_until_parked();
    this.read_with(cx, |this, _| {
        let sides = this.compare.as_ref().unwrap().sides.clone().unwrap().unwrap();
        assert_eq!(sides, [Some("one\ntwo\nthree\n".to_string()), Some("one\n".to_string())]);
    });

    // A commit made elsewhere turns up.
    repo.commit(&[], "Second, better", true).unwrap();
    switch_away_and_back(cx);
    this.read_with(cx, |this, _| assert_eq!(this.log.commits[0].subject, "Second, better"));
}

#[gpui_kit::test]
fn without_a_repository_one_can_be_made(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    this.read_with(cx, |this, _| assert!(this.vcs.repo.is_none()));
    this.update_in(cx, |this, window, cx| this.create_repository(&vcs::CreateRepository, window, cx));
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert!(this.vcs.repo.is_some()));
    assert!(kinds(&this, &sample, cx).iter().all(|(_, kind)| *kind == Kind::Unversioned));
}

fn change_of(this: &Entity<Workspace>, path: &std::path::Path, cx: &VisualTestContext) -> Change {
    this.read_with(cx, |this, _| this.vcs.state.changes.iter().find(|change| change.path == path).cloned().unwrap())
}

#[gpui_kit::test]
fn changes_are_kept_in_lists(cx: &mut TestAppContext) {
    let sample = Sample::new();
    git::tests::start(&sample.0);
    let (program, user) = (sample.path("App/Program.cs"), sample.path("App/Models/User.cs"));
    sample.write("App/Program.cs", "one\n");
    let (this, cx) = sample.open(cx);
    this.update_in(cx, |this, window, cx| this.new_list(Vec::new(), window, cx));
    cx.run_until_parked();
    cx.simulate_input("Later");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    this.update(cx, |this, cx| {
        assert_eq!(this.committing.lists.names(), ["Changes", "Later"]);
        this.change_lists(|lists| lists.active = "Later".into(), cx);
    });
    sample.write("App/Models/User.cs", "class Person;\n");
    switch_away_and_back(cx);
    let lists = |cx: &VisualTestContext| {
        this.read_with(cx, |this, _| [this.committing.lists.of(&program), this.committing.lists.of(&user)])
    };
    assert_eq!(lists(cx), [0, 1]);

    // Only the active list is chosen for the next commit.
    this.update_in(cx, |this, window, cx| this.show_commit(&crate::workspace::ShowCommit, window, cx));
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert_eq!(this.committing.chosen, [user.clone()].into()));
    this.update(cx, |this, cx| this.move_to_list(vec![program.clone()], "Later".into(), cx));
    assert_eq!(lists(cx), [1, 1]);
    this.update(cx, |this, cx| this.delete_list("Later".into(), cx));
    cx.run_until_parked();
    assert_eq!(lists(cx), [0, 0]);
}

#[gpui_kit::test]
fn changes_are_stashed_and_brought_back(cx: &mut TestAppContext) {
    let sample = Sample::new();
    git::tests::start(&sample.0);
    sample.write("App/Program.cs", "changed\n");
    sample.write("App/New.cs", "class New;\n");
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let only = change_of(&this, &sample.path("App/Program.cs"), cx);
    this.update_in(cx, |this, window, cx| this.stash(Some(vec![only]), window, cx));
    cx.run_until_parked();
    cx.simulate_input("For later");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "one\ntwo\nthree\n");
    assert_eq!(kinds(&this, &sample, cx), [("App/New.cs".to_string(), Kind::Unversioned)]);

    // Its files can be looked at.
    this.update_in(cx, |this, window, cx| this.show_stashes(&crate::workspace::Unstash, window, cx));
    cx.run_until_parked();
    let stash = this.read_with(cx, |this, _| {
        let (_, files) = this.stashes.open.as_ref().unwrap();
        assert_eq!(files.len(), 1);
        this.stashes.list[0].clone()
    });
    assert_eq!(stash.subject, "On main: For later");
    this.update_in(cx, |this, window, cx| this.unstash(stash, true, window, cx));
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "changed\n");
    this.read_with(cx, |this, _| assert!(this.stashes.list.is_empty() && this.stashes.open.is_none()));
}

#[gpui_kit::test]
fn conflicts_are_resolved_one_by_one(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let repo = git::tests::start(&sample.0);
    let path = sample.path("App/Program.cs");
    let long = |first: &str, last: &str| format!("{first}\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n{last}\r\n");
    let commit = |text: String| {
        sample.write("App/Program.cs", &text);
        repo.commit(&repo.state().unwrap().changes, "Change", false).unwrap();
    };
    commit(long("one", "nine"));
    repo.new_branch("other", "HEAD", true).unwrap();
    commit(long("other one", "other nine"));
    let main = repo.branches().unwrap().into_iter().find(|branch| branch.name == "main").unwrap();
    repo.check_out(&main).unwrap();
    commit(long("main one", "main nine"));
    repo.merge("other").unwrap_err();

    let (this, cx) = sample.open(cx);
    let change = change_of(&this, &path, cx);
    assert_eq!(change.kind, Kind::Conflict);
    this.update_in(cx, |this, window, cx| this.show_change(Source::Merge(change), window, cx));
    cx.run_until_parked();
    let state = this.read_with(cx, |this, _| this.compare.as_ref().unwrap().state.clone());
    let choose = |at: usize, how, cx: &mut VisualTestContext| {
        state.update(cx, |state, cx| state.resolve_conflict("Program.cs", at, Some(how), cx));
        this.update_in(cx, |this, window, cx| this.apply_merge(window, cx));
        cx.run_until_parked();
    };
    use gpui_kit::component::diff::DiffConflictResolution::{Current, Incoming};
    choose(0, Current, cx);
    assert!(sample.read("App/Program.cs").contains("<<<<<<<"));
    choose(1, Incoming, cx);
    assert_eq!(sample.read("App/Program.cs"), long("main one", "other nine"));
    assert_eq!(kinds(&this, &sample, cx), [("App/Program.cs".to_string(), Kind::Modified)]);
    this.read_with(cx, |this, _| assert!(this.compare.is_none()));
}

#[gpui_kit::test]
fn lines_say_who_changed_them(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let repo = git::tests::start(&sample.0);
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let said = |cx: &VisualTestContext| {
        this.read_with(cx, |this, _| {
            let blame = this.documents[0].page.blame.borrow();
            let rows = blame.as_ref()?.iter().map(|(row, line)| (*row, !line.is_new())).collect::<Vec<_>>();
            Some(rows)
        })
    };
    let annotate = |cx: &mut VisualTestContext| {
        this.update_in(cx, |this, window, cx| this.annotate(&crate::workspace::Annotate, window, cx));
        cx.run_until_parked();
    };
    assert_eq!(said(cx), None);
    annotate(cx);
    // What is after the last line end is no line to git.
    assert_eq!(said(cx).unwrap(), [(0, true), (1, true), (2, true)]);
    cx.simulate_input("zero\n");
    assert_eq!(said(cx).unwrap(), [(0, true), (2, true), (3, true)]);
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(said(cx).unwrap(), [(0, false), (1, true), (2, true), (3, true)]);
    let id = repo.log(None, 1).unwrap()[0].id.clone();
    this.update_in(cx, |this, window, cx| this.show_in_log(id.clone(), window, cx));
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert_eq!(this.log.selected.as_ref(), Some(&id)));
    annotate(cx);
    assert_eq!(said(cx), None);
}
