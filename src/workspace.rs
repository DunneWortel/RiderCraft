//! The main window: solution explorer, editor tabs, and the build panel.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use futures::{
    StreamExt as _,
    channel::{mpsc::UnboundedReceiver, oneshot},
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, TitleBar,
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_resizable,
    input::{
        Editor, EditorState, GoToDefinition, InputEditsEvent, InputEvent, Position, ShowCompletions, ShowHover,
        RopeExt as _, ToggleCodeActions,
    },
    list::ListItem,
    menu::{DropdownMenu as _, PopupMenuItem},
    resizable_panel,
    tree::{Tree, TreeItem, TreeState},
    v_resizable,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::{
    configuration::{Configuration, Configurations},
    csharp::{self, Buffer},
    document::{self, Format, Stamp},
    dotnet::{self, Event, Job, Problem, Severity},
    git,
    icons,
    look,
    lsp::{self, Client},
    search::{Chosen, Search},
    settings::{Group, Settings},
    solution::{self, Needs, Node, Project, Scan},
};

mod attach;
mod breakpoints;
mod changes;
mod code;
mod commit;
mod compare;
mod configurations;
mod debug;
mod disk;
mod files;
mod find;
mod frame;
mod graph;
mod hint;
mod packages;
mod page;
mod preferences;
mod terminal;
mod testing;
mod heap;
mod history;
mod notices;
mod tables;
mod vcs;
mod views;
#[cfg(test)]
mod tests;

use attach::AttachToProcess;
use changes::Peek;
use commit::{Committing, ShowCommit};
use compare::{Compare, NextChange, PreviousChange};
use configurations::{ConfigurationEditor, EditConfigurations};
use code::{FileMembers, FindUsages, Fixes, FormatFile, GoToImplementation, Rename, Usages};
use find::{
    Find, FindInFiles, LeaveFind, NextMatch, PreviousMatch, ReplaceAll, ReplaceInFiles, match_list,
};
pub(crate) use debug::Paused;
use debug::{ApplyChanges, Debugger, JumpToCursor, RunToCursor, StepInto, StepOut, StepOver, ToggleBreakpoint};
use disk::Disk;
use files::{DeleteFile, NewSolution, OpenFile, RenameFile};
use graph::{ZoomIn, ZoomOut, ZoomToActive, ZoomToFit};
use notices::{Level, Notice, Notices};
use history::{Log, ShowLog};
use hint::{HideHint, Hint, NextSignature, ParameterInfo, PreviousSignature};
use packages::{Packages, ShowPackages};
use page::Page;
use preferences::ShowSettings;
use terminal::{Running, Shells, ShowTerminal};
use testing::{TestRun, Tests};
use vcs::Vcs;
use views::View;

actions!([OpenSolution, SearchEverywhere, Save, SaveAll, CloseTab, Build, Run, Debug, Test, Stop, Back, Forward]);

const MAX_OUTPUT_LINES: usize = 20_000;
/// How long typing has to pause before a file is checked.
const CHECK_DELAY: Duration = Duration::from_millis(300);

pub fn bind_keys(cx: &mut App) {
    let keys: [(&str, Box<dyn Action>); 30] = [
        ("secondary-alt-left", Box::new(Back)),
        ("secondary-alt-right", Box::new(Forward)),
        ("secondary-shift-o", Box::new(OpenSolution)),
        ("secondary-t", Box::new(SearchEverywhere)),
        ("secondary-shift-f", Box::new(FindInFiles)),
        ("secondary-shift-h", Box::new(ReplaceInFiles)),
        ("secondary-p", Box::new(ParameterInfo)),
        ("secondary-s", Box::new(Save)),
        ("secondary-shift-s", Box::new(SaveAll)),
        ("secondary-w", Box::new(CloseTab)),
        ("secondary-shift-b", Box::new(Build)),
        ("f5", Box::new(Debug)),
        ("secondary-f5", Box::new(Run)),
        ("secondary-alt-p", Box::new(AttachToProcess)),
        ("f9", Box::new(ToggleBreakpoint)),
        ("f10", Box::new(StepOver)),
        ("secondary-f10", Box::new(RunToCursor)),
        ("secondary-shift-f10", Box::new(JumpToCursor)),
        ("alt-f10", Box::new(ApplyChanges)),
        ("f11", Box::new(StepInto)),
        ("shift-f11", Box::new(StepOut)),
        ("secondary-shift-t", Box::new(Test)),
        ("shift-f5", Box::new(Stop)),
        ("secondary-alt-k", Box::new(ShowCommit)),
        ("secondary-shift-k", Box::new(vcs::Push)),
        ("alt-9", Box::new(ShowLog)),
        ("alt-f12", Box::new(ShowTerminal)),
        ("f7", Box::new(NextChange)),
        ("shift-f7", Box::new(PreviousChange)),
        ("secondary-alt-s", Box::new(ShowSettings)),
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
    let find = Some("Find > Input");
    let hint = Some("Hint > Input");
    let graph = Some("Graph");
    let explorer = Some("Explorer > Tree");
    let [larger, smaller, fit] =
        if cfg!(target_os = "macos") { ["cmd-=", "cmd--", "cmd-0"] } else { ["ctrl-=", "ctrl--", "ctrl-0"] };
    cx.bind_keys([
        KeyBinding::new("f12", GoToDefinition, editor),
        KeyBinding::new("ctrl-f12", GoToImplementation, editor),
        KeyBinding::new("shift-f12", FindUsages, editor),
        KeyBinding::new("alt-\\", FileMembers, editor),
        KeyBinding::new("alt-enter", ToggleCodeActions, editor),
        KeyBinding::new("f2", Rename, editor),
        KeyBinding::new("ctrl-r ctrl-r", Rename, editor),
        KeyBinding::new("ctrl-k ctrl-d", FormatFile, editor),
        KeyBinding::new("ctrl-space", ShowCompletions, editor),
        KeyBinding::new("ctrl-k ctrl-i", ShowHover, editor),
        KeyBinding::new("ctrl-shift-space", ParameterInfo, editor),
        KeyBinding::new("down", NextSignature, hint),
        KeyBinding::new("up", PreviousSignature, hint),
        KeyBinding::new("escape", HideHint, hint),
        KeyBinding::new("alt-a", ReplaceAll, find),
        KeyBinding::new("down", NextMatch, find),
        KeyBinding::new("up", PreviousMatch, find),
        KeyBinding::new("escape", LeaveFind, find),
        KeyBinding::new(larger, ZoomIn, graph),
        KeyBinding::new(smaller, ZoomOut, graph),
        KeyBinding::new(fit, ZoomToFit, graph),
        KeyBinding::new("ctrl-space", ZoomToActive, graph),
        KeyBinding::new("enter", OpenFile, explorer),
        KeyBinding::new("delete", DeleteFile, explorer),
        KeyBinding::new("f2", RenameFile, explorer),
    ]);
}

struct Document {
    path: PathBuf,
    format: Format,
    /// The file on disk as last read or written here.
    stamp: Stamp,
    editor: Entity<EditorState>,
    dirty: bool,
    /// The language server's side of a C# file.
    buffer: Option<Rc<Buffer>>,
    page: Rc<Page>,
    /// Colors the lines of breakpoints, in files that can have them.
    stops: Option<page::Stops>,
    /// The text in the last commit, and where this one differs from it.
    base: Option<Arc<str>>,
    hunks: Rc<Vec<git::Hunk>>,
    _hunks: gpui_kit::Task<()>,
    _check: gpui_kit::Task<()>,
    _events: Vec<Subscription>,
}

impl Document {
    fn name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// Framework code that the language server decompiled into a temporary file.
    fn generated(&self) -> bool {
        generated(&self.path)
    }

    /// False if another program changed the file, which is then left alone.
    fn save(&mut self, cx: &App) -> std::io::Result<bool> {
        let text = self.editor.read(cx).value();
        let Some(stamp) = document::save(&self.path, &text, self.format, self.stamp)? else {
            return Ok(false);
        };
        self.stamp = stamp;
        self.dirty = false;
        if let Some(buffer) = &self.buffer {
            buffer.saved(self.editor.read(cx).text());
        }
        Ok(true)
    }
}

/// The places the user went away from.
#[derive(Default)]
struct Trail {
    before: Vec<(PathBuf, Position)>,
    after: Vec<(PathBuf, Position)>,
}

impl Trail {
    fn can(&self, forward: bool) -> bool {
        !if forward { &self.after } else { &self.before }.is_empty()
    }

    fn left(&mut self, from: Option<(PathBuf, Position)>, to: Option<(PathBuf, Position)>) {
        if let Some(from) = from.filter(|from| Some(from) != to.as_ref()) {
            self.before.push(from);
            self.after.clear();
        }
    }

    fn step(&mut self, forward: bool, here: Option<(PathBuf, Position)>) -> Option<(PathBuf, Position)> {
        let (from, to) = match forward {
            true => (&mut self.after, &mut self.before),
            false => (&mut self.before, &mut self.after),
        };
        let place = from.pop()?;
        to.extend(here);
        Some(place)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Output,
    Problems,
    Usages,
    Find,
    Tests,
    Debug,
    Git,
    /// NuGet.
    Packages,
    /// The program that was run.
    Run,
    /// Shells.
    Terminal,
}

/// What stands left of the code.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Left {
    Explorer,
    Commit,
}

#[derive(Clone, Copy, PartialEq)]
enum Task {
    Build,
    /// The build that comes before debugging, or running.
    Debug,
    Run,
    Test,
    /// Tests whose hosts wait for the debugger.
    DebugTests,
}

impl Task {
    fn label(self) -> &'static str {
        match self {
            Task::Build | Task::Debug | Task::Run => "Build",
            Task::Test | Task::DebugTests => "Test",
        }
    }
}

