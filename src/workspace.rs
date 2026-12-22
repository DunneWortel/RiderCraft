//! The main window: solution explorer, editor tabs, and the build panel.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc::UnboundedReceiver};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, TitleBar,
    button::{Button, ButtonVariants as _},
    h_resizable,
    input::{
        Editor, EditorState, GoToDefinition, InputEvent, Position, ShowCompletions, ShowHover,
    },
    list::ListItem,
    menu::{DropdownMenu as _, PopupMenuItem},
    resizable_panel,
    status_bar::StatusBar,
    tab::{Tab, TabBar},
    tree::{Tree, TreeItem, TreeState},
    v_resizable,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::{
    csharp::{self, Buffer},
    document::{self, Format},
    dotnet::{self, Event, Job, Problem, Severity},
    look,
    lsp::{self, Client},
    solution::{self, Node, Project, Solution},
};

actions!([OpenSolution, Save, SaveAll, CloseTab, Build, Run, Test, Stop]);

const MAX_OUTPUT_LINES: usize = 20_000;
/// How long typing has to pause before a file is checked.
const CHECK_DELAY: Duration = Duration::from_millis(300);

pub fn bind_keys(cx: &mut App) {
    let keys: [(&str, Box<dyn Action>); 8] = [
        ("secondary-shift-o", Box::new(OpenSolution)),
        ("secondary-s", Box::new(Save)),
        ("secondary-shift-s", Box::new(SaveAll)),
        ("secondary-w", Box::new(CloseTab)),
        ("secondary-shift-b", Box::new(Build)),
        ("f5", Box::new(Run)),
        ("secondary-shift-t", Box::new(Test)),
        ("shift-f5", Box::new(Stop)),
    ];
    // `load` resolves `secondary` to Cmd on macOS and Ctrl elsewhere.
    let bindings: Vec<KeyBinding> = keys
        .into_iter()
        .map(|(keys, action)| {
            KeyBinding::load(keys, action, None, false, None, cx).expect("valid keystroke")
        })
        .collect();
    cx.bind_keys(bindings);
    let editor = Some("Input && mode == editor");
    cx.bind_keys([
        KeyBinding::new("f12", GoToDefinition, editor),
        KeyBinding::new("ctrl-space", ShowCompletions, editor),
        KeyBinding::new("ctrl-k ctrl-i", ShowHover, editor),
    ]);
}

struct Document {
    path: PathBuf,
    format: Format,
    editor: Entity<EditorState>,
    dirty: bool,
    /// The language server's side of a C# file.
    buffer: Option<Rc<Buffer>>,
    _check: gpui_kit::Task<()>,
    _changes: Subscription,
}

impl Document {
    fn name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// Framework code that the language server decompiled into a temporary file.
    fn generated(&self) -> bool {
        self.path.iter().any(|part| part == "MetadataAsSource")
    }

