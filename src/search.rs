//! Search everywhere: types, members, files, commands and settings in one
//! list, or one sort of them on a tab. Also the members of one file.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;
use gpui_kit::base::actions::Cancel;
use gpui_kit::component::{
    ActiveTheme as _, IndexPath, WindowExt as _,
    command::{Command, CommandGroup, CommandItem, CommandState},
    input::Position,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    Action, Context, Entity, EventEmitter, FontWeight, HighlightStyle, Hsla, SharedString, StyledText, Task,
    Window, actions, div, px, rems,
};
use serde_json::{Value, json};

use crate::{
    icons::{self, Glyph},
    kinds,
    csharp::matched,
    look,
    lsp::{self, Client},
    offers::{self, Goal, Offer},
    solution::{Node, Scan},
};

actions!([NextSort, PreviousSort]);

/// How long typing has to pause before the server is asked.
const ASK_DELAY: Duration = Duration::from_millis(120);
const MAX_HITS: usize = 30;
/// Commands and settings listed among the rest.
const FEW_OFFERS: usize = 8;

/// The tabs: what is searched.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sort {
    All,
    Classes,
    Files,
    Symbols,
    Actions,
}

impl Sort {
    const EACH: [Self; 5] = [Self::All, Self::Classes, Self::Files, Self::Symbols, Self::Actions];

    fn name(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Classes => "Classes",
            Self::Files => "Files",
            Self::Symbols => "Symbols",
            Self::Actions => "Actions",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::All => "Search types, members, files, actions and settings",
            Self::Classes => "Search types",
            Self::Files => "Search files",
            Self::Symbols => "Search types and members",
            Self::Actions => "Search actions and settings",
        }
    }

    /// Whether the server is asked for it.
    fn in_code(self) -> bool {
        matches!(self, Self::All | Self::Classes | Self::Symbols)
    }
}

/// Something to go to.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub name: SharedString,
    pub path: PathBuf,
    /// In UTF-16 columns, as the server counts.
    pub at: Option<Position>,
    /// Where it is, shown behind the name.
    note: SharedString,
    icon: Glyph,
    /// How far it is nested in others of the list.
    depth: usize,
}

impl Hit {
    fn is_file(&self) -> bool {
        self.at.is_none()
    }
}

/// What was chosen.
pub enum Chosen {
    Place(Hit),
    Run(Box<dyn Action>),
    Settings(usize),
}

pub struct Search {
    state: Entity<CommandState>,
    sort: Sort,
    files: Vec<Hit>,
    offers: Vec<Offer>,
    /// The servers to ask for symbols.
    clients: Vec<Client>,
    symbols: Vec<Hit>,
    /// The symbols are all there are: those of one file.
    one_file: bool,
    /// To be selected once it is listed.
    select: Option<usize>,
    /// What is listed, with the matched parts of each name.
    listed: [Vec<Listed>; 2],
    /// The places in `offers` that are listed after those.
    offered: Vec<(usize, Vec<Range<usize>>)>,
    _ask: Task<()>,
}

type Listed = (Hit, Vec<Range<usize>>);

impl EventEmitter<Chosen> for Search {}

