//! Terminals in the workspace.

use std::time::{Duration, Instant};

use gpui_kit::{ClipboardItem, Focusable as _, Modifiers, MouseButton, point, px};

use super::*;
use crate::{debug::Event, terminal::Terminal, workspace::{How, Task}};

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
    cx.simulate_keystrokes("f10 ctrl-shift-t");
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

#[gpui_kit::test]
fn a_program_runs_and_is_stopped(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    let launch = |script: &str| {
        let (program, flag) = if cfg!(windows) { ("powershell", "-Command") } else { ("/bin/sh", "-c") };
        let program = program.to_string();
        debug::Launch { program, args: vec![flag.into(), script.into()], dir: sample.0.clone(), ..Default::default() }
    };
    let begin = |script: &str, cx: &mut VisualTestContext| {
        this.update_in(cx, |this, window, cx| this.begin("App", &launch(script), How { task: Task::Run, report: None }, window, cx)).unwrap();
        this.read_with(cx, |this, _| {
            assert!(this.busy() && this.panel == Some(Panel::Run));
            this.running.as_ref().unwrap().view.clone()
        })
    };
    let view = begin("echo hello; exit 4", cx);
    until(cx, |cx| !this.read_with(cx, |this, _| this.busy()));
    // PowerShell starts with an empty line.
    assert_eq!(screen(&view, cx).trim_start(), "hello\n\nProcess finished with exit code 4.");
    assert_eq!(this.read_with(cx, |this, _| this.status.clone()), "App exited with code 4");

    let view = begin("echo hello; sleep 60", cx);
    until(cx, |cx| screen(&view, cx).contains("hello"));
    this.update_in(cx, |this, window, cx| {
        this.start(Task::Build, window, cx);
        assert_eq!(this.status, "A task is already running");
        this.stop_job(cx);
        this.stop_job(cx);
    });
    until(cx, |cx| !this.read_with(cx, |this, _| this.busy()));
    assert_eq!(this.read_with(cx, |this, _| this.status.clone()), "App was stopped");
}
