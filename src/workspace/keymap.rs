//! Which keys do what, and the page of the settings that changes them.

use std::collections::{BTreeMap, HashMap, HashSet};

use gpui_kit::component::{checkbox::Checkbox, kbd::Kbd, scroll::ScrollableElement as _};

use super::{plugins::RunPluginCommand, *};
use crate::{
    keymaps::{Keymap, clash},
    offers::{Goal, Offer},
    question::{NextAnswer, PreviousAnswer},
    search::{NextSort, PreviousSort},
};

/// Where the keys of a command work.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Anywhere,
    Editor,
    Find,
    Graph,
    Explorer,
}

impl Place {
    fn context(self) -> Option<&'static str> {
        match self {
            Self::Anywhere => None,
            Self::Editor => Some("Input && mode == editor"),
            Self::Find => Some("Find > Input"),
            Self::Graph => Some("Graph"),
            Self::Explorer => Some("Explorer > Tree"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Anywhere => "",
            Self::Editor => "Editor",
            Self::Find => "Find in files",
            Self::Graph => "Parallel stacks",
            Self::Explorer => "Explorer",
        }
    }

    fn meets(self, other: Self) -> bool {
        self == other || self == Self::Anywhere || other == Self::Anywhere
    }
}

struct Command {
    place: Place,
    action: Box<dyn Action>,
    /// As it comes. `secondary` is Cmd on macOS and Ctrl elsewhere.
    keys: Vec<String>,
    /// The chosen keymap has keys for it that are not Visual Studio's.
    changed: bool,
    /// How a plugin calls it, and the name of that plugin.
    brought: Option<(String, String)>,
}

impl Command {
    /// What it is called in the settings file.
    fn id(&self) -> String {
        id(&*self.action)
    }

    fn name(&self) -> String {
        self.brought.as_ref().map_or_else(|| words(&self.id()), |(title, _)| title.clone())
    }

    fn from(&self) -> SharedString {
        self.brought.as_ref().map_or(self.place.name().into(), |(_, plugin)| plugin.clone().into())
    }

    fn keys(&self, own: &Own, cx: &App) -> Vec<String> {
        match own.get(&self.id()) {
            Some(keys) => keys.iter().filter_map(|keys| normal(keys, cx)).collect(),
            None => self.came(cx),
        }
    }

    fn came(&self, cx: &App) -> Vec<String> {
        self.keys.iter().filter_map(|keys| normal(keys, cx)).collect()
    }
}

/// The keys of the commands that do not have those they came with.
type Own = BTreeMap<String, Vec<String>>;

fn id(action: &dyn Action) -> String {
    if let Some(run) = action.as_any().downcast_ref::<RunPluginCommand>() {
        return format!("{}/{}", run.plugin, run.command);
    }
    let name = action.name();
    name.rsplit("::").next().unwrap_or(name).to_string()
}

/// The commands with the keys of a ready-made keymap. Where that gives keys to
/// one command, another does not keep them from Visual Studio's.
fn mapped(map: Keymap, cx: &App) -> Vec<Command> {
    let mut all = commands();
    let mut changes = map.changes(cx.platform_info().os == gpui_kit::OperatingSystem::Mac);
    let mut given = Vec::new();
    for command in &mut all {
        if let Some(keys) = changes.remove(command.id().as_str()) {
            (command.keys, command.changed) = (keys, true);
            given.extend(command.came(cx).into_iter().map(|keys| (command.place, keys)));
        }
    }
    for command in all.iter_mut().filter(|command| !command.changed) {
        let place = command.place;
        let kept = |keys: &String| {
            let Some(keys) = normal(keys, cx) else { return false };
            !given.iter().any(|(other, theirs)| other.meets(place) && clash(theirs, &keys))
        };
        command.keys.retain(kept);
    }
    all
}

