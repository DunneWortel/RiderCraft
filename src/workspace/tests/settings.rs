//! The settings and what each of them does.

use super::*;
use crate::{
    keymaps::Keymap,
    settings::{Appears, Endings, Group, Settings, Strip},
    workspace::{
        Position, Save,
        notices::{Level, Notice},
        preferences::ShowSettings,
    },
};

fn choose(this: &Entity<Workspace>, cx: &mut VisualTestContext, change: impl FnOnce(&mut Settings)) {
    this.update_in(cx, |this, window, cx| {
        let mut settings = Settings::of(cx).clone();
        change(&mut settings);
        this.apply_settings(settings, window, cx);
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_dialog_saves_or_forgets(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let size = |cx: &mut VisualTestContext| cx.update(|_, cx| Settings::of(cx).code_size);

    for (keys, expected) in [("escape", 13.), ("enter", 20.)] {
        cx.dispatch_action(ShowSettings);
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        let shown = this.read_with(cx, |this, _| this.preferences.upgrade().unwrap());
        shown.update_in(cx, |shown, window, cx| shown.type_size("20", window, cx));
        cx.run_until_parked();
        assert_eq!(size(cx), 13., "nothing changes before it is saved");
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)), "{keys}");
        assert_eq!(size(cx), expected, "{keys}");
    }
}

#[gpui_kit::test]
fn searching_goes_to_the_page_with_it(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    cx.dispatch_action(ShowSettings);
    cx.run_until_parked();
    let shown = this.read_with(cx, |this, _| this.preferences.upgrade().unwrap());
    for (query, section) in [("ligatures", "Font"), ("go to definition", "Keymap"), ("rebase", "Version Control")] {
        shown.update_in(cx, |shown, window, cx| shown.search_for(query, window, cx));
        cx.run_until_parked();
        assert_eq!(shown.read_with(cx, |shown, _| shown.section()), section);
    }
}

#[gpui_kit::test]
fn the_size_of_code_changes_its_lines(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let height = |this: &Entity<Workspace>, cx: &mut VisualTestContext| {
        cx.run_until_parked();
        this.read_with(cx, |this, cx| this.documents[0].editor.read(cx).line_height().unwrap())
    };
    assert_eq!(height(&this, cx), gpui_kit::px(22.));
    choose(&this, cx, |settings| {
        settings.code_size = 20.;
        settings.line_height = 1.5;
    });
    assert_eq!(height(&this, cx), gpui_kit::px(30.));
}

#[gpui_kit::test]
fn leaving_the_window_saves_what_has_no_conflict(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_input("zero ");
    switch_away_and_back(cx);
    assert!(sample.read("App/Program.cs").starts_with("zero one"));
    assert!(!dirty(&this, cx));

    // Another program was first.
    cx.simulate_input("mine ");
    sample.write("App/Program.cs", "theirs\n");
    switch_away_and_back(cx);
    switch_away_and_back(cx);
    assert_eq!(sample.read("App/Program.cs"), "theirs\n");
    assert!(dirty(&this, cx));
    this.read_with(cx, |this, _| {
        let titles: Vec<_> = this.notices.list.iter().map(|notice| notice.title.clone()).collect();
        assert_eq!(titles, ["Program.cs was not saved"], "told once");
    });

    sample.write("App/Program.cs", "zero one\ntwo\nthree\n");
    choose(&this, cx, |settings| settings.autosave = false);
    switch_away_and_back(cx);
    assert!(dirty(&this, cx));
}

#[gpui_kit::test]
fn a_question_does_not_save(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_input("zero ");
    sample.write("App/Program.cs", "theirs\n");
    cx.simulate_keystrokes("secondary-w");
    assert!(cx.has_pending_prompt());
    // It could be saved by now.
    sample.write("App/Program.cs", "one\ntwo\nthree\n");
    switch_away_and_back(cx);
    assert!(sample.read("App/Program.cs").starts_with("one"));
    cx.simulate_prompt_answer("Close Without Saving");
    cx.run_until_parked();
    assert!(sample.read("App/Program.cs").starts_with("one"));
    this.read_with(cx, |this, _| assert_eq!((this.documents.len(), this.asking), (0, 0)));
}