pub struct Workspace {
    focus: FocusHandle,
    scan: Option<Scan>,
    configurations: Configurations,
    tree: Entity<TreeState>,
    /// Shown behind a tree row's name, by row id.
    notes: Rc<HashMap<SharedString, SharedString>>,
    left: Option<Left>,
    disk: Disk,
    documents: Vec<Document>,
    /// The tab in front. The one of `compare` comes after the documents.
    active: usize,
    compare: Option<Compare>,
    vcs: Vcs,
    committing: Committing,
    log: Log,
    packages: Packages,
    peek: Option<Peek>,
    trail: Trail,
    panel: Option<Panel>,
    output: Rc<Vec<SharedString>>,
    output_scroll: UniformListScrollHandle,
    /// Whether keys go to the code.
    typing: bool,
    tab_scroll: ScrollHandle,
    /// What the panel lists: `checked`, then `built` for the other files.
    problems: Rc<Vec<Problem>>,
    built: Vec<Problem>,
    checked: BTreeMap<PathBuf, Vec<Problem>>,
    seen: HashSet<(PathBuf, u32, u32, String)>,
    usages: Option<Rc<Usages>>,
    find: Find,
    tests: Tests,
    debugger: Debugger,
    shells: Shells,
    running: Option<Running>,
    /// What a program that is about to run waits for.
    starting: Option<gpui_kit::Task<()>>,
    hint: Option<Hint>,
    job: Option<(Task, Job)>,
    notices: Notices,
    /// The settings, while they are open.
    preferences: WeakEntity<preferences::Preferences>,
    editing_configurations: WeakEntity<ConfigurationEditor>,
    /// How many questions are open.
    asking: usize,
    stopped: bool,
    status: SharedString,
    server: Option<Client>,
    server_status: SharedString,
    _server: gpui_kit::Task<()>,
    _refresh: gpui_kit::Task<()>,
    /// The last question about usages, a rename or formatting.
    _code: gpui_kit::Task<()>,
    _activation: Subscription,
}