/// Every command, those of plugins last.
fn all(map: Keymap, own: &Own, cx: &App) -> Vec<Command> {
    let mut all = mapped(map, cx);
    let mut taken: HashSet<_> = all.iter().flat_map(|command| command.keys(own, cx)).collect();
    for (plugin, command) in plugins::on(cx).flat_map(|p| p.commands.iter().map(move |c| (p, c))) {
        // A plugin takes no keys away from another command.
        let free = |keys: &&String| normal(keys, cx).is_some_and(|keys| taken.insert(keys));
        all.push(Command {
            place: Place::Anywhere,
            action: Box::new(RunPluginCommand { plugin: plugin.id.clone(), command: command.id.clone() }),
            keys: command.keys.iter().filter(free).cloned().collect(),
            changed: false,
            brought: Some((command.title.clone(), plugin.name.clone())),
        });
    }
    all
}

fn commands() -> Vec<Command> {
    use Place::*;
    fn row<A: Action>(place: Place, action: A, keys: &'static [&'static str]) -> Command {
        let keys = keys.iter().map(|keys| keys.to_string()).collect();
        Command { place, action: Box::new(action), keys, changed: false, brought: None }
    }
    let mut commands = vec![
        row(Anywhere, NewSolution, &[]),
        row(Anywhere, NewScratch, &["secondary-alt-shift-insert"]),
        row(Anywhere, RunScratch, &[]),
        row(Anywhere, OpenSolution, &["secondary-shift-o"]),
        row(Anywhere, SearchEverywhere, &["secondary-t"]),
        row(Anywhere, GoToType, &[]),
        row(Anywhere, GoToFile, &[]),
        row(Anywhere, GoToSymbol, &["alt-shift-t"]),
        row(Anywhere, FindAction, &["secondary-shift-a"]),
        row(Anywhere, RecentFiles, &["secondary-e"]),
        row(Anywhere, FindInFiles, &["secondary-shift-f"]),
        row(Anywhere, ReplaceInFiles, &["secondary-shift-h"]),
        row(Anywhere, Back, &["secondary-alt-left"]),
        row(Anywhere, Forward, &["secondary-alt-right"]),
        row(Anywhere, Save, &["secondary-s"]),
        row(Anywhere, SaveAll, &["secondary-shift-s"]),
        row(Anywhere, CloseTab, &["secondary-w"]),
        row(Anywhere, split::CloseOtherTabs, &[]),
        row(Anywhere, split::CloseAllTabs, &[]),
        row(Anywhere, split::SplitRight, &[]),
        row(Anywhere, split::SplitDown, &[]),
        row(Anywhere, split::SplitAndMoveRight, &[]),
        row(Anywhere, split::SplitAndMoveDown, &[]),
        row(Anywhere, split::OpenInOppositeGroup, &[]),
        row(Anywhere, split::MoveToOppositeGroup, &[]),
        row(Anywhere, split::ChangeSplitterOrientation, &[]),
        row(Anywhere, split::Unsplit, &[]),
        row(Anywhere, split::UnsplitAll, &[]),
        row(Anywhere, split::NextSplitter, &[]),
        row(Anywhere, split::PreviousSplitter, &[]),
        row(Anywhere, Build, &["secondary-shift-b"]),
        row(Anywhere, BuildProject, &["shift-f6"]),
        row(Anywhere, RebuildSolution, &[]),
        row(Anywhere, CleanSolution, &[]),
        row(Anywhere, Run, &["secondary-f5"]),
        row(Anywhere, Debug, &["f5"]),
        row(Anywhere, Test, &["secondary-shift-t"]),
        row(Editor, RunTestsHere, &["ctrl-u ctrl-r"]),
        row(Editor, DebugTestsHere, &["ctrl-u ctrl-d"]),
        row(Editor, CoverTestsHere, &[]),
        row(Anywhere, RunWithCoverage, &[]),
        row(Anywhere, CoverTests, &[]),
        row(Anywhere, ToggleCoverageMarks, &[]),
        row(Anywhere, OpenCoverage, &[]),
        row(Anywhere, ExportCobertura, &[]),
        row(Anywhere, ExportCoveragePage, &[]),
        row(Anywhere, RunWithProfiler, &[]),
        row(Anywhere, ProfileProcess, &[]),
        row(Anywhere, StopProfiler, &[]),
        row(Anywhere, TakeSnapshot, &[]),
        row(Anywhere, SaveProfile, &[]),
        row(Anywhere, OpenProfile, &[]),
        row(Anywhere, Stop, &["shift-f5"]),
        row(Anywhere, EditConfigurations, &[]),
        row(Anywhere, AttachToProcess, &["secondary-alt-p"]),
        row(Anywhere, debug::Pause, &[]),
        row(Anywhere, NextErrorInSolution, &["alt-shift-pagedown"]),
        row(Anywhere, PreviousErrorInSolution, &["alt-shift-pageup"]),
        row(Anywhere, ToggleBreakpoint, &["f9"]),
        row(Anywhere, StepOver, &["f10"]),
        row(Anywhere, StepInto, &["f11"]),
        row(Anywhere, StepOut, &["shift-f11"]),
        row(Anywhere, RunToCursor, &["secondary-f10"]),
        row(Anywhere, JumpToCursor, &["secondary-shift-f10"]),
        row(Anywhere, ApplyChanges, &["alt-f10"]),
        row(Anywhere, ShowCommit, &["secondary-alt-k"]),
        row(Anywhere, vcs::Push, &["secondary-shift-k"]),
        row(Anywhere, vcs::UpdateProject, &[]),
        row(Anywhere, vcs::Fetch, &[]),
        row(Anywhere, vcs::NewBranch, &[]),
        row(Anywhere, StashChanges, &[]),
        row(Anywhere, Unstash, &[]),
        row(Anywhere, Annotate, &[]),
        row(Anywhere, ShowLog, &["alt-9"]),
        row(Anywhere, NextChange, &["f7"]),
        row(Anywhere, PreviousChange, &["shift-f7"]),
        row(Anywhere, ShowTerminal, &["alt-f12"]),
        row(Anywhere, ShowPackages, &[]),
        row(Anywhere, ShowHttp, &[]),
        row(Anywhere, ShowDatabase, &[]),
        row(Anywhere, NewConsole, &[]),
        row(Anywhere, ShowDocker, &[]),
        row(Anywhere, ShowUnreal, &[]),
        row(Anywhere, PlayGame, &[]),
        row(Anywhere, PauseGame, &[]),
        row(Anywhere, CompileLive, &["ctrl-alt-f11"]),
        row(Anywhere, OpenBlueprint, &[]),
        row(Anywhere, PublishProject, &[]),
        row(Anywhere, RunAllRequests, &[]),
        row(Editor, ExecuteHere, &["ctrl-enter"]),
        row(Anywhere, ShowSettings, &["secondary-alt-s"]),
        row(Anywhere, ToggleBookmark, &["ctrl-k ctrl-k"]),
        row(Anywhere, NextBookmark, &["ctrl-k ctrl-n"]),
        row(Anywhere, PreviousBookmark, &["ctrl-k ctrl-p"]),
        row(Anywhere, DescribeBookmark, &[]),
        row(Anywhere, ShowBookmarks, &[]),
        row(Anywhere, LocalHistory, &[]),
        row(Anywhere, PutLabel, &[]),
        row(Anywhere, ParameterInfo, &["secondary-p", "ctrl-shift-space"]),
        row(Editor, GoToDefinition, &["f12"]),
        row(Editor, GoToImplementation, &["ctrl-f12"]),
        row(Editor, FindUsages, &["shift-f12"]),
        row(Editor, CallHierarchy, &["ctrl-k ctrl-t"]),
        row(Editor, TypeHierarchy, &[]),
        row(Editor, FileMembers, &["alt-\\"]),
        row(Editor, ToggleCodeActions, &["alt-enter"]),
        row(Editor, Rename, &["f2", "ctrl-r ctrl-r"]),
        row(Editor, FormatFile, &["ctrl-k ctrl-d"]),
        row(Editor, CleanUp, &["ctrl-k ctrl-e"]),
        row(Editor, CommentLines, &["secondary-/", "ctrl-k ctrl-c"]),
        row(Editor, CommentBlock, &["secondary-?"]),
        row(Editor, DuplicateLines, &["secondary-d"]),
        row(Editor, MoveLinesUp, &["alt-up"]),
        row(Editor, MoveLinesDown, &["alt-down"]),
        // Signs are written as they are with Shift, which is how Linux reports them.
        row(Editor, SelectNextOccurrence, &["alt->"]),
        row(Editor, SelectAllOccurrences, &["alt-:"]),
        row(Editor, ExtendSelection, &["alt-+"]),
        row(Editor, ShrinkSelection, &["alt-_"]),
        row(Editor, ShowCompletions, &["ctrl-space"]),
        row(Editor, ShowHover, &["ctrl-k ctrl-i"]),
        row(Find, ReplaceAll, &["alt-a"]),
        row(Graph, ZoomIn, &["secondary-="]),
        row(Graph, ZoomOut, &["secondary--"]),
        row(Graph, ZoomToFit, &["secondary-0"]),
        row(Graph, ZoomToActive, &["ctrl-space"]),
        row(Explorer, OpenFile, &["enter"]),
        row(Explorer, DeleteFile, &["delete"]),
        row(Explorer, RenameFile, &["f2"]),
    ];
    commands.extend(bookmarks::numbered().into_iter().map(|(action, keys)| {
        Command { place: Editor, action, keys: vec![keys.to_string()], changed: false, brought: None }
    }));
    commands
}

