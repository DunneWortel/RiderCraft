//! The main window: solution explorer, editor tabs, and the build panel.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::Result;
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
        RopeExt as _, TabSize, ToggleCodeActions,
    },
    list::ListItem,
    menu::{DropdownMenu as _, PopupMenuItem},
    resizable_panel,
    tree::{Tree, TreeItem, TreeState},
    v_resizable,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::json;

use crate::{
    configuration::{Configuration, Configurations, Tool},
    csharp::{self, Buffer},
    document::{self, Format, Stamp},
    dotnet::{self, Event, Job, Problem, Severity},
    git,
    icons,
    look,
    lsp::{self, Client, Language},
    markup::{self, Markup},
    plugins::{Installed, Topic},
    recent::Recent,
    snippets::Filling,
    search::{Chosen, Search, Sort},
    settings::{Group, Settings},
    unreal,
    solution::{self, Needs, Node, Project, Scan},
    steps,
};

mod analysis;
mod attach;
mod cleanup;
mod blame;
mod bookmarks;
mod breakpoints;
mod build;
mod changes;
mod code;
mod commit;
mod compare;
mod configurations;
mod coverage;
mod database;
mod debug;
mod docker;
mod editor;
mod disk;
mod drag;
mod editing;
mod engine;
mod files;
mod find;
mod frame;
mod graph;
mod hint;
mod http;
mod ink;
mod refactor;
mod rest;
mod saving;
mod keymap;
mod lists;
mod packages;
mod page;
mod plugins;
mod preferences;
mod profiler;
mod publish;
mod runs;
mod snippets;
mod sources;
mod split;
mod stash;
mod terminal;
mod testing;
mod heap;
mod snapshots;
mod timeline;
mod hierarchy;
mod history;
mod market;
mod notices;
mod tables;
mod vcs;
mod scratches;
mod versions;
mod usages;
mod views;
#[cfg(test)]
mod tests;

use analysis::{Analysis, NextErrorInSolution, PreviousErrorInSolution};
use attach::AttachToProcess;
use cleanup::CleanUp;
use blame::Annotate;
use build::{BuildProject, Builds, CleanSolution, RebuildSolution};
use scratches::{NewScratch, RunScratch, Scratches};
use versions::{LocalHistory, PutLabel, Versions};
use bookmarks::{Bookmarks, DescribeBookmark, NextBookmark, PreviousBookmark, ShowBookmarks, ToggleBookmark};
use changes::Peek;
use commit::{Committing, ShowCommit};
use compare::{Compare, NextChange, PreviousChange};
use configurations::{ConfigurationEditor, EditConfigurations};
use code::{FileMembers, FindUsages, Fixes, FormatFile, GoToImplementation, Rename};
use usages::Usages;
use find::{
    Find, FindInFiles, LeaveFind, NextMatch, PreviousMatch, ReplaceAll, ReplaceInFiles, Scope, match_list,
};
pub(crate) use debug::Paused;
use debug::{ApplyChanges, Debugger, JumpToCursor, RunToCursor, StepInto, StepOut, StepOver, ToggleBreakpoint};
use disk::Disk;
use editing::{
    CommentBlock, CommentLines, DuplicateLines, ExtendSelection, MoveLinesDown, MoveLinesUp, SelectAllOccurrences,
    SelectNextOccurrence, ShrinkSelection,
};
use engine::Engine;
use files::{DeleteFile, NewSolution, OpenFile, RenameFile};
use graph::{ZoomIn, ZoomOut, ZoomToActive, ZoomToFit};
use notices::{Level, Notice, Notices};
use history::{Log, ShowLog};
use hierarchy::{CallHierarchy, TypeHierarchy};
use hint::{HideHint, Hint, NextSignature, ParameterInfo, PreviousSignature};
use database::{Databases, NewConsole, ShowDatabase};
use docker::{Docker, ShowDocker};
use editor::{CompileLive, OpenBlueprint, PauseGame, PlayGame, ShowUnreal, UnrealEditor};
use publish::PublishProject;
use http::{ExecuteHere, Http, RunAllRequests, ShowHttp};
use coverage::{
    CoverTests, Coverage, ExportCobertura, ExportCoveragePage, OpenCoverage, RunWithCoverage, ToggleCoverageMarks,
};
use packages::{Packages, ShowPackages};
use page::Page;
use plugins::Plugins;
use profiler::{ProfileProcess, Profiler, RunWithProfiler, StopProfiler};
use snapshots::{Snapshots, TakeSnapshot};
use timeline::{OpenProfile, SaveProfile};
use preferences::ShowSettings;
use snippets::{AcceptPlace, LeaveTemplate, NextPlace, PreviousPlace};
use split::Split;
use runs::Runs;
use stash::{StashChanges, Stashes, Unstash};
use terminal::{Shells, ShowTerminal};
use testing::{CoverTestsHere, DebugTestsHere, RunTestsHere, TestRun, Tests};
use vcs::Vcs;
use views::View;

actions!([OpenSolution, SearchEverywhere, RecentFiles, Save, SaveAll, CloseTab, Build, Run, Debug, Test, Stop, Back, Forward]);
actions!([GoToType, GoToFile, GoToSymbol, FindAction]);

const MAX_OUTPUT_LINES: usize = 20_000;
/// How long typing has to pause before a file is checked.
const CHECK_DELAY: Duration = Duration::from_millis(300);

struct Document {
    path: PathBuf,
    format: Format,
    /// The file on disk as last read or written here.
    stamp: Stamp,
    editor: Entity<EditorState>,
    dirty: bool,
    /// Which pane of the editors it is in.
    pane: usize,
    /// Whether its last change came from the file's other tab.
    echo: bool,
    /// The language server's side of a file that has one.
    buffer: Option<Rc<Buffer>>,
    /// What there is to say about markup without a server.
    markup: Option<Rc<Markup>>,
    /// The text as saving it changed it, until it is edited.
    tidied: Option<ropey::Rope>,
    page: Rc<Page>,
    /// Colors the lines of breakpoints, in files that can have them.
    stops: Option<page::Stops>,
    /// The text in the last commit, and where this one differs from it.
    base: Option<Arc<str>>,
    hunks: Rc<Vec<git::Hunk>>,
    _hunks: gpui_kit::Task<()>,
    _blame: gpui_kit::Task<()>,
    _tests: gpui_kit::Task<()>,
    _check: gpui_kit::Task<()>,
    _events: Vec<Subscription>,
}

impl Document {
    fn name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// Whether it is only there to read: framework code that the language
    /// server decompiled into a temporary file, or a file of an engine.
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
    /// The programs that were run.
    Run,
    /// Shells.
    Terminal,
    Coverage,
    Profiler,
    /// Who calls what.
    Hierarchy,
    Bookmarks,
    /// Local history.
    Versions,
    Plugins,
    /// Answers to the requests of `.http` files.
    Http,
    /// Data sources and SQL.
    Database,
    Docker,
    /// The Unreal editor and its log.
    Unreal,
}

/// What stands left of the code.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Left {
    Explorer,
    Commit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Task {
    Build,
    /// The build that comes before debugging, or running.
    Debug,
    Run,
    Test,
    /// Tests whose hosts wait for the debugger.
    DebugTests,
    /// The build before a run that is measured, and tests that are.
    Cover,
    CoverTests,
    Profile,
}

impl Task {
    /// Whether a program starts once it is built.
    fn runs(self) -> bool {
        matches!(self, Task::Debug | Task::Run | Task::Cover | Task::Profile)
    }