impl Workspace {
    pub fn new(target: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Settings::start(cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.may_close(window, cx)).unwrap_or(true)
        });
        let mut this = Self {
            focus,
            scan: None,
            configurations: Configurations::default(),
            tree: cx.new(|cx| TreeState::new(cx)),
            notes: Rc::default(),
            left: Some(Left::Explorer),
            disk: Disk::new(cx),
            documents: Vec::new(),
            active: 0,
            compare: None,
            vcs: Vcs::new(window, cx),
            committing: Committing::new(window, cx),
            log: Log::new(window, cx),
            packages: Packages::new(window, cx),
            peek: None,
            trail: Trail::default(),
            panel: None,
            output: Rc::default(),
            output_scroll: UniformListScrollHandle::new(),
            typing: false,
            tab_scroll: ScrollHandle::new(),
            problems: Rc::default(),
            built: Vec::new(),
            checked: BTreeMap::new(),
            seen: HashSet::new(),
            usages: None,
            find: Find::new(window, cx),
            tests: Tests::default(),
            debugger: Debugger::new(window, cx),
            shells: Shells::default(),
            running: None,
            starting: None,
            hint: None,
            job: None,
            notices: Notices::default(),
            preferences: WeakEntity::new_invalid(),
            editing_configurations: WeakEntity::new_invalid(),
            asking: 0,
            stopped: false,
            status: SharedString::default(),
            server: None,
            server_status: SharedString::default(),
            _server: gpui_kit::Task::ready(()),
            _refresh: gpui_kit::Task::ready(()),
            _code: gpui_kit::Task::ready(()),
            _activation: cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.refresh(window, cx);
                } else {
                    this.save_by_itself(cx);
                }
            }),
        };
        if let Some(target) = target {
            this.load(target, cx);
        }
        this
    }

    // Solution

    fn load(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.set_status(format!("Loading {}…", path.display()), cx);
        let scan = cx.background_spawn(async move { Scan::read(&path) });
        cx.spawn(async move |this, cx| {
            let result = scan.await;
            this.update(cx, |this, cx| match result {
                Ok(scan) => {
                    this.configurations = Configurations::load(&scan);
                    this.usages = None;
                    this.find.clear();
                    this.packages.clear();
                    this.tests = Tests::default();
                    this.stop_debugging(cx);
                    this.load_breakpoints(&scan.solution.path);
                    this.start_server(scan.solution.path.clone(), cx);
                    crate::settings::opened(&scan.solution.path);
                    this.show(scan, cx);
                    this.set_status("", cx);
                }
                Err(error) => this.set_status(format!("{error:#}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Fills the explorer, leaving open what was open.
    fn show(&mut self, scan: Scan, cx: &mut Context<Self>) {
        let mut notes = HashMap::new();
        let solution = &scan.solution;
        let projects = solution.projects.iter().zip(scan.files.iter().cloned()).collect();
        let needs = solution.projects.iter().map(|project| &project.path).zip(&scan.needs).collect();
        let root = TreeItem::new("solution", solution.name.clone())
            .folder(true)
            .expanded(true)
            .children(project_items(projects, "folder:", &needs, &mut notes));
        notes.insert("solution".into(), count_projects(solution.projects.len()));
        self.notes = Rc::new(notes);
        self.tree.update(cx, |tree, cx| replace_root(tree, root, cx));
        if let Some(folder) = solution.path.parent() {
            self.show_folder(folder, cx);
            self.show_git(folder, cx);
        }
        self.scan = Some(scan);
        cx.notify();
    }

    /// Takes over what other programs did to the files in the meantime.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reread_files(cx);
        self.reread_git(cx);
        let target = self.scan.as_ref().map(|scan| scan.solution.path.clone());
        let open: Vec<(PathBuf, Stamp)> =
            self.documents.iter().map(|d| (d.path.clone(), d.stamp)).collect();
        let read = cx.background_spawn(async move {
            // A file that cannot be read right now is left for the next time.
            let changed: Vec<(PathBuf, Stamp, Vec<u8>)> = open
                .into_iter()
                .filter_map(|(path, known)| {
                    let bytes = document::changed(&path, known).ok()??;
                    Some((path, known, bytes))
                })
                .collect();
            (changed, target.and_then(|target| Scan::read(&target).ok()))
        });
        self._refresh = cx.spawn_in(window, async move |this, cx| {
            let (changed, scan) = read.await;
            this.update_in(cx, |this, window, cx| {
                for (path, known, bytes) in changed {
                    let index = this.documents.iter().position(|d| d.path == path && d.stamp == known);
                    if let Some(index) = index
                        && !this.documents[index].dirty
                    {
                        this.reload(index, bytes, window, cx);
                    }
                }
                let (Some(scan), Some(old)) = (scan, &this.scan) else { return };
                // Another solution may have been opened since.
                if scan == *old || scan.solution.path != old.solution.path {
                    return;
                }
                let needs = scan.needs != old.needs;
                this.configurations.follow(&scan);
                if scan.solution != old.solution {
                    this.start_server(scan.solution.path.clone(), cx);
                }
                this.show(scan, cx);
                if needs && !this.packages.working {
                    this.packages.stale = true;
                    if this.panel == Some(Panel::Packages) {
                        this.read_packages(cx);
                    }
                }
            })
            .ok();
        });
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

    fn search(&mut self, _: &SearchEverywhere, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scan) = &self.scan else {
            return self.set_status("Open a solution first", cx);
        };
        let client = self.server.clone();
        let search = cx.new(|cx| Search::new(scan, client, window, cx));
        self.show_search(search, window, cx);
    }

    fn show_search(&mut self, search: Entity<Search>, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        if let Some(document) = self.documents.get(self.active) {
            document.editor.update(cx, |editor, cx| editor.clear_hover_state(cx));
        }
        cx.subscribe_in(&search, window, |this, _, Chosen(hit), window, cx| {
            window.close_dialog(cx);
            this.open_file(&hit.path, hit.at, window, cx);
        })
        .detach();
        let opening = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if opening.replace(false) {
                search.update(cx, |search, cx| search.focus(window, cx));
            }
            dialog.close_button(false).w(px(640.)).margin_top(px(90.)).p_0().child(search.clone())
        });
    }

    // C# language server

    /// Starts the server for a solution, in place of the one before it.
    fn start_server(&mut self, target: PathBuf, cx: &mut Context<Self>) {
        self.server = None;
        self.checked.clear();
        self.list_problems();
        for document in &mut self.documents {
            document.buffer = None;
        }
        // Tests run without the server's process and its timing.
        if cfg!(test) {
            return;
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
                        let notice = Notice::new(Group::Server, Level::Error, "C# support stopped");
                        this.notify(notice.text("Open the solution again to restart it."), cx);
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
            buffer.show_values(self.debugger.paused.clone());
            editor.lsp_mut().code_action_providers = vec![Rc::new(Fixes::new(this.clone()))];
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
        let page = document.page.clone();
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
            let locals = buffer.locals(&text).await;
            // This takes longer, so it comes after what is wrong.
            match page::count(&buffer, &text).await {
                Ok(found) => editor.update(cx, |editor, cx| {
                    if *editor.text() == text && page.set(found) {
                        editor.refresh_spacers(cx);
                        cx.notify();
                    }
                }),
                Err(error) => log::warn!("counting usages: {error:#}"),
            }
            let changing = match locals {
                Ok(locals) => page.changing(&text, locals),
                Err(error) => return log::warn!("asking for variables: {error:#}"),
            };
            this.update(cx, |this, cx| {
                let document = this.documents.iter().find(|document| document.editor == editor);
                let document = document.filter(|_| *editor.read(cx).text() == text);
                if let Some(stops) = document.and_then(|document| document.stops.as_ref()) {
                    stops.underline(changing, cx);
                }
            })
            .ok();
        });
    }

    fn list_problems(&mut self) {
        let elsewhere = self.built.iter().filter(|p| !self.checked.contains_key(&p.path));
        self.problems = Rc::new(self.checked.values().flatten().chain(elsewhere).cloned().collect());
    }

    // Documents

    /// The open file and where its cursor is.
    fn here(&self, cx: &App) -> Option<(PathBuf, Position)> {
        let document = self.documents.get(self.active)?;
        let editor = document.editor.read(cx);
        Some((document.path.clone(), csharp::to_utf16(editor.text(), editor.cursor())))
    }

    /// Goes back to where the user was before, or forward again.
    fn walk(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.here(cx);
        let Some((path, at)) = self.trail.step(forward, here) else { return };
        self.show_file(&path, Some(at), window, cx);
    }

    /// `at` counts columns in UTF-16 units, as compilers do.
    fn open_file(
        &mut self,
        path: &Path,
        at: Option<Position>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let here = self.here(cx);
        self.show_file(path, at, window, cx);
        self.trail.left(here, self.here(cx));
    }

    fn show_file(
        &mut self,
        path: &Path,
        at: Option<Position>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = match self.documents.iter().position(|d| d.path == path) {
            Some(index) => index,
            None => {
                let (text, format, stamp) = match document::load(path) {
                    Ok(loaded) => loaded,
                    Err(error) => {
                        return self.set_status(format!("{}: {error:#}", path.display()), cx);
                    }
                };
                let editor = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language(document::language(path))
                        .line_number(true)
                        .soft_wrap(Settings::of(cx).soft_wrap)
                        .searchable(true)
                        .default_value(text)
                });
                let typed = cx.subscribe(&editor, Self::typed);
                let moved = cx.observe_in(&editor, window, Self::follow);
                let changes = cx.subscribe(&editor, |this, editor, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Blur) {
                        this.hint = None;
                        cx.notify();
                    }
                    if matches!(event, InputEvent::Change)
                        && let Some(document) =
                            this.documents.iter_mut().find(|d| d.editor == editor)
                    {
                        document.dirty = true;
                        cx.notify();
                        let index = this.documents.iter().position(|d| d.editor == editor);
                        this.check(index.unwrap_or_default(), CHECK_DELAY, cx);
                        this.find_hunks(index.unwrap_or_default(), changes::HUNK_DELAY, cx);
                        this.peek = None;
                    }
                });
                let mut events = vec![changes, typed, moved];
                let page = Rc::<Page>::default();
                let stops = self.show_breakpoints(path, &editor, cx).map(|edits| {
                    events.push(edits);
                    editor.update(cx, page::stops)
                });
                editor.update(cx, |editor, cx| page::dress(editor, &page, window, cx));
                let followed = page.clone();
                events.push(cx.subscribe(&editor, move |_, editor, event: &InputEditsEvent, cx| {
                    for (edit, text) in event.edits() {
                        followed.follow(edit, text);
                    }
                    editor.update(cx, |editor, cx| editor.refresh_spacers(cx));
                }));
                self.documents.push(Document {
                    path: path.to_path_buf(),
                    format,
                    stamp,
                    editor,
                    dirty: false,
                    buffer: None,
                    page,
                    stops,
                    base: None,
                    hunks: Rc::default(),
                    _hunks: gpui_kit::Task::ready(()),
                    _check: gpui_kit::Task::ready(()),
                    _events: events,
                });
                let index = self.documents.len() - 1;
                self.connect(index, cx);
                self.show_stops(&self.documents[index], cx);
                self.read_bases(cx);
                index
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
        self.peek = None;
        self.tab_scroll.scroll_to_item(index);
        match self.documents.get(index) {
            Some(document) => document.editor.update(cx, |editor, cx| editor.focus(window, cx)),
            None => self.focus.focus(window, cx),
        }
        cx.notify();
    }

    /// Replaces an open file's text with what is on disk.
    fn reload(&mut self, index: usize, bytes: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        let document = &mut self.documents[index];
        let name = document.name();
        let stamp = Stamp::of(&bytes);
        let (text, format) = match document::decode(bytes) {
            Ok(decoded) => decoded,
            Err(error) => return self.set_status(format!("Could not reload {name}: {error:#}"), cx),
        };
        (document.format, document.stamp, document.dirty) = (format, stamp, false);
        let focused = window.focused(cx);
        document.editor.update(cx, |editor, cx| {
            let at = editor.cursor_position();
            editor.set_value(text, window, cx);
            editor.set_cursor_position(at, window, cx);
            editor.refresh(cx);
        });
        // Moving the cursor also takes the focus.
        if let Some(focused) = focused {
            focused.focus(window, cx);
        }
        let lines = document.editor.read(cx).text().lines_len();
        self.debugger.marks.borrow_mut().clip(&document.path, lines);
        self.show_stops(&self.documents[index], cx);
        self.find_hunks(index, Duration::ZERO, cx);
        let document = &self.documents[index];
        if let Some(buffer) = &document.buffer {
            buffer.saved(document.editor.read(cx).text());
        }
        if !document.generated() {
            self.check(index, Duration::ZERO, cx);
        }
        self.set_status(format!("Reloaded {name}, which another program changed"), cx);
    }

    /// Asks which version to keep if another program changed the file.
    fn save_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(document) = self.documents.get_mut(index) else {
            return true;
        };
        if document.generated() {
            return true;
        }
        let name = document.name();
        // Projects and how they start are read from these.
        let of_solution = ["csproj", "fsproj", "vbproj", "sln", "slnx", "props", "targets"]
            .iter()
            .any(|kind| document.path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case(kind)))
            || document.path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("launchSettings.json"));
        let result = document.save(cx);
        let saved = matches!(result, Ok(true));
        let status = match result {
            Ok(true) => format!("Saved {name}"),
            Ok(false) => {
                self.ask_which(index, window, cx);
                format!("{name} was not saved: another program changed it")
            }
            Err(error) => {
                self.tell_unsaved(&name, &error, cx);
                format!("Could not save {name}: {error}")
            }
        };
        if saved && of_solution {
            self.refresh(window, cx);
        } else if saved {
            self.reread_git(cx);
        }
        self.set_status(status, cx);
        saved
    }

    /// Saves what can be saved without a question, as the window is left.
    fn save_by_itself(&mut self, cx: &mut Context<Self>) {
        // Questions are windows too, and may be about just this.
        if self.asking > 0 || !Settings::of(cx).autosave {
            return;
        }
        let mut saved = false;
        for index in 0..self.documents.len() {
            let document = &mut self.documents[index];
            if !document.dirty || document.generated() {
                continue;
            }
            let name = document.name();
            match document.save(cx) {
                Ok(true) => saved = true,
                Ok(false) => {
                    let path = document.path.clone();
                    let notice = Notice::new(Group::Files, Level::Warning, format!("{name} was not saved"))
                        .text("Another program changed it.")
                        .action("Choose a version…", move |this, window, cx| {
                            if let Some(index) = this.documents.iter().position(|d| d.path == path) {
                                this.save_at(index, window, cx);
                            }
                        });
                    self.notify_again(notice, cx);
                }
                Err(error) => self.tell_unsaved(&name, &error, cx),
            }
        }
        if saved {
            self.reread_git(cx);
            cx.notify();
        }
    }

    fn tell_unsaved(&mut self, name: &str, error: &dyn std::fmt::Display, cx: &mut Context<Self>) {
        let notice = Notice::new(Group::Files, Level::Error, format!("Could not save {name}"));
        self.notify_again(notice.text(error.to_string()), cx);
    }

    /// Takes the place of an earlier notification with the same title.
    fn notify_again(&mut self, notice: Notice, cx: &mut Context<Self>) {
        self.notices.forget(&notice.title);
        self.notify(notice, cx);
    }

    /// Asks a question in a window of its own.
    fn prompt<T: Clone + Into<PromptButton>>(
        &mut self,
        level: PromptLevel,
        question: &str,
        detail: Option<&str>,
        answers: &[T],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<usize> {
        let asked = window.prompt(level, question, detail, answers, cx);
        let (tell, answer) = oneshot::channel();
        self.asking += 1;
        cx.spawn(async move |this, cx| {
            let chosen = asked.await;
            this.update(cx, |this, _| this.asking -= 1).ok();
            if let Ok(chosen) = chosen {
                tell.send(chosen).ok();
            }
        })
        .detach();
        answer
    }

    fn ask_which(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let document = &self.documents[index];
        let path = document.path.clone();
        let answer = self.prompt(
            PromptLevel::Warning,
            &format!("Another program changed {}. Which version do you want?", document.name()),
            Some("The other one will be lost."),
            &["Keep Mine", "Load Theirs", "Cancel"],
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                let Some(index) = this.documents.iter().position(|d| d.path == path) else {
                    return;
                };
                let bytes = match (&answer, std::fs::read(&path)) {
                    (Ok(0 | 1), Ok(bytes)) => bytes,
                    (Ok(0 | 1), Err(error)) => {
                        return this.set_status(format!("{}: {error}", path.display()), cx);
                    }
                    _ => return,
                };
                if matches!(answer, Ok(0)) {
                    this.documents[index].stamp = Stamp::of(&bytes);
                    this.save_at(index, window, cx);
                } else {
                    this.reload(index, bytes, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        self.save_at(self.active, window, cx);
    }

    fn save_dirty(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        (0..self.documents.len()).all(|i| !self.documents[i].dirty || self.save_at(i, window, cx))
    }

    fn save_all(&mut self, _: &SaveAll, window: &mut Window, cx: &mut Context<Self>) {
        self.save_dirty(window, cx);
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        match self.comparing() {
            true => self.close_change(window, cx),
            false => self.close(self.active, window, cx),
        }
    }

    fn close(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get(index) else {
            return;
        };
        if !document.dirty {
            return self.remove(index, window, cx);
        }
        let path = document.path.clone();
        let answer = self.prompt(
            PromptLevel::Warning,
            &format!("Save changes to {}?", document.name()),
            None,
            &["Save", "Don't Save", "Cancel"],
            window,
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
                    Ok(0) => this.save_at(index, window, cx),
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
        let last = if self.compare.is_some() { self.documents.len() } else { self.documents.len().saturating_sub(1) };
        self.activate(active.min(last), window, cx);
    }

    /// Asks about unsaved files; closes the window itself once answered.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let unsaved = self.documents.iter().filter(|d| d.dirty).count();
        if unsaved == 0 {
            self.stop_job(cx);
            return true;
        }
        let answer = self.prompt(
            PromptLevel::Warning,
            &format!("Save {unsaved} changed file{}?", if unsaved == 1 { "" } else { "s" }),
            None,
            &["Save All", "Don't Save", "Cancel"],
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                let close = match answer {
                    Ok(0) => this.save_dirty(window, cx),
                    Ok(1) => true,
                    _ => false,
                };
                if close {
                    this.stop_job(cx);
                    window.remove_window();
                }
            })
            .ok();
        })
        .detach();
        false
    }

    // Build, run, test

    fn start(&mut self, task: Task, window: &mut Window, cx: &mut Context<Self>) {
        self.start_with(task, None, window, cx);
    }

    /// `filter` is for tests: which ones to run.
    fn start_with(
        &mut self,
        task: Task,
        filter: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            return self.set_status("A task is already running", cx);
        }
        let Some(Scan { solution, .. }) = &self.scan else {
            return self.set_status("Open a solution first", cx);
        };
        let (mut run, mut wait) = (None, None);
        let (args, target, dir) = match task {
            Task::Build => {
                (vec!["build".to_string()], solution.path.clone(), solution.dir().to_path_buf())
            }
            Task::Test | Task::DebugTests => {
                let some = filter.is_some();
                let command = crate::testing::command(&solution.path, filter);
                wait = (task == Task::DebugTests).then_some(command.wait);
                let owner = solution.path.clone();
                run = command.results.map(|folder| TestRun { folder, some, solution: owner });
                (command.args, solution.path.clone(), solution.dir().to_path_buf())
            }
            Task::Run | Task::Debug => match self.configurations.chosen() {
                Some(starts) => {
                    let mut args = vec!["build".to_string()];
                    if let Some(framework) = &starts.framework {
                        args.extend(["--framework".to_string(), framework.clone()]);
                    }
                    let project = starts.project.clone();
                    let dir = project.parent().unwrap_or(&project).to_path_buf();
                    self.debugger.starts = Some(starts.clone());
                    (args, project, dir)
                }
                None => return self.set_status("No project here can be run", cx),
            },
        };
        if !self.save_dirty(window, cx) {
            return;
        }
        if task == Task::Debug {
            self.debugger.since = Some(std::time::SystemTime::now());
        }
        let (job, mut events) = match Job::start(&args, &target, &dir, wait) {
            Ok(started) => started,
            Err(error) => return self.set_status(format!("{error:#}"), cx),
        };
        self.output = Rc::new(vec![format!("> dotnet {} {}", args.join(" "), target.display()).into()]);
        self.built.clear();
        self.seen.clear();
        let open: HashSet<&PathBuf> = self.documents.iter().map(|d| &d.path).collect();
        self.checked.retain(|path, _| open.contains(path));
        self.list_problems();
        if !(task == Task::Test && self.panel == Some(Panel::Tests)) {
            if Settings::of(cx).show_output {
                self.panel = Some(Panel::Output);
            }
        }
        self.job = Some((task, job));
        self.debugger.hosts.clear();
        if wait.is_some() && run.is_none() {
            self.look_for_hosts(window, cx);
        }
        self.stopped = false;
        self.set_status(format!("{}…", task.label()), cx);
        cx.spawn_in(window, async move |this, cx| {
            while let Some(first) = events.next().await {
                // Take what else has arrived, so a flood costs one repaint.
                let mut batch = vec![first];
                while batch.len() < 1000
                    && let Ok(event) = events.try_recv()
                {
                    batch.push(event);
                }
                let received = this.update_in(cx, |this, window, cx| {
                    this.receive(task, &mut run, batch, window, cx)
                });
                if received.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn receive(
        &mut self,
        task: Task,
        run: &mut Option<TestRun>,
        batch: Vec<Event>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let output = Rc::make_mut(&mut self.output);
        let (mut exited, mut hosts) = (None, Vec::new());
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
                    if task == Task::DebugTests && run.is_some() {
                        hosts.extend(crate::testing::host(&line));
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
        for (id, name) in hosts {
            self.debug_host(id, name, window, cx);
        }
        if let Some(code) = exited {
            self.job = None;
            let status = match code {
                _ if self.stopped => format!("{} stopped", task.label()),
                Some(0) => format!("{} succeeded", task.label()),
                Some(code) => format!("{} failed (exit code {code})", task.label()),
                None => format!("{} was ended by a signal", task.label()),
            };
            if Settings::of(cx).show_problems && self.problems.iter().any(|p| p.severity == Severity::Error) {
                self.panel = Some(Panel::Problems);
            }
            match run.take() {
                Some(run) => self.show_results(run, code != Some(0), status, cx),
                None if matches!(task, Task::Debug | Task::Run) && code == Some(0) && !self.stopped => {
                    match self.debugger.starts.take() {
                        Some(starts) if task == Task::Debug => self.launch(starts, window, cx),
                        Some(starts) => self.run_program(starts, window, cx),
                        None => {}
                    }
                }
                None => {
                    if code != Some(0) && !self.stopped {
                        let errors = self.problems.iter().filter(|p| p.severity == Severity::Error).count();
                        let notice = Notice::new(Group::Build, Level::Error, status.clone());
                        let notice = match errors {
                            0 => notice.action("Show Output", |this, _, cx| this.show_panel(Panel::Output, cx)),
                            1 => notice.text("1 error").action("Show Problems", |this, _, cx| {
                                this.show_panel(Panel::Problems, cx);
                            }),
                            _ => notice.text(format!("{errors} errors")).action("Show Problems", |this, _, cx| {
                                this.show_panel(Panel::Problems, cx);
                            }),
                        };
                        self.notify(notice, cx);
                    }
                    self.set_status(status, cx);
                }
            }
        }
        cx.notify();
    }

    /// Whether something runs that the solution's files are needed for.
    fn busy(&self) -> bool {
        self.job.is_some() || self.debugger.session.is_some() || self.runs()
    }

    fn stop_job(&mut self, cx: &mut Context<Self>) {
        // A program that was attached to may be what the job runs.
        let only_detach = self.debugger.session.as_ref().is_some_and(|session| session.lets_go);
        self.stop_debugging(cx);
        self.stop_program(cx);
        if only_detach {
            return;
        }
        if let Some((_, job)) = &self.job {
            self.stopped = true;
            job.stop();
        }
    }

    fn show_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        self.panel = Some(panel);
        cx.notify();
    }

    fn set_status(&mut self, status: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status = status.into();
        cx.notify();
    }

    // Rendering

    fn shown_tree(&self) -> Entity<TreeState> {
        if self.disk.shown { self.disk.tree.clone() } else { self.tree.clone() }
    }

    fn render_explorer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let owner = this.clone();
        let notes = self.notes.clone();
        let files = self.disk.shown;
        let kinds = self.vcs.kinds.clone();
        card(cx)
            .child(header().px(px(8.)).gap(px(2.)).children([("Solution", false), ("Files", true)].map(
                |(name, files)| {
                    chosen_tab(self.disk.shown == files)
                        .id(name)
                        .px(px(7.))
                        .pt(px(1.))
                        .child(name)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.disk.shown = files;
                            cx.notify();
                        }))
                },
            )))
            .child(div().key_context("Explorer").flex_1().min_h_0().pt(px(5.)).child(Tree::new(
                &self.shown_tree(),
                move |ix, entry, selected, _, cx| {
                    let item = entry.item();
                    let path = PathBuf::from(item.id.to_string());
                    let is_file = !entry.is_folder();
                    let kind = item.id.split(':').next().unwrap_or_default();
                    let need = ["framework", "package", "project"].contains(&kind);
                    let icon = match kind {
                        _ if entry.depth() == 0 && !files => icons::SOLUTION,
                        "needs" => icons::DEPENDENCIES,
                        "project" if is_file => icons::PROJECT,
                        _ if need => if is_file { icons::LIBRARY } else { icons::LIBRARIES },
                        _ if is_file => icons::file(&path),
                        _ if !files && solution::is_project(&path) => icons::PROJECT,
                        _ => icons::FOLDER,
                    };
                    let arrow =
                        if entry.is_expanded() { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
                    let quiet = cx.theme().muted_foreground;
                    // What tools keep for themselves, and in Files where the solution is.
                    let aside = files && [".git", ".idea", ".vs"].contains(&&*item.label);
                    let root = (files && entry.depth() == 0).then(|| path.display().to_string());
                    let this = this.clone();
                    ListItem::new(ix)
                        .selected(selected)
                        .h(px(24.))
                        .py_0()
                        .ml(px(12.))
                        .mr(px(13.))
                        .rounded(px(6.))
                        .pl(px(19. * entry.depth() as f32))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(3.))
                                .text_sm()
                                .whitespace_nowrap()
                                .child(
                                    div().w(px(18.)).h(px(16.)).flex_none().when(!is_file, |slot| slot.child(arrow)),
                                )
                                .child(icon)
                                .child(
                                    div()
                                        .when(aside, |name| name.text_color(quiet))
                                        .when_some(kinds.get(&path), |name, kind| name.text_color(vcs::color(*kind)))
                                        .child(item.label.clone()),
                                )
                                .children(root.map(|root| div().text_color(quiet).child(root)))
                                .children(
                                    notes
                                        .get(&item.id)
                                        .map(|note| div().text_color(quiet).child(format!("· {note}"))),
                                ),
                        )
                        .when(is_file && !need, |row| {
                            row.on_click(move |click, window, cx| {
                                this.update(cx, |this, cx| {
                                    this.open_file(&path, None, window, cx);
                                    if click.click_count() < 2 {
                                        // The next key is still about the file, not its text.
                                        this.shown_tree().update(cx, |tree, cx| tree.focus(window, cx));
                                    }
                                })
                            })
                        })
                },
            )
            .context_menu(move |_, entry, menu, window, cx| {
                Self::row_menu(&owner, &entry.item().id, entry.is_folder(), menu, window, cx)
            })))
    }

    fn render_editors(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let tabs = self.documents.iter().enumerate().map(|(index, document)| {
            let this = this.clone();
            let active = index == self.active;
            chosen_tab(false)
                .id(index)
                .gap(px(5.))
                .pl(px(7.))
                .pr(px(2.))
                .map(|tab| match active {
                    true => lit(tab, self.typing),
                    false => tab.hover(|tab| tab.bg(rgb(look::FRAME))),
                })
                .on_click(cx.listener(move |this, _, w, cx| {
                    let here = this.here(cx);
                    this.activate(index, w, cx);
                    this.trail.left(here, this.here(cx));
                }))
                .child(icons::file(&document.path))
                .child(
                    div()
                        .pt(px(1.))
                        .when_some(self.vcs.kinds.get(&document.path), |name, kind| {
                            name.text_color(vcs::color(*kind))
                        })
                        .child(match document.dirty {
                            true => format!("{} •", document.name()),
                            false => document.name(),
                        }),
                )
                .child(
                    frame::tool(("close", index), icons::CLOSE, 18., "Close (Ctrl+W)", true)
                        .ml(px(-3.))
                        .rounded(px(4.))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            this.update(cx, |this, cx| this.close(index, window, cx)).ok();
                        }),
                )
        });
        let tabs: Vec<_> = tabs.collect();
        let tabs = header()
            .id("documents")
            .gap(px(4.))
            .px(px(6.))
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll)
            .children(tabs)
            .children(self.render_change_tab(cx));
        card(cx)
            .map(|area| match self.documents.get(self.active) {
                Some(document) => area
                    .child(tabs)
                    .child(
                        self.with_hint(div(), &document.editor, cx)
                            .flex_1()
                            .min_h_0()
                            .relative()
                            .capture_any_mouse_down(cx.listener(Self::click_page))
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(
                                div().h_full().ml(px(-page::INSET)).child(
                                    Editor::new(&document.editor)
                                        // The size without space above the code.
                                        .xsmall()
                                        .gutter_style(page::gutter_style(cx))
                                        .h_full()
                                        .line_height(px(look::code_line(cx)))
                                        .font_features(look::features(cx))
                                        .bordered(false)
                                        .readonly(document.generated())
                                        .when(document.buffer.is_some(), |editor| {
                                            let state = document.editor.clone();
                                            let readonly = document.generated();
                                            editor.context_menu(move |menu, _, cx| {
                                                code::menu(menu, &state, readonly, cx)
                                            })
                                        }),
                                ),
                            )
                            .child(self.render_page(document, cx))
                            .children(self.render_beside(document, cx))
                            .children(self.render_tally(document, cx))
                            .children(self.render_peek(cx)),
                    ),
                None if let Some(compare) = &self.compare => area.child(tabs).child(self.render_change(compare, cx)),
                None => area
                    .items_center()
                    .justify_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(shortcuts(self.scan.is_some(), cx)),
            })
            .child(corners())
    }

    fn render_output(&self) -> UniformList {
        lines("output", self.output.clone()).track_scroll(&self.output_scroll)
    }

    fn render_panel(&self, shown: Panel, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id, label: String, panel| {
            chosen_tab(shown == panel)
                .id(id)
                .px(px(8.))
                .cursor_pointer()
                .hover(|tab| tab.bg(rgb(look::FRAME)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.panel = Some(panel);
                    cx.notify();
                }))
        };
        let searches = matches!(shown, Panel::Find | Panel::Usages);
        let title = match shown {
            Panel::Output => "Output",
            Panel::Problems => "Problems",
            Panel::Find | Panel::Usages => "Find",
            Panel::Tests => "Unit Tests",
            Panel::Debug => "Debug",
            Panel::Git => "Git",
            Panel::Packages => "NuGet",
            Panel::Run => "Run",
            Panel::Terminal => "Terminal",
        };
        let list = match shown {
            Panel::Tests => self.render_test_rows(cx),
            Panel::Debug => self.render_frames(cx),
            Panel::Output | Panel::Git | Panel::Packages | Panel::Run | Panel::Terminal => self.render_output(),
            Panel::Usages => {
                let list = self.usages.as_ref().map(|found| found.list.clone()).unwrap_or_default();
                let open = |this: &mut Self, i: usize, window: &mut Window, cx: &mut Context<Self>| {
                    let found = this.usages.as_ref().and_then(|found| found.list.get(i).cloned());
                    if let Some(found) = found {
                        this.open_file(&found.path, Some(found.at), window, cx);
                    }
                };
                match_list("usages", list, None, open, cx)
            }
            Panel::Find => {
                let (list, selected) = (self.find.list.clone(), Some(self.find.selected));
                match_list("matches", list, selected, Self::open_match, cx)
                    .track_scroll(&self.find.scroll)
            }
            Panel::Problems => {
                let problems = self.problems.clone();
                let this = cx.entity();
                uniform_list("problems", problems.len(), move |range, _, cx| {
                    range
                        .map(|i| {
                            let problem = problems[i].clone();
                            let this = this.clone();
                            let icon = match problem.severity {
                                Severity::Error => icons::ERROR,
                                Severity::Warning => icons::WARNING,
                            };
                            let file = problem.path.file_name().unwrap_or_default().to_string_lossy();
                            let place = format!("{file}:{}", problem.line);
                            div()
                                .id(i)
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .whitespace_nowrap()
                                .cursor_pointer()
                                .hover(|row| row.bg(cx.theme().list_hover))
                                .child(icon)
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
        let list = list.flex_1().min_w_0().h_full().text_sm();
        let list = if shown == Panel::Output { look::code(list, cx) } else { list };
        card(cx)
            .child(
                header()
                    .gap(px(4.))
                    .pl(px(12.))
                    .pr(px(8.))
                    .child(div().mr(px(16.)).pt(px(1.)).text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
                    .when(searches, |row| {
                        row.child(tab("show-find", "Find in Files".into(), Panel::Find)).children(
                            self.usages.as_ref().map(|found| {
                                let label = format!("{} {}", found.title, found.list.len());
                                tab("show-usages", label, Panel::Usages)
                            }),
                        )
                    })
                    .when(shown == Panel::Debug, |row| row.children(self.render_session_tab(cx)))
                    .when(shown == Panel::Run, |row| row.children(self.render_run_tab()))
                    .when(shown == Panel::Terminal, |row| row.child(self.render_shells(cx)))
                    .when(shown == Panel::Problems && !self.problems.is_empty(), |row| {
                        let count = self.problems.len().to_string();
                        row.child(div().text_sm().text_color(cx.theme().muted_foreground).child(count))
                    })
                    .child(div().flex_1())
                    .child(
                        frame::tool("hide-panel", icons::HIDE, 24., "Hide", true)
                            .mr(px(2.))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.panel = None;
                                cx.notify();
                            })),
                    ),
            )
            .when(shown == Panel::Find, |card| card.child(self.render_find(cx)))
            .when(shown == Panel::Tests, |card| card.child(self.render_test_bar(cx)))
            .when(shown == Panel::Run, |card| card.child(self.render_run_bar(cx)))
            .when(shown == Panel::Debug, |card| card.child(self.render_debug_bar(cx)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .map(|row| match shown == Panel::Debug && self.debugger.view != View::Frames {
                        _ if shown == Panel::Run => row.child(self.render_run(cx)),
                        _ if shown == Panel::Terminal => row.child(self.render_shell()),
                        _ if shown == Panel::Git => row.child(self.render_log(cx)),
                        _ if shown == Panel::Packages => row.child(self.render_packages(cx)),
                        true => row.child(self.render_view(cx)),
                        false if shown == Panel::Debug => row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .flex()
                                .flex_col()
                                .children(self.render_threads(cx))
                                .child(list.min_h_0()),
                        ),
                        false => row.child(list),
                    })
                    .when(shown == Panel::Debug && self.debugger.view == View::Frames, |row| {
                        row.child(self.render_values(cx))
                    })
                    .when(shown == Panel::Tests, |row| row.child(self.render_details(cx))),
            )
            .child(corners())
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.keep_focus(window, cx);
        let focused = |handle: FocusHandle| handle.is_focused(window);
        let document = self.documents.get(self.active);
        self.typing = document.is_some_and(|document| focused(document.editor.focus_handle(cx)));
        self.debugger.filtering = focused(self.debugger.module_filter.focus_handle(cx));
        div()
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::open_solution))
            .on_action(cx.listener(Self::new_solution))
            .on_action(cx.listener(Self::open_chosen))
            .on_action(cx.listener(Self::delete_chosen))
            .on_action(cx.listener(Self::rename_chosen))
            .on_action(cx.listener(Self::search))
            .on_action(cx.listener(Self::find_in_files))
            .on_action(cx.listener(Self::replace_in_files))
            .on_action(cx.listener(Self::replace_all))
            .on_action(cx.listener(Self::next_match))
            .on_action(cx.listener(Self::previous_match))
            .on_action(cx.listener(Self::leave_find))
            .on_action(cx.listener(Self::find_usages))
            .on_action(cx.listener(Self::go_to_implementation))
            .on_action(cx.listener(Self::file_members))
            .on_action(cx.listener(Self::rename))
            .on_action(cx.listener(Self::parameter_info))
            .on_action(cx.listener(Self::format_file))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_all))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(|this, _: &Build, w, cx| this.start(Task::Build, w, cx)))
            .on_action(cx.listener(|this, _: &Run, w, cx| this.start(Task::Run, w, cx)))
            .on_action(cx.listener(Self::debug))
            .on_action(cx.listener(Self::ask_process))
            .on_action(cx.listener(Self::pause))
            .on_action(cx.listener(Self::run_to_cursor))
            .on_action(cx.listener(Self::jump_to_cursor))
            .on_action(cx.listener(Self::apply_changes))
            .on_action(cx.listener(Self::toggle_breakpoint))
            .on_action(cx.listener(|this, _: &StepOver, _, cx| this.go("next", cx)))
            .on_action(cx.listener(|this, _: &StepInto, _, cx| this.go("stepIn", cx)))
            .on_action(cx.listener(|this, _: &StepOut, _, cx| this.go("stepOut", cx)))
            .on_action(cx.listener(|this, _: &Test, w, cx| this.start(Task::Test, w, cx)))
            .on_action(cx.listener(|this, _: &Stop, _, cx| this.stop_job(cx)))
            .on_action(cx.listener(|this, _: &Back, w, cx| this.walk(false, w, cx)))
            .on_action(cx.listener(|this, _: &Forward, w, cx| this.walk(true, w, cx)))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .text_color(cx.theme().foreground)
            .bg(rgb(look::FRAME))
            .children(Settings::of(cx).tint.then(frame::glow))
            .on_action(cx.listener(Self::show_settings))
            .on_action(cx.listener(Self::edit_configurations))
            .on_action(cx.listener(Self::show_terminal))
            .on_action(cx.listener(Self::create_repository))
            .on_action(cx.listener(Self::show_commit))
            .on_action(cx.listener(Self::show_log))
            .on_action(cx.listener(Self::show_packages))
            .on_action(cx.listener(Self::next_change))
            .on_action(cx.listener(Self::previous_change))
            .on_action(cx.listener(Self::update_project))
            .on_action(cx.listener(Self::push))
            .on_action(cx.listener(Self::fetch))
            .on_action(cx.listener(Self::new_branch))
            .child(self.render_title_bar(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.render_strip(cx))
                    .child(div().flex_1().min_w_0().h_full().child(
                        // The space between the panels shows the frame's tint.
                        v_resizable("rows")
                            .with_handle_appearance(Rc::new(|_, _, _| Some(Empty.into_any_element())))
                            .child(
                                resizable_panel().child(
                                    div().size_full().when(self.panel.is_some(), |area| area.pb(px(frame::GAP))).child(
                                        h_resizable("columns")
                                            .with_handle_appearance(Rc::new(|_, _, _| Some(Empty.into_any_element())))
                                            .child(
                                                resizable_panel()
                                                    .visible(self.left.is_some())
                                                    .size(px(323. + frame::GAP))
                                                    .size_range(px(160.)..px(700.))
                                                    .fixed()
                                                    .child(
                                                        div()
                                                            .size_full()
                                                            .pr(px(frame::GAP))
                                                            .map(|side| match self.left {
                                                                Some(Left::Commit) => side.child(self.render_commit(cx)),
                                                                _ => side.child(self.render_explorer(cx)),
                                                            }),
                                                    ),
                                            )
                                            .child(resizable_panel().child(self.render_editors(cx)))
                                            .child(
                                                resizable_panel()
                                                    .visible(self.notices.open)
                                                    .size(px(323. + frame::GAP))
                                                    .size_range(px(200.)..px(700.))
                                                    .fixed()
                                                    .child(
                                                        div()
                                                            .size_full()
                                                            .pl(px(frame::GAP))
                                                            .child(self.render_notices(cx)),
                                                    ),
                                            ),
                                    ),
                                ),
                            )
                            .child(
                                resizable_panel()
                                    .visible(self.panel.is_some())
                                    .size(px(275.))
                                    .size_range(px(120.)..px(700.))
                                    .fixed()
                                    .children(self.panel.map(|panel| self.render_panel(panel, cx))),
                            ),
                    ))
                    .child(self.render_right_strip(cx)),
            )
            .child(self.render_status_bar(cx))
            .child(self.render_balloons(cx))
    }
}

