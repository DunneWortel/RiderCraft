//! Plugins: starts their programs, does what these ask, and the page of the
//! settings that turns them on.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::component::{checkbox::Checkbox, menu::PopupMenu};
use anyhow::Context as _;
use lsp_types::TextEdit;
use ropey::Rope;
use serde_json::{Value, json};

use super::{market::Market, refactor::Report, *};
use crate::{
    csharp::Edits,
    plugins::{self, API, Change, Event, Installed, Line, Plugin, Program, Reply, Request, Row, Topic},
};

/// Has a plugin do one of the things it brings.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = ridercraft, no_json)]
pub(super) struct RunPluginCommand {
    pub plugin: String,
    pub command: String,
}

/// What a plugin lists in the panel.
pub(super) struct Listed {
    plugin: String,
    title: SharedString,
    rows: Rc<Vec<Row>>,
}

struct Running {
    program: Program,
    _hears: gpui_kit::Task<()>,
}

#[derive(Default)]
pub(super) struct Plugins {
    running: BTreeMap<String, Running>,
    pub pages: Vec<Listed>,
    shown: usize,
}

/// The plugins that the user turned on.
pub(super) fn on(cx: &App) -> impl Iterator<Item = &Plugin> {
    let on = &Settings::of(cx).plugins;
    let installed = cx.try_global::<Installed>().map(|installed| installed.list.as_slice()).unwrap_or_default();
    installed.iter().filter(|plugin| on.contains(&plugin.id))
}

/// Their commands at the end of a menu.
pub(super) fn menu(menu: PopupMenu, cx: &App) -> PopupMenu {
    let mut menu = menu;
    for (nth, (plugin, command)) in on(cx).flat_map(|p| p.commands.iter().map(move |c| (p, c))).enumerate() {
        if nth == 0 {
            menu = menu.separator();
        }
        let action = RunPluginCommand { plugin: plugin.id.clone(), command: command.id.clone() };
        menu = menu.menu(command.title.clone(), Box::new(action));
    }
    menu
}