#[gpui_kit::test]
fn a_question_inside_the_window_takes_the_keys(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    cx.update(|_, cx| crate::question::ask_inside(cx));
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_input("zero ");
    sample.write("App/Program.cs", "theirs\n");
    let asked = |cx: &mut VisualTestContext| cx.update(|window, _| window.has_active_prompt());
    let open = |cx: &mut VisualTestContext| this.read_with(cx, |this, _| this.documents.len());

    // Escape is Cancel, and what is typed does not get into the file.
    cx.simulate_keystrokes("secondary-w");
    assert!(asked(cx));
    let before = text(&this, cx);
    let shut = cx.update(|window, cx| this.update(cx, |this, cx| this.may_close(window, cx)));
    assert!(!shut, "the question comes first");
    cx.simulate_keystrokes("x secondary-w escape");
    cx.run_until_parked();
    assert_eq!((asked(cx), open(cx), text(&this, cx)), (false, 1, before));

    // A click beside it does nothing.
    cx.simulate_keystrokes("secondary-w");
    cx.simulate_click(gpui_kit::point(gpui_kit::px(5.), gpui_kit::px(5.)), gpui_kit::Modifiers::none());
    assert!(asked(cx));

    // Close Without Saving, Cancel.
    cx.simulate_keystrokes("tab right left shift-tab tab left enter");
    cx.run_until_parked();
    assert_eq!((asked(cx), open(cx)), (false, 0));
    assert_eq!(sample.read("App/Program.cs"), "theirs\n");
}

#[gpui_kit::test]
fn closing_saves_without_a_question(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    choose(&this, cx, |settings| settings.autosave = false);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_input("tab ");
    cx.simulate_keystrokes("secondary-w");
    cx.run_until_parked();
    assert!(sample.read("App/Program.cs").starts_with("tab one"));
    this.read_with(cx, |this, _| assert!(this.documents.is_empty()));

    // The window, with a file that can be saved and one that is gone with its folder.
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_input("window ");
    let shut = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| this.update(cx, |this, cx| this.may_close(window, cx)))
    };
    assert!(shut(cx));
    assert!(sample.read("App/Program.cs").starts_with("window tab one"));
    open_file(&this, sample.path("App/Models/User.cs"), cx);
    cx.simulate_input("lost ");
    std::fs::remove_dir_all(sample.path("App/Models")).unwrap();
    assert!(!shut(cx));
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(dirty(&this, cx));
    cx.simulate_keystrokes("secondary-w");
    cx.simulate_prompt_answer("Close Without Saving");
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert_eq!(this.documents.len(), 1));
}

#[gpui_kit::test]
fn notifications_appear_where_they_should(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    choose(&this, cx, |settings| {
        settings.appears.insert(Group::Git, Appears::List);
        settings.appears.insert(Group::Tests, Appears::Nowhere);
    });
    this.update(cx, |this, cx| {
        for group in [Group::Git, Group::Tests, Group::Build] {
            this.notify(Notice::new(group, Level::Info, group.name()), cx);
        }
        let titles: Vec<_> = this.notices.list.iter().map(|notice| notice.title.clone()).collect();
        assert_eq!(titles, [Group::Build.name(), Group::Git.name()]);
        assert_eq!(this.notices.balloons.len(), 1);
    });
}

#[gpui_kit::test]
fn a_light_theme_colours_everything_again(cx: &mut TestAppContext) {
    use crate::{icons, look};
    use gpui_kit::component::ActiveTheme as _;

    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let looks = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let theme = cx.theme();
            let keyword = theme.highlight_theme.style.syntax.style("keyword").and_then(|style| style.color);
            (theme.is_dark(), theme.background, keyword, icons::FOLDER.path())
        })
    };
    let dark = looks(cx);
    choose(&this, cx, |settings| settings.theme = crate::settings::Look::Light);
    let light = looks(cx);
    assert!(dark.0 && !light.0);
    assert_eq!(light.1, look::PANEL.rgb().into());
    assert_ne!(dark.2, light.2);
    assert_ne!(dark.3, light.3);
    assert_ne!(icons::load(dark.3), icons::load(light.3));
    choose(&this, cx, |settings| settings.theme = crate::settings::Look::Dark);
    assert_eq!(looks(cx), dark);
}

