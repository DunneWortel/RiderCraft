//! The Docker panel: what the local engine has, and what can be done with it.

use gpui_kit::component::{input::{Input, InputState}, menu::ContextMenuExt as _};

use super::*;
use crate::docker::{self, Engine, Found};

actions!([ShowDocker]);

const ROW: f32 = 24.;
/// How often the lists are read anew while they are seen.
const EVERY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Containers,
    Compose,
    Images,
    Volumes,
    Networks,
}

impl Part {
    const ALL: [Self; 5] = [Self::Containers, Self::Compose, Self::Images, Self::Volumes, Self::Networks];

    fn name(self) -> &'static str {
        match self {
            Self::Containers => "Containers",
            Self::Compose => "Compose",
            Self::Images => "Images",
            Self::Volumes => "Volumes",
            Self::Networks => "Networks",
        }
    }
}

pub(super) struct Docker {
    pub engine: Engine,
    pub found: Rc<Found>,
    pub failed: Option<SharedString>,
    part: Part,
    chosen: Option<usize>,
    reading: bool,
    /// What the engine is asked to do.
    pub busy: Option<SharedString>,
    /// Keeps the lists fresh while they are seen.
    fresh: Option<gpui_kit::Task<()>>,
}

impl Docker {
    pub fn new() -> Self {
        Self {
            engine: Engine::default(),
            found: Rc::default(),
            failed: None,
            part: Part::Containers,
            chosen: None,
            reading: false,
            busy: None,
            fresh: None,
        }
    }
}

/// One thing that can be done to a row.
#[derive(Clone)]
struct Deed {
    name: &'static str,
    icon: icons::Glyph,
    ready: bool,
    how: How,
}

#[derive(Clone)]
enum How {
    /// The engine does it.
    Ask { doing: String, args: Vec<String> },
    /// The engine does it, once the question is answered.
    Sure { question: String, note: &'static str, button: &'static str, doing: String, args: Vec<String> },
    /// It goes on in a terminal, which stays when it is done if that is said.
    Show { name: String, args: Vec<String>, stays: bool },
    Open(PathBuf),
}

/// What a row shows, and what can be done to it.
struct Row {
    name: String,
    cells: Vec<String>,
    live: Option<bool>,
    deeds: Vec<Deed>,
}

fn args(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| arg.to_string()).collect()
}

fn ask(name: &'static str, icon: icons::Glyph, ready: bool, doing: String, words: &[&str]) -> Deed {
    Deed { name, icon, ready, how: How::Ask { doing, args: args(words) } }
}

fn remove(name: &str, ready: bool, note: &'static str, words: &[&str]) -> Deed {
    let (question, doing) = (format!("Remove {name}?"), format!("Removing {name}"));
    let how = How::Sure { question, note, button: "Remove", doing, args: args(words) };
    Deed { name: "Remove…", icon: icons::DELETE, ready, how }
}

fn containers(found: &Found) -> Vec<Row> {
    let row = |one: &docker::Container| {
        let (id, name, runs) = (one.id.as_str(), &one.names, one.runs());
        let shell = "command -v bash >/dev/null 2>&1 && exec bash || exec sh";
        let logs = args(&["container", "logs", "--follow", "--tail", "1000", id]);
        let enter = args(&["container", "exec", "--interactive", "--tty", id, "sh", "-c", shell]);
        let note = if runs { "It is running, and is stopped first." } else { "What it wrote to its own disk is lost." };
        Row {
            name: name.clone(),
            cells: vec![one.image.clone(), one.status.clone(), one.ports.clone()],
            live: Some(runs),
            deeds: vec![
                match runs {
                    true => ask("Stop", icons::STOP, true, format!("Stopping {name}"), &["container", "stop", id]),
                    false => ask("Start", icons::RUN, true, format!("Starting {name}"), &["container", "start", id]),
                },
                ask("Restart", icons::REFRESH, runs, format!("Restarting {name}"), &["container", "restart", id]),
                Deed {
                    name: "Show Logs",
                    icon: icons::TEXT,
                    ready: true,
                    how: How::Show { name: format!("{name} logs"), args: logs, stays: true },
                },
                Deed {
                    name: "Open Shell",
                    icon: icons::CONSOLE,
                    ready: runs,
                    how: How::Show { name: name.clone(), args: enter, stays: false },
                },
                remove(name, true, note, &["container", "rm", "--force", id]),
            ],
        }
    };
    found.containers.iter().map(row).collect()
}