impl Workspace {
    /// Starts those that want to hear what happens. The others start when needed.
    pub(super) fn start_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hear: Vec<_> = on(cx).filter(|plugin| !plugin.events.is_empty()).map(|plugin| plugin.id.clone()).collect();
        for id in hear {
            self.start_plugin(&id, window, cx);
        }
    }

    /// Ends those that were turned off, and starts those turned on since `before`.
    pub(super) fn turn_plugins(&mut self, before: &BTreeSet<String>, window: &mut Window, cx: &mut Context<Self>) {
        let now: BTreeSet<_> = on(cx).map(|plugin| plugin.id.clone()).collect();
        let off: Vec<_> = before.difference(&now).cloned().collect();
        for id in off {
            self.end_plugin(&id, cx);
        }
        let hear = |id: &&String| on(cx).any(|plugin| plugin.id == **id && !plugin.events.is_empty());
        let start: Vec<_> = now.difference(before).filter(hear).cloned().collect();
        for id in start {
            self.start_plugin(&id, window, cx);
        }
    }

    /// Ends a plugin and takes away what it listed.
    pub(super) fn end_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(running) = self.plugins.running.remove(id) {
            running.program.end();
        }
        self.plugins.pages.retain(|page| page.plugin != id);
        self.plugins.shown = 0;
        if self.plugins.pages.is_empty() && self.panel == Some(Panel::Plugins) {
            self.panel = None;
        }
        cx.notify();
    }

    /// Turns a plugin off for good, before its files change.
    fn drop_plugin(&mut self, id: &str, cx: &mut Context<Self>) {
        self.end_plugin(id, cx);
        let mut settings = Settings::of(cx).clone();
        if settings.plugins.remove(id) {
            settings.set(cx);
            keymap::bind(cx);
        }
    }

    /// Its line, once it runs.
    fn start_plugin(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> Option<Line> {
        if let Some(running) = self.plugins.running.get(id) {
            return Some(running.program.line());
        }
        let plugin = on(cx).find(|plugin| plugin.id == id)?.clone();
        match Program::start(&plugin) {
            Ok((program, events)) => Some(self.hear_plugin(&plugin, program, events, window, cx)),
            Err(error) => {
                let title = format!("{} could not be started", plugin.name);
                self.notify(Notice::new(Group::Plugins, Level::Error, title).text(format!("{error:#}")), cx);
                None
            }
        }
    }

    /// Greets a plugin that runs, and does what it asks from now on.
    pub(super) fn hear_plugin(
        &mut self,
        plugin: &Plugin,
        program: Program,
        mut events: futures::channel::mpsc::UnboundedReceiver<Event>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Line {
        let line = program.line();
        let mut hello = json!({ "api": API, "version": env!("CARGO_PKG_VERSION") });
        hello["solution"] = self.solution_facts();
        line.tell("start", hello);
        let (id, name, told) = (plugin.id.clone(), plugin.name.clone(), line.clone());
        let hears = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let done = this.update_in(cx, |this, window, cx| match event {
                    Event::Message(message) => {
                        let reply = Reply::new(&told, &message);
                        match Request::read(&message) {
                            Some(Ok(request)) => return this.answer_plugin(&id, &name, request, reply, window, cx),
                            Some(Err(error)) => {
                                log::warn!("{id}: {error}");
                                reply.give(Err(error));
                            }
                            None => {}
                        }
                        None
                    }
                    Event::Exited(code, said) => {
                        this.plugin_ended(&id, &name, code, said, cx);
                        None
                    }
                });
                match done {
                    // A change is made before the next is worked out.
                    Ok(Some(done)) => drop(done.await),
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        });
        self.plugins.running.insert(plugin.id.clone(), Running { program, _hears: hears });
        line
    }

    fn plugin_ended(&mut self, id: &str, name: &str, code: Option<i32>, said: String, cx: &mut Context<Self>) {
        // Its task runs this, so it goes only once that is done.
        let gone = self.plugins.running.remove(id);
        cx.spawn(async move |_, _| drop(gone)).detach();
        // One that did what it had to do is no failure.
        if code == Some(0) {
            return;
        }
        let why = code.map(|code| format!("Exit code {code}")).unwrap_or_else(|| "It was ended".into());
        let text = if said.is_empty() { why } else { said };
        self.notify(Notice::new(Group::Plugins, Level::Error, format!("{name} stopped")).text(text), cx);
    }

    fn solution_facts(&self) -> Value {
        match &self.scan {
            Some(scan) => json!({ "file": scan.solution.path, "folder": scan.solution.dir(), "name": scan.solution.name }),
            None => Value::Null,
        }
    }

    /// Tells what happened to the plugins that run and want to hear of it.
    pub(super) fn tell_plugins(&self, topic: Topic, facts: impl FnOnce() -> Value, cx: &App) {
        let hear = on(cx).filter(|plugin| plugin.hears(topic));
        let lines: Vec<_> = hear.filter_map(|p| Some(self.plugins.running.get(&p.id)?.program.line())).collect();
        if !lines.is_empty() {
            let facts = facts();
            lines.iter().for_each(|line| line.tell(topic.name(), facts.clone()));
        }
    }

    pub(super) fn tell_solution(&self, cx: &App) {
        self.tell_plugins(Topic::Solution, || self.solution_facts(), cx);
    }

    pub(super) fn run_plugin_command(&mut self, run: &RunPluginCommand, window: &mut Window, cx: &mut Context<Self>) {
        let Some(line) = self.start_plugin(&run.plugin, window, cx) else { return };
        let mut facts = json!({ "command": run.command, "file": null, "line": null, "column": null, "selection": "" });
        facts["solution"] = self.solution_facts();
        if let Some(document) = self.documents.get(self.active) {
            let editor = document.editor.read(cx);
            let (text, chosen) = (editor.text(), editor.selected_range());
            let place = |offset| {
                let point = text.offset_to_point(offset);
                let column = text.slice_line(point.row).to_string()[..point.column].chars().count() + 1;
                json!({ "line": point.row + 1, "column": column })
            };
            let at = place(editor.cursor());
            (facts["line"], facts["column"]) = (at["line"].clone(), at["column"].clone());
            (facts["start"], facts["end"]) = (place(chosen.start), place(chosen.end));
            facts["file"] = json!(document.path);
            facts["selection"] = json!(text.slice(chosen).to_string());
        }
        line.tell("command", facts);
    }

    /// A file that a plugin names, from the folder of the solution if it is relative.
    fn plugin_file(&self, file: &Path) -> Result<PathBuf> {
        let path = match &self.scan {
            Some(scan) => scan.solution.dir().join(file),
            None => file.to_path_buf(),
        };
        anyhow::ensure!(path.is_absolute(), "no solution is open that {} could be in", file.display());
        // With the separators of the system.
        Ok(path.components().collect())
    }

    /// Does what a plugin asks. What is returned ends when it is done, where
    /// the next request has to wait for that.
    fn answer_plugin(
        &mut self,
        id: &str,
        name: &str,
        request: Request,
        reply: Reply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<oneshot::Receiver<()>> {
        let done = Ok(json!(true));
        match request {
            Request::Notify { title, text, level } => {
                let level = match level {
                    plugins::Level::Info => Level::Info,
                    plugins::Level::Success => Level::Success,
                    plugins::Level::Warning => Level::Warning,
                    plugins::Level::Error => Level::Error,
                };
                self.notify(Notice::new(Group::Plugins, level, format!("{name}: {title}")).text(text), cx);
                reply.give(done);
            }
            Request::Status { text } => {
                self.set_status(text, cx);
                reply.give(done);
            }
            Request::Show { title, mut rows, text, quiet } => {
                rows.extend(text.lines().map(|line| Row { text: line.into(), file: None, line: None, column: None }));
                let page = Listed { plugin: id.into(), title: title.into(), rows: Rc::new(rows) };
                let pages = &mut self.plugins.pages;
                let same = pages.iter().position(|old| old.plugin == page.plugin && old.title == page.title);
                let at = same.unwrap_or(pages.len());
                match same {
                    Some(at) => pages[at] = page,
                    None => pages.push(page),
                }
                if !quiet {
                    self.plugins.shown = at;
                    self.panel = Some(Panel::Plugins);
                }
                cx.notify();
                reply.give(done);
            }
            Request::Open { file, at } => reply.give(self.plugin_file(&file).and_then(|file| {
                anyhow::ensure!(file.is_file(), "there is no {}", file.display());
                self.open_file(&file, at.map(|at| spot(Some(at.line), Some(at.column))), window, cx);
                Ok(json!(true))
            })),
            Request::Read { file } => match self.plugin_file(&file) {
                Ok(file) => match self.documents.iter().find(|document| document.path == file) {
                    Some(document) => reply.give(Ok(json!(document.editor.read(cx).value().to_string()))),
                    None => cx
                        .background_spawn(async move {
                            let text = document::load(&file).with_context(|| file.display().to_string());
                            reply.give(text.map(|(text, ..)| json!(text)));
                        })
                        .detach(),
                },
                Err(error) => reply.give(Err(error)),
            },
            Request::Edit(change) => match self.plugin_file(&change.file) {
                Ok(file) => return Some(self.change_for_plugin(name, Change { file, ..change }, reply, window, cx)),
                Err(error) => reply.give(Err(error)),
            },
            Request::Files {} => {
                let files = self.scan.as_ref().map(crate::search::paths).unwrap_or_default();
                reply.give(Ok(json!(files)));
            }
            Request::Ask { title, value } => {
                // Only one question at a time; it gets no answer.
                if !window.has_active_dialog(cx) {
                    let reply = RefCell::new(Some(reply));
                    self.ask(format!("{name}: {title}"), "OK", value, window, cx, move |_, text, _, _| {
                        if let Some(reply) = reply.take() {
                            reply.give(Ok(json!(text)));
                        }
                    });
                }
            }
            Request::Confirm { title, text } => {
                let detail = (!text.is_empty()).then_some(text.as_str());
                let question = format!("{name}: {title}");
                let answer = self.prompt(PromptLevel::Info, &question, detail, &["Yes", "No"], window, cx);
                cx.spawn(async move |_, _| reply.give(Ok(json!(answer.await == Ok(0))))).detach();
            }
            Request::Build {} => {
                let free = self.scan.is_some() && self.job.is_none();
                if free {
                    self.start(Task::Build, window, cx);
                }
                reply.give(Ok(json!(free)));
            }
        }
        None
    }

    /// Changes a file as if the user had: in its editor if it is open.
    fn change_for_plugin(
        &mut self,
        name: &str,
        change: Change,
        reply: Reply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<()> {
        let open = self.texts(cx).into_iter().find(|(path, _)| *path == change.file).map(|(_, text)| text);
        let work = cx.background_spawn(async move { edits(change, open) });
        let report = Report {
            done: format!("{name} changed text"),
            failed: "Nothing was changed",
            refused: format!("{name} had nothing to change"),
            ..Default::default()
        };
        let (tell, done) = oneshot::channel();
        self.carry_out_and(work, report, window, cx, move |result| {
            reply.give(result.map(|changed| json!(changed)).map_err(anyhow::Error::msg));
            drop(tell);
        });
        done
    }

    // The panel

    pub(super) fn render_plugin_tabs(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let shown = self.plugins.shown;
        let tab = |(at, page): (usize, &Listed)| {
            let label = format!("{} {}", page.title, page.rows.len());
            chosen_tab(at == shown)
                .id(("plugin-page", at))
                .px(px(8.))
                .cursor_pointer()
                .hover(|tab| tab.bg(look::FRAME.rgb()))
                .child(label)
                .debug_selector(|| format!("plugin-page-{at}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.plugins.shown = at;
                    cx.notify();
                }))
                .into_any_element()
        };
        self.plugins.pages.iter().enumerate().map(tab).collect()
    }

    pub(super) fn render_plugin_page(&self, cx: &Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let rows = self.plugins.pages.get(self.plugins.shown).map(|page| page.rows.clone()).unwrap_or_default();
        if rows.is_empty() {
            return div().p_3().text_sm().text_color(quiet).child("Nothing to show").into_any_element();
        }
        let this = cx.entity();
        uniform_list("plugin-rows", rows.len(), move |range, _, cx| {
            let row = |at: usize| {
                let (row, this) = (rows[at].clone(), this.clone());
                let place = row.file.as_ref().map(|file| {
                    let file = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    row.line.map_or(file.clone(), |line| format!("{file}:{line}"))
                });
                let line = div()
                    .id(at)
                    .w_full()
                    .debug_selector(|| format!("plugin-row-{at}"))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .whitespace_nowrap()
                    .child(row.text.clone())
                    .children(place.map(|place| div().text_color(cx.theme().muted_foreground).child(place)));
                let Some(file) = row.file else { return line };
                line.cursor_pointer().hover(|line| line.bg(cx.theme().list_hover)).on_click(move |_, window, cx| {
                    this.update(cx, |this, cx| match this.plugin_file(&file) {
                        Ok(file) => this.open_file(&file, row.line.map(|line| spot(Some(line), row.column)), window, cx),
                        Err(error) => this.set_status(format!("{error:#}"), cx),
                    })
                })
            };
            range.map(row).collect()
        })
        .size_full()
        .text_sm()
        .into_any_element()
    }
}

/// A place counted from 1 as one counted from 0.
fn spot(line: Option<usize>, column: Option<usize>) -> Position {
    let zero = |at: Option<usize>| at.unwrap_or(1).saturating_sub(1).min(u32::MAX as usize) as u32;
    Position::new(zero(line), zero(column))
}

/// Works out what a change does to its file, or nothing if it does nothing.
fn edits(change: Change, open: Option<Rope>) -> Result<Option<Edits>> {
    let Change { file, edits, text } = change;
    let new = open.is_none() && !file.exists();
    let old = match open {
        Some(open) => open,
        None if new => Rope::new(),
        None => Rope::from_str(&document::load(&file)?.0),
    };
    let mut changes = Vec::new();
    if let Some(text) = text {
        // Only what differs, so that the cursor and the breakpoints stay.
        let (text, before) = (text.replace("\r\n", "\n"), old.to_string());
        let same = |(a, b): &(char, char)| a == b;
        let front: usize = before.chars().zip(text.chars()).take_while(same).map(|(c, _)| c.len_utf8()).sum();
        let ends = before[front..].chars().rev().zip(text[front..].chars().rev());
        let back: usize = ends.take_while(same).map(|(c, _)| c.len_utf8()).sum();
        if before != text {
            let at = |offset| csharp::to_utf16(&old, offset);
            let range = lsp_types::Range::new(at(front), at(before.len() - back));
            changes.push(TextEdit::new(range, text[front..text.len() - back].to_string()));
        }
    } else {
        anyhow::ensure!(!new, "there is no {}", file.display());
        for edit in edits {
            let range = lsp_types::Range::new(plugins::place(&old, edit.start)?, plugins::place(&old, edit.end)?);
            changes.push(TextEdit::new(range, edit.text.replace("\r\n", "\n")));
        }
    }
    if changes.is_empty() && !new {
        return Ok(None);
    }
    let new = if new { vec![file.clone()] } else { Vec::new() };
    Ok(Some(Edits { new, files: vec![(file, changes)], ..Default::default() }))
}

const NOTE: &str = "The program of a plugin can do on this computer whatever you can. \
Turn on only those you trust. Changes count after OK.";

/// The page of the settings with the plugins.
pub(super) struct PluginEditor {
    pub(super) on: BTreeSet<String>,
    pub(super) shown: Option<String>,
    pub(super) said: Option<SharedString>,
    pub(super) workspace: WeakEntity<Workspace>,
    pub(super) market: Market,
}

impl PluginEditor {
    pub fn new(
        settings: &Settings,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Someone may have put one there by hand.
        cx.update_global(|installed: &mut Installed, _| installed.look());
        let shown = Installed::of(cx).list.first().map(|plugin| plugin.id.clone());
        let market = Market::new(&settings.plugin_list, window, cx);
        Self { on: settings.plugins.clone(), shown, said: None, workspace, market }
    }

    /// Those that are on, for the settings.
    pub fn on(&self) -> BTreeSet<String> {
        self.on.clone()
    }

    pub fn finds(&self, query: &str, cx: &App) -> bool {
        let has = |text: &str| text.to_lowercase().contains(query);
        "marketplace".contains(query)
            || Installed::of(cx).list.iter().any(|plugin| has(&plugin.name) || has(&plugin.description))
    }

    pub fn turn(&mut self, id: &str, on: bool, cx: &mut Context<Self>) {
        if on {
            self.on.insert(id.into());
        } else {
            self.on.remove(id);
        }
        self.shown = Some(id.into());
        cx.notify();
    }

    /// Installs a plugin, turned off, also when an earlier version was on.
    pub fn install(&mut self, from: &Path, cx: &mut Context<Self>) {
        let result = Plugin::read(from).and_then(|plugin| {
            self.forget(&plugin.id, cx);
            cx.update_global(|installed: &mut Installed, _| installed.install(from))
        });
        self.said = Some(match result {
            Ok(plugin) => {
                self.market.open = false;
                self.shown = Some(plugin.id);
                format!("{} is installed. It does nothing until it is turned on.", plugin.name).into()
            }
            Err(error) => format!("Not installed: {error:#}").into(),
        });
        cx.notify();
    }

    pub fn remove(&mut self, id: &str, cx: &mut Context<Self>) {
        self.forget(id, cx);
        let result = cx.update_global(|installed: &mut Installed, _| installed.remove(id));
        self.said = result.err().map(|error| format!("Not removed: {error:#}").into());
        self.shown = Installed::of(cx).list.first().map(|plugin| plugin.id.clone());
        cx.notify();
    }

    fn forget(&mut self, id: &str, cx: &mut Context<Self>) {
        self.on.remove(id);
        self.workspace.update(cx, |this, cx| this.drop_plugin(id, cx)).ok();
    }

    #[cfg(test)]
    pub fn said(&self) -> &str {
        self.said.as_deref().unwrap_or_default()
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Install".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            this.update(cx, |this, cx| paths.iter().for_each(|path| this.install(path, cx))).ok();
        })
        .detach();
    }

    pub(super) fn ask_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plugin) = self.shown.as_ref().and_then(|id| Installed::of(cx).get(id)) else { return };
        let (id, question, this) = (plugin.id.clone(), format!("Remove {}?\nIts folder goes to the recycle bin.", plugin.name), cx.entity());
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.confirm(PromptLevel::Info, "Remove Plugin", &question, "Remove", window, cx, move |_, _, cx| {
                    // Not from within the workspace, which it changes.
                    cx.defer(move |cx| this.update(cx, |this, cx| this.remove(&id, cx)));
                });
            })
            .ok();
    }

    fn render_details(&self, plugin: &Plugin, cx: &App) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;

        let list = |parts: Vec<&str>| parts.join(", ");
        let facts = [
            ("Made by:", plugin.author.clone()),
            ("Program:", plugin.run.as_ref().map(|run| run.join(" ")).unwrap_or_default()),
            ("Commands:", list(plugin.commands.iter().map(|command| command.title.as_str()).collect())),
            ("Hears when:", list(plugin.heard())),
            ("Templates:", list(plugin.snippets.iter().map(|snippet| snippet.name.as_str()).collect())),
        ];
        let facts = facts.into_iter().filter(|(_, fact)| !fact.is_empty()).map(|(label, fact)| {
            div()
                .flex()
                .gap(px(10.))
                .child(div().w(px(90.)).flex_none().text_color(quiet).child(label))
                .child(div().flex_1().min_w_0().child(fact))
        });
        div().flex().flex_col().flex_none().gap(px(4.)).child(plugin.description.clone()).children(facts)
    }
}

