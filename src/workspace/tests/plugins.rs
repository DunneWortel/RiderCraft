use std::sync::mpsc::Receiver;

use gpui_kit::component::input::Position;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use serde_json::{Value, json};

use super::*;
use crate::{
    market::fake,
    plugins::{Event, Installed, Program},
    settings::Settings,
    workspace::{Panel, plugins::RunPluginCommand, preferences::ShowSettings},
};

fn manifest() -> Value {
    json!({
        "id": "p", "name": "Helper", "version": "1.0", "description": "Saves time", "run": ["ridercraft-no-such-program"],
        "commands": [{ "id": "go", "title": "Go For It", "keys": ["ctrl-alt-shift-g", "ctrl-s"] }],
        "events": ["solution", "opened", "saved", "built"],
        "snippets": [{ "name": "hey", "place": "anywhere", "body": "// hey $0" }, { "name": "cw", "body": "no" }],
    })
}

/// A plugin that is installed and on, with the test as its program.
struct Fake {
    says: UnboundedSender<Event>,
    hears: Receiver<Value>,
}

impl Fake {
    fn new(this: &Entity<Workspace>, sample: &Sample, cx: &mut VisualTestContext) -> Self {
        install(sample, cx);
        let (program, hears) = Program::fake();
        let (says, events) = unbounded();
        this.update_in(cx, |this, window, cx| {
            let plugin = Installed::of(cx).list[0].clone();
            this.hear_plugin(&plugin, program, events, window, cx);
            let mut settings = Settings::of(cx).clone();
            settings.plugins.insert("p".into());
            this.apply_settings(settings, window, cx);
        });
        cx.run_until_parked();
        let this = Self { says, hears };
        let hello = this.heard();
        assert_eq!((&hello[0]["method"], &hello[0]["params"]["solution"]["name"]), (&json!("start"), &json!("Sample")));
        this
    }

    fn heard(&self) -> Vec<Value> {
        self.hears.try_iter().collect()
    }

    fn say(&self, method: &str, params: Value, cx: &mut VisualTestContext) {
        let message = json!({ "id": 7, "method": method, "params": params });
        self.says.unbounded_send(Event::Message(message)).unwrap();
        cx.run_until_parked();
    }

    /// What it gets for that.
    fn asks(&self, method: &str, params: Value, cx: &mut VisualTestContext) -> Value {
        self.say(method, params, cx);
        let heard = self.heard();
        let answer = heard.iter().find(|message| message["id"] == 7).unwrap_or_else(|| panic!("{method}: {heard:?}"));
        answer.get("result").cloned().unwrap_or_else(|| answer["error"]["message"].clone())
    }
}

fn install(sample: &Sample, cx: &mut VisualTestContext) {
    write(sample);
    cx.update(|_, cx| cx.set_global(Installed::at(Some(sample.path("plugins")))));
}

fn write(sample: &Sample) {
    let folder = sample.path("plugins/p");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("plugin.json"), manifest().to_string()).unwrap();
}

#[gpui_kit::test]
fn a_plugin_that_is_on_at_the_start_has_its_keys(cx: &mut TestAppContext) {
    let sample = Sample::new();
    write(&sample);
    cx.update(|cx| {
        Settings::start(cx);
        cx.global_mut::<Settings>().plugins.insert("p".into());
        cx.set_global(Installed::at(Some(sample.path("plugins"))));
    });
    let (_this, cx) = sample.open(cx);
    let go = RunPluginCommand { plugin: "p".into(), command: "go".into() };
    let keys = cx.update(|_, cx| crate::workspace::keymap::keys_of(&go, cx));
    assert!(keys.is_some());
}

