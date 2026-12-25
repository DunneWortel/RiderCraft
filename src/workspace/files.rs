//! What the explorer's rows offer: new files and projects, renaming, deleting, references.

use std::ffi::OsString;

use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Input, InputState},
    menu::PopupMenu,
};

use super::*;
use crate::{
    docker,
    files::{self, Kind, Template, moved},
    scratches::LANGUAGES,
};

actions!([OpenFile, DeleteFile, RenameFile, NewSolution]);

/// A row of the explorer.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Row {
    Solution,
    /// A folder that only the solution has, by its path in it.
    Group(String),
    Project(PathBuf),
    /// Something that a project depends on, or a list of such.
    Need { kind: String, project: PathBuf, name: Option<String> },
    Folder(PathBuf),
    File(PathBuf),
    /// Above the scratch files.
    Scratches,
}

/// `dotnet` with one list of arguments.
pub(super) type Step = Vec<OsString>;

pub(super) fn step(parts: &[&dyn AsRef<std::ffi::OsStr>]) -> Step {
    parts.iter().map(|part| part.as_ref().to_os_string()).collect()
}

impl Workspace {
    pub(super) fn row(&self, id: &str, folder: bool) -> Option<Row> {
        let scan = self.scan.as_ref()?;
        if id == "solution" {
            return Some(Row::Solution);
        }
        if id == "scratches" {
            return Some(Row::Scratches);
        }
        if let Some((kind, rest)) = id.split_once(':').filter(|(kind, _)| kind.len() > 1) {
            if kind == "folder" {
                return Some(Row::Group(rest.trim_end_matches('/').into()));
            }
            // Names of packages have no colon, but paths do.
            let owner = |project: &&Project| {
                let path = project.path.to_string_lossy();
                rest.strip_prefix(&*path).is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
            };
            let project = scan.solution.projects.iter().find(owner)?.path.clone();
            let name = rest[project.to_string_lossy().len()..].strip_prefix(':').map(String::from);
            return Some(Row::Need { kind: kind.into(), project, name });
        }
        let path = PathBuf::from(id);
        Some(match folder {
            // In the Files tab a project is a file like any other.
            true if solution::is_project(&path) => Row::Project(path),
            true => Row::Folder(path),
            false => Row::File(path),
        })
    }

    /// The project that a folder belongs to.
    pub(super) fn project_of(&self, dir: &Path) -> Option<&Project> {
        let projects = self.scan.as_ref()?.solution.projects.iter();
        projects.filter(|project| dir.starts_with(project.dir())).max_by_key(|project| project.dir().as_os_str().len())
    }

    /// What can be added at a row, and what else can be done with it. `None` is a line between.
    fn offers(&self, row: Row, this: &Entity<Self>) -> [Vec<Option<PopupMenuItem>>; 2] {
        let item = |label: &str, act: Rc<dyn Fn(&mut Self, &mut Window, &mut Context<Self>)>| {
            let this = this.clone();
            PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| this.update(cx, |this, cx| act(this, window, cx)))
        };
        let place = match &row {
            Row::Solution => self.scan.as_ref().map(|scan| scan.solution.dir().to_path_buf()),
            Row::Project(path) | Row::File(path) => path.parent().map(Path::to_path_buf),
            Row::Folder(path) => Some(path.clone()),
            Row::Group(_) | Row::Need { .. } | Row::Scratches => None,
        };
        let sharp = place.as_ref().and_then(|dir| self.project_of(dir));
        let sharp = sharp.is_some_and(|project| project.path.extension().is_some_and(|kind| kind == "csproj"));
        let game = self.scan.as_ref().is_some_and(|scan| scan.solution.is_unreal());
        let real = self.scan.as_ref().is_some_and(|scan| !solution::is_project(&scan.solution.path));
        let group = match &row {
            Row::Group(name) => Some(name.clone()),
            _ => None,
        };
        let project = match &row {
            Row::Project(path) => Some(path.clone()),
            Row::Need { kind, project, .. } if kind != "package" && kind != "framework" => Some(project.clone()),
            _ => None,
        };
        if let Row::Folder(path) | Row::File(path) = &row
            && self.engine.holds(path)
        {
            return [Vec::new(), about(path.clone())];
        }
        let whole = matches!(row, Row::Solution | Row::Group(_));
        let tidied = row.clone();

