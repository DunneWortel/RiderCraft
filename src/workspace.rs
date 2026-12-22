//! The main window: solution explorer, editor tabs, and the build panel.

use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc::UnboundedReceiver};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, TitleBar,
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_resizable,
    input::{
        Editor, EditorState, GoToDefinition, InputEvent, Position, ShowCompletions, ShowHover,
        LineDecorationCollection, RopeExt as _, ToggleCodeActions,
    },
    list::ListItem,
    menu::{DropdownMenu as _, PopupMenuItem},
    resizable_panel,
    status_bar::StatusBar,
    tree::{Tree, TreeItem, TreeState},
    v_resizable,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::{
    csharp::{self, Buffer},
    document::{self, Format, Stamp},
    dotnet::{self, Event, Job, Problem, Severity},
    look,
    lsp::{self, Client},
    search::{Chosen, Search},
    solution::{self, Node, Project, Scan},
};

mod attach;
mod breakpoints;
mod code;
mod debug;
mod find;
mod graph;
mod hint;
mod testing;
mod heap;
mod tables;
mod views;
#[cfg(test)]
mod tests;

use attach::AttachToProcess;
use code::{FileMembers, FindUsages, Fixes, FormatFile, GoToImplementation, Rename, Usages};
use find::{
    Find, FindInFiles, LeaveFind, NextMatch, PreviousMatch, ReplaceAll, ReplaceInFiles, match_list,
};
pub(crate) use debug::Paused;
use debug::{ApplyChanges, Debugger, JumpToCursor, RunToCursor, StepInto, StepOut, StepOver, ToggleBreakpoint};
use graph::{ZoomIn, ZoomOut, ZoomToActive, ZoomToFit};
use hint::{HideHint, Hint, NextSignature, ParameterInfo, PreviousSignature};
use testing::{TestRun, Tests};
use views::View;

actions!([OpenSolution, SearchEverywhere, Save, SaveAll, CloseTab, Build, Run, Debug, Test, Stop]);

const MAX_OUTPUT_LINES: usize = 20_000;
/// How long typing has to pause before a file is checked.
const CHECK_DELAY: Duration = Duration::from_millis(300);

pub fn bind_keys(cx: &mut App) {
    let keys: [(&str, Box<dyn Action>); 21] = [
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
    /// Draws breakpoints, in files that can have them.
    lines: Option<LineDecorationCollection>,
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

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Output,
    Problems,
    Usages,
    Find,
    Tests,
    Debug,
}

#[derive(Clone, Copy, PartialEq)]
enum Task {
    Build,
    /// The build that comes before debugging.
    Debug,
    Run,
    Test,
    /// Tests whose hosts wait for the debugger.
    DebugTests,
}

impl Task {
    fn label(self) -> &'static str {
        match self {
            Task::Build | Task::Debug => "Build",
            Task::Run => "Run",
            Task::Test | Task::DebugTests => "Test",
        }
    }
}