/// Keys that move within something open, which are always the same.
fn fixed() -> [KeyBinding; 15] {
    let everywhere = Some("Everywhere > Input");
    let find = Some("Find > Input");
    let hint = Some("Hint > Input");
    let template = Some("Template > Input && mode == editor");
    let question = Some("Question");
    let filling = Some("Filling > Input && mode == editor");
    [
        KeyBinding::new("tab", NextPlace, template),
        KeyBinding::new("shift-tab", PreviousPlace, filling),
        KeyBinding::new("enter", AcceptPlace, filling),
        KeyBinding::new("escape", LeaveTemplate, filling),
        KeyBinding::new("down", NextSignature, hint),
        KeyBinding::new("up", PreviousSignature, hint),
        KeyBinding::new("escape", HideHint, hint),
        KeyBinding::new("down", NextMatch, find),
        KeyBinding::new("up", PreviousMatch, find),
        KeyBinding::new("escape", LeaveFind, find),
        KeyBinding::new("shift-escape", LeaveFind, find),
        KeyBinding::new("tab", NextAnswer, question),
        KeyBinding::new("shift-tab", PreviousAnswer, question),
        KeyBinding::new("tab", NextSort, everywhere),
        KeyBinding::new("shift-tab", PreviousSort, everywhere),
    ]
}