    fn save(&mut self, cx: &App) -> std::io::Result<()> {
        let text = self.editor.read(cx).value();
        std::fs::write(&self.path, document::encode(&text, self.format))?;
        self.dirty = false;
        if let Some(buffer) = &self.buffer {
            buffer.saved(self.editor.read(cx).text());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Output,
    Problems,
}

#[derive(Clone, Copy, PartialEq)]
enum Task {
    Build,
    Run,
    Test,
}

impl Task {
    fn label(self) -> &'static str {
        match self {
            Task::Build => "Build",
            Task::Run => "Run",
            Task::Test => "Test",
        }
    }
}

pub struct Workspace {
    focus: FocusHandle,
    solution: Option<Solution>,
    runnable: Vec<Project>,
    startup: usize,
    tree: Entity<TreeState>,
    /// Shown behind a tree row's name, by row id.
    notes: Rc<HashMap<SharedString, SharedString>>,
    explorer: bool,
    documents: Vec<Document>,
    active: usize,
    panel: Option<Panel>,
    output: Rc<Vec<SharedString>>,
    output_scroll: UniformListScrollHandle,
    /// What the panel lists: `checked`, then `built` for the other files.
    problems: Rc<Vec<Problem>>,
    built: Vec<Problem>,
    checked: BTreeMap<PathBuf, Vec<Problem>>,
    seen: HashSet<(PathBuf, u32, u32, String)>,
    job: Option<(Task, Job)>,
    stopped: bool,
    status: SharedString,
    server: Option<Client>,
    server_status: SharedString,
    _server: gpui_kit::Task<()>,
}

impl Workspace {
    pub fn new(target: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.may_close(window, cx)).unwrap_or(true)
        });
        let mut this = Self {
            focus,
            solution: None,
            runnable: Vec::new(),
            startup: 0,
            tree: cx.new(|cx| TreeState::new(cx)),
            notes: Rc::default(),
            explorer: true,
            documents: Vec::new(),
            active: 0,
            panel: Some(Panel::Output),
            output: Rc::default(),
            output_scroll: UniformListScrollHandle::new(),
            problems: Rc::default(),
            built: Vec::new(),
            checked: BTreeMap::new(),
            seen: HashSet::new(),
            job: None,
            stopped: false,
            status: "Ready".into(),
            server: None,
            server_status: SharedString::default(),
            _server: gpui_kit::Task::ready(()),
        };
        if let Some(target) = target {
            this.load(target, cx);
        }
        this
    }

    // Solution

    fn load(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.set_status(format!("Loading {}…", path.display()), cx);
        let scan = cx.background_spawn(async move {
            let solution = Solution::open(&path)?;
            let trees: Vec<Vec<Node>> =
                solution.projects.iter().map(|p| solution::files(p.dir())).collect();
            let runnable: Vec<Project> =
                solution.projects.iter().filter(|p| p.is_runnable()).cloned().collect();
            anyhow::Ok((solution, trees, runnable))
        });
        cx.spawn(async move |this, cx| {
            let result = scan.await;
            this.update(cx, |this, cx| match result {
                Ok((solution, trees, runnable)) => {
                    let mut notes = HashMap::new();
                    let projects = solution.projects.iter().zip(trees).collect();
                    let root = TreeItem::new("solution", solution.name.clone())
                        .folder(true)
                        .expanded(true)
                        .children(project_items(projects, "folder:", &mut notes));
                    notes.insert("solution".into(), count_projects(solution.projects.len()));
                    this.notes = Rc::new(notes);
                    this.tree.update(cx, |tree, cx| tree.set_items(vec![root], cx));
                    let count = count_projects(solution.projects.len());
                    this.runnable = runnable;
                    this.startup = 0;
                    this.start_server(solution.path.clone(), cx);
                    this.solution = Some(solution);
                    this.set_status(format!("Loaded {count}"), cx);
                }
                Err(error) => this.set_status(format!("{error:#}"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn open_solution(&mut self, _: &OpenSolution, _: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open solution or project".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.into_iter().next()
            {
                this.update(cx, |this, cx| this.load(path, cx)).ok();
            }
        })
        .detach();
    }

    // C# language server

    /// Starts the server for a solution, in place of the one before it.
    fn start_server(&mut self, target: PathBuf, cx: &mut Context<Self>) {
        self.server = None;
        self.checked.clear();
        for document in &mut self.documents {
            document.buffer = None;
        }
        self._server = cx.spawn(async move |this, cx| {
            let say = |text: String, cx: &mut AsyncApp| {
                this.update(cx, |this, cx| {
                    this.server_status = text.into();
                    cx.notify();
                })
                .ok();
            };
            let mut server = cx.background_spawn(async { lsp::installed() }).await;
            if server.is_none() {
                say("Downloading C# support (once, about 280 MB)…".into(), cx);
                match cx.background_spawn(async { lsp::install() }).await {
                    Ok(installed) => server = Some(installed),
                    Err(error) => return say(format!("No C# support: {error:#}"), cx),
                }
            }
            let Some(server) = server else { return };
            say("C#: loading projects…".into(), cx);
            let started = cx.background_spawn(async move { Client::start(&server, &target).await });
            match started.await {
                Ok((client, events)) => {
                    this.update(cx, |this, cx| {
                        this.server = Some(client);
                        for index in 0..this.documents.len() {
                            this.connect(index, cx);
                        }
                    })
                    .ok();
                    Self::listen(this, events, cx).await;
                }
                Err(error) => say(format!("No C# support: {error:#}"), cx),
            }
        });
    }

    async fn listen(
        this: WeakEntity<Self>,
        mut events: UnboundedReceiver<lsp::Event>,
        cx: &mut AsyncApp,
    ) {
        while let Some(event) = events.next().await {
            let updated = this.update(cx, |this, cx| {
                match event {
                    lsp::Event::Loaded => this.server_status = "C#: ready".into(),
                    lsp::Event::Refresh => {}
                    lsp::Event::Exited => {
                        this.server = None;
                        this.server_status = "C# support stopped; open the solution again to restart it".into();
                    }
                }
                for index in 0..this.documents.len() {
                    if this.documents[index].buffer.is_some() {
                        // Has the editor ask for its colors again.
                        this.documents[index].editor.update(cx, |editor, cx| editor.refresh(cx));
                    }
                    this.check(index, CHECK_DELAY, cx);
                }
                cx.notify();
            });
            if updated.is_err() {
                break;
            }
        }
    }

    /// Hands an open C# file to the server.
    fn connect(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(client), Some(document)) = (&self.server, self.documents.get_mut(index)) else {
            return;
        };
        if document::language(&document.path) != "csharp" {
            return;
        }
        let Ok(uri) = lsp::uri(&document.path) else { return };
        let this = cx.entity().downgrade();
        let client = client.clone();
        document.buffer = Some(document.editor.update(cx, |editor, cx| {
            let buffer = Buffer::open(client, uri, editor.text());
            buffer.attach(editor);
            editor.lsp_mut().show_document = Some(Rc::new(move |target, window, cx| {
                let Some(path) = lsp::path(target.uri.as_str()) else { return false };
                let at = target.selection.map(|range| range.start);
                let this = this.clone();
                // The editor that asks is still being updated.
                window.defer(cx, move |window, cx| {
                    this.update(cx, |this, cx| this.open_file(&path, at, window, cx)).ok();
                });
                true
            }));
            editor.refresh(cx);
            buffer
        }));
        if !document.generated() {
            self.check(index, Duration::ZERO, cx);
        }
    }

    /// Asks what is wrong with a file, unless it changes again before `delay`.
    fn check(&mut self, index: usize, delay: Duration, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get_mut(index) else { return };
        let Some(buffer) = document.buffer.clone() else { return };
        let (editor, path) = (document.editor.clone(), document.path.clone());
        document._check = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let text = editor.read_with(cx, |editor, _| editor.text().clone());
            let found = match buffer.diagnostics(&text).await {
                Ok(found) => found,
                Err(error) => return log::warn!("checking {}: {error:#}", path.display()),
            };
            this.update(cx, |this, cx| {
                let problems = found.iter().filter_map(|d| Problem::from_diagnostic(&path, d)).collect();
                this.checked.insert(path, problems);
                this.list_problems();
                editor.update(cx, |editor, cx| {
                    if let Some(shown) = editor.diagnostics_mut() {
                        shown.reset(&text);
                        shown.extend(found.into_iter().map(csharp::visible));
                    }
                    cx.notify();
                });
                cx.notify();
            })
            .ok();
        });
    }

    fn list_problems(&mut self) {
        let elsewhere = self.built.iter().filter(|p| !self.checked.contains_key(&p.path));
        self.problems = Rc::new(self.checked.values().flatten().chain(elsewhere).cloned().collect());
    }

    // Documents

    /// `at` counts columns in UTF-16 units, as compilers do.
    fn open_file(
        &mut self,
        path: &Path,
        at: Option<Position>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = match self.documents.iter().position(|d| d.path == path) {
            Some(index) => index,
            None => {
                let (text, format) = match document::load(path) {
                    Ok(loaded) => loaded,
                    Err(error) => {
                        return self.set_status(format!("{}: {error:#}", path.display()), cx);
                    }
                };
                let editor = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language(document::language(path))
                        .line_number(true)
                        .soft_wrap(false)
                        .searchable(true)
                        .default_value(text)
                });
                let changes = cx.subscribe(&editor, |this, editor, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change)
                        && let Some(document) =
                            this.documents.iter_mut().find(|d| d.editor == editor)
                    {
                        document.dirty = true;
                        cx.notify();
                        let index = this.documents.iter().position(|d| d.editor == editor);
                        this.check(index.unwrap_or_default(), CHECK_DELAY, cx);
                    }
                });
                self.documents.push(Document {
                    path: path.to_path_buf(),
                    format,
                    editor,
                    dirty: false,
                    buffer: None,
                    _check: gpui_kit::Task::ready(()),
                    _changes: changes,
                });
                self.connect(self.documents.len() - 1, cx);
                self.documents.len() - 1
            }
        };
        self.activate(index, window, cx);
        if let Some(at) = at {
            self.documents[index]
                .editor
                .update(cx, |editor, cx| {
                    let at = csharp::from_utf16(editor.text(), at);
                    editor.set_cursor_position(at, window, cx);
                });
        }
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = index;
        match self.documents.get(index) {
            Some(document) => document.editor.update(cx, |editor, cx| editor.focus(window, cx)),
            None => self.focus.focus(window, cx),
        }
        cx.notify();
    }

    fn save_at(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let Some(document) = self.documents.get_mut(index) else {
            return true;
        };
        let name = document.name();
        let result = document.save(cx);
        let saved = result.is_ok();
        self.set_status(
            match result {
                Ok(()) => format!("Saved {name}"),
                Err(error) => format!("Could not save {name}: {error}"),
            },
            cx,
        );
        saved
    }

    fn save(&mut self, _: &Save, _: &mut Window, cx: &mut Context<Self>) {
        self.save_at(self.active, cx);
    }

    fn save_dirty(&mut self, cx: &mut Context<Self>) -> bool {
        (0..self.documents.len()).all(|i| !self.documents[i].dirty || self.save_at(i, cx))
    }

    fn save_all(&mut self, _: &SaveAll, _: &mut Window, cx: &mut Context<Self>) {
        self.save_dirty(cx);
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close(self.active, window, cx);
    }

    fn close(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(index) else {
            return;
        };
        if !document.dirty {
            return self.remove(index, window, cx);
        }
        let path = document.path.clone();
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Save changes to {}?", document.name()),
            None,
            &["Save", "Don't Save", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                // Tabs may have moved while the prompt was open.
                let Some(index) = this.documents.iter().position(|d| d.path == path) else {
                    return;
                };
                let close = match answer {
                    Ok(0) => this.save_at(index, cx),
                    Ok(1) => true,
                    _ => false,
                };
                if close {
                    this.remove(index, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn remove(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let document = self.documents.remove(index);
        if let Some(buffer) = &document.buffer {
            buffer.close();
        }
        if document.dirty {
            // They were about text that is gone now.
            self.checked.remove(&document.path);
            self.list_problems();
        }
        let active = if index < self.active { self.active - 1 } else { self.active };
        self.activate(active.min(self.documents.len().saturating_sub(1)), window, cx);
    }

    /// Asks about unsaved files; closes the window itself once answered.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let unsaved = self.documents.iter().filter(|d| d.dirty).count();
        if unsaved == 0 {
            self.stop_job();
            return true;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Save {unsaved} changed file{}?", if unsaved == 1 { "" } else { "s" }),
            None,
            &["Save All", "Don't Save", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                let close = match answer {
                    Ok(0) => this.save_dirty(cx),
                    Ok(1) => true,
                    _ => false,
                };
                if close {
                    this.stop_job();
                    window.remove_window();
                }
            })
            .ok();
        })
        .detach();
        false
    }

    // Build, run, test

    fn start(&mut self, task: Task, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return self.set_status("A task is already running", cx);
        }
        let Some(solution) = &self.solution else {
            return self.set_status("Open a solution first", cx);
        };
        let (args, target, dir): (&[&str], _, _) = match task {
            Task::Build => (&["build"], solution.path.clone(), solution.dir().to_path_buf()),
            Task::Test => (&["test"], solution.path.clone(), solution.dir().to_path_buf()),
            Task::Run => match self.runnable.get(self.startup) {
                Some(project) => {
                    (&["run", "--project"], project.path.clone(), project.dir().to_path_buf())
                }
                None => return self.set_status("No project here can be run", cx),
            },
        };
        if !self.save_dirty(cx) {
            return;
        }
        let (job, mut events) = match Job::start(args, &target, &dir) {
            Ok(started) => started,
            Err(error) => return self.set_status(format!("{error:#}"), cx),
        };
        self.output = Rc::new(vec![format!("> dotnet {} {}", args.join(" "), target.display()).into()]);
        self.built.clear();
        self.seen.clear();
        let open: HashSet<&PathBuf> = self.documents.iter().map(|d| &d.path).collect();
        self.checked.retain(|path, _| open.contains(path));
        self.list_problems();
        self.panel = Some(Panel::Output);
        self.job = Some((task, job));
        self.stopped = false;
        self.set_status(format!("{}…", task.label()), cx);
        cx.spawn(async move |this, cx| {
            while let Some(first) = events.next().await {
                // Take what else has arrived, so a flood costs one repaint.
                let mut batch = vec![first];
                while batch.len() < 1000
                    && let Ok(event) = events.try_recv()
                {
                    batch.push(event);
                }
                if this.update(cx, |this, cx| this.receive(task, batch, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn receive(&mut self, task: Task, batch: Vec<Event>, cx: &mut Context<Self>) {
        let output = Rc::make_mut(&mut self.output);
        let mut exited = None;
        for event in batch {
            match event {
                Event::Line(line) => {
                    if let Some(problem) = dotnet::parse_problem(&line) {
                        // MSBuild repeats every diagnostic in its summary.
                        let key = (
                            problem.path.clone(),
                            problem.line,
                            problem.column,
                            problem.code.clone(),
                        );
                        if self.seen.insert(key) {
                            self.built.push(problem);
                        }
                    }
                    output.push(line.into());
                }
                Event::Exited(code) => exited = Some(code),
            }
        }
        self.list_problems();
        let output = Rc::make_mut(&mut self.output);
        if output.len() > MAX_OUTPUT_LINES {
            output.drain(..output.len() - MAX_OUTPUT_LINES);
        }
        self.output_scroll.scroll_to_item(self.output.len() - 1, ScrollStrategy::Bottom);
        if let Some(code) = exited {
            self.job = None;
            let status = match code {
                _ if self.stopped => format!("{} stopped", task.label()),
                Some(0) => format!("{} succeeded", task.label()),
                Some(code) => format!("{} failed (exit code {code})", task.label()),
                None => format!("{} was ended by a signal", task.label()),
            };
            if self.problems.iter().any(|p| p.severity == Severity::Error) {
                self.panel = Some(Panel::Problems);
            }
            self.set_status(status, cx);
        }
        cx.notify();
    }

    fn stop_job(&mut self) {
        if let Some((_, job)) = &self.job {
            self.stopped = true;
            job.stop();
        }
    }

    fn set_status(&mut self, status: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status = status.into();
        cx.notify();
    }

    // Rendering

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.job.is_some();
        let idle = self.solution.is_some() && !running;
        let startup = self.runnable.get(self.startup).map(|p| p.name.clone());
        let projects: Vec<String> = self.runnable.iter().map(|p| p.name.clone()).collect();
        let selected = self.startup;
        let this = cx.entity();
        TitleBar::new().child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .gap_1()
                .pr_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("RiderCraft"))
                .child(
                    button("open", IconName::FolderOpen, "Open solution")
                        .on_click(cx.listener(|this, _, w, cx| this.open_solution(&OpenSolution, w, cx))),
                )
                .child(div().flex_1().text_center().text_color(cx.theme().muted_foreground).children(
                    self.solution.as_ref().map(|s| s.name.clone()),
                ))
                .when_some(startup, |row, name| {
                    row.child(
                        Button::new("startup").ghost().small().label(name).dropdown_menu(
                            move |menu, _, _| {
                                projects.iter().enumerate().fold(menu, |menu, (index, name)| {
                                    let this = this.clone();
                                    menu.item(
                                        PopupMenuItem::new(name.clone())
                                            .checked(index == selected)
                                            .on_click(move |_, _, cx| {
                                                this.update(cx, |this, cx| {
                                                    this.startup = index;
                                                    cx.notify();
                                                })
                                            }),
                                    )
                                })
                            },
                        ),
                    )
                })
                .child(
                    button("build", IconName::Hammer, "Build")
                        .disabled(!idle)
                        .on_click(cx.listener(|this, _, _, cx| this.start(Task::Build, cx))),
                )
                .child(
                    button("run", IconName::Play, "Run")
                        .when(idle && !self.runnable.is_empty(), |b| b.text_color(cx.theme().success))
                        .disabled(!idle || self.runnable.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.start(Task::Run, cx))),
                )
                .child(
                    button("test", IconName::FlaskConical, "Test")
                        .disabled(!idle)
                        .on_click(cx.listener(|this, _, _, cx| this.start(Task::Test, cx))),
                )
                .child(
                    button("stop", IconName::Square, "Stop")
                        .when(running, |b| b.text_color(cx.theme().danger))
                        .disabled(!running)
                        .on_click(cx.listener(|this, _, _, _| this.stop_job())),
                ),
        )
    }

    fn render_explorer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let notes = self.notes.clone();
        card(cx)
            .child(heading("Solution", cx))
            .child(div().flex_1().min_h_0().child(Tree::new(
                &self.tree,
                move |ix, entry, selected, _, cx| {
                    let item = entry.item();
                    let path = PathBuf::from(item.id.to_string());
                    let is_file = !entry.is_folder();
                    let icon = match (entry.depth(), is_file) {
                        (0, _) => IconName::Layers,
                        (_, false) if solution::is_project(&path) => IconName::Box,
                        (_, false) if item.id.starts_with("folder:") => IconName::Folders,
                        (_, false) if entry.is_expanded() => IconName::FolderOpen,
                        (_, false) => IconName::Folder,
                        _ => file_icon(&path),
                    };
                    let arrow = if entry.is_expanded() {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    };
                    let quiet = cx.theme().muted_foreground;
                    let this = this.clone();
                    ListItem::new(ix)
                        .selected(selected)
                        .py_0p5()
                        .pl(px(8. + 14. * entry.depth() as f32))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .text_sm()
                                .whitespace_nowrap()
                                .child(div().w(px(12.)).flex_none().when(!is_file, |slot| {
                                    slot.child(Icon::new(arrow).xsmall().text_color(quiet))
                                }))
                                .child(Icon::new(icon).small().text_color(quiet))
                                .child(item.label.clone())
                                .children(
                                    notes
                                        .get(&item.id)
                                        .map(|note| div().text_color(quiet).child(note.clone())),
                                ),
                        )
                        .when(is_file, |row| {
                            row.on_click(move |_, window, cx| {
                                this.update(cx, |this, cx| this.open_file(&path, None, window, cx))
                            })
                        })
                },
            )))
    }

    fn render_editors(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let quiet = cx.theme().muted_foreground;
        let tabs = self.documents.iter().enumerate().map(|(index, document)| {
            let this = this.clone();
            Tab::new()
                .prefix(
                    div()
                        .pl_2()
                        .child(Icon::new(file_icon(&document.path)).small().text_color(quiet)),
                )
                .label(if document.dirty {
                    format!("{} •", document.name())
                } else {
                    document.name()
                })
                .suffix(
                    Button::new(("close", index))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::X))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            this.update(cx, |this, cx| this.close(index, window, cx)).ok();
                        }),
                )
        });
        card(cx)
            .map(|area| match self.documents.get(self.active) {
                Some(document) => area
                    .child(
                        TabBar::new("documents").selected_index(self.active).children(tabs).on_click(
                            cx.listener(|this, index: &usize, w, cx| this.activate(*index, w, cx)),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(
                                Editor::new(&document.editor)
                                    .h_full()
                                    .bordered(false)
                                    .readonly(document.generated()),
                            ),
                    ),
                None => area
                    .items_center()
                    .justify_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(shortcuts(self.solution.is_some(), cx)),
            })
    }

    fn render_panel(&self, shown: Panel, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id, label: String, panel| {
            Button::new(id).ghost().small().label(label).selected(shown == panel).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.panel = Some(panel);
                    cx.notify();
                }),
            )
        };
        let list = match shown {
            Panel::Output => {
                let lines = self.output.clone();
                uniform_list("output", lines.len(), move |range, _, _| {
                    range.map(|i| div().px_3().whitespace_nowrap().child(lines[i].clone())).collect()
                })
                .track_scroll(&self.output_scroll)
                .font_family(cx.theme().mono_font_family.clone())
            }
            Panel::Problems => {
                let problems = self.problems.clone();
                let this = cx.entity();
                uniform_list("problems", problems.len(), move |range, _, cx| {
                    range
                        .map(|i| {
                            let problem = problems[i].clone();
                            let this = this.clone();
                            let (icon, color) = match problem.severity {
                                Severity::Error => (IconName::CircleX, cx.theme().danger),
                                Severity::Warning => (IconName::TriangleAlert, cx.theme().warning),
                            };
                            let file = problem.path.file_name().unwrap_or_default().to_string_lossy();
                            let place = format!("{file}:{}", problem.line);
                            div()
                                .id(i)
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .whitespace_nowrap()
                                .cursor_pointer()
                                .hover(|row| row.bg(cx.theme().list_hover))
                                .child(Icon::new(icon).small().text_color(color))
                                .child(format!("{}  {}", problem.code, problem.message))
                                .child(div().text_color(cx.theme().muted_foreground).child(place))
                                .on_click(move |_, window, cx| {
                                    let at = Position::new(
                                        problem.line.saturating_sub(1),
                                        problem.column.saturating_sub(1),
                                    );
                                    this.update(cx, |this, cx| {
                                        this.open_file(&problem.path, Some(at), window, cx)
                                    })
                                })
                        })
                        .collect()
                })
            }
        };
        card(cx)
            .child(
                div()
                    .flex()
                    .gap_1()
                    .p_1()
                    .child(tab("show-output", "Output".into(), Panel::Output))
                    .child(tab(
                        "show-problems",
                        format!("Problems {}", self.problems.len()),
                        Panel::Problems,
                    )),
            )
            .child(list.flex_1().min_h_0().text_sm())
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let place = self.documents.get(self.active).map(|document| {
            let at = document.editor.read(cx).cursor_position();
            let ending = if document.format.crlf { "CRLF" } else { "LF" };
            format!("Ln {}, Col {}   {ending}   UTF-8", at.line + 1, at.character + 1)
        });
        StatusBar::new()
            .left(self.breadcrumb())
            .child(self.status.clone())
            .right(format!("{}   {}", self.server_status, place.unwrap_or_default()))
    }

    /// Where the open file sits: solution, folders, project, path.
    fn breadcrumb(&self) -> String {
        let Some(solution) = &self.solution else {
            return String::new();
        };
        let mut parts = vec![solution.name.clone()];
        if let Some(document) = self.documents.get(self.active) {
            let owner = solution
                .projects
                .iter()
                .filter(|project| document.path.starts_with(project.dir()))
                .max_by_key(|project| project.dir().components().count());
            match owner {
                Some(project) => {
                    parts.extend(project.folders.iter().cloned());
                    parts.push(project.name.clone());
                    let inside = document.path.strip_prefix(project.dir()).unwrap_or(&document.path);
                    parts.extend(
                        inside.iter().map(|part| part.to_string_lossy().into_owned()),
                    );
                }
                None => parts = vec![document.path.display().to_string()],
            }
        }
        parts.join("  ›  ")
    }

    /// The buttons at the left edge that show and hide each panel.
    fn render_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let toggle = |id, icon, tooltip, panel| {
            button(id, icon, tooltip).selected(self.panel == Some(panel)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.panel = if this.panel == Some(panel) { None } else { Some(panel) };
                    cx.notify();
                },
            ))
        };
        div()
            .flex_none()
            .w(px(38.))
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .py_1()
            .child(
                button("toggle-explorer", IconName::FolderTree, "Solution")
                    .selected(self.explorer)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.explorer = !this.explorer;
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(toggle("toggle-output", IconName::SquareTerminal, "Output", Panel::Output))
            .child(toggle("toggle-problems", IconName::CircleAlert, "Problems", Panel::Problems))
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::open_solution))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_all))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(|this, _: &Build, _, cx| this.start(Task::Build, cx)))
            .on_action(cx.listener(|this, _: &Run, _, cx| this.start(Task::Run, cx)))
            .on_action(cx.listener(|this, _: &Test, _, cx| this.start(Task::Test, cx)))
            .on_action(cx.listener(|this, _: &Stop, _, _| this.stop_job()))
            .size_full()
            .flex()
            .flex_col()
            .text_color(cx.theme().foreground)
            .bg(rgb(look::FRAME))
            .child(self.render_title_bar(cx))
            .child(
                div().flex_1().min_h_0().flex().pr_1().child(self.render_strip(cx)).child(
                    div().flex_1().min_w_0().child(
                        h_resizable("columns")
                            .child(
                                resizable_panel()
                                    .visible(self.explorer)
                                    .size(px(280.))
                                    .size_range(px(160.)..px(600.))
                                    .child(self.render_explorer(cx)),
                            )
                            .child(
                                resizable_panel().child(
                                    v_resizable("rows")
                                        .child(resizable_panel().child(self.render_editors(cx)))
                                        .child(
                                            resizable_panel()
                                                .visible(self.panel.is_some())
                                                .size(px(240.))
                                                .size_range(px(80.)..px(600.))
                                                .children(
                                                    self.panel.map(|p| self.render_panel(p, cx)),
                                                ),
                                        ),
                                ),
                            ),
                    ),
                ),
            )
            .child(self.render_status_bar(cx))
    }
}