#[gpui_kit::test]
fn a_command_gets_other_keys(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let open = |cx: &mut VisualTestContext| {
        cx.dispatch_action(ShowSettings);
        cx.run_until_parked();
        this.read_with(cx, |this, _| this.preferences.upgrade().unwrap())
    };
    let tabs = |cx: &mut VisualTestContext| this.read_with(cx, |this, _| this.documents.len());
    let dialog = |cx: &mut VisualTestContext| cx.update(|window, cx| window.has_active_dialog(cx));

    let shown = open(cx);
    let keys = shown.read_with(cx, |shown, _| shown.keys.clone());
    keys.update_in(cx, |keys, window, cx| keys.record_for("CloseTab", window, cx));
    // A letter alone would type it, and what the keys do now does not happen.
    cx.simulate_keystrokes("x ctrl-shift-b enter");
    assert_eq!(keys.read_with(cx, |keys, _| keys.note().map(String::from)).unwrap(), {
        let taken = if cfg!(target_os = "macos") { return } else { "Ctrl+Shift+B was taken from “Build”." };
        taken
    });
    assert!(dialog(cx), "enter ends the recording first");
    keys.update_in(cx, |keys, window, cx| keys.record_for("Save", window, cx));
    cx.simulate_keystrokes("f9 escape");
    assert!(dialog(cx), "escape leaves the recording first");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(!dialog(cx));

    let own = cx.update(|_, cx| Settings::of(cx).keys.clone());
    assert_eq!(own["CloseTab"], ["ctrl-w", "ctrl-shift-b"]);
    assert!(own["Build"].is_empty());
    assert_eq!(own.len(), 2, "{own:?}");
    // The dialog fades before the editor has the focus again.
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-b");
    cx.run_until_parked();
    assert_eq!(tabs(cx), 0);
    assert!(this.read_with(cx, |this, _| this.job.is_none()));

    // As it came, with the keys of the fields still there.
    choose(&this, cx, |settings| settings.keys.clear());
    open_file(&this, sample.path("App/Program.cs"), cx);
    let before = text(&this, cx);
    cx.simulate_keystrokes("x backspace ctrl-s");
    assert_eq!(text(&this, cx), before);
    cx.simulate_keystrokes("ctrl-w");
    cx.run_until_parked();
    assert_eq!(tabs(cx), 0);
}

#[gpui_kit::test]
fn keys_that_a_field_has_can_be_chosen(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    choose(&this, cx, |settings| {
        settings.keys.insert("CloseTab".into(), vec!["ctrl-z".into(), "ctrl-k ctrl-w".into(), "no-such-key-".into()]);
    });
    for keys in ["ctrl-z", "ctrl-k ctrl-w"] {
        open_file(&this, sample.path("App/Program.cs"), cx);
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
        assert_eq!(this.read_with(cx, |this, _| this.documents.len()), 0, "{keys}");
    }
}

#[gpui_kit::test]
fn another_keymap_lies_under_the_own_keys(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    choose(&this, cx, |settings| {
        settings.keys.insert("Save".into(), vec!["ctrl-shift-r".into()]);
        settings.keys.insert("CloseTab".into(), vec!["ctrl-f4".into()]);
    });
    cx.dispatch_action(ShowSettings);
    cx.run_until_parked();
    let shown = this.read_with(cx, |this, _| this.preferences.upgrade().unwrap());
    let keys = shown.read_with(cx, |shown, _| shown.keys.clone());
    keys.update(cx, |keys, cx| {
        assert_eq!(keys.clashes(cx), []);
        keys.choose(Keymap::IntelliJ, cx);
        // Both commands have it, and the page says so.
        let names: Vec<_> = keys.clashes(cx).into_iter().map(|(.., name)| name).collect();
        assert_eq!(names, ["Save", "Replace in files"].map(String::from));
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|_, cx| {
        let settings = Settings::of(cx);
        assert_eq!(settings.keymap, Keymap::IntelliJ);
        // The one that the keymap has by itself is no change any more.
        assert_eq!(settings.keys.keys().collect::<Vec<_>>(), ["Save"]);
    });
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();

    let tabs = |cx: &mut VisualTestContext| this.read_with(cx, |this, _| this.documents.len());
    let file = sample.path("App/Program.cs");
    open_file(&this, file.clone(), cx);
    // The old keys do nothing, the new and the own ones do.
    cx.simulate_keystrokes("x ctrl-w");
    cx.run_until_parked();
    assert_eq!(tabs(cx), 1);
    cx.simulate_keystrokes("ctrl-shift-r");
    cx.run_until_parked();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text(&this, cx), "saved, not replaced in files");
    cx.simulate_keystrokes("ctrl-f4");
    cx.run_until_parked();
    assert_eq!(tabs(cx), 0);
}