/// One or two strokes in the way that they are kept, or nothing if they are no keys.
fn normal(keys: &str, cx: &App) -> Option<String> {
    let os = cx.platform_info().os;
    let strokes = keys.split_whitespace().map(|stroke| Some(Keystroke::parse_with_os(stroke, os).ok()?.unparse(os)));
    strokes.collect::<Option<Vec<_>>>().filter(|strokes| !strokes.is_empty()).map(|strokes| strokes.join(" "))
}

/// `ctrl-k ctrl-d` as it is written for people.
fn shown(keys: &str, cx: &App) -> String {
    let os = cx.platform_info().os;
    let strokes = keys.split_whitespace().filter_map(|stroke| Keystroke::parse_with_os(stroke, os).ok());
    strokes.map(|stroke| Kbd::format(&stroke)).collect::<Vec<_>>().join(", ")
}

/// What was bound besides the commands, and what these have.
struct Bound {
    others: Vec<KeyBinding>,
    shown: HashMap<String, SharedString>,
}

impl Global for Bound {}

/// Gives every command the keys that the settings have for it.
pub fn bind(cx: &mut App) {
    let others = match cx.has_global::<Bound>() {
        true => cx.remove_global::<Bound>().others,
        false => cx.key_bindings().borrow().bindings().cloned().collect(),
    };
    let Settings { keymap, keys: own, .. } = Settings::of(cx).clone();
    let (mut bindings, mut first) = (Vec::new(), HashMap::new());
    let mut all = all(keymap, &own, cx);
    // The last one wins: those that were chosen.
    all.sort_by_key(|command| own.contains_key(&command.id()));
    for command in all {
        let keys = command.keys(&own, cx);
        if let Some(keys) = keys.first() {
            first.insert(command.id(), shown(keys, cx).into());
        }
        // Chosen keys also count where a field would use them for itself.
        let chosen = command.changed || own.contains_key(&command.id());
        let fields = command.place == Place::Anywhere && chosen;
        let places = [command.place.context()].into_iter().chain(fields.then_some(Some("Input")));
        for place in places {
            let place = place.map(|place| Rc::new(KeyBindingContextPredicate::parse(place).expect("valid context")));
            bindings.extend(keys.iter().filter_map(|keys| {
                KeyBinding::load(keys, command.action.boxed_clone(), place.clone(), false, None, cx).ok()
            }));
        }
    }
    cx.clear_key_bindings();
    cx.bind_keys(others.iter().cloned());
    cx.bind_keys(bindings);
    cx.bind_keys(fixed());
    cx.set_global(Bound { others, shown: first });
}

