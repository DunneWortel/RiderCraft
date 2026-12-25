//! The Docker panel, with a command that only writes down what it is asked.

use std::time::{Duration, Instant};

use super::*;
use crate::{docker::Engine, workspace::docker::ShowDocker};

const WEB: &str = r#"{"ID":"4c01","Image":"nginx","Names":"web","State":"running","Status":"Up 2 hours"}"#;
const CACHE: &str = r#"{"ID":"4c02","Image":"redis","Names":"cache","State":"exited","Status":"Exited (0)"}"#;

/// Answers with the file that is named after its first two words, if there is one.
fn fake(sample: &Sample) -> Engine {
    std::fs::create_dir_all(sample.path("fake")).unwrap();
    sample.write("fake/container-ls.txt", &format!("{WEB}\n{CACHE}\n"));
    sample.write("fake/image-ls.txt", "{\"ID\":\"ab\",\"Repository\":\"redis\",\"Tag\":\"7\",\"Size\":\"40MB\"}\n");
    sample.write("fake/network-ls.txt", "{\"Name\":\"bridge\",\"Driver\":\"bridge\",\"Scope\":\"local\"}\n");
    sample.write("fake/image-rm.fail", "it is being used\n");
    let program = if cfg!(windows) {
        let script = "@echo off\r\necho %*>>\"%~dp0asked.txt\"\r\nif exist \"%~dp0%1-%2.fail\" (type \"%~dp0%1-%2.fail\" 1>&2 & exit /b 1)\r\nif exist \"%~dp0%1-%2.txt\" type \"%~dp0%1-%2.txt\"\r\nexit /b 0\r\n";
        sample.write("fake/docker.cmd", script);
        sample.path("fake/docker.cmd")
    } else {
        let script = "#!/bin/sh\nhere=$(dirname \"$0\")\necho \"$@\" >> \"$here/asked.txt\"\n[ -f \"$here/$1-$2.fail\" ] && cat \"$here/$1-$2.fail\" >&2 && exit 1\n[ -f \"$here/$1-$2.txt\" ] && cat \"$here/$1-$2.txt\"\nexit 0\n";
        sample.write("fake/docker", script);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(sample.path("fake/docker"), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        sample.path("fake/docker")
    };
    Engine { program: program.into() }
}

fn show<'a>(sample: &Sample, cx: &'a mut TestAppContext) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let engine = fake(sample);
    let (this, cx) = sample.open(cx);
    this.update(cx, |this, _| this.docker.engine = engine);
    cx.dispatch_action(ShowDocker);
    cx.run_until_parked();
    (this, cx)
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not there"));
    cx.simulate_click(bounds.center(), Default::default());
    cx.run_until_parked();
}

fn asked(sample: &Sample, what: &str) -> bool {
    sample.read("fake/asked.txt").lines().any(|line| line.replace('"', "").contains(what))
}

/// Waits for the command in a terminal.
fn until_asked(sample: &Sample, what: &str, cx: &mut VisualTestContext) {
    let start = Instant::now();
    while !asked(sample, what) {
        cx.run_until_parked();
        assert!(start.elapsed() < Duration::from_secs(30), "{}", sample.read("fake/asked.txt"));
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[gpui_kit::test]
fn containers_are_listed_stopped_and_removed(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = show(&sample, cx);
    this.read_with(cx, |this, _| assert_eq!(this.docker.found.containers.len(), 2));
    click("docker-row-0", cx);
    click("docker-Stop", cx);
    assert!(asked(&sample, "container stop 4c01"));

    click("docker-row-1", cx);
    click("docker-Start", cx);
    assert!(asked(&sample, "container start 4c02"));

    click("docker-Remove…", cx);
    assert!(!asked(&sample, "container rm"), "it did not ask first");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(!asked(&sample, "container rm"));
    click("docker-Remove…", cx);
    cx.simulate_prompt_answer("Remove");
    cx.run_until_parked();
    assert!(asked(&sample, "container rm --force 4c02"));
}

#[gpui_kit::test]
fn what_the_engine_refuses_is_told(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = show(&sample, cx);
    click("docker-Images", cx);
    click("docker-row-0", cx);
    click("docker-Remove…", cx);
    cx.simulate_prompt_answer("Remove");
    cx.run_until_parked();
    assert!(asked(&sample, "image rm redis:7"));
    let told = this.read_with(cx, |this, _| this.docker.busy.is_none() && this.notices.list.iter().any(|one| one.title.contains("did not work")));
    assert!(told, "{}", this.read_with(cx, |this, _| this.status.clone()));
    // The engine's own networks stay.
    click("docker-Networks", cx);
    click("docker-row-0", cx);
    click("docker-Remove…", cx);
    assert!(!cx.has_pending_prompt());
}

#[gpui_kit::test]
fn lists_are_read_again_while_they_are_seen(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = show(&sample, cx);
    sample.write("fake/container-ls.txt", &format!("{CACHE}\n"));
    cx.executor().advance_clock(Duration::from_secs(6));
    cx.run_until_parked();
    this.read_with(cx, |this, _| assert_eq!(this.docker.found.containers.len(), 1));
    this.update(cx, |this, _| this.panel = None);
    cx.executor().advance_clock(Duration::from_secs(6));
    cx.run_until_parked();
    let before = sample.read("fake/asked.txt");
    cx.executor().advance_clock(Duration::from_secs(20));
    cx.run_until_parked();
    assert_eq!(sample.read("fake/asked.txt"), before);
}

#[gpui_kit::test]
fn a_missing_engine_is_told(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (this, cx) = sample.open(cx);
    this.update(cx, |this, _| this.docker.engine = Engine { program: "no-such-docker".into() });
    cx.dispatch_action(ShowDocker);
    cx.run_until_parked();
    assert!(this.read_with(cx, |this, _| this.docker.failed.as_ref().is_some_and(|text| text.contains("not found"))));
}

#[gpui_kit::test]
fn logs_compose_files_and_images_run_in_terminals(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let sample = Sample::new();
    sample.write("compose.yml", "services: {}\n");
    sample.write("App/Dockerfile", "FROM sdk\nCOPY App/App.csproj App/\n");
    let (this, cx) = show(&sample, cx);
    click("docker-row-0", cx);
    click("docker-Show Logs", cx);
    until_asked(&sample, "container logs --follow --tail 1000 4c01", cx);

    this.update_in(cx, |this, window, cx| this.show_docker(&ShowDocker, window, cx));
    cx.run_until_parked();
    click("docker-Compose", cx);
    click("docker-row-0", cx);
    click("docker-Up", cx);
    until_asked(&sample, "compose.yml up --detach --build", cx);

    this.update_in(cx, |this, window, cx| this.ask_image(sample.path("App/Dockerfile"), window, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    until_asked(&sample, "--tag app", cx);
    // They stay to be read.
    this.read_with(cx, |this, _| assert_eq!(this.shells.list.len(), 3));
}