    fn label(self) -> &'static str {
        match self {
            Task::Build | Task::Debug | Task::Run | Task::Cover | Task::Profile => "Build",
            Task::Test | Task::DebugTests | Task::CoverTests => "Test",
        }
    }
}

/// What a job does.
enum Work {
    /// Those tests that the filter lets through.
    Tests(Option<String>),
    Build(steps::Build),
    Tool(Tool),
}

/// What is known of the job that runs, for when it has ended.
struct Doing {
    task: Task,
    label: SharedString,
    /// If it is a build, the log that MSBuild writes.
    log: Option<PathBuf>,
    run: Option<TestRun>,
    covers: Option<PathBuf>,
}

pub struct Workspace {
    focus: FocusHandle,
    scan: Option<Scan>,
    configurations: Configurations,
    builds: Builds,
    tree: Entity<TreeState>,
    /// Shown behind a tree row's name, by row id.
    notes: Rc<HashMap<SharedString, SharedString>>,
    left: Option<Left>,
    engine: Engine,
    disk: Disk,
    documents: Vec<Document>,
    /// The tab in front. The one of `compare` comes after the documents.
    active: usize,
    selecting: editing::Selecting,
    compare: Option<Compare>,
    vcs: Vcs,
    committing: Committing,
    stashes: Stashes,
    /// The commit whose menu is open beside the code.
    asked: Option<Arc<git::Blame>>,
    log: Log,
    packages: Packages,
    http: Http,
    databases: Databases,
    docker: Docker,
    unreal: UnrealEditor,
    peek: Option<Peek>,
    trail: Trail,
    panel: Option<Panel>,
    output: Rc<Vec<SharedString>>,
    output_scroll: UniformListScrollHandle,
    /// Whether keys go to the code.
    typing: bool,
    split: Split,
    recent: Recent,
    /// The places of a live template that are still to be filled in.
    filling: Option<(Entity<EditorState>, Filling)>,
    /// What the panel lists, of all that `list_problems` puts together.
    problems: Rc<Vec<Problem>>,
    built: Vec<Problem>,
    checked: BTreeMap<PathBuf, Vec<Problem>>,
    analysis: Analysis,
    seen: HashSet<(PathBuf, u32, u32, String)>,
    usages: Option<Usages>,
    /// What the usages are grouped by.
    levels: crate::usages::Levels,
    hierarchy: Option<hierarchy::Shown>,
    bookmarks: Bookmarks,
    versions: Versions,
    scratches: Scratches,
    find: Find,
    tests: Tests,
    coverage: Coverage,
    profiler: Profiler,
    snapshots: Snapshots,
    plugins: Plugins,
    debugger: Debugger,
    shells: Shells,
    runs: Runs,
    hint: Option<Hint>,
    rest: rest::Rest,
    job: Option<(Task, Job)>,
    notices: Notices,
    /// The settings, while they are open.
    preferences: WeakEntity<preferences::Preferences>,
    #[cfg(test)]
    searching: WeakEntity<Search>,
    editing_configurations: WeakEntity<ConfigurationEditor>,
    /// How many questions are open.
    asking: usize,
    stopped: bool,
    status: SharedString,
    server: Option<Client>,
    server_status: SharedString,
    _server: gpui_kit::Task<()>,
    /// The same for F#, in solutions that have some.
    fsharp: Option<Client>,
    fsharp_status: SharedString,
    _fsharp: gpui_kit::Task<()>,
    /// The same for C++, in Unreal projects with code.
    cpp: Option<Client>,
    cpp_status: SharedString,
    _cpp: gpui_kit::Task<()>,
    /// What XAML can use, by project.
    names: HashMap<PathBuf, Arc<markup::Names>>,
    _refresh: gpui_kit::Task<()>,
    /// The last question about usages, a rename or formatting.
    _code: gpui_kit::Task<()>,
    /// Saves once nobody types any more.
    _saving: gpui_kit::Task<()>,
    /// Reformats what was saved.
    _finishing: gpui_kit::Task<()>,
    _activation: Subscription,
    _appearance: Subscription,
}