fn button(id: &'static str, icon: icons::Glyph, tooltip: &'static str) -> Button {
    frame::tool(id, icon, 24., tooltip, true)
}

/// How round a panel is.
const CORNER: f32 = 10.;

/// A rounded panel that sits on the window's frame.
fn card(cx: &App) -> Div {
    div()
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .rounded(px(CORNER))
        .overflow_hidden()
        .bg(cx.theme().background)
}

/// The frame around a panel's lower corners, for what is in it only ends at its edges.
fn corners() -> Div {
    div()
        .absolute()
        .bottom(px(-CORNER))
        .left(px(-CORNER))
        .right(px(-CORNER))
        .h(px(5. * CORNER))
        .rounded_b(px(2. * CORNER))
        .border_color(rgb(look::FRAME))
        .border_l(px(CORNER))
        .border_r(px(CORNER))
        .border_b(px(CORNER))
}

/// What the empty editor area offers.
fn shortcuts(loaded: bool, cx: &App) -> impl IntoElement {
    let ctrl = if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" };
    let mut rows = vec![("Open solution", format!("{ctrl}+Shift+O"))];
    if loaded {
        rows.extend([
            ("Search everywhere", format!("{ctrl}+T")),
            ("Build", format!("{ctrl}+Shift+B")),
            ("Debug", "F5".into()),
            ("Run", format!("{ctrl}+F5")),
            ("Test", format!("{ctrl}+Shift+T")),
        ]);
    }
    let keys = cx.theme().foreground;
    div().flex().flex_col().gap_3().children(rows.into_iter().map(move |(name, key)| {
        div()
            .flex()
            .gap_4()
            .child(div().w(px(150.)).child(name))
            .child(div().text_color(keys).child(key))
    }))
}