impl Search {
    pub fn new(
        sort: Sort,
        scan: Option<&Scan>,
        offers: Vec<Offer>,
        clients: Vec<Client>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            state: cx.new(|cx| CommandState::new(window, cx)),
            sort,
            files: scan.map(files).unwrap_or_default(),
            offers,
            clients,
            symbols: Vec::new(),
            one_file: false,
            select: None,
            listed: Default::default(),
            offered: Vec::new(),
            _ask: Task::ready(()),
        };
        this.list("");
        this
    }

    #[cfg(test)]
    pub fn sort(&self) -> Sort {
        self.sort
    }

    /// The names of all that is listed.
    #[cfg(test)]
    pub fn names(&self) -> Vec<SharedString> {
        let hits = self.listed.iter().flatten().map(|(hit, _)| hit.name.clone());
        hits.chain(self.offered.iter().map(|(at, _)| self.offers[*at].name.clone())).collect()
    }

    /// Lists what is in the file at `path`, with what is around `cursor`
    /// selected.
    pub fn in_file(
        path: PathBuf,
        cursor: Position,
        answer: impl Future<Output = Result<Value>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = cx.new(|cx| CommandState::new(window, cx));
        state.update(cx, |state, cx| state.set_loading(true, window, cx));
        let _ask = cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                match answer {
                    Ok(answer) => (this.symbols, this.select) = members(&answer, &path, cursor),
                    Err(error) => log::warn!("listing the members of {}: {error:#}", path.display()),
                }
                this.state.update(cx, |state, cx| state.set_loading(false, window, cx));
                let typed = this.state.read(cx).query(cx);
                this.list(typed.trim());
                cx.notify();
            })
            .ok();
        });
        Self {
            state,
            sort: Sort::All,
            files: Vec::new(),
            offers: Vec::new(),
            clients: Vec::new(),
            symbols: Vec::new(),
            one_file: true,
            select: None,
            listed: Default::default(),
            offered: Vec::new(),
            _ask,
        }
    }

    /// Lists files as they are given, with the second one selected: the first
    /// is the one that is open.
    pub fn recent(paths: Vec<PathBuf>, base: &Path, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let symbols: Vec<_> = paths.into_iter().map(|path| file(path, base)).collect();
        let mut this = Self {
            state: cx.new(|cx| CommandState::new(window, cx)),
            sort: Sort::All,
            files: Vec::new(),
            offers: Vec::new(),
            clients: Vec::new(),
            select: (symbols.len() > 1).then_some(1),
            symbols,
            one_file: true,
            listed: Default::default(),
            offered: Vec::new(),
            _ask: Task::ready(()),
        };
        this.list("");
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }

    /// Goes to another tab and searches there for the same.
    fn show(&mut self, sort: Sort, window: &mut Window, cx: &mut Context<Self>) {
        if self.one_file {
            return;
        }
        self.sort = sort;
        let typed = self.state.read(cx).query(cx);
        self.look_for(&typed, window, cx);
        self.focus(window, cx);
    }

    fn step(&mut self, by: usize, window: &mut Window, cx: &mut Context<Self>) {
        let at = Sort::EACH.iter().position(|sort| *sort == self.sort).unwrap_or(0);
        self.show(Sort::EACH[(at + by) % Sort::EACH.len()], window, cx);
    }

    fn look_for(&mut self, typed: &str, window: &mut Window, cx: &mut Context<Self>) {
        let typed = typed.trim().to_string();
        self.list(&typed);
        cx.notify();
        if self.one_file {
            return;
        }
        let asks = !typed.is_empty() && self.sort.in_code();
        let clients = if asks { self.clients.clone() } else { Vec::new() };
        let state = self.state.clone();
        state.update(cx, |state, cx| state.set_loading(!clients.is_empty(), window, cx));
        if clients.is_empty() {
            self._ask = Task::ready(());
            return;
        }
        // Replacing the task drops the question about what was typed before.
        self._ask = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(ASK_DELAY).await;
            let asked = clients.iter().map(|client| client.request("workspace/symbol", json!({ "query": typed })));
            let answers = futures::future::join_all(asked).await;
            this.update_in(cx, |this, window, cx| {
                let mut found = None;
                for answer in answers {
                    match answer {
                        Ok(answer) => found.get_or_insert_with(Vec::new).extend(symbols(&answer)),
                        Err(error) => log::warn!("searching for {typed}: {error:#}"),
                    }
                }
                if let Some(found) = found {
                    this.symbols = found;
                }
                this.list(&typed);
                state.update(cx, |state, cx| state.set_loading(false, window, cx));
                cx.notify();
            })
            .ok();
        });
    }

    /// Earlier symbols that still fit stay listed until the server answers.
    fn list(&mut self, typed: &str) {
        self.listed = if self.one_file {
            if !typed.is_empty() {
                self.select = None;
            }
            [rank_members(typed, &self.symbols), Vec::new()]
        } else if typed.is_empty() {
            Default::default()
        } else {
            let sort = self.sort;
            let fits = |hit: &&Hit| sort != Sort::Classes || kinds::is_type(hit.icon);
            let symbols = if sort.in_code() { rank_symbols(typed, self.symbols.iter().filter(fits)) } else { Vec::new() };
            let files = matches!(sort, Sort::All | Sort::Files).then(|| rank_files(typed, &self.files));
            [symbols, files.unwrap_or_default()]
        };
        self.offered = match self.sort {
            Sort::Actions => offers::rank(typed, &self.offers),
            Sort::All if !typed.is_empty() => offers::rank(typed, &self.offers),
            _ => Vec::new(),
        };
        if self.sort == Sort::All {
            self.offered.truncate(FEW_OFFERS);
        }
    }

    fn choose(&mut self, index: IndexPath, cx: &mut Context<Self>) {
        if let Some(list) = self.listed.get(index.section) {
            if let Some((hit, _)) = list.get(index.row) {
                cx.emit(Chosen::Place(hit.clone()));
            }
        } else if let Some((at, _)) = self.offered.get(index.row) {
            cx.emit(match &self.offers[*at].goal {
                Goal::Run(action) => Chosen::Run(action.boxed_clone()),
                Goal::Settings(page) => Chosen::Settings(*page),
            });
        }
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let quiet = cx.theme().muted_foreground;
        let shown = self.sort;
        div().flex().gap(px(4.)).px(px(8.)).pt(px(8.)).children(Sort::EACH.map(|sort| {
            div()
                .id(sort.name())
                .debug_selector(|| format!("sort-{}", sort.name()))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(5.))
                .text_sm()
                .cursor_pointer()
                .map(|tab| if sort == shown { tab.bg(look::SELECTED.rgb()) } else { tab.text_color(quiet) })
                .child(sort.name())
                .on_click(cx.listener(move |this, _, window, cx| this.show(sort, window, cx)))
        }))
    }
}