pub struct Workspace {
    focus: FocusHandle,
    scan: Option<Scan>,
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
    hint: Option<Hint>,
    job: Option<(Task, Job)>,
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
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.may_close(window, cx)).unwrap_or(true)
        });
        let mut this = Self {
            focus,
            scan: None,
            startup: 0,
            tree: cx.new(|cx| TreeState::new(cx)),
            notes: Rc::default(),
            explorer: true,
            documents: Vec::new(),
            active: 0,
            panel: Some(Panel::Output),
            output: Rc::default(),
            output_scroll: UniformListScrollHandle::new(),
            tab_scroll: ScrollHandle::new(),
            problems: Rc::default(),
            built: Vec::new(),
            checked: BTreeMap::new(),
            seen: HashSet::new(),
            usages: None,
            find: Find::new(window, cx),
            tests: Tests::default(),
            debugger: Debugger::new(window, cx),
            hint: None,
            job: None,
            stopped: false,
            status: "Ready".into(),
            server: None,
            server_status: SharedString::default(),
            _server: gpui_kit::Task::ready(()),
            _refresh: gpui_kit::Task::ready(()),
            _code: gpui_kit::Task::ready(()),
            _activation: cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.refresh(window, cx);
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
                    let count = count_projects(scan.solution.projects.len());
                    this.startup = 0;
                    this.usages = None;
                    this.find.clear();
                    this.tests = Tests::default();
                    this.stop_debugging(cx);
                    this.load_breakpoints(&scan.solution.path);
                    this.start_server(scan.solution.path.clone(), cx);
                    this.show(scan, cx);
                    this.set_status(format!("Loaded {count}"), cx);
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
        let root = TreeItem::new("solution", solution.name.clone())
            .folder(true)
            .expanded(true)
            .children(project_items(projects, "folder:", &mut notes));
        notes.insert("solution".into(), count_projects(solution.projects.len()));
        self.notes = Rc::new(notes);
        self.tree.update(cx, |tree, cx| {
            if let Some(old) = tree.entry(0) {
                keep_expanded(old.item(), &root);
            }
            let selected = tree.selected_item().map(|item| item.id.clone());
            tree.set_items(vec![root], cx);
            let selected = selected.and_then(|id| tree.index_of(&id));
            tree.set_selected_index(selected, cx);
        });
        self.scan = Some(scan);
        cx.notify();
    }

    /// Takes over what other programs did to the files in the meantime.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                let startup = old.runnable.get(this.startup).map(|p| p.path.clone());
                this.startup =
                    scan.runnable.iter().position(|p| Some(&p.path) == startup.as_ref()).unwrap_or(0);
                if scan.solution != old.solution {
                    this.start_server(scan.solution.path.clone(), cx);
                }
                this.show(scan, cx);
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
                        .soft_wrap(false)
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
                    }
                });
                let mut events = vec![changes, typed, moved];
                let lines = self.show_breakpoints(path, &editor, cx).map(|(lines, edits)| {
                    events.push(edits);
                    lines
                });
                self.documents.push(Document {
                    path: path.to_path_buf(),
                    format,
                    stamp,
                    editor,
                    dirty: false,
                    buffer: None,
                    lines,
                    _check: gpui_kit::Task::ready(()),
                    _events: events,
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
        let result = document.save(cx);
        let saved = matches!(result, Ok(true));
        let status = match result {
            Ok(true) => format!("Saved {name}"),
            Ok(false) => {
                self.ask_which(index, window, cx);
                format!("{name} was not saved: another program changed it")
            }
            Err(error) => format!("Could not save {name}: {error}"),
        };
        self.set_status(status, cx);
        saved
    }

    fn ask_which(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let document = &self.documents[index];
        let path = document.path.clone();
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Another program changed {}. Which version do you want?", document.name()),
            Some("The other one will be lost."),
            &["Keep Mine", "Load Theirs", "Cancel"],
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
        self.activate(active.min(self.documents.len().saturating_sub(1)), window, cx);
    }

    /// Asks about unsaved files; closes the window itself once answered.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let unsaved = self.documents.iter().filter(|d| d.dirty).count();
        if unsaved == 0 {
            self.stop_job(cx);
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
        let Some(Scan { solution, runnable, .. }) = &self.scan else {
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
            Task::Run | Task::Debug => match runnable.get(self.startup) {
                Some(project) if task == Task::Debug => {
                    self.debugger.project = Some(project.path.clone());
                    (vec!["build".to_string()], project.path.clone(), project.dir().to_path_buf())
                }
                Some(project) => {
                    let args = vec!["run".to_string(), "--project".to_string()];
                    (args, project.path.clone(), project.dir().to_path_buf())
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
            self.panel = Some(Panel::Output);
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
            if self.problems.iter().any(|p| p.severity == Severity::Error) {
                self.panel = Some(Panel::Problems);
            }
            match run.take() {
                Some(run) => self.show_results(run, code != Some(0), status, cx),
                None if task == Task::Debug && code == Some(0) && !self.stopped => {
                    if let Some(project) = self.debugger.project.take() {
                        self.launch(project, window, cx);
                    }
                }
                None => self.set_status(status, cx),
            }
        }
        cx.notify();
    }

    /// Whether something runs that the solution's files are needed for.
    fn busy(&self) -> bool {
        self.job.is_some() || self.debugger.session.is_some()
    }

    fn stop_job(&mut self, cx: &mut Context<Self>) {
        // A program that was attached to may be what the job runs.
        let only_detach = self.debugger.session.as_ref().is_some_and(|session| session.lets_go);
        self.stop_debugging(cx);
        if only_detach {
            return;
        }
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
        let running = self.busy();
        let idle = self.scan.is_some() && !running;
        let runnable = self.scan.as_ref().map(|scan| &scan.runnable[..]).unwrap_or_default();
        let startup = runnable.get(self.startup).map(|p| p.name.clone());
        let projects: Vec<String> = runnable.iter().map(|p| p.name.clone()).collect();
        let selected = self.startup;
        let this = cx.entity();
        // Rider tints its title bar from the left.
        let (edge, tint) = (rgb(look::FRAME), rgb(look::TINT));
        let fade = |from, to| linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.));
        let tint = div()
            .absolute()
            .inset_0()
            .flex()
            .child(div().w(px(200.)).h_full().bg(fade(edge, tint)))
            .child(div().w(px(600.)).h_full().bg(fade(tint, edge)));
        let bar = TitleBar::new().bg(transparent_black()).child(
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
                .child(
                    button("search", IconName::Search, "Search everywhere")
                        .disabled(self.scan.is_none())
                        .on_click(cx.listener(|this, _, w, cx| this.search(&SearchEverywhere, w, cx))),
                )
                .child(div().flex_1().text_center().text_color(cx.theme().muted_foreground).children(
                    self.scan.as_ref().map(|scan| scan.solution.name.clone()),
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
                        .on_click(cx.listener(|this, _, w, cx| this.start(Task::Build, w, cx))),
                )
                .child(
                    button("run", IconName::Play, "Run")
                        .when(idle && !runnable.is_empty(), |b| b.text_color(cx.theme().success))
                        .disabled(!idle || runnable.is_empty())
                        .on_click(cx.listener(|this, _, w, cx| this.start(Task::Run, w, cx))),
                )
                .child(
                    button("debug", IconName::Bug, "Debug")
                        .when(idle && !runnable.is_empty(), |b| b.text_color(cx.theme().success))
                        .disabled(!idle || runnable.is_empty())
                        .on_click(cx.listener(|this, _, w, cx| this.debug(&Debug, w, cx))),
                )
                .child(
                    button("attach", IconName::Plug, "Attach to a running program")
                        .disabled(self.debugger.session.is_some())
                        .on_click(cx.listener(|this, _, w, cx| this.ask_process(&AttachToProcess, w, cx))),
                )
                .child(
                    button("test", IconName::FlaskConical, "Test")
                        .disabled(!idle)
                        .on_click(cx.listener(|this, _, w, cx| this.start(Task::Test, w, cx))),
                )
                .child(
                    button("stop", IconName::Square, "Stop")
                        .when(running, |b| b.text_color(cx.theme().danger))
                        .disabled(!running)
                        .on_click(cx.listener(|this, _, _, cx| this.stop_job(cx))),
                ),
        );
        div().relative().flex_none().child(tint).child(bar)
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
                                .child(Icon::new(icon).small().text_color(rgb(look::ICON)))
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
        let tabs = self.documents.iter().enumerate().map(|(index, document)| {
            let this = this.clone();
            let active = index == self.active;
            let edge = if active { rgb(look::TAB_EDGE).into() } else { transparent_black() };
            div()
                .id(index)
                .flex_none()
                .flex()
                .items_center()
                .gap_1p5()
                .h(px(28.))
                .pl_2()
                .pr_1()
                .rounded(px(6.))
                .border_1()
                .border_color(edge)
                .text_sm()
                .whitespace_nowrap()
                .map(|tab| match active {
                    true => tab.bg(rgb(look::TAB)),
                    false => tab.hover(|tab| tab.bg(rgb(look::FRAME))),
                })
                .on_click(cx.listener(move |this, _, w, cx| this.activate(index, w, cx)))
                .child(Icon::new(file_icon(&document.path)).small().text_color(rgb(look::ICON)))
                .child(if document.dirty {
                    format!("{} •", document.name())
                } else {
                    document.name()
                })
                .child(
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
        let tabs: Vec<_> = tabs.collect();
        card(cx)
            .map(|area| match self.documents.get(self.active) {
                Some(document) => area
                    .child(
                        div()
                            .id("documents")
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1()
                            .h(px(40.))
                            .px_1()
                            .border_b_1()
                            .border_color(rgb(look::FRAME))
                            .overflow_x_scroll()
                            .track_scroll(&self.tab_scroll)
                            .children(tabs),
                    )
                    .child(
                        self.with_hint(div(), &document.editor, cx)
                            .flex_1()
                            .min_h_0()
                            .relative()
                            .capture_any_mouse_down(cx.listener(Self::click_gutter))
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(
                                Editor::new(&document.editor)
                                    .h_full()
                                    .line_height(px(look::CODE_LINE))
                                    .font_features(FontFeatures::disable_ligatures())
                                    .bordered(false)
                                    .readonly(document.generated())
                                    .when(document.buffer.is_some(), |editor| {
                                        let state = document.editor.clone();
                                        let readonly = document.generated();
                                        editor.context_menu(move |menu, _, cx| {
                                            code::menu(menu, &state, readonly, cx)
                                        })
                                    }),
                            )
                            .children(self.render_beside(document, cx)),
                    ),
                None => area
                    .items_center()
                    .justify_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(shortcuts(self.scan.is_some(), cx)),
            })
    }

    fn render_panel(&self, shown: Panel, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id, label: String, panel| {
            let on = shown == panel;
            let edge = if on { rgb(look::EDGE).into() } else { transparent_black() };
            div()
                .id(id)
                .px_2()
                .py_0p5()
                .rounded(px(6.))
                .border_1()
                .border_color(edge)
                .text_sm()
                .cursor_pointer()
                .when(on, |tab| tab.bg(rgb(look::FRAME)))
                .hover(|tab| tab.bg(rgb(look::FRAME)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.panel = Some(panel);
                    cx.notify();
                }))
        };
        let list = match shown {
            Panel::Tests => self.render_test_rows(cx),
            Panel::Debug => self.render_frames(cx),
            Panel::Output => {
                let lines = self.output.clone();
                uniform_list("output", lines.len(), move |range, _, _| {
                    let line = |i: usize| div().px_3().whitespace_nowrap().child(lines[i].clone());
                    range.map(line).collect()
                })
                .track_scroll(&self.output_scroll)
            }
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
                            let (icon, color) = match problem.severity {
                                Severity::Error => (IconName::CircleX, cx.theme().danger),
                                Severity::Warning => (IconName::TriangleAlert, cx.theme().warning),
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
        let list = list.flex_1().min_w_0().h_full().text_sm();
        let list = if shown == Panel::Output { look::code(list, cx) } else { list };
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
                    ))
                    .child(tab("show-find", "Find".into(), Panel::Find))
                    .child(tab("show-tests", "Tests".into(), Panel::Tests))
                    .child(tab("show-debug", "Debug".into(), Panel::Debug))
                    .children(self.usages.as_ref().map(|found| {
                        let label = format!("{} {}", found.title, found.list.len());
                        tab("show-usages", label, Panel::Usages)
                    })),
            )
            .when(shown == Panel::Find, |card| card.child(self.render_find(cx)))
            .when(shown == Panel::Tests, |card| card.child(self.render_test_bar(cx)))
            .when(shown == Panel::Debug, |card| card.child(self.render_debug_bar(cx)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .map(|row| match shown == Panel::Debug && self.debugger.view != View::Frames {
                        true => row.child(self.render_view(cx)),
                        false => row.child(list),
                    })
                    .when(shown == Panel::Debug && self.debugger.view == View::Frames, |row| {
                        row.child(self.render_values(cx))
                    })
                    .when(shown == Panel::Tests, |row| row.child(self.render_details(cx))),
            )
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let place = self.documents.get(self.active).map(|document| {
            let at = document.editor.read(cx).cursor_position();
            let ending = if document.format.crlf { "CRLF" } else { "LF" };
            format!("Ln {}, Col {}   {ending}   UTF-8", at.line + 1, at.character + 1)
        });
        StatusBar::new()
            .text_sm()
            .text_color(rgb(look::STATUS))
            .left(self.breadcrumb())
            .child(self.status.clone())
            .right(format!("{}   {}", self.server_status, place.unwrap_or_default()))
    }

    /// Where the open file sits: solution, folders, project, path.
    fn breadcrumb(&self) -> String {
        let Some(Scan { solution, .. }) = &self.scan else {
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
                None if document.generated() => parts = vec![format!("{} (read-only)", document.name())],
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
            .child(toggle("toggle-find", IconName::Search, "Find in files", Panel::Find))
            .child(toggle("toggle-tests", IconName::FlaskConical, "Tests", Panel::Tests))
            .child(toggle("toggle-debug", IconName::Bug, "Debug", Panel::Debug))
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::open_solution))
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

fn file_icon(path: &Path) -> IconName {
    if path.extension().is_some_and(|e| e == "cs") { IconName::FileCode } else { IconName::File }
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