        let mut adds: Vec<Option<PopupMenuItem>> = Vec::new();
        if whole {
            let into = group.clone();
            let new = item("New Project…", Rc::new(move |this, w, cx| this.ask_project(Some(into.clone()), w, cx)));
            let into = group.clone();
            let old = item("Existing Project…", Rc::new(move |this, w, cx| this.pick_project(into.clone(), w, cx)));
            adds.extend([Some(new.disabled(!real)), Some(old.disabled(!real)), None]);
        }
        if let Some(dir) = &place {
            let code = if sharp && !whole { &Kind::CODE[..] } else { &[] };
            for kind in code.iter().copied().chain([Kind::File, Kind::Folder]) {
                if kind == Kind::File && !code.is_empty() {
                    adds.push(None);
                }
                let dir = dir.clone();
                let act = move |this: &mut Self, w: &mut Window, cx: &mut Context<Self>| this.ask_new(kind, dir.clone(), w, cx);
                let this = this.clone();
                let label = move |_: &mut Window, _: &mut App| {
                    div().flex().items_center().gap(px(6.)).child(kind_icon(kind)).child(format!("{}…", kind.name()))
                };
                adds.push(Some(PopupMenuItem::element(label).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| act(this, window, cx))
                })));
            }
        }
        if row == Row::Scratches {
            adds.extend(LANGUAGES.iter().map(|(name, extension)| {
                Some(item(name, Rc::new(|this, window, cx| this.new_scratch(extension, window, cx))))
            }));
        }
        if let Some(project) = project.clone().filter(|_| !game) {
            let packages_of = project.clone();
            if !adds.is_empty() {
                adds.push(None);
            }
            let act = move |this: &mut Self, w: &mut Window, cx: &mut Context<Self>| this.ask_references(project.clone(), w, cx);
            adds.push(Some(item("Project Reference…", Rc::new(act))));
            let act = move |this: &mut Self, w: &mut Window, cx: &mut Context<Self>| {
                this.show_packages_of(Some(packages_of.clone()), w, cx)
            };
            adds.push(Some(item("NuGet Package…", Rc::new(act))));
        }
        let act = |label: &str, path: &Path, act: fn(&mut Self, PathBuf, &mut Window, &mut Context<Self>)| {
            let path = path.to_path_buf();
            item(label, Rc::new(move |this, window, cx| act(this, path.clone(), window, cx)))
        };
        let more = match row {
            Row::Solution => {
                let path = self.scan.as_ref().map(|scan| scan.solution.path.clone()).unwrap_or_default();
                let mut items = self.build_items(&path, this);
                items.push(None);
                items.extend(about(path));
                items
            }
            Row::Need { kind, project, name: Some(name) } if kind == "project" => {
                let remove = move |this: &mut Self, w: &mut Window, cx: &mut Context<Self>| {
                    this.remove_reference(project.clone(), &name, w, cx)
                };
                vec![Some(item("Remove Reference", Rc::new(remove)))]
            }
            Row::Need { kind, project, name } if kind == "package" => {
                let of = project.clone();
                let manage = item("Manage NuGet Packages", Rc::new(move |this, w, cx| {
                    this.show_packages_of(Some(of.clone()), w, cx)
                }));
                let remove = name.map(|name| {
                    let id = name.split('/').next().unwrap_or_default().to_string();
                    let act = move |this: &mut Self, w: &mut Window, cx: &mut Context<Self>| {
                        this.remove_package(&id, vec![project.clone()], w, cx)
                    };
                    item("Remove Package", Rc::new(act))
                });
                std::iter::once(manage).chain(remove).map(Some).collect()
            }
            Row::Group(_) | Row::Need { .. } => Vec::new(),
            Row::Scratches => about(self.scratches.root.clone().unwrap_or_default()),
            Row::Project(path) => {
                let startup = self.configurations.all().iter().position(|one| one.project == path);
                let starts = self.configurations.chosen().is_some_and(|one| one.project == path);
                let first = item("Set as Startup Project", Rc::new(move |this, _, cx| {
                    this.configurations.choose(startup.unwrap_or_default());
                    cx.notify();
                }));
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let mut items = self.build_items(&path, this);
                items.extend([
                    None,
                    Some(first.disabled(startup.is_none()).checked(starts)),
                    Some(act(&format!("Edit {name}"), &path, |this, path, w, cx| this.open_file(&path, None, w, cx))),
                    None,
                    Some(act("Publish…", &path, Self::ask_publish).disabled(game)),
                    // The names of its targets and modules hang on it.
                    Some(act("Rename…", &path, Self::ask_rename).disabled(game)),
                    Some(act("Remove from Solution…", &path, Self::remove_project).disabled(!real)),
                    None,
                ]);
                items.extend(about(path));
                items
            }
            Row::Folder(path) | Row::File(path) => {
                let fixed = self.is_fixed(&path);
                let run = self.is_scratch_to_run(&path).then(|| act("Run", &path, |this, path, w, cx| this.run_scratch_at(&path, w, cx)));
                let mut items: Vec<_> = run.into_iter().flat_map(|run| [Some(run), None]).collect();
                if docker::is_dockerfile(&path) {
                    items.extend([Some(act("Build Image…", &path, Self::ask_image)), None]);
                }
                if docker::is_compose(&path) {
                    items.extend([Some(act("Compose Up", &path, Self::compose_up)), None]);
                }
                items.extend([
                    Some(act("Rename…", &path, Self::ask_rename).disabled(fixed)),
                    Some(act("Delete…", &path, Self::ask_delete).disabled(fixed)),
                    None,
                ]);
                items.extend(about(path));
                items
            }
        };
        let mut more = more;
        let place = match &tidied {
            Row::Folder(path) | Row::File(path) | Row::Project(path) => Some(path.clone()),
            Row::Solution => place,
            _ => None,
        };
        if let Some(place) = place {
            let show = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| this.show_versions(place.clone(), cx);
            more.extend([None, Some(item("Local History", Rc::new(show)))]);
        }
        let scope = match &tidied {
            Row::Solution => Some(Scope::Solution),
            Row::Project(path) => Some(Scope::Project(path.clone())),
            Row::Folder(path) => Some(Scope::Folder(path.clone())),
            _ => None,
        };
        if let Some(scope) = scope {
            let find = item("Find in Files…", Rc::new(move |this, window, cx| this.find_in(scope.clone(), window, cx)));
            more.splice(0..0, [Some(find), None]);
        }
        if !matches!(tidied, Row::Need { .. }) && !self.cleanable(&tidied).is_empty() {
            let clean = item("Code Cleanup", Rc::new(move |this, window, cx| {
                this.clean_up_files(this.cleanable(&tidied), window, cx)
            }));
            if !more.is_empty() {
                more.push(None);
            }
            more.push(Some(clean));
        }
        [adds, more]
    }

    /// The menu of a row of the explorer.
    pub(super) fn row_menu(
        this: &Entity<Self>,
        id: &str,
        folder: bool,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let workspace = this.read(cx);
        let Some(row) = workspace.row(id, folder) else { return menu };
        let [adds, more] = workspace.offers(row, this);
        let fill = |menu: PopupMenu, items: Vec<Option<PopupMenuItem>>| {
            items.into_iter().fold(menu, |menu, item| match item {
                Some(item) => menu.item(item),
                None => menu.separator(),
            })
        };
        let mut menu = menu.min_w(px(220.));
        if !adds.is_empty() {
            let adds = RefCell::new(adds);
            menu = menu.submenu("Add", window, cx, move |menu, _, _| fill(menu, adds.take()));
            if !more.is_empty() {
                menu = menu.separator();
            }
        }
        fill(menu, more)
    }

    /// Whether a file or folder has to keep its name and place.
    fn is_fixed(&self, path: &Path) -> bool {
        self.engine.holds(path) || self.scan.as_ref().is_some_and(|scan| scan.solution.path.starts_with(path))
    }

    pub(super) fn chosen_row(&self, cx: &App) -> Option<Row> {
        let tree = if self.disk.shown { &self.disk.tree } else { &self.tree }.read(cx);
        let entry = tree.selected_entry()?;
        self.row(&entry.item().id, entry.is_folder())
    }

    pub(super) fn open_chosen(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        match self.chosen_row(cx) {
            Some(Row::File(path)) => self.open_file(&path, None, window, cx),
            _ => cx.propagate(), // Opens or closes the folder.
        }
    }

    pub(super) fn delete_chosen(&mut self, _: &DeleteFile, window: &mut Window, cx: &mut Context<Self>) {
        match self.chosen_row(cx) {
            Some(Row::File(path) | Row::Folder(path)) if !self.is_fixed(&path) => self.ask_delete(path, window, cx),
            Some(Row::Project(path)) => self.remove_project(path, window, cx),
            Some(Row::Need { kind, project, name: Some(name) }) if kind == "project" => {
                self.remove_reference(project, &name, window, cx)
            }
            _ => {}
        }
    }

    pub(super) fn rename_chosen(&mut self, _: &RenameFile, window: &mut Window, cx: &mut Context<Self>) {
        match self.chosen_row(cx) {
            Some(Row::File(path) | Row::Folder(path) | Row::Project(path)) if !self.is_fixed(&path) => {
                self.ask_rename(path, window, cx)
            }
            _ => {}
        }
    }

    pub(super) fn failed(&mut self, title: impl Into<SharedString>, error: &anyhow::Error, cx: &mut Context<Self>) {
        self.notify(Notice::new(Group::Files, Level::Error, title).text(format!("{error:#}")), cx);
    }

    // Files

    fn ask_new(&mut self, kind: Kind, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.ask(format!("Add {}", kind.name()), "Add", "", window, cx, move |this, name, window, cx| {
            this.create(kind, &name, &dir, window, cx)
        });
    }

    pub(super) fn create(&mut self, kind: Kind, name: &str, dir: &Path, window: &mut Window, cx: &mut Context<Self>) {
        match files::create(kind, name, dir, self.project_of(dir), Settings::of(cx).endings) {
            Ok(path) => {
                if kind != Kind::Folder {
                    // Inside the braces, where there are any.
                    let line = std::fs::read_to_string(&path).unwrap_or_default().lines().position(|line| line == "{");
                    let at = line.map(|line| Position::new(line as u32, 1));
                    self.open_file(&path, at, window, cx);
                }
                self.refresh(window, cx);
            }
            Err(error) => self.failed(format!("No {} was added", kind.name().to_lowercase()), &error, cx),
        }
    }

    fn ask_rename(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let project = solution::is_project(&path);
        let name = if project { path.file_stem() } else { path.file_name() };
        let name = name.unwrap_or_default().to_string_lossy().into_owned();
        self.ask(format!("Rename {name}"), "Rename", name.clone(), window, cx, move |this, new, window, cx| {
            let kind = path.extension().unwrap_or_default().to_string_lossy();
            let new = if project { format!("{new}.{kind}") } else { new };
            if path.file_name().is_none_or(|old| *old != *new) && !this.offer_type(&path, &new, window, cx) {
                this.rename_path(&path, &new, window, cx);
            }
        });
    }

    pub(super) fn rename_path(&mut self, from: &Path, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let result = files::check_name(name).and_then(|()| self.relocate(from, &from.with_file_name(name), window, cx));
        match result {
            Ok(false) => {}
            Ok(true) => {
                self.set_status(format!("Renamed to {name}"), cx);
                self.refresh(window, cx);
            }
            Err(error) => {
                let old = from.file_name().unwrap_or_default().to_string_lossy().into_owned();
                self.failed(format!("{old} was not renamed"), &error, cx);
            }
        }
    }

    /// Gives a file or folder another path, unless something in it cannot be saved.
    pub(super) fn relocate(
        &mut self,
        from: &Path,
        to: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<bool> {
        let Some(scan) = &self.scan else { return Ok(false) };
        let solution = scan.solution.clone();
        // What is unsaved would otherwise end up under the old name.
        let inside: Vec<usize> = (0..self.documents.len()).filter(|i| self.documents[*i].path.starts_with(from)).collect();
        for index in inside {
            if self.documents[index].dirty && !self.save_at(index, window, cx) {
                return Ok(false);
            }
        }
        files::relocate(from, to, &solution)?;
        let (old, new, at) = (from.to_path_buf(), to.to_path_buf(), crate::local_history::now());
        self.keep(cx, move |store| store.moved(&old, &new, at));
        self.moved(from, to, window, cx);
        self.configurations.moved(|path| moved(path, from, to));
        Ok(true)
    }

    /// Closes the tabs of what was deleted, and drops its breakpoints.
    pub(super) fn forget(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(index) = self.documents.iter().position(|d| d.path.starts_with(path)) {
            self.remove(index, window, cx);
        }
        self.debugger.marks.borrow_mut().files.retain(|file, _| !file.starts_with(path));
        self.save_breakpoints();
        self.bookmarks.forget(path);
        self.save_bookmarks();
    }

    /// Has tabs, breakpoints and the way back follow a file or folder.
    fn moved(&mut self, from: &Path, to: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let mut marks = self.debugger.marks.borrow_mut();
        let before = std::mem::take(&mut marks.files);
        marks.files = before.into_iter().map(|(path, points)| (moved(&path, from, to).unwrap_or(path), points)).collect();
        for point in marks.files.values_mut().flatten() {
            if let Some(after) = &mut point.rule.after
                && let Some(path) = moved(&after.path, from, to)
            {
                after.path = path;
            }
        }
        drop(marks);
        self.save_breakpoints();
        self.bookmarks.moved(|path| moved(path, from, to));
        self.save_bookmarks();
        for (path, _) in self.trail.before.iter_mut().chain(&mut self.trail.after) {
            if let Some(new) = moved(path, from, to) {
                *path = new;
            }
        }
        let active = self.active;
        for index in 0..self.documents.len() {
            let Some(path) = moved(&self.documents[index].path, from, to) else { continue };
            let at = self.documents[index].editor.read(cx).cursor_position();
            self.checked.remove(&self.documents[index].path);
            let pane = self.pane(index);
            if self.open_view(&path, pane, window, cx).is_ok() {
                // It takes the place of the old one.
                let old = self.documents.swap_remove(index);
                self.split.moved(&old.editor, &self.documents[index].editor);
                if let Some(buffer) = &old.buffer {
                    buffer.close();
                }
                self.documents[index].editor.update(cx, |editor, cx| editor.set_cursor_position(at, window, cx));
            }
        }
        self.list_problems();
        self.activate(active, window, cx);
    }

    pub(super) fn ask_delete(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (title, kind) = match path.is_dir() {
            true => ("Delete Folder", "The folder and everything in it"),
            false => ("Delete File", "The file"),
        };
        let bin = if cfg!(windows) { "recycle bin" } else { "trash" };
        let question = format!("Delete {name}?\n{kind} will go to the {bin}.");
        self.confirm(PromptLevel::Info, title, &question, "Delete", window, cx, move |this, window, cx| {
            this.delete_path(path, window, cx)
        });
    }

    pub(super) fn delete_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scan) = &self.scan else { return };
        let inside = scan.solution.projects.iter().filter(|project| project.path.starts_with(&path));
        let mut steps: Vec<Step> =
            inside.map(|project| step(&[&"sln", &scan.solution.path, &"remove", &project.path])).collect();
        if solution::is_project(&scan.solution.path) {
            steps.clear();
        }
        self.dotnet("Deleting", "Nothing was deleted", steps, window, cx, move |this, window, cx| {
            let (deleted, store) = (path.clone(), this.versions.store.clone());
            let work = cx.background_spawn(async move {
                if let Some(Err(error)) = store.map(|store| store.keep_deleted(&deleted)) {
                    log::warn!("local history: {error:#}");
                }
                files::delete(&deleted)
            });
            cx.spawn_in(window, async move |this, cx| {
                let result = work.await;
                this.update_in(cx, |this, window, cx| {
                    if let Err(error) = result {
                        return this.failed("Not everything was deleted", &error, cx);
                    }
                    this.forget(&path, window, cx);
                    this.refresh(window, cx);
                    this.keep(cx, |_| Ok(())); // Lists what was kept.
                })
                .ok();
            })
            .detach();
            this.set_status("", cx);
        });
    }

    // Projects

    /// Runs `dotnet` once for each step, until one fails.
    pub(super) fn dotnet(
        &mut self,
        doing: &str,
        failed: &'static str,
        steps: Vec<Step>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if steps.is_empty() {
            return then(self, window, cx);
        }
        self.set_status(format!("{doing}…"), cx);
        let dir = self.scan.as_ref().map(|scan| scan.solution.dir().to_path_buf()).unwrap_or_else(std::env::temp_dir);
        let work = cx.background_spawn(async move {
            steps.iter().try_for_each(|args| dotnet::ask(args, &dir).map(drop))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            this.update_in(cx, |this, window, cx| {
                this.set_status("", cx);
                match result {
                    Ok(()) => then(this, window, cx),
                    Err(error) => {
                        this.failed(failed, &error, cx);
                        this.refresh(window, cx);
                        if std::mem::take(&mut this.packages.working) {
                            this.read_packages(cx); // Some may have gone well.
                        }
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn remove_project(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scan) = self.scan.as_ref().filter(|scan| !solution::is_project(&scan.solution.path)) else { return };
        let steps = vec![step(&[&"sln", &scan.solution.path, &"remove", &path])];
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let question = format!("Remove {name} from the solution?\nIts files stay where they are.");
        self.confirm(PromptLevel::Info, "Remove Project", &question, "Remove", window, cx, move |this, window, cx| {
            this.dotnet("Removing the project", "The project was not removed", steps, window, cx, |this, window, cx| {
                this.refresh(window, cx)
            });
        });
    }

    fn pick_project(&mut self, group: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add projects".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            this.update_in(cx, |this, window, cx| {
                let Some(scan) = &this.scan else { return };
                let add = |path: &PathBuf| add_step(&scan.solution.path, path, group.as_deref());
                let steps = paths.iter().map(add).collect();
                this.dotnet("Adding the project", "The project was not added", steps, window, cx, |this, window, cx| {
                    this.refresh(window, cx)
                });
            })
            .ok();
        })
        .detach();
    }

    /// The projects of the solution, but for one.
    fn others(&self, project: &Path) -> Vec<Project> {
        let all = self.scan.iter().flat_map(|scan| &scan.solution.projects);
        all.filter(|other| other.path != project).cloned().collect()
    }

    fn ask_references(&mut self, project: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let old = Rc::new(solution::references(&project));
        let others = Rc::new(self.others(&project));
        let chosen = Rc::new(RefCell::new((*old).clone()));
        let name = project.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let accept = {
                let (this, project, old, chosen) = (this.clone(), project.clone(), old.clone(), chosen.clone());
                move |window: &mut Window, cx: &mut App| {
                    this.update(cx, |this, cx| {
                        let new = chosen.borrow();
                        let added = new.iter().filter(|path| !old.contains(path));
                        let gone = old.iter().filter(|path| !new.contains(path));
                        let steps = added
                            .map(|path| step(&[&"add", &project, &"reference", path]))
                            .chain(gone.map(|path| step(&[&"remove", &project, &"reference", path])))
                            .collect();
                        this.dotnet("Changing the references", "The references were not changed", steps, window, cx, |this, window, cx| {
                            this.refresh(window, cx)
                        });
                    })
                    .ok();
                }
            };
            let boxes = others.iter().enumerate().map(|(at, other)| {
                let (chosen, path) = (chosen.clone(), other.path.clone());
                let on = chosen.borrow().contains(&path);
                Checkbox::new(("reference", at)).label(other.name.clone()).checked(on).on_click(move |on, window, _| {
                    let mut chosen = chosen.borrow_mut();
                    chosen.retain(|other| *other != path);
                    if *on {
                        chosen.push(path.clone());
                    }
                    window.refresh();
                })
            });
            let list = div().id("references").flex().flex_col().gap_2().max_h(px(360.)).overflow_y_scroll().children(boxes);
            let none = others.is_empty().then(|| {
                div().text_color(cx.theme().muted_foreground).child("The solution has no other project.")
            });
            dialog
                .title(format!("References of {name}"))
                .w(px(440.))
                .on_ok({
                    let accept = accept.clone();
                    move |_, window, cx| {
                        accept(window, cx);
                        true
                    }
                })
                .child(div().flex().flex_col().gap_3().text_sm().child(list).children(none).child(
                    div().flex().justify_end().child(Button::new("accept").primary().label("OK").on_click(
                        move |_, window, cx| {
                            window.close_dialog(cx);
                            accept(window, cx);
                        },
                    )),
                ))
        });
    }

    fn remove_reference(&mut self, project: PathBuf, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let all = solution::references(&project);
        let Some(path) = all.iter().find(|path| path.file_stem().is_some_and(|stem| *stem == *name)) else { return };
        let steps = vec![step(&[&"remove", &project, &"reference", path])];
        self.dotnet("Removing the reference", "The reference was not removed", steps, window, cx, |this, window, cx| {
            this.refresh(window, cx)
        });
    }

    pub(super) fn new_solution(&mut self, _: &NewSolution, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_project(None, window, cx);
    }

    /// Asks for a new project: in a solution folder, in none, or with a solution of its own.
    fn ask_project(&mut self, into: Option<Option<String>>, window: &mut Window, cx: &mut Context<Self>) {
        let fresh = into.is_none();
        let dir = self.scan.as_ref().map(|scan| scan.solution.dir().to_path_buf());
        let place = match dir {
            // Next to the solution that is open.
            Some(dir) if fresh => dir.parent().map(Path::to_path_buf).unwrap_or(dir),
            Some(dir) => dir,
            None => dirs::document_dir().or_else(dirs::home_dir).unwrap_or_default(),
        };
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(if fresh { "Solution1" } else { "Project1" }));
        let place = cx.new(|cx| InputState::new(window, cx).default_value(place.display().to_string()));
        let templates = Rc::new(RefCell::new(Template::usual()));
        let chosen = Rc::new(RefCell::new(("console".to_string(), "C#".to_string())));
        let (list, this, handle) = (templates.clone(), cx.entity().downgrade(), window.window_handle());
        // What the rest of the solution uses, so that projects can refer to each other.
        let usual = self.scan.as_ref().filter(|_| !fresh).and_then(|scan| {
            let path = self.configurations.chosen().map(|one| &one.project);
            let at = scan.solution.projects.iter().position(|project| Some(&project.path) == path).unwrap_or(0);
            let name = scan.needs.get(at)?.frameworks.first()?;
            name.split('-').next().map(String::from) // without "-windows"
        });
        let frameworks = Rc::new(RefCell::new(Frameworks { usual, ..Default::default() }));
        Frameworks::ask(&frameworks, "console", handle, cx);
        let asked = cx.background_spawn(async {
            let args = step(&[&"new", &"list", &"--type", &"project", &"--columns", &"language"]);
            dotnet::ask(&args, &std::env::temp_dir()).map(|text| Template::parse(&text))
        });
        cx.spawn(async move |_, cx| {
            if let Ok(all) = asked.await
                && !all.is_empty()
            {
                list.replace(all);
                handle.update(cx, |_, window, _| window.refresh()).ok();
            }
        })
        .detach();
        let opening = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if opening.replace(false) {
                name.update(cx, |input, cx| input.focus(window, cx));
            }
            let accept = {
                let (this, into, chosen) = (this.clone(), into.clone(), chosen.clone());
                let frameworks = frameworks.clone();
                let (name, place) = (name.clone(), place.clone());
                move |window: &mut Window, cx: &mut App| {
                    let name = name.read(cx).value().trim().to_string();
                    let place = PathBuf::from(place.read(cx).value().trim());
                    let (template, language) = chosen.borrow().clone();
                    if frameworks.borrow().waiting() {
                        return false;
                    }
                    let framework = frameworks.borrow().chosen.clone();
                    this.update(cx, |this, cx| {
                        if let Err(error) = files::check_name(&name) {
                            this.set_status(format!("{error}"), cx);
                            return false;
                        }
                        this.make_project(&name, &place, [&template, &language], framework, into.clone(), window, cx);
                        true
                    })
                    .unwrap_or(true)
                }
            };
            let labeled = |label: &'static str| {
                let label = div().w(px(80.)).flex_none().text_color(cx.theme().muted_foreground).child(label);
                div().flex().items_center().gap_2().child(label)
            };
            let (now, language) = chosen.borrow().clone();
            let all = templates.borrow().clone();
            let current = all.iter().find(|template| template.short == now).cloned();
            let kinds = {
                let (chosen, frameworks) = (chosen.clone(), frameworks.clone());
                let label = current.as_ref().map_or(now.clone(), |template| template.name.clone());
                Button::new("template").outline().small().label(label).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
                    all.iter().fold(menu.scrollable(true).max_h(px(420.)), |menu, template| {
                        let (chosen, picked, frameworks) = (chosen.clone(), template.clone(), frameworks.clone());
                        menu.item(PopupMenuItem::new(template.name.clone()).checked(template.short == now).on_click(
                            move |_, window, cx| {
                                Frameworks::ask(&frameworks, &picked.short, handle, cx);
                                let mut chosen = chosen.borrow_mut();
                                chosen.0 = picked.short.clone();
                                if !picked.languages.contains(&chosen.1) {
                                    chosen.1 = picked.languages.first().cloned().unwrap_or_default();
                                }
                                window.refresh();
                            },
                        ))
                    })
                })
            };
            let languages = {
                let (chosen, now) = (chosen.clone(), language.clone());
                let languages = current.map(|template| template.languages).unwrap_or_default();
                Button::new("language").outline().small().label(language).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
                    languages.iter().fold(menu, |menu, name| {
                        let (chosen, picked) = (chosen.clone(), name.clone());
                        menu.item(PopupMenuItem::new(name.clone()).checked(*name == now).on_click(move |_, window, _| {
                            chosen.borrow_mut().1 = picked.clone();
                            window.refresh();
                        }))
                    })
                })
            };
            let targets = {
                let asked = frameworks.borrow();
                let (offered, now) = (asked.offered.clone().unwrap_or_default(), asked.chosen.clone());
                let label = if asked.waiting() { "…".into() } else { now.clone().unwrap_or_else(|| "Default".into()) };
                let frameworks = frameworks.clone();
                let button = Button::new("framework").outline().small().label(label).disabled(offered.is_empty());
                button.dropdown_caret(true).dropdown_menu(move |menu, _, _| {
                    offered.iter().fold(menu, |menu, name| {
                        let (frameworks, picked) = (frameworks.clone(), name.clone());
                        let item = PopupMenuItem::new(name.clone()).checked(now.as_ref() == Some(name));
                        menu.item(item.on_click(move |_, window, _| {
                            frameworks.borrow_mut().chosen = Some(picked.clone());
                            window.refresh();
                        }))
                    })
                })
            };
            let waiting = frameworks.borrow().waiting();
            dialog
                .title(if fresh { "New Solution" } else { "New Project" })
                .w(px(520.))
                .on_ok({
                    let accept = accept.clone();
                    move |_, window, cx| accept(window, cx)
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .text_sm()
                        .child(labeled("Name").child(div().flex_1().child(Input::new(&name))))
                        .child(labeled("Folder").child(div().flex_1().child(Input::new(&place))))
                        .child(labeled("Type").child(kinds))
                        .child(labeled("Language").child(languages))
                        .child(labeled("Framework").child(targets))
                        .child(div().flex().justify_end().child(Button::new("accept").primary().label("Create").disabled(waiting).on_click(
                            move |_, window, cx| {
                                if accept(window, cx) {
                                    window.close_dialog(cx);
                                }
                            },
                        ))),
                )
        });
    }

    fn make_project(
        &mut self,
        name: &str,
        place: &Path,
        [template, language]: [&str; 2],
        framework: Option<String>,
        into: Option<Option<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let home = place.join(name);
        if std::fs::read_dir(&home).is_ok_and(|mut inside| inside.next().is_some()) {
            let error = anyhow::anyhow!("{} is not empty", home.display());
            return self.failed("No project was created", &error, cx);
        }
        let (project, extra) = if into.is_some() { (home.clone(), None) } else { (home.join(name), Some(&home)) };
        let kind = match language {
            "F#" => "fsproj",
            "VB" => "vbproj",
            _ => "csproj",
        };
        let file = project.join(format!("{name}.{kind}"));
        let mut new = step(&[&"new", &template, &"--name", &name, &"--output", &project, &"--language", &language]);
        if let Some(framework) = &framework {
            new.extend(step(&[&"--framework", framework]));
        }
        let mut steps = Vec::new();
        match (extra, &self.scan) {
            (Some(home), _) => {
                // Which of .sln and .slnx it makes depends on the SDK, so the folder is named.
                steps.push(step(&[&"new", &"sln", &"--name", &name, &"--output", home]));
                steps.push(new);
                steps.push(step(&[&"sln", home, &"add", &file]));
            }
            (None, Some(scan)) => {
                steps.push(new);
                steps.push(add_step(&scan.solution.path, &file, into.flatten().as_deref()));
            }
            _ => return,
        }
        let fresh = extra.cloned();
        self.dotnet(&format!("Creating {name}"), "The project was not created", steps, window, cx, move |this, window, cx| {
            match fresh {
                Some(home) => this.load(home, cx),
                None => this.refresh(window, cx),
            }
        });
    }
}