#[gpui_kit::test]
fn restored_keys_are_taken_back(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    choose(&this, cx, |settings| {
        settings.keys.insert("Debug".into(), Vec::new());
        settings.keys.insert("SplitDown".into(), vec!["f5".into(), "f8".into()]);
    });
    cx.dispatch_action(ShowSettings);
    cx.run_until_parked();
    let shown = this.read_with(cx, |this, _| this.preferences.upgrade().unwrap());
    let keys = shown.read_with(cx, |shown, _| shown.keys.clone());
    keys.update(cx, |keys, cx| keys.restore_for("Debug", cx));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let own = cx.update(|_, cx| Settings::of(cx).keys.clone());
    assert_eq!(own.into_iter().collect::<Vec<_>>(), [("SplitDown".to_string(), vec!["f8".to_string()])]);
}

#[gpui_kit::test]
fn saving_takes_away_new_trailing_spaces(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    sample.write("App/Program.cs", "old  \nnew\nend\n");
    open_file(&this, sample.path("App/Program.cs"), cx);
    let put = |to: &str, cx: &mut VisualTestContext| {
        this.update_in(cx, |this, window, cx| {
            this.documents[0].editor.update(cx, |editor, cx| {
                editor.select_all(window, cx);
                editor.replace(to.to_string(), window, cx);
            });
        });
        cx.run_until_parked();
    };
    put("old  \nnew  \nend", cx);
    cx.dispatch_action(Save);
    cx.run_until_parked();
    assert_eq!(sample.read("App/Program.cs"), "old  \nnew\nend", "only the line that changed");
    assert!(!dirty(&this, cx), "what saving did is saved too");

    choose(&this, cx, |settings| (settings.strip, settings.end_line) = (Strip::All, true));
    put("old  \nnew \nend", cx);
    assert!(dirty(&this, cx));
    cx.dispatch_action(Save);
    cx.run_until_parked();
    assert_eq!(sample.read("App/Program.cs"), "old\nnew\nend\n");
    assert!(!dirty(&this, cx));
}

#[gpui_kit::test]
fn files_are_saved_when_nobody_types(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    choose(&this, cx, |settings| settings.idle_save = 5);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_input("x");
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.simulate_input("y");
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert!(dirty(&this, cx), "typing starts the wait again");
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
    assert!(!dirty(&this, cx));
    assert!(sample.read("App/Program.cs").contains("xy"));
}

#[gpui_kit::test]
fn tab_goes_as_deep_as_the_file_or_the_settings_say(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let begins = |expected: &str, cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        assert_eq!(text(&this, cx), format!("{expected}one\ntwo\nthree\n"));
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        this.update_in(cx, |this, window, cx| {
            this.documents[0].editor.update(cx, |editor, cx| {
                editor.select_all(window, cx);
                editor.replace("one\ntwo\nthree\n".to_string(), window, cx);
                editor.set_cursor_position(Position::new(0, 0), window, cx);
            });
        });
        cx.run_until_parked();
    };
    begins("    ", cx);
    choose(&this, cx, |settings| settings.indent = 3);
    begins("   ", cx);
    choose(&this, cx, |settings| settings.tabs = true);
    begins("\t", cx);
    sample.write(".editorconfig", "[*.cs]\nindent_style = space\nindent_size = 5\n");
    choose(&this, cx, |_| {});
    begins("     ", cx);
}

#[gpui_kit::test]
fn a_saved_file_is_reformatted_if_that_is_wanted(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    choose(&this, cx, |settings| settings.format_on_save = true);
    let server = Server::connect(&this, cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    cx.simulate_input("x");
    cx.dispatch_action(Save);
    cx.run_until_parked();
    assert_eq!(sample.read("App/Program.cs"), "xone\ntwo\nthree\n", "it does not wait for the server");
    server.answer("textDocument/formatting", json!([{ "range": range(1, 0, 0), "newText": "    " }]), cx);
    assert_eq!(sample.read("App/Program.cs"), "xone\n    two\nthree\n");
    assert!(!dirty(&this, cx));
}

#[gpui_kit::test]
fn new_files_end_their_lines_as_chosen(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let dir = sample.path("App");
    for (endings, name, expected) in [(Endings::Lf, "A", false), (Endings::Crlf, "B", true)] {
        choose(&this, cx, |settings| settings.endings = endings);
        this.update_in(cx, |this, window, cx| this.create(crate::files::Kind::Class, name, &dir, window, cx));
        cx.run_until_parked();
        assert_eq!(std::fs::read_to_string(dir.join(format!("{name}.cs"))).unwrap().contains("\r\n"), expected);
    }
}