/// What starts the containers of compose files.
fn up(files: &[PathBuf], name: &str) -> How {
    let mut words = args(&["compose"]);
    // Files that were found are named by their folder, as Compose does by itself.
    if !name.is_empty() {
        words.extend(["--project-name".to_string(), name.to_string()]);
    }
    words.extend(files.iter().flat_map(|file| ["--file".to_string(), file.display().to_string()]));
    words.extend(args(&["up", "--detach", "--build"]));
    How::Show { name: "compose up".into(), args: words, stays: true }
}

fn composed(found: &Found) -> Vec<Row> {
    let row = |one: &docker::Composed| {
        let (name, files, known) = (one.name.as_str(), one.files(), !one.name.is_empty());
        let there = files.iter().all(|file| file.is_file()) && !files.is_empty();
        let folder = files.first().and_then(|file| file.parent()?.file_name()).unwrap_or_default().to_string_lossy();
        let of = |deed: &'static str| ["compose", "--project-name", name, deed];
        let note = "Its containers and networks go; its volumes stay.";
        let mut down = remove(name, known, note, &of("down"));
        down.name = "Down…";
        if let How::Sure { question, button, doing, .. } = &mut down.how {
            (*question, *button, *doing) = (format!("Take {name} down?"), "Take Down", format!("Taking {name} down"));
        }
        Row {
            name: if known { name.into() } else { folder.into() },
            cells: vec![
                if known { one.status.clone() } else { "not run yet".into() },
                files.iter().map(|file| file.display().to_string()).collect::<Vec<_>>().join(", "),
            ],
            live: Some(one.runs()),
            deeds: vec![
                Deed { name: "Up", icon: icons::RUN, ready: there, how: up(&files, name) },
                ask("Stop", icons::STOP, one.runs(), format!("Stopping {name}"), &of("stop")),
                ask("Restart", icons::REFRESH, one.runs(), format!("Restarting {name}"), &of("restart")),
                Deed {
                    name: "Show Logs",
                    icon: icons::TEXT,
                    ready: known,
                    how: How::Show {
                        name: format!("{name} logs"),
                        args: args(&["compose", "--project-name", name, "logs", "--follow", "--tail", "1000"]),
                        stays: true,
                    },
                },
                Deed {
                    name: "Open File",
                    icon: icons::EDIT,
                    ready: there,
                    how: How::Open(files.first().cloned().unwrap_or_default()),
                },
                down,
            ],
        }
    };
    found.composed.iter().map(row).collect()
}

fn rows(found: &Found, part: Part) -> Vec<Row> {
    let plain = |name: String, cells: Vec<String>, deed: Deed| Row { name, cells, live: None, deeds: vec![deed] };
    match part {
        Part::Containers => containers(found),
        Part::Compose => composed(found),
        Part::Images => found.images.iter().map(|one| {
            let name = one.name();
            let deed = remove(&name, true, "Containers that need it have to go first.", &["image", "rm", &name]);
            plain(name, vec![one.id.clone(), one.size.clone(), one.created_since.clone()], deed)
        }).collect(),
        Part::Volumes => found.volumes.iter().map(|one| {
            let deed = remove(&one.name, true, "All data in it is lost.", &["volume", "rm", &one.name]);
            plain(one.name.clone(), vec![one.driver.clone()], deed)
        }).collect(),
        Part::Networks => found.networks.iter().map(|one| {
            let note = "Containers that use it have to go first.";
            let deed = remove(&one.name, !one.fixed(), note, &["network", "rm", &one.name]);
            plain(one.name.clone(), vec![one.driver.clone(), one.scope.clone()], deed)
        }).collect(),
    }
}