impl Render for Search {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(row) = self.select.take() {
            // The palette knows its items after this frame.
            let state = self.state.clone();
            window.defer(cx, move |window, cx| {
                state.update(cx, |state, cx| {
                    state.set_selected_index(Some(IndexPath::new(row)), window, cx);
                });
            });
        }
        let one_file = self.one_file;
        let recent = self.symbols.first().is_some_and(Hit::is_file);
        let quiet = cx.theme().muted_foreground;
        let marked = cx.theme().primary;
        let [symbols, files] = &self.listed;
        let group = |label: &'static str, list: &[Listed]| {
            CommandGroup::new().label(label).items(list.iter().map(|hit| item(hit, quiet, marked)))
        };
        let offered = self.offered.iter().map(|(at, ranges)| offer(&self.offers[*at], ranges, quiet, marked));
        let typed = !self.state.read(cx).query(cx).trim().is_empty();
        let ready = !self.clients.is_empty() || !self.sort.in_code();
        let palette = Command::new(&self.state)
            .filterable(false)
            .bordered(false)
            .placeholder(if recent {
                "Search recent files"
            } else if one_file {
                "Search this file"
            } else if ready {
                self.sort.hint()
            } else if self.sort == Sort::All {
                "Search files and actions (C# support is not ready yet)"
            } else {
                "C# support is not ready yet"
            })
            // All groups are always there, so that a late answer about
            // symbols leaves a selected file selected.
            .group(group(if recent { "Recent files" } else if one_file { "In this file" } else { "Types and members" }, symbols))
            .when(!one_file, |list| {
                list.group(group("Files", files))
                    .group(CommandGroup::new().label("Actions and settings").items(offered))
            })
            .empty(move |_, _, _| {
                div().py_4().text_center().text_color(quiet).when(typed || one_file, |e| e.child("Nothing found"))
            })
            .on_query({
                let this = cx.entity().downgrade();
                move |typed, window, cx| {
                    this.update(cx, |this, cx| this.look_for(typed, window, cx)).ok();
                }
            })
            .on_confirm({
                let this = cx.entity().downgrade();
                move |index, _, cx| {
                    this.update(cx, |this, cx| this.choose(index, cx)).ok();
                }
            });
        // On its own, the palette's Escape first clears the text.
        div()
            .key_context("Everywhere")
            .capture_action(|_: &Cancel, window, cx| {
                cx.stop_propagation();
                window.close_dialog(cx);
            })
            .on_action(cx.listener(|this, _: &NextSort, window, cx| this.step(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousSort, window, cx| {
                this.step(Sort::EACH.len() - 1, window, cx)
            }))
            .when(!one_file, |all| all.child(self.render_tabs(cx)))
            .child(palette)
    }
}