#[gpui_kit::test]
fn a_plugin_hears_what_happens(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let fake = Fake::new(&this, &sample, cx);
    let file = sample.path("App/Program.cs");
    open_file(&this, file.clone(), cx);
    let heard = fake.heard();
    assert_eq!(heard.iter().map(|one| &one["method"]).collect::<Vec<_>>(), ["opened"]);
    assert_eq!(heard[0]["params"]["file"], json!(file));

    cx.simulate_input("x");
    cx.dispatch_action(crate::workspace::Save);
    cx.run_until_parked();
    assert!(fake.heard().iter().any(|one| one["method"] == "saved" && one["params"]["file"] == json!(file)));

    // Its keys, except for those that save.
    cx.simulate_keystrokes("ctrl-alt-shift-g");
    cx.run_until_parked();
    let heard = fake.heard();
    let facts = &heard[0]["params"];
    assert_eq!((&heard[0]["method"], &facts["command"]), (&json!("command"), &json!("go")));
    assert_eq!((&facts["line"], &facts["column"], &facts["selection"]), (&json!(1), &json!(2), &json!("")));
    cx.simulate_keystrokes("ctrl-s");
    cx.run_until_parked();
    assert!(!fake.heard().iter().any(|one| one["method"] == "command"), "the others keep theirs");

    // Off, it hears nothing, not even that.
    this.update_in(cx, |this, window, cx| {
        let mut settings = Settings::of(cx).clone();
        settings.plugins.clear();
        this.apply_settings(settings, window, cx);
    });
    cx.simulate_keystrokes("ctrl-alt-shift-g");
    cx.run_until_parked();
    assert!(fake.heard().is_empty());
}

#[gpui_kit::test]
fn a_plugin_changes_text(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let fake = Fake::new(&this, &sample, cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let edit = |line: u32, text: &str| {
        let at = json!({ "line": line, "column": 1 });
        json!({ "file": "App/Program.cs", "edits": [{ "start": at, "end": { "line": line, "column": 4 }, "text": text }] })
    };
    assert_eq!(fake.asks("edit", edit(2, "2"), cx), true);
    assert_eq!(text(&this, cx), "one\n2\nthree\n");
    assert!(dirty(&this, cx), "the user decides about saving");
    assert_eq!(fake.asks("read", json!({ "file": "App/Program.cs" }), cx), "one\n2\nthree\n");
    assert!(fake.asks("edit", edit(9, "2"), cx).as_str().unwrap().contains("there is no line 9"));

    // Two at once: the second is about what the first made.
    fake.says.unbounded_send(Event::Message(json!({ "id": 1, "method": "edit", "params": edit(1, "1\n1") }))).unwrap();
    assert_eq!(fake.asks("edit", edit(4, "3"), cx), true);
    assert_eq!(text(&this, cx), "1\n1\n2\n3ee\n");

    let whole = json!({ "file": "App/Program.cs", "text": "1\nü\n3ee\n" });
    assert_eq!(fake.asks("edit", whole.clone(), cx), true);
    assert_eq!(text(&this, cx), "1\nü\n3ee\n");
    assert_eq!(fake.asks("edit", whole, cx), false, "there was nothing to change");

    assert_eq!(fake.asks("edit", json!({ "file": "App/New.cs", "text": "class New;\n" }), cx), true);
    assert_eq!(sample.read("App/New.cs"), "class New;\n");
    assert!(fake.asks("read", json!({ "file": "App/None.cs" }), cx).as_str().unwrap().contains("None.cs"));
}

#[gpui_kit::test]
fn a_plugin_lists_places(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let fake = Fake::new(&this, &sample, cx);
    let rows = json!([{ "text": "a note" }, { "text": "the user", "file": "App/Program.cs", "line": 2, "column": 3 }]);
    fake.asks("show", json!({ "title": "Notes", "rows": rows, "quiet": true }), cx);
    let panel = |cx: &mut VisualTestContext| this.read_with(cx, |this, _| this.panel);
    assert!(panel(cx) != Some(Panel::Plugins));
    fake.asks("show", json!({ "title": "Notes", "rows": rows }), cx);
    fake.asks("show", json!({ "title": "More", "text": "a\nb", "quiet": true }), cx);
    assert!(panel(cx) == Some(Panel::Plugins));

    let click = |name: &'static str, cx: &mut VisualTestContext| {
        let bounds = cx.debug_bounds(name).unwrap_or_else(|| panic!("no {name}"));
        cx.simulate_click(bounds.center(), Default::default());
        cx.run_until_parked();
    };
    click("plugin-row-1", cx);
    let at = this.read_with(cx, |this, cx| this.documents[0].editor.read(cx).cursor_position());
    assert_eq!(at, Position::new(1, 2));
    click("plugin-page-1", cx);
    assert!(cx.debug_bounds("plugin-row-1").is_some());

    // What it broke down over is told, and what it listed stays.
    fake.says.unbounded_send(Event::Exited(Some(1), "no such thing".into())).unwrap();
    cx.run_until_parked();
    assert!(panel(cx) == Some(Panel::Plugins));
    let told = this.read_with(cx, |this, _| this.notices.list.iter().any(|notice| notice.title == "Helper stopped"));
    assert!(told);
}

