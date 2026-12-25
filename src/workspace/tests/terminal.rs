//! Terminals in the workspace.

use std::time::{Duration, Instant};

use gpui_kit::{ClipboardItem, Focusable as _, Modifiers, MouseButton, point, px};

use super::*;
use crate::{debug::Event, terminal::Terminal, workspace::{Task, runs::How}};

/// What was typed for the program since the last time.
fn typed(sent: &std::sync::mpsc::Receiver<Value>) -> String {
    let typed = sent.try_iter().filter(|ask| ask["command"] == "type");
    typed.map(|ask| ask["arguments"]["text"].as_str().unwrap().to_string()).collect()
}

pub(super) fn screen(console: &Entity<Terminal>, cx: &VisualTestContext) -> String {
    console.read_with(cx, |console, _| console.text())
}

#[gpui_kit::test]
fn a_debugged_program_has_a_terminal(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let (client, sent) = debug::Client::fake();
    let (events, received) = futures::channel::mpsc::unbounded();
    this.update_in(cx, |this, window, cx| {
        this.debugger.session = Some(Default::default());
        this.converse(client.clone(), received, debug::Target::Program(Default::default()), window, cx);
    });
    let commands = serve(&client, &sent, &sample.path("App/Program.cs"), cx);
    assert!(commands.iter().any(|command| command == "launch"));
    let send = |event, cx: &mut VisualTestContext| {
        events.unbounded_send(event).unwrap();
        cx.run_until_parked();
    };
    let console = this.read_with(cx, |this, _| {
        assert!(this.panel == Some(Panel::Debug) && this.debugger.view == View::Console);
        this.debugger.console.clone().unwrap()
    });
    send(Event::Terminal("Your \x1b[31mname\x1b[0m? ".into()), cx);
    assert_eq!(screen(&console, cx), "Your name?");

    console.update_in(cx, |console, window, cx| console.focus_handle(cx).focus(window, cx));
    cx.run_until_parked();
    sent.try_iter().count();
    cx.simulate_input("Ada 1");
    cx.simulate_keystrokes("backspace up ctrl-c enter");
    assert_eq!(typed(&sent), "Ada 1\x7f\x1b[A\x03\r");
    // This key is the window's: nothing stands, so nothing steps.
    cx.simulate_keystrokes("f10");
    assert_eq!(typed(&sent), "");
    cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("a\r\nb".into())));
    cx.simulate_keystrokes("ctrl-v");
    assert_eq!(typed(&sent), "a\rb");
    send(Event::Terminal("\x1b[?2004h".into()), cx);
    cx.simulate_keystrokes("ctrl-shift-v");
    assert_eq!(typed(&sent), "\x1b[200~a\rb\x1b[201~");
    // It answers what programs ask.
    send(Event::Terminal("\x1b[6n".into()), cx);
    assert_eq!(typed(&sent), "\x1b[1;12R");

    // With text selected, the same key copies.
    let bounds = cx.debug_bounds("terminal").unwrap();
    let at = bounds.origin + point(px(24.), px(10.));
    cx.simulate_event(gpui_kit::MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.simulate_keystrokes("ctrl-c");
    let copied = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!((copied.as_str(), typed(&sent).as_str()), ("Your", ""));
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(typed(&sent), "\x03");

    send(Event::Exited(3), cx);
    send(Event::Ended, cx);
    assert_eq!(screen(&console, cx), "Your name?\n\nProcess finished with exit code 3.");
    this.read_with(cx, |this, _| {
        assert!(this.panel == Some(Panel::Debug) && this.debugger.view == View::Console);
    });
    cx.simulate_input("x");
    assert_eq!(typed(&sent), "");
    // Keys still arrive when another panel takes its place.
    this.update(cx, |this, cx| this.show_panel(Panel::Output, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("alt-9");
    assert!(this.read_with(cx, |this, _| this.panel == Some(Panel::Git)));
}

/// Waits for programs outside of the test.
#[track_caller]
pub(super) fn until(cx: &mut VisualTestContext, mut done: impl FnMut(&mut VisualTestContext) -> bool) {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "it takes too long");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[gpui_kit::test]
fn a_shell_runs_in_the_solutions_folder(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    cx.simulate_keystrokes("alt-f12");
    let shell = this.read_with(cx, |this, _| {
        assert!(this.panel == Some(Panel::Terminal));
        this.shells.list[0].view.clone()
    });
    // The prompt.
    until(cx, |cx| !screen(&shell, cx).is_empty());
    cx.simulate_input("echo 4$(ls App/App.csproj)2");
    cx.simulate_keystrokes("enter");
    until(cx, |cx| screen(&shell, cx).lines().any(|line| line.contains("App.csproj") && !line.contains("$(")));
    for shown in [false, true, false, true] {
        cx.simulate_keystrokes("alt-f12");
        cx.run_until_parked();
        assert_eq!(this.read_with(cx, |this, _| this.panel == Some(Panel::Terminal)), shown);
    }
    cx.simulate_input("exit");
    cx.simulate_keystrokes("enter");
    until(cx, |cx| this.read_with(cx, |this, _| this.shells.list.is_empty()));
    assert!(this.read_with(cx, |this, _| this.panel.is_none()));
}

/// Runs a script as if it were a project's program.
fn begin(this: &Entity<Workspace>, name: &str, script: &str, sample: &Sample, cx: &mut VisualTestContext) -> Entity<Terminal> {
    let (program, flag) = if cfg!(windows) { ("powershell", "-Command") } else { ("/bin/sh", "-c") };
    let (program, args) = (program.to_string(), vec![flag.into(), script.into()]);
    let launch = debug::Launch { program, args, dir: sample.0.clone(), ..Default::default() };
    this.update_in(cx, |this, window, cx| {
        this.begin(name, &launch, How { task: Task::Run, report: None }, window, cx).unwrap();
        assert!(this.runs.is_live(name) && !this.busy() && this.panel == Some(Panel::Run));
        this.runs.list[this.runs.shown].view.clone()
    })
}

fn names(this: &Entity<Workspace>, cx: &VisualTestContext) -> Vec<String> {
    this.read_with(cx, |this, _| this.runs.list.iter().map(|one| one.name.to_string()).collect())
}

#[gpui_kit::test]
fn a_program_runs_and_is_stopped(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let view = begin(&this, "App", "echo hello; exit 4", &sample, cx);
    until(cx, |cx| !this.read_with(cx, |this, _| this.is_live("App")));
    // PowerShell starts with an empty line.
    assert_eq!(screen(&view, cx).trim_start(), "hello\n\nProcess finished with exit code 4.");
    assert_eq!(this.read_with(cx, |this, _| this.status.clone()), "App exited with code 4");

    let view = begin(&this, "App", "echo hello; sleep 60", &sample, cx);
    assert_eq!(names(&this, cx), ["App"]);
    until(cx, |cx| screen(&view, cx).contains("hello"));
    // What runs already is not started once more without a question.
    this.update_in(cx, |this, window, cx| {
        this.start(Task::Run, window, cx);
        assert!(this.job.is_none() && this.asking == 1);
        this.stop_job(cx);
        this.stop_job(cx);
    });
    until(cx, |cx| !this.read_with(cx, |this, _| this.is_live("App")));
    assert_eq!(this.read_with(cx, |this, _| this.status.clone()), "App was stopped");
}

#[gpui_kit::test]
fn programs_run_beside_each_other(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let first = begin(&this, "One", "echo first; sleep 60", &sample, cx);
    let second = begin(&this, "Two", "echo second; sleep 60", &sample, cx);
    assert_eq!(names(&this, cx), ["One", "Two"]);
    until(cx, |cx| screen(&first, cx).contains("first") && screen(&second, cx).contains("second"));

    // Stop asks which one: here the second of the list.
    cx.simulate_keystrokes("shift-f5");
    cx.run_until_parked();
    cx.simulate_input("two");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    // Not every shell heeds Ctrl+C here; then its time runs out.
    cx.executor().advance_clock(Duration::from_secs(3));
    until(cx, |cx| !this.read_with(cx, |this, _| this.is_live("Two")));
    assert!(this.read_with(cx, |this, _| this.is_live("One")));

    // The tab of one that ended just closes, that of a live one asks.
    this.update_in(cx, |this, window, cx| this.close_run(&second, window, cx));
    assert_eq!(names(&this, cx), ["One"]);
    this.update_in(cx, |this, window, cx| this.close_run(&first, window, cx));
    cx.run_until_parked();
    cx.simulate_prompt_answer("Stop and Close");
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(3));
    until(cx, |cx| names(&this, cx).is_empty());
}
