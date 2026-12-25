//! The NuGet packages of the solution: finding, adding, updating and removing them.

use gpui_kit::component::{
    checkbox::Checkbox,
    input::{Input, InputState},
};

use super::{files::step, *};
use crate::{
    packages::{self, Found, Installed, Query, order},
    sources::{self, Places},
};

actions!([ShowPackages]);

/// How long to wait for the next letter before searching.
const DELAY: Duration = Duration::from_millis(400);
const ROW: f32 = 26.;

pub(super) struct Packages {
    typed: Entity<InputState>,
    prerelease: bool,
    /// The names of the sources that are on, and the one to look in; without
    /// one, all of them.
    pub sources: Rc<Vec<String>>,
    pub source: Option<String>,
    /// Without a project, all of them.
    of: Option<PathBuf>,
    pub installed: Rc<Vec<Installed>>,
    /// Whether the projects may ask for others by now.
    pub stale: bool,
    pub found: Rc<Vec<Found>>,
    pub selected: Option<String>,
    /// The versions of the selected package, and what the newest says of it.
    pub detail: Option<(Rc<Vec<String>>, Found)>,
    /// The version to install; without one, the newest.
    version: Option<String>,
    reading: bool,
    searching: bool,
    /// Projects are being changed.
    pub working: bool,
    /// Why there is no list, or nothing was found.
    unread: Option<SharedString>,
    unfound: Option<SharedString>,
    undetailed: Option<SharedString>,
    scroll: UniformListScrollHandle,
    _read: gpui_kit::Task<()>,
    _search: gpui_kit::Task<()>,
    _detail: gpui_kit::Task<()>,
    _typed: Subscription,
}

impl Packages {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let typed = cx.new(|cx| InputState::new(window, cx).placeholder("Search packages"));
        let _typed = cx.subscribe(&typed, |this, _, event, cx| match event {
            InputEvent::Change => this.search_packages(DELAY, cx),
            InputEvent::PressEnter { .. } => this.search_packages(Duration::ZERO, cx),
            _ => {}
        });
        Self {
            typed,
            prerelease: false,
            sources: Rc::default(),
            source: None,
            of: None,
            installed: Rc::default(),
            stale: true,
            found: Rc::default(),
            selected: None,
            detail: None,
            version: None,
            reading: false,
            searching: false,
            working: false,
            unread: None,
            unfound: None,
            undetailed: None,
            scroll: UniformListScrollHandle::new(),
            _read: gpui_kit::Task::ready(()),
            _search: gpui_kit::Task::ready(()),
            _detail: gpui_kit::Task::ready(()),
            _typed,
        }
    }

    /// Forgets the packages of the solution that was open.
    pub fn clear(&mut self) {
        (self.of, self.selected, self.detail, self.version) = (None, None, None, None);
        (self.sources, self.source) = (Rc::default(), None);
        (self.installed, self.stale, self.reading, self.unread) = (Rc::default(), true, false, None);
        self._read = gpui_kit::Task::ready(());
    }

    fn installed(&self, id: &str) -> Option<&Installed> {
        self.installed.iter().find(|one| one.id.eq_ignore_ascii_case(id))
    }
}

#[derive(Clone)]
enum Line {
    Heading(SharedString),
    Installed(Installed),
    Found(Found),
    Note(SharedString),
}

fn first_line(error: &anyhow::Error) -> SharedString {
    format!("{error:#}").lines().next().unwrap_or_default().to_string().into()
}

impl Workspace {
    pub(super) fn show_packages(&mut self, _: &ShowPackages, window: &mut Window, cx: &mut Context<Self>) {
        self.show_packages_of(None, window, cx);
    }

    pub(super) fn show_packages_of(&mut self, of: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.packages.of = of;
        self.show_panel(Panel::Packages, cx);
        self.packages.typed.update(cx, |typed, cx| typed.focus(window, cx));
        if self.packages.stale {
            self.read_packages(cx);
        }
    }

