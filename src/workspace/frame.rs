//! What surrounds the panels: the title bar, the strips at the sides and the status bar.

use super::*;
use crate::{
    icons::{self, Glyph},
    look::Shade,
};

/// How wide the strips with buttons are, and the space between panels.
pub(super) const STRIP: f32 = 41.;
pub(super) const GAP: f32 = 5.;
const BAR: f32 = 43.;
/// How wide a recent solution's name and folder can get.
const RECENT: f32 = 480.;
/// Where the title bar's tint has faded away.
const DARK: f32 = 295.;

/// The tint behind everything, from the left edge on.
const GLOW: [(f32, Shade); 10] = [
    (0., Shade(0x26282c, 0xe9eaee)),
    (40., Shade(0x29312e, 0xe0e8e5)),
    (115., Shade(0x2f4233, 0xd0e3d5)),
    (180., Shade(0x344f37, 0xc3e0c8)),
    (250., Shade(0x334a35, 0xc8e1cd)),
    (340., Shade(0x314434, 0xcee3d3)),
    (450., Shade(0x2e3d32, 0xd5e5da)),
    (600., Shade(0x2a332f, 0xdee7e3)),
    (780., Shade(0x26282c, 0xe9eaee)),
    (781., Shade(0x26282c, 0xe9eaee)),
];

pub(super) fn glow() -> impl IntoElement {
    let pieces = GLOW.windows(2).map(|ends| {
        let [(from, left), (to, right)] = [ends[0], ends[1]];
        let fade = linear_gradient(
            90.,
            linear_color_stop(left.rgb(), 0.),
            linear_color_stop(right.rgb(), 1.),
        );
        div().absolute().top_0().left(px(from)).w(px(to - from)).h(px(DARK)).bg(fade)
    });
    // Pieces can end inside a pixel, where the ground would shine through as a line.
    let joins = GLOW.map(|(at, color)| {
        div().absolute().top_0().left(px(at - 2.)).w(px(4.)).h(px(DARK)).bg(color.rgb())
    });
    let frame = Hsla::from(look::FRAME.rgb());
    let fade = linear_gradient(
        180.,
        linear_color_stop(frame.opacity(0.1), 0.),
        linear_color_stop(frame, 1.),
    );
    let below = div().absolute().top(px(BAR)).left_0().w(px(GLOW[9].0 + 2.)).h(px(DARK - BAR + 1.)).bg(fade);
    div().absolute().inset_0().overflow_hidden().children(joins).children(pieces).child(below)
}

/// A square button of `size` with a coloured icon.
pub(super) fn tool(
    id: impl Into<ElementId>,
    icon: Glyph,
    size: f32,
    tooltip: impl Into<SharedString>,
    ready: bool,
) -> Button {
    let icon = icon.into_element().when(!ready, |icon| icon.opacity(0.35));
    square(id, size, tooltip).disabled(!ready).child(icon)
}

fn square(id: impl Into<ElementId>, size: f32, tooltip: impl Into<SharedString>) -> Button {
    Button::new(id).ghost().size(px(size)).p_0().rounded(px(6.)).tooltip(tooltip)
}

/// A filled button of the title bar, there while something runs.
fn filled(id: &'static str, icon: Glyph, color: Shade, tooltip: impl Into<SharedString>) -> Stateful<Div> {
    let tooltip = tooltip.into();
    div()
        .id(id)
        .flex_none()
        .size(px(30.))
        .mx(px(-1.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .bg(color.rgb())
        .hover(|button| button.opacity(0.85))
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx))
        .child(icon.tinted(white()))
}

pub(super) fn line(height: f32) -> Div {
    div().flex_none().w(px(1.)).h(px(height)).bg(look::LINE.rgb())
}

/// Up to two letters that stand for a solution.
fn initials(name: &str) -> String {
    let words = name.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty());
    let firsts: String = words.filter_map(|word| word.chars().next()).take(2).collect();
    let letters = match firsts.chars().count() {
        2 => firsts,
        _ => {
            let capitals: String = name.chars().filter(|c| c.is_uppercase()).take(2).collect();
            if capitals.chars().count() == 2 { capitals } else { name.chars().take(2).collect() }
        }
    };
    letters.to_uppercase()
}