/// The keys of a command, if it has some.
pub(super) fn keys_of(action: &dyn Action, cx: &App) -> Option<SharedString> {
    cx.try_global::<Bound>()?.shown.get(&id(action)).cloned()
}

/// Every command, to be searched for. One that nothing would take where the
/// focus is does not work.
pub(super) fn offers(window: &Window, cx: &App) -> Vec<Offer> {
    let offer = |command: Command| Offer {
        name: command.name().into(),
        note: command.from(),
        keys: keys_of(&*command.action, cx),
        works: window.is_action_available(&*command.action, cx),
        goal: Goal::Run(command.action),
    };
    let settings = Settings::of(cx);
    all(settings.keymap, &settings.keys, cx).into_iter().map(offer).collect()
}

/// A name with the keys that do the same, for a tooltip.
pub(super) fn tip(name: &str, action: &dyn Action, cx: &App) -> SharedString {
    match keys_of(action, cx) {
        Some(keys) => format!("{name} ({keys})").into(),
        None => name.to_string().into(),
    }
}

/// `GoToDefinition` as `Go to definition`.
fn words(name: &str) -> String {
    let mut words = String::new();
    for c in name.chars() {
        if (c.is_uppercase() || c.is_ascii_digit()) && !words.is_empty() {
            words.push(' ');
            words.extend(c.to_lowercase());
        } else {
            words.push(c);
        }
    }
    words
}

/// Keys that are being pressed for a command.
struct Recording {
    command: usize,
    strokes: Vec<Keystroke>,
    _keys: Subscription,
}

/// The page that lists the commands and changes their keys.
pub(super) struct KeymapEditor {
    pub map: Keymap,
    commands: Vec<Command>,
    /// Lists only the commands whose keys another one has too.
    pub clashing: bool,
    own: Own,
    query: String,
    recording: Option<Recording>,
    /// What happened to other commands.
    note: Option<SharedString>,
}

impl KeymapEditor {
    pub fn new(map: Keymap, own: &Own, cx: &App) -> Self {
        let commands = all(map, own, cx);
        let (query, own) = (String::new(), own.clone());
        Self { map, commands, clashing: false, own, query, recording: None, note: None }
    }

    /// Takes another ready-made keymap, under what was changed.
    pub fn choose(&mut self, map: Keymap, cx: &mut Context<Self>) {
        self.map = map;
        self.commands = all(map, &self.own, cx);
        // What the keymap has by itself is no change.
        let same = |command: &&Command| self.own.get(&command.id()).is_some_and(|keys| *keys == command.came(cx));
        let same: Vec<_> = self.commands.iter().filter(same).map(Command::id).collect();
        self.own.retain(|id, _| !same.contains(id));
        self.leave(cx);
    }