impl Workspace {
    pub(super) fn show_docker(&mut self, _: &ShowDocker, window: &mut Window, cx: &mut Context<Self>) {
        self.show_panel(Panel::Docker, cx);
        self.read_docker(window, cx);
        self.docker.fresh = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                let seen = this.update_in(cx, |this, window, cx| {
                    let seen = this.panel == Some(Panel::Docker);
                    if seen {
                        this.read_docker(window, cx);
                    }
                    seen
                });
                if !seen.unwrap_or(false) {
                    return;
                }
            }
        }));
    }

    fn read_docker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.docker.reading, true) {
            return;
        }
        let engine = self.docker.engine.clone();
        let folders = self.scan.as_ref().map(|scan| {
            let projects = scan.solution.projects.iter().map(|project| project.dir().to_path_buf());
            std::iter::once(scan.solution.dir().to_path_buf()).chain(projects).collect::<Vec<_>>()
        });
        let read = cx.background_spawn(async move { engine.read(&folders.unwrap_or_default()) });
        cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            this.update(cx, |this, cx| {
                this.docker.reading = false;
                match read {
                    Ok(found) => {
                        this.docker.failed = None;
                        // Another row may be in its place now.
                        if *this.docker.found != found {
                            let name = |found: &Found, at: usize| rows(found, this.docker.part).get(at).map(|row| row.name.clone());
                            let old = this.docker.chosen.and_then(|at| name(&this.docker.found, at));
                            let new = rows(&found, this.docker.part);
                            this.docker.chosen = new.iter().position(|row| Some(&row.name) == old.as_ref());
                            this.docker.found = Rc::new(found);
                        }
                    }
                    Err(error) => {
                        this.docker.failed = Some(format!("{error:#}").into());
                        this.docker.found = Rc::default();
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn do_docker(&mut self, how: How, window: &mut Window, cx: &mut Context<Self>) {
        match how {
            How::Ask { doing, args } => self.ask_docker(doing, args, window, cx),
            How::Sure { question, note, button, doing, args } => {
                self.confirm(PromptLevel::Warning, &question, note, button, window, cx, move |this, window, cx| {
                    this.ask_docker(doing, args, window, cx)
                })
            }
            How::Show { name, args, stays } => {
                let program = self.docker.engine.program.clone();
                self.run_in_terminal(&name, &program, &args, None, stays, window, cx);
            }
            How::Open(file) => self.open_file(&file, None, window, cx),
        }
    }

    fn ask_docker(&mut self, doing: String, args: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(busy) = &self.docker.busy {
            let busy = format!("{busy} is not done yet");
            return self.set_status(busy, cx);
        }
        self.docker.busy = Some(doing.clone().into());
        self.set_status(format!("{doing}…"), cx);
        let engine = self.docker.engine.clone();
        let done = cx.background_spawn(async move { engine.ask(&args) });
        cx.spawn_in(window, async move |this, cx| {
            let done = done.await;
            this.update_in(cx, |this, window, cx| {
                this.docker.busy = None;
                match done {
                    Ok(_) => this.set_status(format!("{doing}: done"), cx),
                    Err(error) => this.failed(&format!("{doing} did not work"), &error, cx),
                }
                this.read_docker(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Starts the containers of a compose file.
    pub(super) fn compose_up(&mut self, file: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.do_docker(up(&[file], ""), window, cx);
    }

    /// Asks what the image of a Dockerfile is to be called, and builds it.
    pub(super) fn ask_image(&mut self, file: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let name = docker::image_name(file.parent().unwrap_or(Path::new(".")));
        let folder = docker::context(&file, &text).display().to_string();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let folder = cx.new(|cx| InputState::new(window, cx).default_value(folder));
        let this = cx.entity().downgrade();
        let opening = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if opening.replace(false) {
                name.update(cx, |input, cx| input.focus(window, cx));
            }
            let labeled = |label: &'static str, input: &Entity<InputState>| {
                let label = div().w(px(70.)).flex_none().text_color(cx.theme().muted_foreground).child(label);
                div().flex().items_center().gap_2().child(label).child(div().flex_1().child(Input::new(input)))
            };
            let accept = {
                let (this, file, name, folder) = (this.clone(), file.clone(), name.clone(), folder.clone());
                move |window: &mut Window, cx: &mut App| {
                    let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
                    let (name, folder) = (text(&name), text(&folder));
                    if name.is_empty() || !Path::new(&folder).is_dir() {
                        return false;
                    }
                    let words = args(&["build", "--file", &file.display().to_string(), "--tag", &name, &folder]);
                    this.update(cx, |this, cx| {
                        this.do_docker(How::Show { name: format!("build {name}"), args: words, stays: true }, window, cx)
                    })
                    .ok();
                    true
                }
            };
            let build = Button::new("accept").primary().label("Build").on_click({
                let accept = accept.clone();
                move |_, window, cx| {
                    if accept(window, cx) {
                        window.close_dialog(cx);
                    }
                }
            });
            dialog.title("Build Image").w(px(520.)).on_ok(move |_, window, cx| accept(window, cx)).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .text_sm()
                    .child(labeled("Name", &name))
                    .child(labeled("Folder", &folder))
                    .child(div().flex().justify_end().child(build)),
            )
        });
    }

    pub(super) fn render_docker(&self, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let found = &self.docker.found;
        let count = |part| match part {
            Part::Containers => found.containers.len(),
            Part::Compose => found.composed.len(),
            Part::Images => found.images.len(),
            Part::Volumes => found.volumes.len(),
            Part::Networks => found.networks.len(),
        };
        let tabs = Part::ALL.map(|part| {
            chosen_tab(self.docker.part == part)
                .id(part.name())
                .debug_selector(move || format!("docker-{}", part.name()))
                .px(px(8.))
                .cursor_pointer()
                .child(match count(part) {
                    0 => part.name().to_string(),
                    count => format!("{} ({count})", part.name()),
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    (this.docker.part, this.docker.chosen) = (part, None);
                    cx.notify();
                }))
        });
        let rows = rows(found, self.docker.part);
        let chosen = self.docker.chosen.and_then(|at| rows.get(at));
        let deeds = chosen.into_iter().flat_map(|row| row.deeds.clone()).map(|deed| {
            let ready = deed.ready && self.docker.busy.is_none();
            frame::tool(deed.name, deed.icon, 24., deed.name, ready)
                .debug_selector(move || format!("docker-{}", deed.name))
                .on_click(cx.listener(move |this, _, window, cx| this.do_docker(deed.how.clone(), window, cx)))
        });
        let bar = div()
            .flex_none()
            .h(px(34.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(4.))
            .children(tabs)
            .child(button("docker-refresh", icons::REFRESH, "Refresh").on_click(cx.listener(
                |this, _, window, cx| this.read_docker(window, cx),
            )))
            .child(div().w(px(12.)))
            .children(deeds)
            .child(div().flex_1())
            .children(self.docker.busy.clone().map(|busy| div().text_color(quiet).child(format!("{busy}…"))));
        let page = match &self.docker.failed {
            Some(failed) => div().p(px(10.)).text_color(look::ERROR.rgb()).child(failed.clone()).into_any_element(),
            None if rows.is_empty() => {
                let text = if self.docker.reading { "Reading…" } else { "There are none" };
                div().p(px(10.)).text_color(quiet).child(text).into_any_element()
            }
            None => {
                let rows = Rc::new(rows);
                uniform_list(
                    "docker-rows",
                    rows.len(),
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        range.map(|at| this.render_docker_row(at, &rows[at], cx)).collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .min_h_0()
                .into_any_element()
            }
        };
        div().size_full().flex().flex_col().text_sm().child(bar).child(page).into_any_element()
    }

    fn render_docker_row(&self, at: usize, row: &Row, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let light = row.live.map(|live| {
            let shade = if live { look::RUNS } else { look::EDGE };
            div().flex_none().size(px(8.)).rounded_full().bg(shade.rgb())
        });
        let (this, deeds, name) = (cx.entity().downgrade(), row.deeds.clone(), row.name.clone());
        let cells = row.cells.iter().enumerate();
        let cells = cells.map(|(i, cell)| div().when(i > 0, |cell| cell.text_color(quiet)).flex_1().min_w_0().truncate().child(cell.clone()));
        div()
            .id(("docker-row", at))
            .debug_selector(|| format!("docker-row-{at}"))
            .w_full()
            .h(px(ROW))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(8.))
            .whitespace_nowrap()
            .cursor_pointer()
            .map(|line| match self.docker.chosen == Some(at) {
                true => line.bg(look::TAB.rgb()),
                false => line.hover(|line| line.bg(cx.theme().list_hover)),
            })
            .children(light)
            .child(div().w(px(260.)).flex_none().truncate().child(row.name.clone()))
            .children(cells)
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.docker.chosen = Some(at);
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, _, _, cx| {
                this.docker.chosen = Some(at);
                cx.notify();
            }))
            .context_menu(move |menu, _, _| {
                let menu = deeds.iter().cloned().fold(menu, |menu, deed| {
                    let this = this.clone();
                    menu.item(PopupMenuItem::new(deed.name).disabled(!deed.ready).on_click(move |_, window, cx| {
                        this.update(cx, |this, cx| this.do_docker(deed.how.clone(), window, cx)).ok();
                    }))
                });
                let name = name.clone();
                menu.item(PopupMenuItem::new("Copy Name").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(name.clone()))
                }))
            })
    }
}