#[gpui_kit::test]
fn a_plugin_asks_the_user(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let fake = Fake::new(&this, &sample, cx);
    fake.say("ask", json!({ "title": "Name?", "value": "old" }), cx);
    assert!(fake.heard().is_empty(), "nobody answered yet");
    cx.simulate_input("new");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(fake.heard()[0]["result"], "new");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    fake.say("ask", json!({ "title": "Name?" }), cx);
    cx.simulate_keystrokes("escape");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(fake.heard()[0]["result"], Value::Null);

    fake.say("confirm", json!({ "title": "Sure?" }), cx);
    cx.simulate_prompt_answer("Yes");
    cx.run_until_parked();
    assert_eq!(fake.heard()[0]["result"], true);
    assert!(fake.asks("fly", json!({}), cx).as_str().unwrap().contains("fly"));
    let files = fake.asks("files", json!({}), cx);
    assert!(files.as_array().unwrap().contains(&json!(sample.path("App/Models/User.cs"))));
}

#[gpui_kit::test]
fn a_plugin_brings_templates(cx: &mut TestAppContext) {
    let sample = Sample::new();
    sample.write("App/Program.cs", "class A { void B() {\n\n} }\n");
    let (this, cx) = sample.open(cx);
    let _fake = Fake::new(&this, &sample, cx);
    open_file(&this, sample.path("App/Program.cs"), cx);
    let editor = this.read_with(cx, |this, _| this.documents[0].editor.clone());
    editor.update_in(cx, |editor, window, cx| editor.set_cursor_position(Position::new(1, 0), window, cx));
    cx.simulate_input("hey");
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(text(&this, cx), "class A { void B() {\n// hey \n} }\n");
}

#[gpui_kit::test]
fn plugins_are_turned_on_in_the_settings(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    install(&sample, cx);
    let on = |cx: &mut VisualTestContext| cx.update(|_, cx| Settings::of(cx).plugins.len());
    let open = |cx: &mut VisualTestContext| {
        cx.dispatch_action(ShowSettings);
        cx.run_until_parked();
        let shown = this.read_with(cx, |this, _| this.preferences.upgrade().unwrap());
        shown.update_in(cx, |shown, window, cx| shown.search_for("saves time", window, cx));
        cx.run_until_parked();
        assert_eq!(shown.read_with(cx, |shown, _| shown.section()), "Plugins");
        shown.read_with(cx, |shown, _| shown.plugins.clone())
    };

    // An installed one does nothing yet, not even through its command.
    cx.dispatch_action(RunPluginCommand { plugin: "p".into(), command: "go".into() });
    cx.run_until_parked();
    assert!(this.read_with(cx, |this, _| this.notices.list.is_empty()));

    open(cx);
    let tick = cx.debug_bounds("plugin-on-0").unwrap();
    cx.simulate_click(tick.center(), Default::default());
    cx.run_until_parked();
    assert_eq!(on(cx), 0, "nothing changes before it is saved");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(on(cx), 1);
    let told = |cx: &mut VisualTestContext| {
        this.read_with(cx, |this, _| this.notices.list.iter().any(|notice| notice.title == "Helper could not be started"))
    };
    assert!(told(cx), "its program does not exist");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    // A new version waits until it is turned on again.
    let source = sample.path("source");
    std::fs::create_dir_all(&source).unwrap();
    let mut newer = manifest();
    newer["version"] = json!("2.0");
    std::fs::write(source.join("plugin.json"), newer.to_string()).unwrap();
    let page = open(cx);
    page.update(cx, |page, cx| page.install(&source, cx));
    assert!(page.read_with(cx, |page, _| page.said().contains("is installed")));
    assert_eq!(on(cx), 0);
    assert_eq!(cx.update(|_, cx| Installed::of(cx).list[0].version.clone()), "2.0");

    page.update(cx, |page, cx| page.remove("p", cx));
    assert!(cx.update(|_, cx| Installed::of(cx).list.is_empty()));
    assert!(!sample.path("plugins/p").exists());
}