/// A name with the parts that fit what was typed.
fn marked_name(name: &SharedString, ranges: &[Range<usize>], marked: Hsla) -> StyledText {
    let style = HighlightStyle {
        color: Some(marked),
        font_weight: Some(FontWeight::SEMIBOLD),
        ..Default::default()
    };
    StyledText::new(name.clone()).with_highlights(ranges.iter().map(|range| (range.clone(), style)))
}

/// A command with its keys, or a setting.
fn offer(offer: &Offer, ranges: &[Range<usize>], quiet: Hsla, marked: Hsla) -> CommandItem {
    let (name, note, keys, works) = (offer.name.clone(), offer.note.clone(), offer.keys.clone(), offer.works);
    let icon = matches!(offer.goal, Goal::Settings(_)).then_some(icons::SETTING);
    let ranges = ranges.to_vec();
    CommandItem::new().label(name.clone()).child(move |_, _| {
        div()
            .flex()
            .w_full()
            .items_center()
            .gap_2()
            .whitespace_nowrap()
            .child(div().flex().flex_none().size(px(16.)).children(icon))
            .child(div().flex_none().when(!works, |e| e.text_color(quiet)).child(marked_name(&name, &ranges, marked)))
            .child(div().flex_1().min_w_0().truncate().text_color(quiet).child(note.clone()))
            .children(keys.clone().map(|keys| div().flex_none().text_color(quiet).child(keys)))
    })
}

fn item((hit, ranges): &Listed, quiet: Hsla, marked: Hsla) -> CommandItem {
    let (hit, ranges) = (hit.clone(), ranges.clone());

    CommandItem::new().label(hit.name.clone()).child(move |_, _| {
        let name = marked_name(&hit.name, &ranges, marked);
        div()
            .flex()
            .w_full()
            .items_center()
            .gap_2()
            .whitespace_nowrap()
            .pl(rems(hit.depth as f32))
            .child(hit.icon)
            .child(div().flex_none().child(name))
            .child(div().min_w_0().truncate().text_color(quiet).child(hit.note.clone()))
    })
}

fn collect(nodes: &[Node], into: &mut Vec<PathBuf>) {
    for node in nodes {
        match node {
            Node::Dir { children, .. } => collect(children, into),
            Node::File(path) => into.push(path.clone()),
        }
    }
}