    /// Lists what the projects have, and after that what the sources know of it.
    pub(super) fn read_packages(&mut self, cx: &mut Context<Self>) {
        let Some(scan) = &self.scan else { return };
        if scan.solution.is_unreal() {
            self.packages.stale = false;
            return self.set_status("Unreal projects have plugins, not NuGet packages", cx);
        }
        let (solution, prerelease) = (scan.solution.path.clone(), self.packages.prerelease);
        (self.packages.stale, self.packages.reading) = (false, true);
        cx.notify();
        let places = Places::real(self.packages_dir());
        self.packages._read = cx.spawn(async move |this, cx| {
            let sources = cx.background_spawn(async move { sources::read(&places).0 }).await;
            let there = this.update(cx, |this, cx| {
                let on: Vec<_> = sources.into_iter().filter(|one| one.on).map(|one| one.name).collect();
                this.packages.source.take_if(|name| !on.contains(name));
                this.packages.sources = Rc::new(on);
                cx.notify();
            });
            if there.is_err() {
                return;
            }
            let from = solution.clone();
            let read = cx.background_spawn(async move { packages::installed(&from) }).await;
            let known = read.as_ref().map(Vec::clone).unwrap_or_default();
            let listed = this.update(cx, |this, cx| {
                this.packages.unread = read.as_ref().err().map(first_line);
                this.packages.installed = Rc::new(read.unwrap_or_default());
                cx.notify();
            });
            if listed.is_err() {
                return;
            }
            let known = match known.is_empty() {
                true => known,
                false => cx.background_spawn(async move { packages::look_up(known, &solution, prerelease) }).await,
            };
            this.update(cx, |this, cx| {
                this.packages.installed = Rc::new(known);
                this.packages.reading = false;
                cx.notify();
            })
            .ok();
        });
    }

    /// Where `dotnet` looks for `nuget.config`.
    pub(super) fn packages_dir(&self) -> Option<PathBuf> {
        self.scan.as_ref().map(|scan| scan.solution.dir().to_path_buf())
    }

    fn query(&self, text: String, dir: PathBuf) -> Query {
        Query { text, prerelease: self.packages.prerelease, source: self.packages.source.clone(), dir }
    }

    /// Asks the sources again, after another choice of what to look for.
    pub(super) fn look_again(&mut self, cx: &mut Context<Self>) {
        self.search_packages(Duration::ZERO, cx);
        if let Some(id) = self.packages.selected.clone() {
            self.select_package(id, cx);
        }
    }