/// A list on this machine, whose address is the user's.
#[gpui_kit::test]
fn plugins_come_from_a_list(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    cx.update(|_, cx| cx.set_global(Installed::at(Some(sample.path("plugins")))));

    let package = |id: &str, version: &str| {
        let mut manifest = manifest();
        (manifest["id"], manifest["version"]) = (json!(id), json!(version));
        fake::pack(&[("plugin.json", &manifest.to_string())])
    };
    let (first, second) = (package("p", "1.0"), package("p", "1.10"));
    let entry = |id: &str, name: &str, version: &str, file: &str, package: &[u8]| {
        json!({ "id": id, "name": name, "version": version, "download": file, "sha256": fake::checksum(package) })
    };
    let bad = entry("bad", "Bad", "1.0", "second.zip", b"something else");
    let old = json!({ "plugins": [entry("p", "Helper", "1.0", "first.zip", &first), bad] });
    let new = json!({ "plugins": [entry("p", "Helper", "1.10", "second.zip", &second)] });
    let url = fake::serve(vec![
        ("old.json", old.to_string().into_bytes()),
        ("new.json", new.to_string().into_bytes()),
        ("first.zip", first),
        ("second.zip", second),
    ]);

    cx.dispatch_action(ShowSettings);
    cx.run_until_parked();
    let shown = this.read_with(cx, |this, _| this.preferences.upgrade().unwrap());
    shown.update_in(cx, |shown, window, cx| shown.search_for("marketplace", window, cx));
    cx.run_until_parked();
    assert_eq!(shown.read_with(cx, |shown, _| shown.section()), "Plugins");
    let page = shown.read_with(cx, |shown, _| shown.plugins.clone());
    let load = |list: &str, cx: &mut VisualTestContext| {
        let address = format!("{url}{list}");
        page.update_in(cx, |page, window, cx| {
            page.market.list.update(cx, |input, cx| input.set_value(address, window, cx));
            page.show_market(true, cx);
            page.load_list(cx);
        });
        super::terminal::until(cx, |cx| page.read_with(cx, |page, _| page.market.fetching.is_none()));
        cx.run_until_parked();
    };
    let get = |id: &str, cx: &mut VisualTestContext| {
        page.update_in(cx, |page, window, cx| page.fetch(id, window, cx));
        super::terminal::until(cx, |cx| page.read_with(cx, |page, _| page.market.fetching.is_none()));
        cx.run_until_parked();
    };
    let versions = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| Installed::of(cx).list.iter().map(|one| one.version.clone()).collect::<Vec<_>>())
    };

    load("old.json", cx);
    page.update_in(cx, |page, window, cx| {
        assert_eq!(page.market.offers.len(), 2, "{:?}", page.market.said);
        page.market.search.update(cx, |search, cx| search.set_value("help", window, cx));
    });
    page.read_with(cx, |page, cx| assert_eq!(page.market.found(cx).len(), 1));
    assert!(cx.debug_bounds("offer-0").is_some());

    // What is not what the list says is not even asked about.
    get("bad", cx);
    assert!(!cx.has_pending_prompt());
    assert!(page.read_with(cx, |page, _| page.market.said.clone().unwrap().contains("checksum")));

    for (answer, installed) in [("Cancel", vec![]), ("Install", vec!["1.0"])] {
        get("p", cx);
        let (title, question) = cx.pending_prompt().unwrap();
        assert_eq!(title, "Install Helper 1.0?");
        for part in ["ridercraft-no-such-program", "all your files", "Go For It", "a file is saved", "hey, cw"] {
            assert!(question.contains(part), "{part} in {question}");
        }
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        assert_eq!(versions(cx), installed);
    }
    // It is there, but off.
    page.update(cx, |page, cx| {
        assert!(page.on().is_empty());
        page.turn("p", true, cx);
    });

    load("new.json", cx);
    get("p", cx);
    assert_eq!(cx.pending_prompt().unwrap().0, "Update Helper from 1.0 to 1.10?");
    cx.simulate_prompt_answer("Update");
    cx.run_until_parked();
    assert_eq!(versions(cx), ["1.10"]);
    assert_eq!(page.read_with(cx, |page, _| page.on().len()), 1, "an update stays on");

    page.update_in(cx, |page, window, cx| page.ask_remove(window, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Remove");
    cx.run_until_parked();
    assert!(versions(cx).is_empty());

    // The address is kept with the other settings.
    load("gone.json", cx);
    assert!(page.read_with(cx, |page, _| page.market.said.clone().unwrap().contains("404")));
    shown.update_in(cx, |shown, window, cx| shown.save(window, cx));
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| Settings::of(cx).plugin_list.clone()), format!("{url}gone.json"));
}
