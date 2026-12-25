//! The Unreal editor that runs: playing the game in it, Live Coding,
//! Blueprints, and the log.

use std::{rc::Rc, sync::Arc, time::Duration};

use futures::StreamExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::Button,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use lsp_types::Position;
use serde_json::{Value, json};

use super::{Panel, Scan, Workspace, chosen_tab, frame};
use crate::{
    debug::Launch,
    icons, look, unreal,
    unreal_link::{self, Link, Listener, Mode, Play, Told},
    unreal_log::{self, Follower, Leads, Level, Line},
};

actions!([ShowUnreal, PlayGame, PauseGame, CompileLive, OpenBlueprint]);

/// How often the log is read while it is shown.
const EVERY: Duration = Duration::from_millis(400);

pub(super) struct UnrealEditor {
    /// The project whose editor this is.
    project: Option<std::path::PathBuf>,
    window: AnyWindowHandle,
    /// Editors that are started connect to this.
    pub listener: Option<Arc<Listener>>,
    pub link: Option<Link>,
    /// Which of those that came it is.
    number: u64,
    pub playing: bool,
    pub paused: bool,
    play: Play,
    log: Follower,
    lines: Vec<Line>,
    /// Those the filter lets through, by their place.
    shown: Rc<Vec<usize>>,
    least: Level,
    filter: Entity<InputState>,
    scroll: UniformListScrollHandle,
    /// Whether Live Coding was asked for, and has not said how it went.
    compiling: bool,
    _filtered: Subscription,
    _told: Option<gpui_kit::Task<()>>,
    _read: Option<gpui_kit::Task<()>>,
}

impl UnrealEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter: words, -without"));
        let _filtered = cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter_log(cx);
            }
        });
        Self {
            project: None,
            window: window.window_handle(),
            listener: None,
            link: None,
            number: 0,
            playing: false,
            paused: false,
            play: Play::default(),
            log: Follower::default(),
            lines: Vec::new(),
            shown: Rc::default(),
            least: Level::default(),
            filter,
            scroll: UniformListScrollHandle::new(),
            compiling: false,
            _filtered,
            _told: None,
            _read: None,
        }
    }

    fn went(&mut self) {
        (self.link, self.playing, self.paused, self.compiling) = (None, false, false, false);
    }
}

/// Has an Unreal editor that is started connect to RiderCraft. It starts
/// without the link too.
pub(super) fn invite(listener: Option<&Listener>, launch: &mut Launch) {
    if let Some(listener) = listener.filter(|_| launch.native)
        && let Err(error) = listener.invite(launch)
    {
        log::warn!("no link with the Unreal editor: {error:#}");
    }
}

impl Workspace {
    pub(super) fn is_game(&self) -> bool {
        self.unreal.project.is_some()
    }

    /// Waits for the editor of the project, if it is one of Unreal.
    pub(super) fn watch_editor(&mut self, scan: &Scan, cx: &mut Context<Self>) {
        let project = scan.solution.is_unreal().then(|| scan.solution.path.clone());
        if self.unreal.project == project {
            return;
        }
        let unreal = &mut self.unreal;
        unreal.went();
        (unreal.listener, unreal._told, unreal.lines, unreal.shown) = Default::default();
        unreal.log = project.as_deref().map(Follower::new).unwrap_or_default();
        unreal.project = project;
        if unreal.project.is_none() {
            return;
        }
        let (listener, mut told) = match Listener::new() {
            Ok(listener) => listener,
            Err(error) => return log::warn!("no link with the Unreal editor: {error:#}"),
        };
        unreal.listener = Some(Arc::new(listener));
        unreal._told = Some(cx.spawn(async move |this, cx| {
            while let Some((number, told)) = told.next().await {
                if this.update(cx, |this, cx| this.editor_told(number, told, cx)).is_err() {
                    return;
                }
            }
        }));
    }