    pub(super) fn search_packages(&mut self, wait: Duration, cx: &mut Context<Self>) {
        let text = self.packages.typed.read(cx).value().trim().to_string();
        self.packages.unfound = None;
        cx.notify();
        let dir = self.packages_dir().filter(|_| !text.is_empty() && !text.starts_with('-'));
        let Some(dir) = dir else {
            (self.packages.found, self.packages.searching) = (Rc::default(), false);
            self.packages._search = gpui_kit::Task::ready(());
            return;
        };
        let query = self.query(text, dir);
        self.packages.searching = true;
        self.packages._search = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let found = cx.background_spawn(async move { packages::search(&query) }).await;
            this.update(cx, |this, cx| {
                this.packages.searching = false;
                this.packages.unfound = match &found {
                    Ok(found) if found.is_empty() => Some("Nothing found".into()),
                    Ok(_) => None,
                    Err(error) => Some(first_line(error)),
                };
                this.packages.found = Rc::new(found.unwrap_or_default());
                cx.notify();
            })
            .ok();
        });
    }

    pub(super) fn select_package(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(dir) = self.packages_dir() else { return };
        let query = self.query(id.clone(), dir);
        self.packages.selected = Some(id);
        (self.packages.detail, self.packages.version, self.packages.undetailed) = (None, None, None);
        cx.notify();
        self.packages._detail = cx.spawn(async move |this, cx| {
            let read = cx.background_spawn(async move { packages::versions(&query) }).await;
            this.update(cx, |this, cx| {
                match read {
                    Ok((versions, newest)) => this.packages.detail = Some((Rc::new(versions), newest)),
                    Err(error) => this.packages.undetailed = Some(first_line(&error)),
                }
                cx.notify();
            })
            .ok();
        });
    }

    /// Adds a package to projects, or gives it another version there.
    pub(super) fn install_package(
        &mut self,
        id: &str,
        version: &str,
        projects: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let add = |project: &PathBuf| step(&[&"add", project, &"package", &id, &"--version", &version]);
        let steps = projects.iter().map(add).collect();
        self.change_packages(&format!("Installing {id} {version}"), "The package was not installed", steps, window, cx);
    }

    pub(super) fn remove_package(
        &mut self,
        id: &str,
        projects: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let steps = projects.iter().map(|project| step(&[&"remove", project, &"package", &id])).collect();
        self.change_packages(&format!("Removing {id}"), "The package was not removed", steps, window, cx);
    }

    /// Each project that has an older version of a package than there is.
    pub(super) fn outdated(&self) -> Vec<(String, String, PathBuf)> {
        let of = self.packages.of.as_ref();
        let old = self.packages.installed.iter().flat_map(|one| {
            let latest = one.latest.iter();
            latest.flat_map(move |latest| {
                let old = one.uses.iter().filter(move |used| order(latest, &used.version).is_gt());
                old.map(move |used| (one.id.clone(), latest.clone(), used.project.clone()))
            })
        });
        old.filter(|(_, _, project)| of.is_none_or(|of| of == project)).collect()
    }

    pub(super) fn update_packages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.outdated();
        let add = |(id, version, project): &(String, String, PathBuf)| {
            step(&[&"add", project, &"package", id, &"--version", version])
        };
        let steps = old.iter().map(add).collect();
        self.change_packages("Updating packages", "Not all packages were updated", steps, window, cx);
    }

    fn change_packages(
        &mut self,
        doing: &str,
        failed: &'static str,
        steps: Vec<files::Step>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scan) = self.scan.as_ref().filter(|_| !self.packages.working && !steps.is_empty()) else { return };
        // It writes the project files, and would lose what is typed in them.
        let projects: Vec<_> = scan.solution.projects.iter().map(|project| project.path.clone()).collect();
        for index in 0..self.documents.len() {
            let document = &self.documents[index];
            if document.dirty && projects.contains(&document.path) && !self.save_at(index, window, cx) {
                return;
            }
        }
        self.packages.working = true;
        self.dotnet(doing, failed, steps, window, cx, |this, window, cx| {
            this.packages.working = false;
            this.refresh(window, cx);
            this.read_packages(cx);
        });
    }

    fn render_packages_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let projects = self.scan.iter().flat_map(|scan| &scan.solution.projects);
        let projects: Vec<_> = projects.map(|project| (project.name.clone(), project.path.clone())).collect();
        let of = self.packages.of.clone();
        let name = projects.iter().find(|(_, path)| Some(path) == of.as_ref()).map_or("All projects", |(name, _)| name);
        let label = SharedString::from(name.to_string());
        let this = cx.entity();
        let scope = Button::new("packages-of").outline().small().label(label).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                let all = std::iter::once(("All projects".to_string(), None));
                let each = projects.iter().map(|(name, path)| (name.clone(), Some(path.clone())));
                all.chain(each).fold(menu.scrollable(true).max_h(px(420.)), |menu, (name, path)| {
                    let (this, chosen) = (this.clone(), path == of);
                    menu.item(PopupMenuItem::new(name).checked(chosen).on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.packages.of = path.clone();
                            cx.notify();
                        })
                    }))
                })
            },
        );
        let (sources, chosen, this) = (self.packages.sources.clone(), self.packages.source.clone(), cx.entity());
        let label = chosen.clone().unwrap_or_else(|| "All sources".into());
        let source = Button::new("packages-source").outline().small().label(label).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                let all = std::iter::once(("All sources".to_string(), None));
                let each = sources.iter().map(|name| (name.clone(), Some(name.clone())));
                let menu = all.chain(each).fold(menu.scrollable(true).max_h(px(420.)), |menu, (name, source)| {
                    let (this, now) = (this.clone(), source == chosen);
                    menu.item(PopupMenuItem::new(name).checked(now).on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.packages.source = source.clone();
                            this.look_again(cx);
                        })
                    }))
                });
                let this = this.clone();
                menu.separator().item(PopupMenuItem::new("Package Sources…").on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| this.show_settings_page(preferences::NUGET, window, cx))
                }))
            },
        );
        let old = self.outdated().len();
        let doing = match (self.packages.searching, self.packages.reading) {
            (true, _) => "Searching…",
            (_, true) => "Checking versions…",
            _ => "",
        };
        div()
            .flex_none()
            .h(px(34.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(260.)).child(Input::new(&self.packages.typed).small().prefix(icons::SEARCH)))
            .child(scope)
            .child(source)
            .child(Checkbox::new("prerelease").label("Prerelease").checked(self.packages.prerelease).on_click(cx.listener(
                |this, on, _, cx| {
                    this.packages.prerelease = *on;
                    this.read_packages(cx);
                    this.look_again(cx);
                },
            )))
            .child(div().flex_1().min_w_0().truncate().text_color(quiet).child(doing))
            .when(old > 0, |bar| {
                let update = Button::new("update-packages").outline().small().label(format!("Update All ({old})"));
                bar.child(
                    update
                        .disabled(self.packages.working)
                        .on_click(cx.listener(|this, _, window, cx| this.update_packages(window, cx))),
                )
            })
            .child(
                button("packages-refresh", icons::REFRESH, "Refresh")
                    .on_click(cx.listener(|this, _, _, cx| this.read_packages(cx))),
            )
    }

    fn package_lines(&self, cx: &App) -> Vec<Line> {
        let this = &self.packages;
        let typed = this.typed.read(cx).value().trim().to_lowercase();
        let here = |one: &&Installed| {
            one.id.to_lowercase().contains(&typed) && this.of.as_ref().is_none_or(|of| one.of(of).is_some())
        };
        let installed: Vec<_> = this.installed.iter().filter(here).cloned().map(Line::Installed).collect();
        let mut lines = vec![Line::Heading(format!("Installed Packages ({})", installed.len()).into())];
        match &this.unread {
            Some(error) => lines.push(Line::Note(error.clone())),
            None if installed.is_empty() && this.reading => lines.push(Line::Note("Reading…".into())),
            None => lines.extend(installed),
        }
        if !typed.is_empty() {
            let title = format!("Available Packages ({})", this.found.len());
            lines.push(Line::Heading(title.into()));
            lines.extend(this.found.iter().cloned().map(Line::Found));
            lines.extend(this.unfound.clone().map(Line::Note));
        }
        lines
    }

    fn render_package_row(&self, i: usize, line: &Line, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let row = div().w_full().h(px(ROW)).px(px(10.)).flex().items_center().gap(px(8.)).whitespace_nowrap();
        let (id, end, about) = match line {
            Line::Heading(title) => {
                return row.font_weight(FontWeight::SEMIBOLD).child(title.clone()).into_any_element();
            }
            Line::Note(text) => {
                return row.pl(px(22.)).text_color(quiet).child(div().truncate().child(text.clone())).into_any_element();
            }
            Line::Installed(one) => {
                let version = div().flex_none().flex().items_center().gap(px(6.)).child(one.version());
                let newer = one.latest.clone().map(|latest| {
                    div().text_color(look::LINK.rgb()).child(format!("→ {latest}"))
                });
                let risk = (!one.warnings.is_empty()).then_some(icons::WARNING);
                (one.id.clone(), version.children(newer).children(risk), String::new())
            }
            Line::Found(one) => {
                let count = one.downloads.map(|count| {
                    div().text_color(quiet).child(format!("{} downloads", packages::short(count)))
                });
                let version = div().flex_none().flex().gap(px(10.)).children(count).child(one.latest.clone());
                (one.id.clone(), version, one.description.lines().next().unwrap_or_default().to_string())
            }
        };
        let selected = self.packages.selected.as_deref() == Some(&*id);
        let clicked = id.clone();
        row.id(("package", i))
            .debug_selector(|| format!("package-{id}"))
            .pl(px(22.))
            .cursor_pointer()
            .map(|row| match selected {
                true => row.bg(look::TAB.rgb()),
                false => row.hover(|row| row.bg(cx.theme().list_hover)),
            })
            .child(icons::LIBRARY)
            .child(div().flex_none().child(id))
            .child(div().flex_1().min_w_0().truncate().text_color(quiet).child(about))
            .child(end)
            .on_click(cx.listener(move |this, _, _, cx| this.select_package(clicked.clone(), cx)))
            .into_any_element()
    }

    pub(super) fn render_packages(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.scan.is_none() {
            let text = div().size_full().flex().items_center().justify_center().text_sm();
            return text.text_color(cx.theme().muted_foreground).child("Open a solution first").into_any_element();
        }
        let lines = self.package_lines(cx);
        let list = uniform_list(
            "packages",
            lines.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                range.map(|i| this.render_package_row(i, &lines[i], cx)).collect::<Vec<_>>()
            }),
        );
        let list = list.track_scroll(&self.packages.scroll).flex_1().min_h_0();
        div()
            .size_full()
            .flex()
            .text_sm()
            .child(
                div().flex_1().min_w_0().h_full().flex().flex_col().child(self.render_packages_bar(cx)).child(list),
            )
            .child(self.render_package_detail(cx))
            .into_any_element()
    }

    fn render_package_detail(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let panel = div().id("package-detail").flex_none().w(px(440.)).h_full().border_l_1().border_color(look::FRAME.rgb());
        let Some(id) = self.packages.selected.clone() else {
            let text = div().size_full().flex().items_center().justify_center().text_color(quiet);
            return panel.child(text.child("Select a package to see its details"));
        };
        let installed = self.packages.installed(&id);
        let (versions, newest) = match &self.packages.detail {
            Some((versions, newest)) => (versions.clone(), Some(newest)),
            None => Default::default(),
        };
        // A search tells more than asking for the versions does.
        let found = self.packages.found.iter().find(|one| one.id == id);
        let text = |of: fn(&Found) -> &String| {
            found.into_iter().chain(newest).map(of).find(|text| !text.is_empty()).cloned().unwrap_or_default()
        };
        let (owners, about, url) = (text(|one| &one.owners), text(|one| &one.description), text(|one| &one.url));
        // Others wrote it, so it may only lead to a page.
        let url = Some(url).filter(|url| url.starts_with("https://") || url.starts_with("http://"));
        let version = self.packages.version.clone().or_else(|| versions.first().cloned());

        let this = cx.entity();
        let (all, chosen) = (versions.clone(), version.clone());
        let have = installed.map(|one| one.uses.iter().map(|used| used.version.clone()).collect::<Vec<_>>());
        let have = have.unwrap_or_default();
        let pick = Button::new("package-version")
            .outline()
            .small()
            .label(version.clone().unwrap_or("…".into()))
            .disabled(versions.is_empty())
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                all.iter().fold(menu.scrollable(true).max_h(px(420.)), |menu, version| {
                    let label = if have.contains(version) { format!("{version} (installed)") } else { version.clone() };
                    let (this, chosen, version) = (this.clone(), chosen.as_ref() == Some(version), version.clone());
                    menu.item(PopupMenuItem::new(label).checked(chosen).on_click(move |_, _, cx| {
                        this.update(cx, |this, cx| {
                            this.packages.version = Some(version.clone());
                            cx.notify();
                        })
                    }))
                })
            });

        let projects = self.scan.iter().flat_map(|scan| &scan.solution.projects);
        let projects: Vec<_> = projects
            .filter(|project| self.packages.of.as_ref().is_none_or(|of| *of == project.path))
            .map(|project| {
                let used = installed.and_then(|one| one.of(&project.path)).map(|used| used.version.clone());
                (project.name.clone(), project.path.clone(), used)
            })
            .collect();
        let idle = !self.packages.working;
        // What a button for a version does: a sign, a word, and whether it does anything.
        let change = |used: &Option<String>| match (&version, used) {
            (Some(new), Some(old)) => match order(new, old) {
                std::cmp::Ordering::Greater => Some("Update"),
                std::cmp::Ordering::Less => Some("Downgrade"),
                std::cmp::Ordering::Equal => None,
            },
            (Some(_), None) => Some("Install"),
            (None, _) => None,
        };
        let act = |key: SharedString, label: &'static str, to: Vec<PathBuf>, cx: &mut Context<Self>| {
            let (id, version) = (id.clone(), version.clone().unwrap_or_default());
            Button::new(key).outline().xsmall().label(label).disabled(!idle).on_click(cx.listener(
                move |this, _, window, cx| this.install_package(&id, &version, to.clone(), window, cx),
            ))
        };
        let remove = |key: SharedString, label: &'static str, from: Vec<PathBuf>, cx: &mut Context<Self>| {
            let id = id.clone();
            Button::new(key).ghost().xsmall().label(label).disabled(!idle).on_click(cx.listener(
                move |this, _, window, cx| this.remove_package(&id, from.clone(), window, cx),
            ))
        };
        let users: Vec<_> = projects.iter().filter(|(_, _, used)| used.is_some()).map(|(_, path, _)| path.clone()).collect();
        // Those that have it, or all when none does.
        let changed = projects.iter().filter(|(_, _, used)| {
            (used.is_some() || users.is_empty()) && change(used).is_some()
        });
        let changed: Vec<_> = changed.map(|(_, path, _)| path.clone()).collect();
        let several = projects.len() > 1 && (users.is_empty() || users.len() > 1);
        let everywhere = several.then(|| {
            let line = div().flex().items_center().gap(px(6.)).child(div().flex_1().text_color(quiet).child("All projects"));
            line.when(!changed.is_empty(), |line| {
                let label = if users.is_empty() { "Install" } else { "Set Version" };
                line.child(act("install-all".into(), label, changed, cx))
            })
            .when(users.len() > 1, |line| line.child(remove("remove-all".into(), "Remove", users, cx)))
        });
        let mut rows = Vec::new();
        for (at, (name, path, used)) in projects.into_iter().enumerate() {
            let label = change(&used);
            rows.push(
                div()
                    .h(px(ROW))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(icons::PROJECT)
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .children(used.clone().map(|used| div().flex_none().text_color(quiet).child(used)))
                    .children(label.map(|label| act(format!("install-{at}").into(), label, vec![path.clone()], cx)))
                    .children(used.map(|_| remove(format!("remove-{at}").into(), "Remove", vec![path], cx))),
            );
        }
        let warnings = installed.map(|one| one.warnings.clone()).unwrap_or_default().into_iter().enumerate();
        let warnings = warnings.map(|(at, warning)| {
            let link = warning.url.filter(|url| url.starts_with("https://"));
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(icons::WARNING)
                .child(div().min_w_0().child(warning.text))
                .children(link.map(|url| link_to(("advisory", at), "Details", url)))
        });
        panel.overflow_y_scroll().child(
            div()
                .p(px(12.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(id.clone()))
                .when(!owners.is_empty(), |panel| panel.child(div().text_color(quiet).child(format!("by {owners}"))))
                .children(warnings)
                .children(self.packages.undetailed.clone().map(|error| div().text_color(quiet).child(error)))
                .child(div().flex().items_center().gap(px(8.)).child("Version").child(pick))
                .children(everywhere)
                .child(div().flex().flex_col().children(rows))
                .when(!about.is_empty(), |panel| panel.child(div().text_color(quiet).child(about)))
                .children(url.map(|url| div().flex().child(link_to(("package-page", 0), "Project page", url)))),
        )
    }
}

fn link_to(id: (&'static str, usize), label: &'static str, url: String) -> impl IntoElement {
    let link = div().id(id).flex_none().text_color(look::LINK.rgb()).cursor_pointer().child(label);
    link.on_click(move |_, _, cx| cx.open_url(&url))
}