/// Whether the language server made the file, from an assembly.
fn generated(path: &Path) -> bool {
    path.iter().any(|part| part == "MetadataAsSource")
}

fn count_projects(count: usize) -> SharedString {
    format!("{count} project{}", if count == 1 { "" } else { "s" }).into()
}

/// Rows for projects, grouped by their solution folders. `prefix` is the id
/// of the folder they are in.
fn project_items(
    projects: Vec<(&Project, Vec<Node>)>,
    prefix: &str,
    needs: &HashMap<&PathBuf, &Needs>,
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
                    .children(needs.get(&project.path).map(|needs| needs_item(project, needs)))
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
                .children(project_items(inside, &id, needs, notes))
        })
        .collect();
    items.extend(here);
    items
}

/// What a project depends on. The ids of the rows start with their kind.
fn needs_item(project: &Project, needs: &Needs) -> TreeItem {
    let at = project.path.display();
    let group = |kind: &str, label: &str, names: &[String]| {
        (!names.is_empty()).then(|| {
            TreeItem::new(format!("{kind}:{at}"), label.to_string()).folder(true).children(
                names.iter().map(|name| TreeItem::new(format!("{kind}:{at}:{name}"), name.clone())),
            )
        })
    };
    TreeItem::new(format!("needs:{at}"), "Dependencies")
        .folder(true)
        .children(group("framework", "Frameworks", &needs.frameworks))
        .children(group("package", "Packages", &needs.packages))
        .children(group("project", "Projects", &needs.projects))
}