fn button(id: &'static str, icon: IconName, tooltip: &'static str) -> Button {
    Button::new(id).ghost().small().icon(Icon::new(icon)).tooltip(tooltip)
}

/// A rounded panel that sits on the window's frame.
fn card(cx: &App) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .rounded(px(8.))
        .overflow_hidden()
        .border_2()
        .border_color(rgb(look::FRAME))
        .bg(cx.theme().background)
}

/// What the empty editor area offers.
fn shortcuts(loaded: bool, cx: &App) -> impl IntoElement {
    let ctrl = if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" };
    let mut rows = vec![("Open solution", format!("{ctrl}+Shift+O"))];
    if loaded {
        rows.extend([
            ("Build", format!("{ctrl}+Shift+B")),
            ("Run", "F5".into()),
            ("Test", format!("{ctrl}+Shift+T")),
        ]);
    }
    let keys = cx.theme().foreground;
    div().flex().flex_col().gap_3().children(rows.into_iter().map(move |(name, key)| {
        div()
            .flex()
            .gap_4()
            .child(div().w(px(120.)).child(name))
            .child(div().text_color(keys).child(key))
    }))
}

fn file_icon(path: &Path) -> IconName {
    if path.extension().is_some_and(|e| e == "cs") { IconName::FileCode } else { IconName::File }
}