    /// The keys that more than one command has, with the numbers of both and
    /// the name of the other.
    pub fn clashes(&self, cx: &App) -> Vec<(usize, String, String)> {
        let each = self.commands.iter().enumerate();
        let keys: Vec<_> =
            each.flat_map(|(at, one)| one.keys(&self.own, cx).into_iter().map(move |keys| (at, one.place, keys))).collect();
        // Only what starts with the same stroke can clash.
        let mut starts: HashMap<&str, Vec<&(usize, Place, String)>> = HashMap::new();
        for one in &keys {
            starts.entry(one.2.split(' ').next().unwrap_or_default()).or_default().push(one);
        }
        let mut found = Vec::new();
        for (at, place, pressed) in &keys {
            for (other, there, theirs) in &starts[pressed.split(' ').next().unwrap_or_default()] {
                if at != other && place.meets(*there) && clash(pressed, theirs) {
                    found.push((*at, pressed.clone(), self.commands[*other].name()));
                }
            }
        }
        found
    }

    pub fn own(&self) -> Own {
        self.own.clone()
    }

    pub fn look_for(&mut self, query: &str, cx: &mut Context<Self>) {
        self.query = query.to_string();
        self.leave(cx);
    }

    pub fn leave(&mut self, cx: &mut Context<Self>) {
        self.recording = None;
        self.note = None;
        cx.notify();
    }

    pub fn finds(&self, query: &str, cx: &App) -> bool {
        self.commands.iter().any(|command| self.matches(command, query, cx))
    }

    fn matches(&self, command: &Command, query: &str, cx: &App) -> bool {
        command.name().to_lowercase().contains(query)
            || command.from().to_lowercase().contains(query)
            || command.keys(&self.own, cx).iter().any(|keys| shown(keys, cx).to_lowercase().contains(query))
    }

    fn put(&mut self, at: usize, keys: Vec<String>, cx: &App) {
        let command = &self.commands[at];
        if keys == command.came(cx) {
            self.own.remove(&command.id());
        } else {
            self.own.insert(command.id(), keys);
        }
    }