/// Shows a new version of a tree, with the same rows open and selected.
fn replace_root(tree: &mut TreeState, root: TreeItem, cx: &mut Context<TreeState>) {
    if let Some(old) = tree.entry(0).filter(|old| old.item().id == root.id) {
        keep_expanded(old.item(), &root);
    }
    let selected = tree.selected_item().map(|item| item.id.clone());
    tree.set_items(vec![root], cx);
    let selected = selected.and_then(|id| tree.index_of(&id));
    tree.set_selected_index(selected, cx);
}

/// Opens and closes the folders in `new` as they are in `old`.
fn keep_expanded(old: &TreeItem, new: &TreeItem) {
    fn note(item: &TreeItem, states: &mut HashMap<SharedString, bool>) {
        states.insert(item.id.clone(), item.is_expanded());
        item.children.iter().filter(|child| child.is_folder()).for_each(|child| note(child, states));
    }
    fn apply(item: &TreeItem, states: &HashMap<SharedString, bool>) {
        if let Some(open) = states.get(&item.id) {
            // Clones share their state.
            let _ = item.clone().expanded(*open);
        }
        item.children.iter().filter(|child| child.is_folder()).for_each(|child| apply(child, states));
    }
    let mut states = HashMap::new();
    note(old, &mut states);
    apply(new, &states);
}

/// A list of printed lines.
fn lines(id: &'static str, lines: Rc<Vec<SharedString>>) -> UniformList {
    uniform_list(id, lines.len(), move |range, _, _| {
        range.map(|i| div().px_3().whitespace_nowrap().child(lines[i].clone())).collect()
    })
}

/// The row at the top of a card, over a line.
fn header() -> Div {
    div()
        .flex_none()
        .h(px(41.))
        .flex()
        .items_center()
        .border_b_1()
        .border_color(rgb(look::FRAME))
}

/// A boxed tab in a header.
fn chosen_tab(on: bool) -> Div {
    div()
        .flex_none()
        .h(px(28.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .border_1()
        .border_color(transparent_black())
        .text_sm()
        .whitespace_nowrap()
        .when(on, |tab| tab.bg(rgb(look::FRAME)).border_color(rgb(look::EDGE)))
}

/// Colors a tab that is on, stronger if what it shows is what keys go to.
fn lit<E: Styled>(tab: E, focused: bool) -> E {
    match focused {
        true => tab.bg(rgb(look::TAB)).border_color(rgb(look::TAB_EDGE)),
        false => tab.bg(rgb(look::FRAME)).border_color(rgb(look::EDGE)),
    }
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