fn count_projects(count: usize) -> SharedString {
    format!("{count} project{}", if count == 1 { "" } else { "s" }).into()
}

/// Rows for projects, grouped by their solution folders. `prefix` is the id
/// of the folder they are in.
fn project_items(
    projects: Vec<(&Project, Vec<Node>)>,
    prefix: &str,
    notes: &mut HashMap<SharedString, SharedString>,
) -> Vec<TreeItem> {
    let depth = prefix.matches('/').count();
    let (mut folders, mut here) = (BTreeMap::<&str, Vec<_>>::new(), Vec::new());
    for (project, nodes) in projects {
        match project.folders.get(depth) {
            Some(folder) => folders.entry(folder).or_default().push((project, nodes)),
            None => here.push(
                TreeItem::new(id(&project.path), project.name.clone())
                    .folder(true)
                    .children(nodes.into_iter().map(tree_item)),
            ),
        }
    }
    let mut items: Vec<TreeItem> = folders
        .into_iter()
        .map(|(name, inside)| {
            let id = format!("{prefix}{name}/");
            notes.insert(id.clone().into(), count_projects(inside.len()));
            TreeItem::new(id.clone(), name.to_string())
                .folder(true)
                .expanded(true)
                .children(project_items(inside, &id, notes))
        })
        .collect();
    items.extend(here);
    items
}

fn heading(label: &'static str, cx: &App) -> impl IntoElement {
    div().px_3().py_2().text_xs().text_color(cx.theme().muted_foreground).child(label)
}

fn id(path: &Path) -> SharedString {
    path.to_string_lossy().into_owned().into()
}

fn tree_item(node: Node) -> TreeItem {
    let label = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    match node {
        Node::Dir { path, children } => TreeItem::new(id(&path), label(&path))
            .folder(true)
            .children(children.into_iter().map(tree_item)),
        Node::File(path) => TreeItem::new(id(&path), label(&path)),
    }
}