    fn record(&mut self, command: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (this, ours) = (cx.weak_entity(), window.window_handle());
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() == ours {
                let stroke = event.keystroke.clone();
                this.update(cx, |this, cx| this.press(stroke, cx)).ok();
                cx.stop_propagation();
            }
        });
        self.note = None;
        self.recording = Some(Recording { command, strokes: Vec::new(), _keys: keys });
        cx.notify();
    }

    fn press(&mut self, mut stroke: Keystroke, cx: &mut Context<Self>) {
        let Some(recording) = &mut self.recording else { return };
        stroke.key_char = None;
        let held = stroke.modifiers.modified();
        match stroke.key.as_str() {
            "escape" if !held => return self.leave(cx),
            "enter" if !held && !recording.strokes.is_empty() => return self.accept(cx),
            _ => {}
        }
        let modifiers = stroke.modifiers;
        let function = stroke.key.strip_prefix('f').is_some_and(|number| number.parse::<u32>().is_ok());
        let types = !(modifiers.control || modifiers.alt || modifiers.platform || function);
        let explorer = self.commands[recording.command].place == Place::Explorer;
        if types && !(explorer && stroke.key.chars().count() > 1) {
            self.note = Some("Keys that type need Ctrl or Alt with them.".into());
        } else {
            self.note = None;
            if recording.strokes.len() == 2 {
                recording.strokes.clear();
            }
            recording.strokes.push(stroke);
        }
        cx.notify();
    }

    /// Gives the pressed keys to the command, and takes them from others.
    fn accept(&mut self, cx: &mut Context<Self>) {
        let Some(Recording { command: at, strokes, .. }) = self.recording.take() else { return };
        let os = cx.platform_info().os;
        let pressed = strokes.iter().map(|stroke| stroke.unparse(os)).collect::<Vec<_>>().join(" ");
        let mut keys = self.commands[at].keys(&self.own, cx);
        if !pressed.is_empty() && !keys.contains(&pressed) {
            keys.push(pressed.clone());
            self.put(at, keys, cx);
        }
        self.note = self.take(at, &pressed, cx);
        cx.notify();
    }

    /// Leaves keys to one command, and tells who had them.
    fn take(&mut self, at: usize, pressed: &String, cx: &App) -> Option<SharedString> {
        let place = self.commands[at].place;
        let mut losers = Vec::new();
        for other in 0..self.commands.len() {
            let command = &self.commands[other];
            let mut keys = command.keys(&self.own, cx);
            if other != at && command.place.meets(place) && keys.contains(pressed) {
                losers.push(command.name());
                keys.retain(|keys| keys != pressed);
                self.put(other, keys, cx);
            }
        }
        let had = losers.join("” and “");
        (!losers.is_empty()).then(|| format!("{} was taken from “{had}”.", shown(pressed, cx)).into())
    }

    fn remove(&mut self, at: usize, keys: &str, cx: &mut Context<Self>) {
        let mut left = self.commands[at].keys(&self.own, cx);
        left.retain(|other| other != keys);
        self.put(at, left, cx);
        self.leave(cx);
    }

    fn restore(&mut self, at: usize, cx: &mut Context<Self>) {
        self.own.remove(&self.commands[at].id());
        self.leave(cx);
        let taken = self.commands[at].came(cx).iter().filter_map(|keys| self.take(at, keys, cx)).last();
        self.note = taken;
    }

    #[cfg(test)]
    pub fn record_for(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.commands.iter().position(|command| command.id() == name).unwrap();
        self.record(at, window, cx);
    }

    #[cfg(test)]
    pub fn restore_for(&mut self, name: &str, cx: &mut Context<Self>) {
        let at = self.commands.iter().position(|command| command.id() == name).unwrap();
        self.restore(at, cx);
    }

    #[cfg(test)]
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    fn render_command(
        &self,
        at: usize,
        clashes: &[(usize, String, String)],
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let command = &self.commands[at];
        let quiet = cx.theme().muted_foreground;
        let line = div().flex().items_center().gap(px(6.)).min_h(px(26.));
        let name = div().w(px(210.)).flex_none().child(SharedString::from(command.name()));
        let place = div().w(px(100.)).flex_none().truncate().text_xs().text_color(quiet).child(command.from());
        let line = line.child(name).child(place);
        if let Some(recording) = self.recording.as_ref().filter(|recording| recording.command == at) {
            let pressed = recording.strokes.iter().map(Kbd::format).collect::<Vec<_>>().join(", ");
            let text = if pressed.is_empty() { "Press the keys…".to_string() } else { pressed };
            let some = !recording.strokes.is_empty();
            let field = div()
                .h(px(22.))
                .min_w(px(120.))
                .px(px(6.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .border_1()
                .border_color(look::FOCUS.rgb())
                .when(!some, |field| field.text_color(quiet))
                .child(SharedString::from(text));
            let button = |id: &'static str, label: &'static str| Button::new(id).ghost().xsmall().label(label);
            return line
                .child(field)
                .child(button("take-keys", "Accept (Enter)").disabled(!some).on_click(cx.listener(|this, _, _, cx| this.accept(cx))))
                .child(button("leave-keys", "Cancel (Esc)").on_click(cx.listener(|this, _, _, cx| this.leave(cx))));
        }
        let keys = command.keys(&self.own, cx).into_iter().enumerate().map(|(nth, keys)| {
            let text = SharedString::from(shown(&keys, cx));
            let others = clashes.iter().filter(|(one, pressed, _)| *one == at && *pressed == keys);
            let others: Vec<_> = others.map(|(.., name)| name.as_str()).collect();
            let clash = (!others.is_empty()).then(|| {
                let tip = SharedString::from(format!("Also “{}”", others.join("” and “")));
                div()
                    .id(("clash", at * 10 + nth))
                    .child(icons::WARNING)
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
            });
            let remove = frame::tool(("remove-keys", at * 10 + nth), icons::CLOSE, 14., "Remove", true)
                .on_click(cx.listener(move |this, _, _, cx| this.remove(at, &keys, cx)));
            div()
                .h(px(22.))
                .pl(px(6.))
                .pr(px(3.))
                .gap(px(3.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .bg(look::CHIP.rgb())
                .children(clash)
                .child(text)
                .child(remove)
        });
        let keys = keys.collect::<Vec<_>>();
        let add = frame::tool(("add-keys", at), icons::ADD, 22., "Add keys", true)
            .on_click(cx.listener(move |this, _, window, cx| this.record(at, window, cx)));
        let restore = self.own.contains_key(&command.id()).then(|| {
            Button::new(("restore-keys", at))
                .ghost()
                .xsmall()
                .label("Restore")
                .on_click(cx.listener(move |this, _, _, cx| this.restore(at, cx)))
        });
        line.children(keys).child(add).children(restore)
    }
}

impl Render for KeymapEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let whole = "keymap".contains(&self.query);
        let clashes = self.clashes(cx);
        // The clashes are listed as long as there are some.
        let only = self.clashing && !clashes.is_empty();
        let found = |at: &usize| {
            (whole || self.matches(&self.commands[*at], &self.query, cx))
                && (!only || clashes.iter().any(|(one, ..)| one == at))
        };
        let found: Vec<usize> = (0..self.commands.len()).filter(found).collect();
        let rows = found.into_iter().map(|at| self.render_command(at, &clashes, cx)).collect::<Vec<_>>();
        let (this, now) = (cx.entity(), self.map);
        let maps = Button::new("keymap").outline().small().label(now.name()).dropdown_caret(true);
        let maps = maps.dropdown_menu(move |menu, _, _| {
            Keymap::ALL.into_iter().fold(menu, |menu, map| {
                let this = this.clone();
                let item = PopupMenuItem::new(map.name()).checked(map == now);
                menu.item(item.on_click(move |_, _, cx| this.update(cx, |this, cx| this.choose(map, cx))))
            })
        });
        let mut clashing: Vec<_> = clashes.iter().map(|(at, ..)| *at).collect();
        clashing.dedup();
        let label = format!("Only the {} commands whose keys clash", clashing.len());
        let clashing = (!clashing.is_empty()).then(|| {
            Checkbox::new("clashing").label(label).checked(only).on_click(cx.listener(|this, on: &bool, _, cx| {
                this.clashing = *on;
                cx.notify();
            }))
        });
        let head = div().flex().flex_none().items_center().gap(px(12.)).child(maps).children(clashing);
        let note = self.note.clone().unwrap_or_else(|| "One or two strokes for each. Changes count after OK.".into());
        let note = div().flex_none().text_xs().text_color(cx.theme().muted_foreground).child(note);
        let list = div().id("commands").flex_1().min_h_0().flex().flex_col().children(rows).overflow_y_scrollbar();
        div().size_full().flex().flex_col().gap(px(8.)).child(head).child(list).child(note)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    use super::{KeymapEditor, Own, commands, mapped, normal, words};
    use crate::keymaps::Keymap;

    #[gpui_kit::test]
    fn ready_made_keymaps_fit_the_commands(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let names: Vec<_> = commands().iter().map(|command| command.id()).collect();
            for map in Keymap::ALL {
                for mac in [false, true] {
                    for (name, keys) in map.changes(mac) {
                        assert!(names.iter().any(|one| one == name), "{map:?} has no command {name}");
                        assert!(keys.iter().all(|keys| normal(keys, cx).is_some()), "{map:?} {name} {keys:?}");
                    }
                }
                let clashes = KeymapEditor {
                    map,
                    commands: mapped(map, cx),
                    clashing: false,
                    own: Own::new(),
                    query: String::new(),
                    recording: None,
                    note: None,
                };
                assert_eq!(clashes.clashes(cx), [], "{map:?}");
            }
        });
    }

    #[test]
    fn names_of_actions_are_words() {
        assert_eq!(words("GoToDefinition"), "Go to definition");
    }

    #[test]
    fn every_command_is_there_once() {
        let mut names: Vec<_> = commands().iter().map(|command| command.id()).collect();
        let all = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), all);
    }
}