impl Workspace {
    pub(super) fn render_title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let running = !self.stoppable().is_empty();
        let idle = self.scan.is_some() && !self.busy();
        let startup = self.configurations.chosen().map(|one| one.name.clone());
        let configurations = self.configurations.all().iter().enumerate();
        let configurations: Vec<(String, bool)> =
            configurations.map(|(at, one)| (one.name.clone(), self.configurations.is_chosen(at))).collect();
        let session = self.debugger.session.as_ref();
        let stopped = session.is_some_and(|session| session.stopped);
        let starts = idle && self.configurations.chosen().is_some();
        let debugs = if session.is_some() { stopped } else { starts };
        let loaded = self.scan.is_some();

        let solution = self.scan.as_ref().map(|scan| scan.solution.name.clone());
        let badge = solution.as_deref().map(|name| {
            div()
                .flex_none()
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .bg(linear_gradient(
                    45.,
                    linear_color_stop(rgb(0x3f9182), 0.),
                    linear_color_stop(rgb(0x5aaa69), 1.),
                ))
                .text_size(px(10.))
                .font_weight(FontWeight::BOLD)
                .text_color(white())
                .child(initials(name))
        });
        let name = Button::new("open")
            .ghost()
            .h(px(30.))
            .px(px(6.))
            .rounded(px(6.))
            .tooltip(keymap::tip("Open solution", &OpenSolution, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_sm()
                    .children(badge)
                    .child(solution.unwrap_or_else(|| "RiderCraft".into()))
                    .child(icons::CHEVRON_DOWN.into_element().ml(px(-4.))),
            )
            .dropdown_menu({
                let this = this.clone();
                let others = self.recent.others();
                move |menu, _, _| {
                    let menu = menu
                        .menu("New Solution…", Box::new(NewSolution))
                        .menu("Open…", Box::new(OpenSolution));
                    if others.is_empty() {
                        return menu;
                    }
                    let menu = menu.max_w(px(RECENT + 40.)).separator().label("Recent Solutions");
                    others.iter().fold(menu, |menu, path| {
                        let (this, path) = (this.clone(), path.clone());
                        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                        let folder = path.parent().unwrap_or(&path).display().to_string();
                        let item = PopupMenuItem::element(move |_, cx| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .max_w(px(RECENT))
                                .overflow_hidden()
                                .child(div().flex_none().max_w(px(RECENT * 0.6)).truncate().child(name.clone()))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(folder.clone()),
                                )
                        });
                        menu.item(item.on_click(move |_, _, cx| {
                            this.update(cx, |this, cx| this.load(path.clone(), cx))
                        }))
                    })
                }
            });
        let left = div()
            .flex()
            .items_center()
            .child(div().ml(px(10.)).child(img(look::LOGO).size(px(20.)).flex_none()))
            .child(
                tool("menu", icons::MENU, 30., "Main menu", true).ml(px(14.)).dropdown_menu(move |menu, _, cx| {
                    let menu = menu.menu("New solution…", Box::new(NewSolution))
                        .menu("Open solution…", Box::new(OpenSolution))
                        .menu("New scratch file…", Box::new(NewScratch))
                        .menu_with_disabled("Search everywhere", Box::new(SearchEverywhere), !loaded)
                        .menu("Find action…", Box::new(FindAction))
                        .menu_with_disabled("Recent files", Box::new(RecentFiles), !loaded)
                        .menu_with_disabled("Find in files", Box::new(FindInFiles), !loaded)
                        .menu("Save all", Box::new(SaveAll))
                        .separator()
                        .menu_with_disabled("Build", Box::new(Build), !idle)
                        .menu_with_disabled("Run", Box::new(Run), !starts)
                        .menu_with_disabled("Debug", Box::new(Debug), !debugs)
                        .menu_with_disabled("Run all tests", Box::new(Test), !idle)
                        .menu_with_disabled("Edit configurations…", Box::new(EditConfigurations), !loaded)
                        .menu("Attach to process…", Box::new(AttachToProcess))
                        .menu_with_disabled("Manage NuGet packages", Box::new(ShowPackages), !loaded)
                        .menu("HTTP client", Box::new(ShowHttp))
                        .menu("Database", Box::new(ShowDatabase))
                        .menu("Docker", Box::new(ShowDocker))
                        .menu("Publish…", Box::new(PublishProject))
                        .menu_with_disabled("Stop", Box::new(Stop), !running)
                        .separator()
                        .menu("Settings…", Box::new(ShowSettings));
                    plugins::menu(menu, cx)
                }),
            )
            .child(
                tool("back", icons::BACK, 30., keymap::tip("Back", &Back, cx), self.trail.can(false))
                    .ml(px(9.))
                    .on_click(cx.listener(|this, _, w, cx| this.walk(false, w, cx))),
            )
            .child(
                tool("forward", icons::FORWARD, 30., keymap::tip("Forward", &Forward, cx), self.trail.can(true))
                    .ml(px(10.))
                    .on_click(cx.listener(|this, _, w, cx| this.walk(true, w, cx))),
            )
            .child(div().ml(px(14.)).child(name))
            .children(self.render_branch(cx).map(|branch| div().ml(px(4.)).child(branch)));

        let build = div()
            .flex()
            .items_center()
            .child(
                tool("build", icons::BUILD, 28., keymap::tip("Build", &Build, cx), idle)
                    .on_click(cx.listener(|this, _, w, cx| this.start(Task::Build, w, cx))),
            )
            .child(line(20.).ml(px(5.)))
            .child(
                tool("build-more", icons::CHEVRON_DOWN, 20., "Build and test", loaded).ml(px(5.)).dropdown_menu(
                    move |menu, _, _| {
                        menu.menu_with_disabled("Build solution", Box::new(Build), !idle)
                            .menu_with_disabled("Rebuild solution", Box::new(RebuildSolution), !idle)
                            .menu_with_disabled("Clean solution", Box::new(CleanSolution), !idle)
                            .menu_with_disabled("Build this project", Box::new(BuildProject), !idle)
                            .separator()
                            .menu_with_disabled("Run all tests", Box::new(Test), !idle)
                    },
                ),
            );
        let startup = startup.map(|name| {
            let icon = self.icon_of(&name);
            Button::new("startup")
                .ghost()
                .h(px(28.))
                .pl(px(9.))
                .pr(px(8.))
                .rounded(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_sm()
                        .child(icon.into_element().mr(px(2.)))
                        .child(name)
                        .child(icons::CHEVRON_DOWN.into_element().ml(px(-5.)).mr(px(-4.))),
                )
                .dropdown_menu(move |menu, _, _| {
                    let menu = configurations.iter().enumerate().fold(menu, |menu, (index, (name, chosen))| {
                        let this = this.clone();
                        menu.item(PopupMenuItem::new(name.clone()).checked(*chosen).on_click(move |_, _, cx| {
                            this.update(cx, |this, cx| {
                                this.configurations.choose(index);
                                cx.notify();
                            })
                        }))
                    });
                    menu.separator().menu("Edit Configurations…", Box::new(EditConfigurations))
                })
        });
        let go = match session {
            Some(_) => tool("resume", icons::RESUME_OUTLINED, 28., keymap::tip("Resume", &Debug, cx), stopped)
                .on_click(cx.listener(|this, _, _, cx| this.go("continue", cx))),
            None => tool("run", icons::RUN, 28., keymap::tip("Run", &Run, cx), starts)
                .on_click(cx.listener(|this, _, w, cx| this.start(Task::Run, w, cx))),
        };
        let restarts = session.is_some_and(|session| !session.lets_go && !session.tests);
        let debug = if restarts {
            filled("restart-debug", icons::RESTART_DEBUG_FILLED, look::GO, "Debug again")
                .on_click(cx.listener(|this, _, w, cx| this.debug_again(w, cx)))
                .into_any_element()
        } else {
            tool("debug", icons::DEBUG, 28., keymap::tip("Debug", &Debug, cx), debugs)
                .on_click(cx.listener(|this, _, w, cx| this.debug(&Debug, w, cx)))
                .into_any_element()
        };
        let stop = running.then(|| {
            let detaches = session.is_some_and(|session| session.lets_go);
            let tooltip = if detaches { keymap::tip("Detach", &Stop, cx) } else { keymap::tip("Stop", &Stop, cx) };
            filled("stop", icons::STOP_FILLED, look::HALT, tooltip)
                .on_click(cx.listener(|this, _, w, cx| this.stop(&Stop, w, cx)))
        });
        let right = div()
            .flex()
            .items_center()
            .child(build)
            .child(div().ml(px(16.)).children(startup))
            .child(
                div().ml(px(7.)).flex().items_center().gap(px(6.)).child(go).child(debug).children(stop).child(
                    tool("run-more", icons::MORE, 28., "More", loaded).dropdown_menu(move |menu, _, _| {
                        menu.menu_with_disabled("Run", Box::new(Run), !starts)
                            .menu_with_disabled("Run with coverage", Box::new(RunWithCoverage), !starts)
                            .menu_with_disabled("Run all tests with coverage", Box::new(CoverTests), !idle)
                            .menu("Open coverage results…", Box::new(OpenCoverage))
                            .menu_with_disabled("Run with profiler", Box::new(RunWithProfiler), !starts)
                            .menu("Profile process…", Box::new(ProfileProcess))
                            .menu("Take memory snapshot…", Box::new(TakeSnapshot))
                            .menu("Open profile…", Box::new(OpenProfile))
                            .separator()
                            .menu("Attach to process…", Box::new(AttachToProcess))
                            .menu_with_disabled("Run all tests", Box::new(Test), !idle)
                    }),
                ),
            )
            .child(
                tool("search", icons::SEARCH_LARGE, 30., keymap::tip("Search everywhere", &SearchEverywhere, cx), loaded)
                    .ml(px(if running { 24. } else { 58. }))
                    .mr(px(10.))
                    .on_click(cx.listener(|this, _, w, cx| this.search(Sort::All, w, cx))),
            )
            .child(
                tool("settings", icons::SETTINGS, 30., keymap::tip("Settings", &ShowSettings, cx), true)
                    .mr(px(9.))
                    .on_click(cx.listener(|this, _, w, cx| this.show_settings(&ShowSettings, w, cx))),
            )
            .children(controls(window, cx));
        TitleBar::new()
            .window_controls(false)
            .h(px(BAR))
            .when(!cfg!(target_os = "macos"), |bar| bar.pl_0())
            .border_b_0()
            .bg(transparent_black())
            .child(left)
            .child(right)
    }

    /// The buttons at the left edge that show and hide each panel.
    pub(super) fn render_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        strip()
            .pt(px(3.))
            .child(
                self.toggle_left("toggle-explorer", icons::SOLUTION_WINDOW, "Solution", Left::Explorer, cx),
            )
            .child(self.toggle_left("toggle-commit", icons::COMMIT_WINDOW, "Commit", Left::Commit, cx))
            .child(div().flex_none().w(px(24.)).h(px(1.)).bg(look::LINE.rgb()))
            .child(div().flex_1())
            .child(self.toggle("toggle-debug", icons::DEBUG_WINDOW, "Debug".into(), Panel::Debug, cx))
            .child(self.toggle("toggle-run", icons::RUN_WINDOW, "Run".into(), Panel::Run, cx))
            .child(self.toggle("toggle-output", icons::BUILD, "Output".into(), Panel::Output, cx))
            .child(self.toggle(
                "toggle-terminal",
                icons::TERMINAL_WINDOW,
                keymap::tip("Terminal", &ShowTerminal, cx),
                Panel::Terminal,
                cx,
            ))
            .child(self.toggle("toggle-packages", icons::PACKAGES_WINDOW, "NuGet".into(), Panel::Packages, cx))
            .children((self.panel == Some(Panel::Coverage) || !self.coverage.rows.is_empty()).then(|| {
                self.toggle("toggle-coverage", icons::COVERAGE_WINDOW, "Coverage".into(), Panel::Coverage, cx)
            }))
            .children((self.panel == Some(Panel::Profiler) || self.has_profile()).then(|| {
                self.toggle("toggle-profiler", icons::PROFILER_WINDOW, "Profiler".into(), Panel::Profiler, cx)
            }))
            .children((self.panel == Some(Panel::Http) || !self.http.history.is_empty()).then(|| {
                self.toggle("toggle-http", icons::HTTP_WINDOW, "HTTP Client".into(), Panel::Http, cx)
            }))
            .children((self.panel == Some(Panel::Hierarchy) || self.hierarchy.is_some()).then(|| {
                self.toggle("toggle-hierarchy", icons::STRUCTURE, "Hierarchy".into(), Panel::Hierarchy, cx)
            }))
            .children((self.panel == Some(Panel::Bookmarks) || !self.bookmarks.is_empty()).then(|| {
                self.toggle("toggle-bookmarks", icons::BOOKMARKS_WINDOW, "Bookmarks".into(), Panel::Bookmarks, cx)
            }))
            .children((self.panel == Some(Panel::Versions)).then(|| {
                self.toggle("toggle-versions", icons::VERSIONS_WINDOW, "Local History".into(), Panel::Versions, cx)
            }))
            .children((!self.plugins.pages.is_empty()).then(|| {
                self.toggle("toggle-plugins", icons::PLUGINS_WINDOW, "Plugins".into(), Panel::Plugins, cx)
            }))
            .child(self.toggle("toggle-problems", icons::PROBLEMS_WINDOW, "Problems".into(), Panel::Problems, cx))
            .child(self.toggle("toggle-git", icons::GIT_WINDOW, keymap::tip("Git", &ShowLog, cx), Panel::Git, cx))
    }

    pub(super) fn render_right_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        strip()
            .w(px(40.))
            .child(self.render_bell(cx))
            .child(div().flex_1())
            .child(self.toggle("toggle-tests", icons::TESTS_WINDOW, "Unit tests".into(), Panel::Tests, cx))
            .child(self.toggle("toggle-find", icons::FIND_WINDOW, "Find in files".into(), Panel::Find, cx))
            .child(self.toggle("toggle-database", icons::DATABASE_WINDOW, "Database".into(), Panel::Database, cx))
            .child(self.toggle("toggle-docker", icons::DOCKER_WINDOW, "Docker".into(), Panel::Docker, cx))
            .children((self.panel == Some(Panel::Unreal) || self.is_game()).then(|| {
                self.toggle("toggle-unreal", icons::UNREAL_WINDOW, "Unreal".into(), Panel::Unreal, cx)
            }))
    }

    fn render_bell(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shown = self.notices.open;
        let bell = strip_button("toggle-notices", icons::NOTICES_WINDOW, "Notifications", shown)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_notices(cx)));
        let dot = self.notices.unread.then(|| {
            div().absolute().top(px(3.)).right(px(3.)).size(px(6.)).rounded_full().bg(look::CHOSEN.rgb())
        });
        div().flex_none().relative().child(bell).children(dot)
    }

    fn toggle_left(
        &self,
        id: &'static str,
        icon: Glyph,
        tooltip: &'static str,
        left: Left,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let shown = self.left == Some(left);
        strip_button(id, icon, tooltip, shown).on_click(cx.listener(move |this, _, window, cx| {
            match (shown, left) {
                (true, _) => this.left = None,
                (false, Left::Commit) => this.show_commit(&ShowCommit, window, cx),
                (false, left) => this.left = Some(left),
            }
            cx.notify();
        }))
    }

    fn toggle(
        &self,
        id: &'static str,
        icon: Glyph,
        tooltip: SharedString,
        panel: Panel,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let shown = self.panel == Some(panel) || (panel == Panel::Find && self.panel == Some(Panel::Usages));
        let live = match panel {
            Panel::Debug => self.debugger.session.is_some(),
            Panel::Run => self.runs.live().next().is_some(),
            Panel::Unreal => self.unreal.link.is_some(),
            _ => false,
        };
        let button = match shown {
            true => square(id, 30., tooltip).selected(true).bg(look::CHOSEN.rgb()).child(icon.tinted(look::ON.rgb())),
            false => strip_button(id, icon, tooltip, false),
        };
        let button = button
            .on_click(cx.listener(move |this, _, window, cx| {
                this.panel = if shown { None } else { Some(panel) };
                if this.panel == Some(Panel::Docker) {
                    this.show_docker(&ShowDocker, window, cx);
                }
                if this.panel == Some(Panel::Unreal) {
                    this.show_unreal(&ShowUnreal, window, cx);
                }
                if this.panel == Some(Panel::Terminal) {
                    this.show_terminal(&ShowTerminal, window, cx);
                }
                if this.panel == Some(Panel::Git) {
                    this.read_log(cx);
                }
                if this.panel == Some(Panel::Packages) && this.packages.stale {
                    this.read_packages(cx);
                }
                cx.notify();
            }));
        let dot = live.then(|| {
            div().absolute().top(px(3.)).right(px(3.)).size(px(6.)).rounded_full().bg(look::LIVE.rgb())
        });
        div().flex_none().relative().child(button).children(dot)
    }

    pub(super) fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let document = self.documents.get(self.active);
        let place = document.map(|document| {
            let at = document.editor.read(cx).cursor_position();
            let ending = if document.format.crlf { "CRLF" } else { "LF" };
            let lock = if document.generated() { icons::LOCKED } else { icons::UNLOCKED };
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(16.))
                .child(format!("{}:{}", at.line + 1, at.character + 1))
                .child(ending)
                .child("UTF-8")
                .child(div().flex().items_center().gap(px(4.)).child(icons::INDENT).child("4 spaces"))
                .child(lock)
        });
        let statuses = [&self.server_status, &self.fsharp_status, &self.cpp_status];
        let statuses = statuses.into_iter().filter(|status| !status.is_empty());
        let statuses = statuses.map(|status| status.as_ref()).collect::<Vec<_>>().join("\n");
        let ready = (!statuses.is_empty()).then(|| {
            div()
                .id("server")
                .flex_none()
                .child(icons::READY)
                .tooltip({
                    let status = SharedString::from(statuses);
                    move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(status.clone()).build(window, cx)
                    }
                })
        });
        div()
            .flex_none()
            .h(px(31.))
            .flex()
            .items_center()
            .gap(px(16.))
            .pl(px(14.))
            .pr(px(48.))
            .text_sm()
            .text_color(look::STATUS.rgb())
            .whitespace_nowrap()
            .children(Settings::of(cx).breadcrumb.then(|| self.render_breadcrumb(cx)))
            .child(div().flex_1().min_w_0().flex().justify_end().child(div().truncate().child(self.status.clone())))
            .children(self.render_errors(cx))
            .children(ready)
            .children(place)
    }

    fn render_breadcrumb(&self, cx: &App) -> impl IntoElement + use<> {
        let parts = self.breadcrumb();
        let row = div().flex_none().flex().items_center().gap(px(4.));
        let row = parts.into_iter().enumerate().fold(row, |row, (i, part)| {
            row.when(i > 0, |row| row.child(icons::CHEVRON_RIGHT)).child(part)
        });
        let around = self.documents.get(self.active).map(|document| {
            document.page.around(document.editor.read(cx).cursor_position().line as usize)
        });
        around.unwrap_or_default().into_iter().fold(row, |row, (icon, name)| {
            let part = div().flex().items_center().gap(px(5.)).child(icon).child(name);
            row.child(icons::CHEVRON_RIGHT).child(part)
        })
    }

    /// Where the open file sits: solution, folders, project, path.
    pub(super) fn breadcrumb(&self) -> Vec<String> {
        let Some(Scan { solution, .. }) = &self.scan else {
            return Vec::new();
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
                    parts.extend(inside.iter().map(|part| part.to_string_lossy().into_owned()));
                }
                None if let Some(inside) = self.engine.parts(&document.path) => parts.extend(inside),
                None if document.generated() => parts = vec![format!("{} (read-only)", document.name())],
                None => parts = vec![document.path.display().to_string()],
            }
        }
        parts
    }
}