impl Render for PluginEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.market.open {
            return self.render_market(cx);
        }
        let tabs = self.render_tabs(cx);
        let quiet = cx.theme().muted_foreground;
        let installed = Installed::of(cx);
        let rows = installed.list.iter().enumerate().map(|(at, plugin)| {
            let (id, turned, on) = (plugin.id.clone(), plugin.id.clone(), self.on.contains(&plugin.id));
            div()
                .id(("plugin", at))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(self.shown.as_ref() == Some(&plugin.id), |row| row.bg(look::SELECTED.rgb()))
                .child(
                    div().debug_selector(|| format!("plugin-on-{at}")).child(
                        Checkbox::new(("plugin-on", at))
                            .checked(on)
                            .on_click(cx.listener(move |this, on: &bool, _, cx| this.turn(&turned, *on, cx))),
                    ),
                )
                .child(plugin.name.clone())
                .child(div().flex_none().text_color(quiet).child(plugin.version.clone()))
                .child(div().flex_1().min_w_0().truncate().text_color(quiet).child(plugin.description.clone()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.shown = Some(id.clone());
                    cx.notify();
                }))
        });
        let rows = rows.collect::<Vec<_>>();
        let broken = installed.broken.iter().map(|(name, why)| {
            let text = format!("{name}: {why}");
            let icon = div().flex_none().child(icons::WARNING);
            div().flex().flex_none().gap(px(8.)).px(px(8.)).py(px(4.)).child(icon).child(div().min_w_0().child(text))
        });
        let broken = broken.collect::<Vec<_>>();
        let none = (rows.is_empty() && broken.is_empty())
            .then(|| div().p(px(8.)).text_color(quiet).child("No plugins are installed."));
        let details = self.shown.as_ref().and_then(|id| installed.get(id)).map(|one| self.render_details(one, cx));
        let (some, folder) = (details.is_some(), installed.folder().map(Path::to_path_buf));
        let button = |id, label| Button::new(id).outline().small().label(label);
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(tabs)
            .child(
                div()
                    .id("plugins")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .p(px(4.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_y_scroll()
                    .children(rows)
                    .children(broken)
                    .children(none),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(8.))
                    .child(
                        button("install", "Install from Disk…")
                            .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx))),
                    )
                    .child(
                        button("remove", "Remove")
                            .disabled(!some)
                            .on_click(cx.listener(|this, _, window, cx| this.ask_remove(window, cx))),
                    )
                    .child(button("open-folder", "Open Plugins Folder").disabled(folder.is_none()).on_click(
                        move |_, _, cx| {
                            if let Some(folder) = &folder
                                && std::fs::create_dir_all(folder).is_ok()
                            {
                                cx.open_with_system(folder);
                            }
                        },
                    )),
            )
            .children(details)
            .children(self.said.clone().map(|said| div().flex_none().child(said)))
            .child(div().flex_none().text_xs().text_color(quiet).child(NOTE))
            .into_any_element()
    }
}