/// Every file of the project at `path`.
pub fn paths_of(scan: &Scan, path: &Path) -> Vec<PathBuf> {
    let mut paths = vec![path.to_path_buf()];
    for (project, nodes) in scan.solution.projects.iter().zip(&scan.files) {
        if project.path == path {
            collect(nodes, &mut paths);
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

/// Every file of a solution, once.
pub fn paths(scan: &Scan) -> Vec<PathBuf> {
    let mut paths = vec![scan.solution.path.clone()];
    paths.extend(scan.solution.projects.iter().map(|project| project.path.clone()));
    scan.files.iter().for_each(|nodes| collect(nodes, &mut paths));
    // A lone project is its own solution, and projects can share a folder.
    paths.sort();
    paths.dedup();
    paths
}

fn files(scan: &Scan) -> Vec<Hit> {
    let base = scan.solution.dir();
    paths(scan)
        .into_iter()
        .map(|path| file(path, base))
        .collect()
}

fn file(path: PathBuf, base: &Path) -> Hit {
    Hit {
        name: file_name(&path).into(),
        note: folder(&path, base).into(),
        icon: icons::file(&path),
        path,
        at: None,
        depth: 0,
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn folder(path: &Path, base: &Path) -> String {
    let folder = path.parent().unwrap_or(path);
    folder.strip_prefix(base).unwrap_or(folder).to_string_lossy().into_owned()
}

/// Reads the answer to `workspace/symbol`. What has no file is left out.
pub fn symbols(answer: &Value) -> Vec<Hit> {
    let found = answer.as_array().into_iter().flatten();
    found
        .filter_map(|symbol| {
            let path = lsp::path(symbol["location"]["uri"].as_str()?)?;
            let at = serde_json::from_value(symbol["location"]["range"]["start"].clone()).ok()?;
            // "in Greeter (project App (net11.0))", or only the project.
            let holder = symbol["containerName"].as_str().unwrap_or_default();
            let holder = holder.split_once(" (project ").map(|(holder, _)| holder);
            let file = file_name(&path);
            Some(Hit {
                name: symbol["name"].as_str()?.to_string().into(),
                note: holder.map(|holder| format!("{holder}, {file}")).unwrap_or(file).into(),
                path,
                at: Some(at),
                icon: kinds::symbol(&symbol["kind"]),
                depth: 0,
            })
        })
        .collect()
}


/// Reads the answer to `textDocument/documentSymbol`, without the namespaces,
/// and finds the innermost member around `cursor`.
pub fn members(answer: &Value, path: &Path, cursor: Position) -> (Vec<Hit>, Option<usize>) {
    fn collect(symbols: &Value, holder: &str, depth: usize, add: &mut impl FnMut(&Value, &str, usize)) {
        for symbol in symbols.as_array().into_iter().flatten() {
            if symbol["kind"] == 3 {
                collect(&symbol["children"], holder, depth, add);
            } else {
                add(symbol, holder, depth);
                let name = symbol["name"].as_str().unwrap_or_default();
                collect(&symbol["children"], name, depth + 1, add);
            }
        }
    }
    let (mut hits, mut around) = (Vec::new(), None);
    let range = |value: &Value| serde_json::from_value::<lsp_types::Range>(value.clone()).ok();
    collect(answer, "", 0, &mut |symbol, holder, depth| {
        let (Some(name), Some(at)) = (symbol["name"].as_str(), range(&symbol["selectionRange"])) else {
            return;
        };
        // What is inside comes after what it is in.
        if range(&symbol["range"]).is_some_and(|range| range.start <= cursor && cursor <= range.end) {
            around = Some(hits.len());
        }
        hits.push(Hit {
            name: name.to_string().into(),
            path: path.to_path_buf(),
            at: Some(at.start),
            note: holder.to_string().into(),
            icon: kinds::symbol(&symbol["kind"]),
            depth,
        });
    });
    (hits, around)
}

/// The whole tree, or the best matches with what they are in.
fn rank_members(typed: &str, members: &[Hit]) -> Vec<Listed> {
    if typed.is_empty() {
        let plain = |hit: &Hit| match hit.is_file() {
            true => hit.clone(),
            false => Hit { note: SharedString::default(), ..hit.clone() },
        };
        return members.iter().map(|hit| (plain(hit), Vec::new())).collect();
    }
    let mut ranked: Vec<_> = members
        .iter()
        .filter_map(|hit| {
            // Not the types behind the name.
            let name = match hit.is_file() {
                true => &hit.name,
                false => hit.name.split(['(', '<', '[']).next()?.split(" : ").next()?,
            };
            let (rank, ranges) = matched(typed, name)?;
            Some((rank, (Hit { depth: 0, ..hit.clone() }, ranges)))
        })
        .collect();
    // Keeps the order of the file among equals.
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, listed)| listed).collect()
}

/// The server also takes `Type.Member`; only the last part is in the name.
fn rank_symbols<'a>(typed: &str, symbols: impl Iterator<Item = &'a Hit>) -> Vec<Listed> {
    let mut ranked = rank(typed.rsplit('.').next().unwrap_or(typed), symbols);
    // The same place again, from a project built for several frameworks.
    ranked.dedup_by(|a, b| (&a.0.path, a.0.at) == (&b.0.path, b.0.at));
    ranked.truncate(MAX_HITS);
    ranked
}

/// `models/us` looks for `us` in folders that end with `models`.
fn rank_files(typed: &str, files: &[Hit]) -> Vec<Listed> {
    let plain = |text: &str| text.replace('\\', "/").to_lowercase();
    let typed = typed.replace('\\', "/");
    let (inside, name) = typed.rsplit_once('/').unwrap_or(("", &typed));
    let inside = plain(inside);
    let mut ranked = rank(name, files.iter().filter(|file| plain(&file.note).ends_with(&inside)));
    ranked.truncate(MAX_HITS);
    ranked
}

/// Best match first, then the shortest name.
fn rank<'a>(typed: &str, hits: impl Iterator<Item = &'a Hit>) -> Vec<Listed> {
    let mut ranked: Vec<_> = hits
        .filter_map(|hit| matched(typed, &hit.name).map(|(rank, ranges)| (rank, hit, ranges)))
        .collect();
    ranked.sort_by_key(|(rank, hit, _)| (*rank, hit.name.len(), &hit.name, &hit.path, hit.at));
    ranked.into_iter().map(|(_, hit, ranges)| (hit.clone(), ranges)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(listed: &[Listed]) -> Vec<&str> {
        listed.iter().map(|(hit, _)| hit.name.as_ref()).collect()
    }

    fn file(folder: &str, name: &str) -> Hit {
        Hit {
            name: name.to_string().into(),
            path: Path::new(folder).join(name),
            at: None,
            note: folder.to_string().into(),
            icon: crate::icons::CSHARP,
            depth: 0,
        }
    }

    #[test]
    fn files_rank_by_name_and_folder() {
        let files = [
            file(r"App\Models", "UserStore.cs"),
            file(r"App\Models", "User.cs"),
            file(r"App\Views", "User.cs"),
            file("App", "SuperUser.cs"),
            file("App", "UtcStamp.cs"),
        ];
        assert_eq!(names(&rank_files("user", &files)), ["User.cs", "User.cs", "UserStore.cs", "SuperUser.cs"]);
        assert_eq!(names(&rank_files("USt", &files)), ["UtcStamp.cs", "UserStore.cs"]);
        for typed in ["models/user", r"app\models\user"] {
            let found = rank_files(typed, &files);
            assert_eq!(names(&found), ["User.cs", "UserStore.cs"], "{typed}");
        }
    }

    #[test]
    fn symbols_say_where_they_are() {
        let uri = if cfg!(windows) { "file:///c%3A/a/Greeter.cs" } else { "file:///a/Greeter.cs" };
        let symbol = |name, kind, uri, holder| {
            let start = json!({ "line": 1, "character": 6 });
            json!({ "name": name, "kind": kind, "containerName": holder,
                "location": { "uri": uri, "range": { "start": start, "end": start } } })
        };
        let found = symbols(&json!([
            symbol("Greet", 6, uri, "in Greeter (project App (net11.0))"),
            symbol("Greet", 6, uri, "in Greeter (project App (net10.0))"),
            symbol("Greeter", 5, uri, "project App (net11.0)"),
            symbol("Made", 5, "roslyn-source-generated://x/y.cs", ""),
        ]));
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].note, "in Greeter, Greeter.cs");
        assert_eq!(found[2].note, "Greeter.cs");
        assert_eq!(found[2].icon, crate::icons::TYPE);
        assert_eq!(names(&rank_symbols("Greeter.gr", found[..2].iter())), ["Greet"]);
    }
}