    fn editor_told(&mut self, number: u64, told: Told, cx: &mut Context<Self>) {
        let unreal = &mut self.unreal;
        match told {
            Told::Came(link) => {
                unreal.went();
                (unreal.link, unreal.number) = (Some(link), number);
            }
            _ if unreal.number != number => return,
            Told::Plays { on, paused } => (unreal.playing, unreal.paused) = (on, paused),
            Told::Went => unreal.went(),
            Told::Show(name) => self.show_class(name, cx),
        }
        cx.notify();
    }

    /// Shows a C++ class that was chosen in the editor.
    fn show_class(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(project) = self.unreal.project.clone() else { return };
        self.set_status(format!("Looking for {name}…"), cx);
        let find = cx.background_spawn({
            let name = name.clone();
            async move { unreal::class(&project, &name) }
        });
        let window = self.unreal.window;
        cx.spawn(async move |this, cx| {
            let found = find.await;
            window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| match found {
                    Some((path, line)) => {
                        this.set_status("", cx);
                        this.open_file(&path, Some(Position::new(line - 1, 0)), window, cx);
                        window.activate_window();
                    }
                    None => this.set_status(format!("There is no C++ class {name}"), cx),
                })
            })
        })
        .detach();
    }

    /// Has the editor do something, and goes on with its answer.
    fn ask_editor(
        &mut self,
        what: &str,
        with: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Value, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(link) = &self.unreal.link else {
            return self.set_status("No Unreal editor is linked: start it with Run or Debug", cx);
        };
        // It does nothing then, not even answer.
        if self.debugger.session.as_ref().is_some_and(|session| session.native && session.stopped) {
            return self.set_status("The Unreal editor stands still in the debugger", cx);
        }
        let answer = link.ask(what, with);
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(answer) => then(this, answer, window, cx),
                Err(error) => this.set_status(format!("Unreal: {error:#}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Plays the game in the editor, or stops it.
    pub(super) fn play_game(&mut self, _: &PlayGame, window: &mut Window, cx: &mut Context<Self>) {
        let (what, with) = match self.unreal.playing {
            true => ("stop", json!({})),
            false => ("play", self.unreal.play.ask()),
        };
        self.ask_editor(what, with, window, cx, |_, _, _, _| {});
    }

    pub(super) fn pause_game(&mut self, _: &PauseGame, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_editor("pause", json!({ "on": !self.unreal.paused }), window, cx, |_, _, _, _| {});
    }

    /// Puts changes of the code in the editor while it runs.
    pub(super) fn compile_live(&mut self, _: &CompileLive, window: &mut Window, cx: &mut Context<Self>) {
        if self.unreal.link.is_none() || !self.save_dirty(window, cx) {
            return self.ask_editor("compile", json!({}), window, cx, |_, _, _, _| {});
        }
        self.show_unreal(&ShowUnreal, window, cx);
        self.ask_editor("compile", json!({}), window, cx, |this, _, _, cx| {
            this.unreal.compiling = true;
            this.set_status("Live Coding…", cx);
        });
    }

    pub(super) fn open_blueprint(&mut self, _: &OpenBlueprint, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_editor("blueprints", json!({}), window, cx, |this, answer, window, cx| {
            let all = unreal_link::blueprints(&answer);
            if all.is_empty() {
                return this.set_status("The project has no Blueprints", cx);
            }
            let label = |one: &unreal_link::Blueprint| {
                let (folder, name) = one.path.rsplit_once('/').unwrap_or(("", &one.path));
                (icons::UNREAL, format!("{name} : {}   {folder}", one.parent).into())
            };
            let labels = all.iter().map(label).collect();
            this.choose("Open a Blueprint: its name, folder or parent", labels, window, cx, move |this, at, window, cx| {
                this.open_asset(all[at].path.clone(), window, cx);
            });
        });
    }

    fn open_asset(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let said = format!("{path} is open in the Unreal editor");
        self.ask_editor("open", json!({ "path": path }), window, cx, |this, _, _, cx| this.set_status(said, cx));
    }

    // The log

    pub(super) fn show_unreal(&mut self, _: &ShowUnreal, _: &mut Window, cx: &mut Context<Self>) {
        self.show_panel(Panel::Unreal, cx);
        self.unreal._read = Some(cx.spawn(async move |this, cx| {
            loop {
                let seen = this.update(cx, |this, cx| {
                    this.read_unreal_log(cx);
                    this.panel == Some(Panel::Unreal)
                });
                if !seen.unwrap_or(false) {
                    return;
                }
                cx.background_executor().timer(EVERY).await;
            }
        }));
    }

    fn read_unreal_log(&mut self, cx: &mut Context<Self>) {
        let news = self.unreal.log.read();
        if news.anew {
            self.unreal.lines.clear();
            self.filter_log(cx);
        }
        if news.lines.is_empty() {
            return;
        }
        if self.unreal.compiling
            && let Some(said) = news.lines.iter().rev().find_map(|line| line.text.split_once("Live coding ")?.1.into())
        {
            self.unreal.compiling = false;
            self.set_status(format!("Live Coding {said}"), cx);
        }
        let typed = self.unreal.filter.read(cx).value().to_lowercase();
        let unreal = &mut self.unreal;
        // Whoever reads further up stays there.
        let follows = unreal.scroll.is_scrolled_to_end().unwrap_or(true);
        let first = unreal.lines.len();
        unreal.lines.extend(news.lines);
        let new = (first..unreal.lines.len()).filter(|at| unreal_log::fits(&unreal.lines[*at], unreal.least, &typed));
        Rc::make_mut(&mut unreal.shown).extend(new);
        if follows && !unreal.shown.is_empty() {
            unreal.scroll.scroll_to_item(unreal.shown.len() - 1, ScrollStrategy::Bottom);
        }
        cx.notify();
    }

    fn filter_log(&mut self, cx: &mut Context<Self>) {
        let typed = self.unreal.filter.read(cx).value().to_lowercase();
        let unreal = &mut self.unreal;
        let fits = |at: &usize| unreal_log::fits(&unreal.lines[*at], unreal.least, &typed);
        unreal.shown = Rc::new((0..unreal.lines.len()).filter(fits).collect());
        unreal.scroll.scroll_to_item(unreal.shown.len().max(1) - 1, ScrollStrategy::Bottom);
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn unreal_lines(&self) -> Vec<&str> {
        self.unreal.shown.iter().map(|at| &*self.unreal.lines[*at].text).collect()
    }

    pub(super) fn render_unreal(&self, cx: &mut Context<Self>) -> AnyElement {
        let unreal = &self.unreal;
        let (linked, quiet) = (unreal.link.is_some(), cx.theme().muted_foreground);
        let (icon, tip) = match unreal.playing {
            true => (icons::STOP_FILLED, "Stop playing"),
            false => (icons::RUN, "Play in the editor"),
        };
        let pause = match unreal.paused {
            true => (icons::RESUME, "Go on"),
            false => (icons::PAUSE, "Pause the game"),
        };
        let levels = [("All", Level::Message), ("Warnings", Level::Warning), ("Errors", Level::Error)].map(|(name, level)| {
            chosen_tab(unreal.least == level).id(name).debug_selector(move || format!("unreal-{name}")).px(px(8.)).cursor_pointer().child(name).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.unreal.least = level;
                    this.filter_log(cx);
                }),
            )
        });
        let state = match (linked, unreal.playing, unreal.paused) {
            (false, ..) => "No editor is linked: start it with Run or Debug",
            (_, true, true) => "Paused",
            (_, true, false) => "Playing",
            _ => "Linked",
        };
        let tool = |id: &'static str, icon, tip: &'static str, ready| {
            frame::tool(id, icon, 24., tip, ready).debug_selector(move || id.into())
        };
        let bar = div()
            .flex_none()
            .h(px(34.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(4.))
            .child(tool("unreal-play", icon, tip, linked).on_click(cx.listener(|this, _, w, cx| this.play_game(&PlayGame, w, cx))))
            .child(
                tool("unreal-pause", pause.0, pause.1, unreal.playing)
                    .on_click(cx.listener(|this, _, w, cx| this.pause_game(&PauseGame, w, cx))),
            )
            .child(self.render_play(cx))
            .child(
                tool("unreal-live", icons::BUILD_STEP, "Live Coding (Ctrl+Alt+F11)", linked)
                    .on_click(cx.listener(|this, _, w, cx| this.compile_live(&CompileLive, w, cx))),
            )
            .child(
                tool("unreal-blueprint", icons::UNREAL, "Open a Blueprint…", linked)
                    .on_click(cx.listener(|this, _, w, cx| this.open_blueprint(&OpenBlueprint, w, cx))),
            )
            .child(div().w(px(12.)))
            .children(levels)
            .child(div().w(px(260.)).child(Input::new(&unreal.filter).small()))
            .child(div().flex_1())
            .child(div().text_color(quiet).whitespace_nowrap().child(state));
        let list = match unreal.shown.is_empty() {
            true => {
                let text = if unreal.lines.is_empty() { "The project has no log yet" } else { "No line fits the filter" };
                div().p(px(10.)).text_color(quiet).child(text).into_any_element()
            }
            false => {
                let shown = unreal.shown.clone();
                let rows = cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    // What is shown may be older than what there is.
                    range.filter_map(|row| Some(this.render_unreal_line(row, *shown.get(row)?, cx))).collect::<Vec<_>>()
                });
                let list = uniform_list("unreal-log", unreal.shown.len(), rows).track_scroll(&unreal.scroll);
                look::code(list.flex_1().min_h_0(), cx).into_any_element()
            }
        };
        div().size_full().min_w_0().flex().flex_col().text_sm().child(bar).child(list).into_any_element()
    }

    /// The menu of how the game is played.
    fn render_play(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (play, this) = (self.unreal.play, cx.entity());
        let label = match (play.players, play.mode) {
            (None, None) => "As in the editor".into(),
            (players, mode) => {
                let players = players.map(|players| format!("{players} player{}", if players == 1 { "" } else { "s" }));
                [players, mode.map(|mode| mode.label().into())].into_iter().flatten().collect::<Vec<String>>().join(", ")
            }
        };
        let button = Button::new("unreal-players").small().label(label).disabled(self.unreal.playing);
        button.dropdown_menu(move |menu, _, _| {
            let item = |label: String, new: Play| {
                let this = this.clone();
                PopupMenuItem::new(label).checked(new == play).on_click(move |_, _, cx| {
                    this.update(cx, |this, cx| {
                        this.unreal.play = new;
                        cx.notify();
                    })
                })
            };
            let menu = menu.item(item("As in the editor".into(), Play::default())).separator();
            let menu = (1..=4).fold(menu, |menu, players| {
                let label = if players == 1 { "1 player".into() } else { format!("{players} players") };
                menu.item(item(label, Play { players: Some(players), ..play }))
            });
            Mode::ALL.into_iter().fold(menu.separator(), |menu, mode| {
                menu.item(item(mode.label().into(), Play { mode: Some(mode), ..play }))
            })
        })
    }

    fn render_unreal_line(&self, row: usize, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(line) = self.unreal.lines.get(at) else { return div().into_any_element() };
        let color = match line.level {
            Level::Message => None,
            Level::Warning => Some(cx.theme().warning),
            Level::Error => Some(look::ERROR.rgb().into()),
        };
        let line_row = div().px_3().whitespace_nowrap().when_some(color, |row, color| row.text_color(color));
        let text = SharedString::from(line.text.clone());
        let links = unreal_log::links(&text);
        if links.is_empty() {
            return line_row.child(text).into_any_element();
        }
        let style = HighlightStyle { color: Some(cx.theme().link), ..HighlightStyle::default() };
        let (ranges, leads): (Vec<_>, Vec<_>) = links.into_iter().unzip();
        let styled = StyledText::new(text).with_highlights(ranges.iter().map(|range| (range.clone(), style)));
        let this = cx.entity();
        line_row
            .child(InteractiveText::new(row, styled).on_click(ranges, move |at, window, cx| {
                this.update(cx, |this, cx| match &leads[at] {
                    Leads::File(path, line, column) => {
                        this.open_printed(path, Position::new(line - 1, column - 1), window, cx)
                    }
                    Leads::Asset(path) => this.open_asset(path.clone(), window, cx),
                });
            }))
            .into_any_element()
    }
}