fn strip() -> Div {
    div().flex_none().w(px(STRIP)).h_full().flex().flex_col().items_center().gap(px(10.)).pb(px(3.))
}

fn strip_button(id: &'static str, icon: Glyph, tooltip: impl Into<SharedString>, shown: bool) -> Button {
    tool(id, icon, 30., tooltip, true).selected(shown).when(shown, |button| button.bg(look::PRESSED.rgb()))
}

/// Minimize, maximize and close, where the system does not draw them.
fn controls(window: &Window, cx: &mut Context<Workspace>) -> Option<impl IntoElement + use<>> {
    let ours = match window.window_decorations() {
        Decorations::Client { .. } => true,
        Decorations::Server => cfg!(windows),
    };
    if cfg!(target_os = "macos") || !ours {
        return None;
    }
    let middle = if window.is_maximized() { icons::UNMAXIMIZE } else { icons::MAXIMIZE };
    let buttons = [
        ("minimize", icons::MINIMIZE, WindowControlArea::Min),
        ("maximize", middle, WindowControlArea::Max),
        ("close", icons::CLOSE_WINDOW, WindowControlArea::Close),
    ];
    // What they are in is only as high as its other buttons. It also moves the
    // window, which would come before these if they did not cover it.
    Some(div().occlude().flex_none().h(px(BAR)).flex().children(buttons.map(|(id, icon, area)| {
        let hover = if id == "close" { rgb(0xc42b1c) } else { Shade(0xffffff18, 0x00000012).rgba() };
        div()
            .id(id)
            .w(px(47.))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .hover(|button| button.bg(hover))
            .child(icon)
            .map(|button| match cfg!(windows) {
                // The system presses these itself.
                true => button.window_control_area(area),
                false => button
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, window, cx| match id {
                        "minimize" => window.minimize_window(),
                        "maximize" => window.zoom_window(),
                        _ if this.may_close(window, cx) => window.remove_window(),
                        _ => {}
                    })),
            })
    })))
}