/// The frameworks a template can target, which only `dotnet new` knows.
#[derive(Default)]
struct Frameworks {
    usual: Option<String>,
    template: String,
    offered: Option<Vec<String>>,
    chosen: Option<String>,
}

impl Frameworks {
    fn waiting(&self) -> bool {
        self.offered.is_none()
    }

    fn ask(this: &Rc<RefCell<Self>>, template: &str, window: AnyWindowHandle, cx: &mut App) {
        {
            let mut old = this.borrow_mut();
            (old.template, old.offered, old.chosen) = (template.to_string(), None, None);
        }
        let (this, template) = (this.clone(), template.to_string());
        let args = step(&[&"new", &template, &"--help"]);
        let asked = cx.background_spawn(async move { dotnet::ask(&args, &std::env::temp_dir()) });
        cx.spawn(async move |cx| {
            let (offered, first) = files::frameworks(&asked.await.unwrap_or_default());
            {
                let mut this = this.borrow_mut();
                if this.template != template {
                    return; // Another one was chosen since.
                }
                this.chosen = this.usual.clone().filter(|usual| offered.contains(usual)).or(first);
                this.offered = Some(offered);
            }
            window.update(cx, |_, window, _| window.refresh()).ok();
        })
        .detach();
    }
}

fn add_step(solution: &Path, project: &Path, group: Option<&str>) -> Step {
    let mut add = step(&[&"sln", &solution, &"add", &project]);
    add.extend(match group {
        Some(group) => step(&[&"--solution-folder", &group]),
        None => step(&[&"--in-root"]),
    });
    add
}

fn about(path: PathBuf) -> Vec<Option<PopupMenuItem>> {
    let shown = path.clone();
    let place = if cfg!(windows) { "Show in Explorer" } else { "Show in File Manager" };
    let copy = PopupMenuItem::new("Copy Path").on_click(move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(path.display().to_string()))
    });
    vec![Some(copy), Some(PopupMenuItem::new(place).on_click(move |_, _, cx| cx.reveal_path(&shown)))]
}

fn kind_icon(kind: Kind) -> icons::Glyph {
    match kind {
        Kind::Folder => icons::FOLDER,
        Kind::File => icons::TEXT,
        _ => icons::CSHARP,
    }
}