impl Workspace {
    pub fn new(target: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Settings::start(cx);
        Installed::start(cx);
        // Plugins bring keys too.
        keymap::bind(cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.may_close(window, cx)).unwrap_or(true)
        });
        let tree = cx.new(|cx| TreeState::new(cx));
        let mut this = Self {
            focus,
            scan: None,
            configurations: Configurations::default(),
            builds: Builds::default(),
            engine: Engine::new(&tree, cx),
            tree,
            notes: Rc::default(),
            left: Some(Left::Explorer),
            disk: Disk::new(cx),
            documents: Vec::new(),
            active: 0,
            selecting: Default::default(),
            compare: None,
            vcs: Vcs::new(window, cx),
            committing: Committing::new(window, cx),
            stashes: Stashes::default(),
            asked: None,
            log: Log::new(window, cx),
            packages: Packages::new(window, cx),
            http: Http::new(window, cx),
            databases: Databases::new(),
            docker: Docker::new(),
            unreal: UnrealEditor::new(window, cx),
            peek: None,
            trail: Trail::default(),
            panel: None,
            output: Rc::default(),
            output_scroll: UniformListScrollHandle::new(),
            typing: false,
            split: Split::default(),
            recent: Recent::read(),
            filling: None,
            problems: Rc::default(),
            built: Vec::new(),
            checked: BTreeMap::new(),
            analysis: Analysis::default(),
            seen: HashSet::new(),
            usages: None,
            hierarchy: None,
            bookmarks: Bookmarks::default(),
            versions: Versions::default(),
            scratches: Scratches::default(),
            levels: Default::default(),
            find: Find::new(window, cx),
            tests: Tests::default(),
            coverage: Coverage::default(),
            profiler: Profiler::default(),
            snapshots: Snapshots::new(window, cx),
            plugins: Plugins::default(),
            debugger: Debugger::new(window, cx),
            shells: Shells::default(),
            runs: Runs::default(),
            hint: None,
            rest: Default::default(),
            job: None,
            notices: Notices::default(),
            preferences: WeakEntity::new_invalid(),
            #[cfg(test)]
            searching: WeakEntity::new_invalid(),
            editing_configurations: WeakEntity::new_invalid(),
            asking: 0,
            stopped: false,
            status: SharedString::default(),
            server: None,
            server_status: SharedString::default(),
            _server: gpui_kit::Task::ready(()),
            fsharp: None,
            fsharp_status: SharedString::default(),
            _fsharp: gpui_kit::Task::ready(()),
            cpp: None,
            cpp_status: SharedString::default(),
            _cpp: gpui_kit::Task::ready(()),
            names: HashMap::new(),
            _refresh: gpui_kit::Task::ready(()),
            _code: gpui_kit::Task::ready(()),
            _saving: gpui_kit::Task::ready(()),
            _finishing: gpui_kit::Task::ready(()),
            _appearance: cx.observe_window_appearance(window, |this, window, cx| this.repaint(window, cx)),
            _activation: cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.refresh(window, cx);
                } else if Settings::of(cx).autosave {
                    this.save_by_itself(window, cx);
                }
            }),
        };
        if let Some(target) = target {
            this.load(target, cx);
        }
        this.start_plugins(window, cx);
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
                    this.hierarchy = None;
                    this.find.clear();
                    this.find.scope = Scope::Solution;
                    this.packages.clear();
                    this.http.clear();
                    this.tests = Tests::default();
                    this.clear_coverage(cx);
                    this.clear_profile(cx);
                    this.stop_debugging(cx);
                    this.load_breakpoints(&scan.solution.path);
                    this.load_bookmarks(&scan.solution.path);
                    this.load_versions(&scan.solution.path, cx);
                    this.names.clear();
                    this.start_servers(&scan, cx);
                    crate::settings::opened(&scan.solution.path);
                    this.recent = Recent::load(&scan.solution.path);
                    this.show(scan, cx);
                    this.list_scratches(cx);
                    this.tell_solution(cx);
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
        self.engine.turn_to(scan.engine.clone());
        self.watch_editor(&scan, cx);
        if let Some(folder) = scan.solution.path.parent() {
            self.show_folder(folder, cx);
            self.show_git(folder, cx);
        }
        self.scan = Some(scan);
        self.fill_explorer(cx);
        self.list_tests(cx);
        self.look_over(cx);
    }

    fn fill_explorer(&mut self, cx: &mut Context<Self>) {
        let Some(scan) = &self.scan else { return };
        let mut notes = HashMap::new();
        let solution = &scan.solution;
        let projects = solution.projects.iter().zip(scan.files.iter().cloned()).collect();
        let needs = solution.projects.iter().map(|project| &project.path).zip(&scan.needs).collect();
        let root = TreeItem::new("solution", solution.name.clone())
            .folder(true)
            .expanded(true)
            .children(self.engine.item())
            .children(project_items(projects, "folder:", &needs, &mut notes));
        notes.extend(self.engine.note());
        notes.insert("solution".into(), count_projects(solution.projects.len()));
        self.notes = Rc::new(notes);
        let roots = std::iter::once(root).chain(self.scratches.item()).collect();
        self.tree.update(cx, |tree, cx| replace_roots(tree, roots, cx));
        cx.notify();
    }

    /// Takes over what other programs did to the files in the meantime.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reread_files(cx);
        self.list_scratches(cx);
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
                this.list_tests(cx);
                let (Some(scan), Some(old)) = (scan, &this.scan) else { return };
                // Another solution may have been opened since.
                if scan == *old || scan.solution.path != old.solution.path {
                    return;
                }
                let needs = scan.needs != old.needs;
                this.configurations.follow(&scan);
                if scan.solution != old.solution {
                    this.start_servers(&scan, cx);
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

    fn search(&mut self, sort: Sort, window: &mut Window, cx: &mut Context<Self>) {
        if self.scan.is_none() && sort != Sort::Actions {
            return self.set_status("Open a solution first", cx);
        }
        let mut offers = keymap::offers(window, cx);
        offers.extend(preferences::offers());
        let clients = self.server.iter().chain(&self.fsharp).chain(&self.cpp).cloned().collect();
        let search = cx.new(|cx| Search::new(sort, self.scan.as_ref(), offers, clients, window, cx));
        self.show_search(search, window, cx);
    }

    fn show_recent(&mut self, _: &RecentFiles, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scan) = &self.scan else {
            return self.set_status("Open a solution first", cx);
        };
        let mut files = self.recent.files();
        // Without an open file there is none to go back from.
        if let Some(open) = self.documents.get(self.active).filter(|open| files.first() != Some(&open.path)) {
            files.insert(0, open.path.clone());
        }
        if files.is_empty() {
            return self.set_status("No file was opened yet", cx);
        }
        let search = cx.new(|cx| Search::recent(files, scan.solution.dir(), window, cx));
        self.show_search(search, window, cx);
    }

    fn show_search(&mut self, search: Entity<Search>, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        if let Some(document) = self.documents.get(self.active) {
            document.editor.update(cx, |editor, cx| editor.clear_hover_state(cx));
        }
        #[cfg(test)]
        {
            self.searching = search.downgrade();
        }
        cx.subscribe_in(&search, window, |this, _, chosen, window, cx| {
            // This gives the focus back, so a command runs where it was.
            window.close_dialog(cx);
            match chosen {
                Chosen::Place(hit) => {
                    this.open_file(&hit.path, hit.at, window, cx);
                }
                Chosen::Run(action) => window.dispatch_action(action.boxed_clone(), cx),
                Chosen::Settings(page) => this.show_settings_page(*page, window, cx),
            }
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

    // Language servers

    /// The running server for a file's language.
    fn server_for(&self, path: &Path) -> Option<&Client> {
        match Language::of(path)?.0 {
            Language::CSharp => self.server.as_ref(),
            Language::FSharp => self.fsharp.as_ref(),
            Language::Cpp => self.cpp.as_ref(),
        }
    }

    fn set_server(&mut self, language: Language, client: Option<Client>) {
        match language {
            Language::CSharp => self.server = client,
            Language::FSharp => self.fsharp = client,
            Language::Cpp => self.cpp = client,
        }
    }

    fn set_server_status(&mut self, language: Language, status: String, cx: &mut Context<Self>) {
        match language {
            Language::CSharp => self.server_status = status.into(),
            Language::FSharp => self.fsharp_status = status.into(),
            Language::Cpp => self.cpp_status = status.into(),
        }
        cx.notify();
    }

    /// Starts the servers for a solution, in place of those before them.
    fn start_servers(&mut self, scan: &Scan, cx: &mut Context<Self>) {
        (self.server, self.fsharp, self.cpp) = (None, None, None);
        (self._server, self._fsharp) = (gpui_kit::Task::ready(()), gpui_kit::Task::ready(()));
        self._cpp = gpui_kit::Task::ready(());
        (self.fsharp_status, self.cpp_status) = Default::default();
        self.checked.clear();
        self.forget_analysis();
        for document in &mut self.documents {
            document.buffer = None;
        }
        // Tests run without the servers' processes and their timing.
        if cfg!(test) {
            return;
        }
        let target = &scan.solution.path;
        if scan.solution.is_unreal() {
            self.server_status = SharedString::default();
            if crate::unreal::target(target).is_some() {
                self._cpp = self.start_server(Language::Cpp, target.clone(), Vec::new(), cx);
            }
            return;
        }
        self._server = self.start_server(Language::CSharp, target.clone(), Vec::new(), cx);
        let projects = scan.solution.projects.iter().map(|project| project.path.clone());
        let projects: Vec<_> = projects.filter(|path| path.extension().is_some_and(|e| e == "fsproj")).collect();
        if !projects.is_empty() {
            self._fsharp = self.start_server(Language::FSharp, target.clone(), projects, cx);
        }
    }

    fn start_server(
        &self,
        language: Language,
        target: PathBuf,
        projects: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Task<()> {
        let name = language.name();
        cx.spawn(async move |this, cx| {
            let say = |text: String, cx: &mut AsyncApp| {
                this.update(cx, |this, cx| this.set_server_status(language, text, cx)).ok();
            };
            let mut server = cx.background_spawn(async move { language.installed() }).await;
            if server.is_none() {
                say(format!("Downloading {name} support (once, {})…", language.size()), cx);
                match cx.background_spawn(async move { language.install() }).await {
                    Ok(installed) => server = Some(installed),
                    Err(error) => return say(format!("No {name} support: {error:#}"), cx),
                }
            }
            let Some(server) = server else { return };
            say(format!("{name}: loading projects…"), cx);
            let started = cx.background_spawn(async move {
                let target = if language == Language::Cpp { crate::unreal::database(&target)? } else { target };
                Client::start(language, &server, &target, &projects).await
            });
            match started.await {
                Ok((client, events)) => {
                    this.update(cx, |this, cx| {
                        this.set_server(language, Some(client));
                        for index in 0..this.documents.len() {
                            this.connect(index, cx);
                        }
                    })
                    .ok();
                    Self::listen(this, language, events, cx).await;
                }
                Err(error) => say(format!("No {name} support: {error:#}"), cx),
            }
        })
    }

    async fn listen(
        this: WeakEntity<Self>,
        language: Language,
        mut events: UnboundedReceiver<lsp::Event>,
        cx: &mut AsyncApp,
    ) {
        let name = language.name();
        while let Some(event) = events.next().await {
            let updated = this.update(cx, |this, cx| {
                match event {
                    lsp::Event::Checked(path) => {
                        for index in this.all_at(&path) {
                            this.check(index, CHECK_DELAY, cx);
                        }
                        return;
                    }
                    lsp::Event::Loaded => {
                        this.set_server_status(language, format!("{name}: ready"), cx);
                        if language == Language::CSharp {
                            this.analyse(cx);
                        }
                    }
                    lsp::Event::Refresh => {}
                    lsp::Event::Indexing => {
                        return this.set_server_status(language, format!("{name}: indexing the project…"), cx);
                    }
                    lsp::Event::Exited => {
                        this.set_server(language, None);
                        let status = format!("{name} support stopped; open the solution again to restart it");
                        this.set_server_status(language, status, cx);
                        let notice = Notice::new(Group::Server, Level::Error, format!("{name} support stopped"));
                        this.notify(notice.text("Open the solution again to restart it."), cx);
                    }
                }
                for index in 0..this.documents.len() {
                    if Language::of(&this.documents[index].path).is_none_or(|(of, _)| of != language) {
                        continue;
                    }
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

    /// Hands an open file to the server for its language.
    fn connect(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(path) = self.documents.get(index).map(|document| document.path.clone()) else { return };
        let shared = self.all_at(&path).into_iter().find_map(|other| self.documents[other].buffer.clone());
        if let Some(markup) = &self.documents[index].markup {
            markup.client.replace(self.server.clone());
        }
        let Some(client) = self.server_for(&path).cloned() else { return };
        let Some(document) = self.documents.get_mut(index) else { return };
        let Ok(uri) = lsp::uri(&document.path) else { return };
        let this = cx.entity().downgrade();
        // The file's other tab may have told the server about it.
        let shared = shared.filter(|_| document.buffer.is_none());
        document.buffer = Some(document.editor.update(cx, |editor, cx| {
            let buffer = shared.unwrap_or_else(|| Buffer::open(client, uri, editor.text()));
            buffer.attach(editor);
            buffer.show_values(self.debugger.paused.clone());
            buffer.indent.set(document.page.indent.get());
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

    /// Reads what XAML can use in the project that a file is in. What was
    /// read before serves until then.
    fn read_names(&mut self, path: &Path, cx: &mut Context<Self>) {
        let projects = self.scan.iter().flat_map(|scan| &scan.solution.projects);
        let project = projects.filter(|project| path.starts_with(project.dir()));
        let Some(project) = project.max_by_key(|project| project.dir().as_os_str().len()) else { return };
        let project = project.path.clone();
        let read = cx.background_spawn({
            let project = project.clone();
            async move { markup::Names::read(&project) }
        });
        cx.spawn(async move |this, cx| {
            let names = read.await;
            if names.is_empty() {
                return;
            }
            this.update(cx, |this, _| {
                this.names.insert(project, Arc::new(names));
                this.share_names();
            })
            .ok();
        })
        .detach();
    }

    fn share_names(&self) {
        for document in &self.documents {
            let Some(markup) = &document.markup else { continue };
            let of = self.names.iter().filter(|(project, _)| {
                project.parent().is_some_and(|folder| document.path.starts_with(folder))
            });
            if let Some((_, names)) = of.max_by_key(|(project, _)| project.as_os_str().len()) {
                markup.names.replace(names.clone());
            }
        }
    }

    /// Asks what is wrong with a file, unless it changes again before `delay`.
    fn check(&mut self, index: usize, delay: Duration, cx: &mut Context<Self>) {
        let Some(document) = self.documents.get_mut(index) else { return };
        // Only the project's own files come with how they are compiled.
        if crate::unreal::of_engine(&document.path) {
            return;
        }
        let buffer = document.buffer.clone();
        let markup = document.markup.as_ref().is_some_and(|markup| markup.kind() != markup::Kind::Html);
        if buffer.is_none() && !markup {
            return;
        }
        let (editor, path) = (document.editor.clone(), document.path.clone());
        let page = document.page.clone();
        let own = analysis::is_csharp(&path) && !document.generated();
        document._check = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let text = editor.read_with(cx, |editor, _| editor.text().clone());
            let own = own.then(|| {
                let about = this.read_with(cx, |this, cx| (Settings::of(cx).inspections.clone(), this.unused_in(&path)));
                let (path, text) = (path.clone(), text.clone());
                cx.background_spawn(async move {
                    let Ok((strengths, unused)) = about else { return Vec::new() };
                    let found = analysis::inspect(&path, &text.to_string(), &strengths, unused);
                    found.iter().map(|one| one.diagnostic(&text)).collect()
                })
            });
            let found = match &buffer {
                Some(buffer) => buffer.diagnostics(&text).await,
                None => Ok(markup::problem(&text.to_string()).into_iter().map(|(at, message)| lsp_types::Diagnostic {
                    severity: Some(lsp_types::DiagnosticSeverity::ERROR),
                    ..lsp_types::Diagnostic::new_simple(lsp_types::Range::new(at, at), message)
                }).collect()),
            };
            let mut found = match found {
                Ok(found) => found,
                Err(error) => return log::warn!("checking {}: {error:#}", path.display()),
            };
            if let Some(own) = own {
                found.extend(own.await);
            }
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
            let Some(buffer) = buffer else { return };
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
        let index = match self.open_at(path) {
            Some(index) => index,
            None => match self.open_view(path, self.pane(self.active), window, cx) {
                Ok(index) => index,
                Err(error) => return self.set_status(format!("{}: {error:#}", path.display()), cx),
            },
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

    /// Opens a tab, which starts as the file's other one if there is one.
    fn open_view(&mut self, path: &Path, pane: usize, window: &mut Window, cx: &mut Context<Self>) -> Result<usize> {
        let (text, format, stamp, dirty) = match self.open_at(path).map(|index| &self.documents[index]) {
            Some(other) => (other.editor.read(cx).value().to_string(), other.format, other.stamp, other.dirty),
            None => {
                let (text, format, stamp) = document::load(path)?;
                (text, format, stamp, false)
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
        let changes = cx.subscribe_in(&editor, window, |this, editor, event: &InputEvent, window, cx| {
            let Some(index) = this.documents.iter().position(|d| d.editor == *editor) else { return };
            match event {
                InputEvent::Blur => {
                    this.hint = None;
                    cx.notify();
                }
                InputEvent::Focus if this.front(this.pane(index)) == Some(index) && index != this.active => {
                    this.turn_to(index);
                    cx.notify();
                }
                InputEvent::Change => {
                    if !std::mem::take(&mut this.documents[index].echo) {
                        this.spread(index, window, cx);
                    }
                    cx.notify();
                    this.check(index, CHECK_DELAY, cx);
                    this.find_hunks(index, changes::HUNK_DELAY, cx);
                    this.paint(&this.documents[index], cx);
                    this.read_blame(index, blame::DELAY, cx);
                    this.find_tests(index, testing::FIND_DELAY, cx);
                    this.peek = None;
                    this.save_later(window, cx);
                }
                _ => {}
            }
        });
        let mut events = vec![changes, typed, moved];
        let page = Rc::<Page>::default();
        let marked = self.open_at(path).map(|index| {
            let other = &self.documents[index].page;
            page.blame.replace(other.blame.borrow().clone());
            other.covered()
        });
        let stops = self.show_breakpoints(path, &editor, cx).map(|edits| {
            events.push(edits);
            editor.update(cx, page::stops)
        });
        editor.update(cx, |editor, cx| page::dress(editor, &page, window, cx));
        let followed = page.clone();
        events.push(cx.subscribe(&editor, move |this, editor, event: &InputEditsEvent, cx| {
            for (edit, text) in event.edits() {
                followed.follow(edit, text);
            }
            this.fill(&editor, event, cx);
            this.follow_bookmarks(&editor, event);
            editor.update(cx, |editor, cx| editor.refresh_spacers(cx));
        }));
        events.push(cx.subscribe_in(&editor, window, |this, editor, event: &InputEditsEvent, window, cx| {
            this.end_tag(editor, event, window, cx);
        }));
        let markup = match Language::of(path) {
            Some(_) => None,
            None => markup::Kind::of(path).map(|kind| Markup::new(kind, path.to_path_buf())),
        };
        if let Some(markup) = &markup {
            editor.update(cx, |editor, _| markup.attach(editor));
            if markup.kind() == markup::Kind::Xaml {
                self.read_names(path, cx);
            }
        }
        if self.open_at(path).is_none() {
            self.bookmarks.settle(path, editor.read(cx).text());
        }
        // The compared change comes after the documents.
        let comparing = self.comparing();
        self.documents.push(Document {
            path: path.to_path_buf(),
            format,
            stamp,
            editor,
            dirty,
            pane,
            echo: false,
            buffer: None,
            markup,
            tidied: None,
            page,
            stops,
            base: None,
            hunks: Rc::default(),
            _hunks: gpui_kit::Task::ready(()),
            _blame: gpui_kit::Task::ready(()),
            _tests: gpui_kit::Task::ready(()),
            _check: gpui_kit::Task::ready(()),
            _events: events,
        });
        self.active += comparing as usize;
        let index = self.documents.len() - 1;
        self.indent(index, cx);
        match marked {
            Some(rows) => self.documents[index].page.cover(rows),
            None => self.mark_coverage(index),
        }
        self.connect(index, cx);
        self.complete_sql(&self.documents[index], cx);
        if self.documents[index].buffer.is_none() {
            self.check(index, Duration::ZERO, cx);
        }
        self.share_names();
        self.show_stops(&self.documents[index], cx);
        self.paint(&self.documents[index], cx);
        self.read_bases(cx);
        self.find_tests(index, Duration::ZERO, cx);
        Ok(index)
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.turn_to(index);
        self.peek = None;
        self.show_tab(index);
        match self.documents.get(index) {
            Some(document) => {
                self.recent.opened(&document.path);
                self.tell_plugins(Topic::Opened, || json!({ "file": document.path }), cx);
                document.editor.update(cx, |editor, cx| editor.focus(window, cx))
            }
            None => self.focus.focus(window, cx),
        }
        cx.notify();
    }

    /// Replaces an open file's text with what is on disk.
    fn reload(&mut self, index: usize, bytes: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        let document = &self.documents[index];
        let old = document::encode(&document.editor.read(cx).value(), document.format).into_bytes();
        let why = ["Before another program changed it", "Changed by another program"];
        self.keep_change(&document.path.clone(), [Some(old), Some(bytes.clone())], why, cx);
        for index in self.all_at(&self.documents[index].path.clone()) {
            self.reload_view(index, bytes.clone(), window, cx);
        }
    }

    fn reload_view(&mut self, index: usize, bytes: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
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
        let text = document.editor.read(cx).text();
        self.debugger.marks.borrow_mut().clip(&document.path, text.lines_len());
        self.bookmarks.settle(&document.path, text);
        self.show_stops(&self.documents[index], cx);
        self.paint(&self.documents[index], cx);
        self.find_hunks(index, Duration::ZERO, cx);
        self.read_blame(index, Duration::ZERO, cx);
        self.find_tests(index, Duration::ZERO, cx);
        self.mark_coverage(index);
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
        let Some(document) = self.documents.get(index).filter(|document| !document.generated()) else {
            return true;
        };
        let name = document.name();
        let result = self.try_save(index, window, cx);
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
        self.set_status(status, cx);
        saved
    }

    /// False if another program changed the file.
    fn try_save(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> std::io::Result<bool> {
        let document = &mut self.documents[index];
        if document.generated() {
            return Ok(true);
        }
        // Projects and how they start are read from these.
        let of_solution = ["csproj", "fsproj", "vbproj", "sln", "slnx", "props", "targets", "uproject"]
            .iter()
            .any(|kind| document.path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case(kind)))
            || document.path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("launchSettings.json"));
        let saved = self.write(index, window, cx)?;
        if saved {
            self.saved_at(index, cx);
            self.look_over(cx);
            if of_solution {
                self.refresh(window, cx);
            } else {
                self.reread_git(cx);
            }
        }
        Ok(saved)
    }

    /// Saves what can be saved without a question, as the window is left.
    fn save_by_itself(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Questions are windows too, and may be about just this.
        if self.asking > 0 {
            return;
        }
        let mut saved = false;
        for index in 0..self.documents.len() {
            let document = &self.documents[index];
            if !document.dirty || document.generated() {
                continue;
            }
            let (name, path) = (document.name(), document.path.clone());
            match self.write(index, window, cx) {
                Ok(true) => {
                    self.saved_at(index, cx);
                    saved = true;
                }
                Ok(false) => {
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

    /// Asks a question, under a short title.
    fn prompt<T: Clone + Into<PromptButton>>(
        &mut self,
        level: PromptLevel,
        title: &str,
        question: Option<&str>,
        answers: &[T],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<usize> {
        let asked = window.prompt(level, title, question, answers, cx);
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
            "File Changed on Disk",
            Some(&format!(
                "Another program changed {}.\nWhich version do you want? The other one will be lost.",
                document.name()
            )),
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
        let changed: Vec<_> = self.documents.get(self.active).into_iter().filter(|d| d.dirty).map(|d| d.path.clone()).collect();
        if self.save_at(self.active, window, cx) {
            self.finish_saving(changed, window, cx);
        }
    }

    fn save_dirty(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        (0..self.documents.len()).all(|i| !self.documents[i].dirty || self.save_at(i, window, cx))
    }

    fn save_all(&mut self, _: &SaveAll, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.documents.iter().filter(|d| d.dirty).map(|d| d.path.clone()).collect();
        if self.save_dirty(window, cx) {
            self.finish_saving(changed, window, cx);
        }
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
        // What is in another tab too is not lost.
        if !document.dirty || self.all_at(&document.path).len() > 1 {
            return self.remove(index, window, cx);
        }
        let path = document.path.clone();
        let lost = self.save_closing(vec![path.clone()], window, cx);
        self.if_lost(lost, window, cx, move |this, window, cx| {
            // Tabs may have moved while the question was open.
            if let Some(index) = this.documents.iter().position(|d| d.path == path) {
                this.remove(index, window, cx);
            }
        });
    }

    /// Saves files that are about to close, and tells why some could not be.
    fn save_closing(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Vec<String> {
        let mut lost = Vec::new();
        for path in paths {
            let Some(index) = self.documents.iter().position(|d| d.path == path) else { continue };
            let name = self.documents[index].name();
            match self.try_save(index, window, cx) {
                Ok(true) => {}
                Ok(false) => lost.push(format!("{name}: another program changed it.")),
                Err(error) => lost.push(format!("{name}: {error}")),
            }
        }
        lost
    }

    /// Goes on at once if nothing is lost by it, and asks otherwise.
    fn if_lost(
        &mut self,
        lost: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if lost.is_empty() {
            return then(self, window, cx);
        }
        let title = if lost.len() == 1 { "File Not Saved" } else { "Files Not Saved" };
        let question = format!("{}\n\nClose anyway? What you changed is lost.", lost.join("\n"));
        self.confirm(PromptLevel::Warning, title, &question, "Close Without Saving", window, cx, then);
    }

    fn remove(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.leave(index);
        let document = self.documents.remove(index);
        self.active = active;
        self.settle();
        let last = self.all_at(&document.path).is_empty();
        if let Some(buffer) = document.buffer.as_ref().filter(|_| last) {
            buffer.close();
        }
        if document.dirty && last {
            // They were about text that is gone now.
            self.checked.remove(&document.path);
            self.list_problems();
        }
        self.activate(active, window, cx);
    }

    /// Saves everything first. If that fails it asks, and closes the window itself once answered.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // A question that is open wants its answer first.
        if self.asking > 0 {
            return false;
        }
        let mut unsaved: Vec<_> = self.documents.iter().filter(|d| d.dirty).map(|d| d.path.clone()).collect();
        unsaved.sort();
        unsaved.dedup();
        let lost = self.save_closing(unsaved, window, cx);
        if lost.is_empty() {
            self.stop_job(cx);
            return true;
        }
        self.if_lost(lost, window, cx, |this, window, cx| {
            this.stop_job(cx);
            window.remove_window();
        });
        false
    }

    // Build, run, test

    fn start(&mut self, task: Task, window: &mut Window, cx: &mut Context<Self>) {
        self.start_with(task, None, window, cx);
    }

    /// Why a task is not for the project that is open.
    fn cannot(&self, task: Task) -> Option<&'static str> {
        self.scan.as_ref().filter(|scan| scan.solution.is_unreal())?;
        match task {
            Task::Build | Task::Run | Task::Debug => None,
            Task::Test | Task::DebugTests | Task::CoverTests => {
                Some("Tests of Unreal projects can't be run here, but in the editor's Session Frontend")
            }
            Task::Cover | Task::Profile => {
                Some("Only .NET programs can be measured here: Unreal Insights measures the editor and the game")
            }
        }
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
        if matches!(task, Task::Debug | Task::DebugTests) && self.debugger.session.is_some() {
            return self.set_status("Something is being debugged already", cx);
        }
        if self.scan.is_none() {
            return self.set_status("Open a solution first", cx);
        }
        if let Some(why) = self.cannot(task) {
            return self.set_status(why, cx);
        }
        if !task.runs() {
            let solution = self.scan.as_ref().map(|scan| scan.solution.path.clone()).unwrap_or_default();
            let work = match task {
                Task::Build => Work::Build(steps::Build { target: solution, ..Default::default() }),
                _ => Work::Tests(filter),
            };
            self.start_job(task, work, window, cx);
            return;
        }
        match self.configurations.chosen().cloned() {
            Some(starts) => self.start_configuration(starts, task, window, cx),
            None => self.set_status("No project here can be run", cx),
        }
    }

    /// Whether it did.
    fn start_job(&mut self, task: Task, work: Work, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(Scan { solution, .. }) = &self.scan else { return false };
        let (mut run, mut switches) = (None, Vec::new());
        let (mut covers, mut other) = (None, None);
        let mut label: SharedString = task.label().into();
        let (mut log, mut title) = (None, String::new());
        let (mut args, target, dir) = match work {
            Work::Build(build) => {
                if task == Task::Build {
                    label = build.verb.name().into();
                }
                log = Some(crate::build::place());
                title = build.title();
                let dir = build.target.parent().unwrap_or(&build.target).to_path_buf();
                if unreal::is_project(&build.target) {
                    match unreal::build(&build.target, build.verb) {
                        Ok((command, said)) => {
                            other = Some(command);
                            (said, build.target, dir)
                        }
                        Err(error) => {
                            self.set_status(format!("{error:#}"), cx);
                            return false;
                        }
                    }
                } else {
                    (build.args(), build.target, dir)
                }
            }
            Work::Tool(tool) => {
                other = Some(steps::command(&tool, &solution.path));
                label = tool.program.clone().into();
                (vec![tool.program, tool.args], PathBuf::new(), PathBuf::new())
            }
            Work::Tests(filter) => {
                let some = filter.is_some();
                let command = crate::testing::command(&solution.path, filter);
                let mut args = command.args;
                match task {
                    Task::DebugTests => switches.push(command.wait),
                    Task::CoverTests => {
                        let Some(tool) = crate::coverage::installed() else { return false };
                        let report = crate::coverage::place();
                        args = [crate::coverage::args(&tool, &report), vec!["dotnet".to_string()], args].concat();
                        switches.extend(crate::coverage::SWITCHES);
                        covers = Some(report);
                    }
                    _ => {}
                }
                let owner = solution.path.clone();
                run = command.results.map(|folder| TestRun { folder, some, solution: owner });
                (args, solution.path.clone(), solution.dir().to_path_buf())
            }
        };
        if !self.save_dirty(window, cx) {
            return false;
        }
        if task == Task::CoverTests {
            self.coverage.began = Some(SystemTime::now());
        }
        let (said, started) = match other {
            Some(command) => {
                let started = Job::run(command).map_err(|error| error.context(format!("{label} did not start")));
                (format!("> {}", args.join(" ")), started)
            }
            None => {
                let said = format!("> dotnet {} {}", args.join(" "), target.display());
                args.extend(log.as_deref().map(crate::build::switch));
                (said, Job::start(&args, &target, &dir, &switches))
            }
        };
        let (job, mut events) = match started {
            Ok(started) => started,
            Err(error) => {
                self.set_status(format!("{error:#}"), cx);
                return false;
            }
        };
        let goes_on = self.runs.goes_on();
        self.builds.start(log.is_some().then_some(title), goes_on, self.scan.as_ref());
        if goes_on {
            // It adds to what the steps before it said.
            Rc::make_mut(&mut self.output).extend([SharedString::default(), said.into()]);
        } else {
            self.output = Rc::new(vec![said.into()]);
            self.built.clear();
            self.seen.clear();
            let open: HashSet<&PathBuf> = self.documents.iter().map(|d| &d.path).collect();
            self.checked.retain(|path, _| open.contains(path));
        }
        self.list_problems();
        if !(matches!(task, Task::Test | Task::CoverTests) && self.panel == Some(Panel::Tests)) {
            if Settings::of(cx).show_output {
                self.panel = Some(Panel::Output);
            }
        }
        self.job = Some((task, job));
        self.debugger.hosts.clear();
        if task == Task::DebugTests && run.is_none() {
            self.look_for_hosts(window, cx);
        }
        self.stopped = false;
        self.set_status(format!("{label}…"), cx);
        let mut doing = Doing { task, label, log, run, covers };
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
                    this.receive(&mut doing, batch, window, cx)
                });
                if received.is_err() {
                    break;
                }
            }
        })
        .detach();
        true
    }

    fn receive(&mut self, doing: &mut Doing, batch: Vec<Event>, window: &mut Window, cx: &mut Context<Self>) {
        let Doing { task, label, log, run, covers } = doing;
        let (task, builds) = (*task, log.is_some());
        let game = self.scan.as_ref().map(|scan| &scan.solution).filter(|solution| builds && solution.is_unreal());
        let output = Rc::make_mut(&mut self.output);
        let (mut exited, mut hosts) = (None, Vec::new());
        for event in batch {
            match event {
                Event::Line(line) => {
                    if builds {
                        self.builds.read(&line);
                    }
                    let problem = match game {
                        Some(game) => unreal::problem(&line, &game.path),
                        None => dotnet::parse_problem(&line),
                    };
                    if let Some(problem) = problem {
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
                _ if self.stopped => format!("{label} stopped"),
                Some(0) => format!("{label} succeeded"),
                Some(code) => format!("{label} failed (exit code {code})"),
                None => format!("{label} was ended by a signal"),
            };
            if log.is_some() || run.is_some() {
                self.put_label(status.clone(), cx);
            }
            if let Some(log) = log.take() {
                self.build_ended(log, code == Some(0), cx);
                let errors = self.built.iter().filter(|p| p.severity == Severity::Error).count();
                let facts = || json!({ "succeeded": code == Some(0) && !self.stopped, "errors": errors });
                self.tell_plugins(Topic::Built, facts, cx);
            }
            if Settings::of(cx).show_problems && self.built.iter().any(|p| p.severity == Severity::Error) {
                self.panel = Some(Panel::Problems);
            }
            // Tests that did not come to run leave nothing.
            if let Some(file) = covers.take().filter(|file| file.exists()) {
                if self.stopped {
                    let _ = std::fs::remove_file(file);
                } else {
                    self.read_coverage(file, cx);
                }
            }
            match run.take() {
                Some(run) => self.show_results(run, code != Some(0), status, cx),
                None if task.runs() && code == Some(0) && !self.stopped => self.go_on(window, cx),
                None => {
                    self.runs.give_up();
                    if code != Some(0) && !self.stopped {
                        let errors = self.built.iter().filter(|p| p.severity == Severity::Error).count();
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

    /// Whether nothing else can be built or started yet. Programs that run do
    /// not count.
    fn busy(&self) -> bool {
        self.job.is_some() || self.runs.is_starting()
    }

    /// Stops everything.
    fn stop_job(&mut self, cx: &mut Context<Self>) {
        for (one, _) in self.stoppable() {
            self.halt(&one, cx);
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
                    let need = ["framework", "package", "project", "engine", "module", "plugin"].contains(&kind);
                    let icon = match kind {
                        "solution" => icons::SOLUTION,
                        "needs" => icons::DEPENDENCIES,
                        "project" if is_file => icons::PROJECT,
                        _ if need => if is_file { icons::LIBRARY } else { icons::LIBRARIES },
                        _ if is_file => icons::file(&path),
                        _ if !files && unreal::is_project(&path) => icons::UNREAL,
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

    fn render_panel(&self, shown: Panel, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id, label: String, panel| {
            chosen_tab(shown == panel)
                .id(id)
                .px(px(8.))
                .cursor_pointer()
                .hover(|tab| tab.bg(look::FRAME.rgb()))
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
            Panel::Coverage => "Coverage",
            Panel::Profiler => "Profiler",
            Panel::Hierarchy => "Hierarchy",
            Panel::Bookmarks => "Bookmarks",
            Panel::Versions => "Local History",
            Panel::Plugins => "Plugins",
            Panel::Http => "HTTP Client",
            Panel::Database => "Database",
            Panel::Docker => "Docker",
            Panel::Unreal => "Unreal",
        };
        let list = match shown {
            Panel::Tests => self.render_test_rows(cx),
            Panel::Debug => self.render_frames(cx),
            Panel::Output | Panel::Git | Panel::Packages | Panel::Run | Panel::Terminal | Panel::Coverage
            | Panel::Profiler | Panel::Hierarchy | Panel::Bookmarks | Panel::Versions | Panel::Plugins
            | Panel::Http | Panel::Database | Panel::Docker | Panel::Unreal => self.render_output(cx),
            Panel::Usages => self.render_usages(cx),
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
                            let icon = analysis::icon(problem.severity);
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
                                    let at = analysis::place(&problem);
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
                    .when(shown == Panel::Run, |row| row.child(self.render_run_tabs(cx)))
                    .when(shown == Panel::Terminal, |row| row.child(self.render_shells(cx)))
                    .when(shown == Panel::Plugins, |row| row.children(self.render_plugin_tabs(cx)))
                    .when(shown == Panel::Problems, |row| row.child(self.render_kinds(cx)))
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
            .when(shown == Panel::Usages, |card| card.child(self.render_usage_bar(cx)))
            .when(shown == Panel::Tests, |card| card.child(self.render_test_bar(cx)))
            .when(shown == Panel::Coverage, |card| card.child(self.render_coverage_bar(cx)))
            .when(shown == Panel::Profiler, |card| card.child(self.render_profiler_bar(cx)))
            .when(shown == Panel::Hierarchy, |card| card.child(self.render_hierarchy_bar(cx)))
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
                        _ if shown == Panel::Coverage => row.child(self.render_coverage(cx)),
                        _ if shown == Panel::Profiler => row.child(self.render_profiler(cx)),
                        _ if shown == Panel::Hierarchy => row.child(self.render_hierarchy(cx)),
                        _ if shown == Panel::Bookmarks => row.child(self.render_bookmarks(cx)),
                        _ if shown == Panel::Versions => row.child(self.render_versions(cx)),
                        _ if shown == Panel::Plugins => row.child(self.render_plugin_page(cx)),
                        _ if shown == Panel::Git => row.child(self.render_log(cx)),
                        _ if shown == Panel::Packages => row.child(self.render_packages(cx)),
                        _ if shown == Panel::Http => row.child(self.render_http(cx)),
                        _ if shown == Panel::Database => row.child(self.render_database(cx)),
                        _ if shown == Panel::Docker => row.child(self.render_docker(cx)),
                        _ if shown == Panel::Unreal => row.child(self.render_unreal(cx)),
                        _ if shown == Panel::Output => row.child(self.render_build(look::code(list, cx), cx)),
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
            .on_action(cx.listener(Self::run_plugin_command))
            .on_action(cx.listener(Self::clean_up))
            .on_action(cx.listener(Self::build_project))
            .on_action(cx.listener(Self::rebuild_solution))
            .on_action(cx.listener(Self::clean_solution))
            .on_action(cx.listener(Self::next_error))
            .on_action(cx.listener(Self::previous_error))
            .on_action(cx.listener(Self::open_solution))
            .on_action(cx.listener(Self::new_solution))
            .on_action(cx.listener(Self::open_chosen))
            .on_action(cx.listener(Self::delete_chosen))
            .on_action(cx.listener(Self::rename_chosen))
            .on_action(cx.listener(|this, _: &SearchEverywhere, window, cx| this.search(Sort::All, window, cx)))
            .on_action(cx.listener(|this, _: &GoToType, window, cx| this.search(Sort::Classes, window, cx)))
            .on_action(cx.listener(|this, _: &GoToFile, window, cx| this.search(Sort::Files, window, cx)))
            .on_action(cx.listener(|this, _: &GoToSymbol, window, cx| this.search(Sort::Symbols, window, cx)))
            .on_action(cx.listener(|this, _: &FindAction, window, cx| this.search(Sort::Actions, window, cx)))
            .on_action(cx.listener(Self::show_recent))
            .on_action(cx.listener(Self::find_in_files))
            .on_action(cx.listener(Self::replace_in_files))
            .on_action(cx.listener(Self::replace_all))
            .on_action(cx.listener(Self::next_match))
            .on_action(cx.listener(Self::previous_match))
            .on_action(cx.listener(Self::leave_find))
            .on_action(cx.listener(Self::find_usages))
            .on_action(cx.listener(Self::call_hierarchy))
            .on_action(cx.listener(Self::type_hierarchy))
            .on_action(cx.listener(Self::toggle_bookmark))
            .on_action(cx.listener(Self::next_bookmark))
            .on_action(cx.listener(Self::previous_bookmark))
            .on_action(cx.listener(Self::describe_bookmark))
            .on_action(cx.listener(Self::show_bookmarks))
            .on_action(cx.listener(Self::local_history))
            .on_action(cx.listener(Self::ask_label))
            .on_action(cx.listener(Self::ask_scratch))
            .on_action(cx.listener(Self::run_scratch))
            .map(|root| bookmarks::listen(root, cx))
            .on_action(cx.listener(Self::go_to_implementation))
            .on_action(cx.listener(Self::file_members))
            .on_action(cx.listener(Self::rename))
            .on_action(cx.listener(Self::parameter_info))
            .on_action(cx.listener(Self::format_file))
            .on_action(cx.listener(Self::run_these))
            .on_action(cx.listener(Self::run_tests_here))
            .on_action(cx.listener(Self::debug_tests_here))
            .on_action(cx.listener(Self::cover_tests_here))
            .on_action(cx.listener(Self::comment_lines))
            .on_action(cx.listener(Self::comment_block))
            .on_action(cx.listener(Self::duplicate_lines))
            .on_action(cx.listener(Self::move_lines_up))
            .on_action(cx.listener(Self::move_lines_down))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_every))
            .on_action(cx.listener(Self::extend_selection))
            .on_action(cx.listener(Self::shrink_selection))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_all))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::close_others))
            .on_action(cx.listener(Self::close_every))
            .on_action(cx.listener(Self::split_right))
            .on_action(cx.listener(Self::split_down))
            .on_action(cx.listener(Self::split_and_move))
            .on_action(cx.listener(Self::split_and_move_down))
            .on_action(cx.listener(Self::open_opposite))
            .on_action(cx.listener(Self::move_opposite))
            .on_action(cx.listener(Self::turn_split))
            .on_action(cx.listener(Self::unsplit_all))
            .on_action(cx.listener(Self::previous_splitter))
            .on_action(cx.listener(Self::unsplit))
            .on_action(cx.listener(Self::next_splitter))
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
            .on_action(cx.listener(Self::stop))
            .on_action(cx.listener(|this, _: &Back, w, cx| this.walk(false, w, cx)))
            .on_action(cx.listener(|this, _: &Forward, w, cx| this.walk(true, w, cx)))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .text_color(cx.theme().foreground)
            .bg(look::FRAME.rgb())
            .children(Settings::of(cx).tint.then(frame::glow))
            .on_action(cx.listener(Self::show_settings))
            .on_action(cx.listener(Self::edit_configurations))
            .on_action(cx.listener(Self::show_terminal))
            .on_action(cx.listener(Self::create_repository))
            .on_action(cx.listener(Self::show_commit))
            .on_action(cx.listener(Self::stash_changes))
            .on_action(cx.listener(Self::show_stashes))
            .on_action(cx.listener(Self::annotate))
            .on_action(cx.listener(Self::show_log))
            .on_action(cx.listener(Self::show_packages))
            .on_action(cx.listener(Self::show_http))
            .on_action(cx.listener(Self::execute_here))
            .on_action(cx.listener(Self::run_all_requests))
            .on_action(cx.listener(Self::show_database))
            .on_action(cx.listener(Self::new_console))
            .on_action(cx.listener(Self::show_docker))
            .on_action(cx.listener(Self::show_unreal))
            .on_action(cx.listener(Self::play_game))
            .on_action(cx.listener(Self::pause_game))
            .on_action(cx.listener(Self::compile_live))
            .on_action(cx.listener(Self::open_blueprint))
            .on_action(cx.listener(Self::publish_project))
            .on_action(cx.listener(|this, _: &RunWithCoverage, w, cx| this.cover(Task::Cover, None, w, cx)))
            .on_action(cx.listener(|this, _: &CoverTests, w, cx| this.cover(Task::CoverTests, None, w, cx)))
            .on_action(cx.listener(Self::toggle_coverage))
            .on_action(cx.listener(Self::open_coverage))
            .on_action(cx.listener(|this, _: &ExportCobertura, _, cx| this.export_coverage(false, cx)))
            .on_action(cx.listener(|this, _: &ExportCoveragePage, _, cx| this.export_coverage(true, cx)))
            .on_action(cx.listener(Self::profile))
            .on_action(cx.listener(Self::profile_process))
            .on_action(cx.listener(Self::take_snapshot))
            .on_action(cx.listener(Self::save_profile))
            .on_action(cx.listener(Self::open_profile))
            .on_action(cx.listener(|this, _: &StopProfiler, _, cx| this.stop_measuring(cx)))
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

fn button(id: &'static str, icon: icons::Glyph, tooltip: impl Into<SharedString>) -> Button {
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
        .border_color(look::FRAME.rgb())
        .border_l(px(CORNER))
        .border_r(px(CORNER))
        .border_b(px(CORNER))
}

/// What the empty editor area offers.
fn shortcuts(loaded: bool, cx: &App) -> impl IntoElement {
    let mut rows: Vec<(&str, &dyn Action)> = vec![("Open solution", &OpenSolution)];
    if loaded {
        rows.extend([
            ("Search everywhere", &SearchEverywhere as &dyn Action),
            ("Recent files", &RecentFiles),
            ("Build", &Build),
            ("Debug", &Debug),
            ("Run", &Run),
            ("Test", &Test),
        ]);
    }
    let rows: Vec<_> = rows.into_iter().filter_map(|(name, action)| Some((name, keymap::keys_of(action, cx)?))).collect();
    let keys = cx.theme().foreground;
    div().flex().flex_col().gap_3().children(rows.into_iter().map(move |(name, key)| {
        div()
            .flex()
            .gap_4()
            .child(div().w(px(150.)).child(name))
            .child(div().text_color(keys).child(key))
    }))
}

fn generated(path: &Path) -> bool {
    decompiled(path) || unreal::is_installed(path)
}

/// Whether the language server made the file, from an assembly.
fn decompiled(path: &Path) -> bool {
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
        .children(group("engine", "Engine", needs.engine.as_slice()))
        .children(group("module", "Modules", &needs.modules))
        .children(group("plugin", "Plugins", &needs.plugins))
}

/// Shows a new version of a tree, with the same rows open and selected.
fn replace_roots(tree: &mut TreeState, roots: Vec<TreeItem>, cx: &mut Context<TreeState>) {
    for old in (0..).map_while(|i| tree.entry(i)).filter(|entry| entry.depth() == 0) {
        if let Some(root) = roots.iter().find(|root| root.id == old.item().id) {
            keep_expanded(old.item(), root);
        }
    }
    let selected = tree.selected_item().map(|item| item.id.clone());
    tree.set_items(roots, cx);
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
        .border_color(look::FRAME.rgb())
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
        .when(on, |tab| tab.bg(look::FRAME.rgb()).border_color(look::EDGE.rgb()))
}

/// Colors a tab that is on, stronger if what it shows is what keys go to.
fn lit<E: Styled>(tab: E, focused: bool) -> E {
    match focused {
        true => tab.bg(look::TAB.rgb()).border_color(look::TAB_EDGE.rgb()),
        false => tab.bg(look::FRAME.rgb()).border_color(look::EDGE.rgb()),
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
