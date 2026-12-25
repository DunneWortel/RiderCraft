//! Search everywhere: types, members and files in one list. Also the members
//! of one file.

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
    Context, Entity, EventEmitter, FontWeight, HighlightStyle, Hsla, SharedString, StyledText, Task,
    Window, div, rems,
};
use serde_json::{Value, json};

use crate::{
    icons,
    csharp::matched,
    lsp::{self, Client},
    solution::{Node, Scan},
};

/// How long typing has to pause before the server is asked.
const ASK_DELAY: Duration = Duration::from_millis(120);
const MAX_HITS: usize = 30;

/// Something to go to.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub name: SharedString,
    pub path: PathBuf,
    /// In UTF-16 columns, as the server counts.
    pub at: Option<Position>,
    /// Where it is, shown behind the name.
    note: SharedString,
    kind: Kind,
    /// How far it is nested in others of the list.
    depth: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Type,
    Method,
    Member,
    File,
}

/// A hit was chosen.
pub struct Chosen(pub Hit);

pub struct Search {
    state: Entity<CommandState>,
    files: Vec<Hit>,
    /// The servers to ask for symbols.
    clients: Vec<Client>,
    symbols: Vec<Hit>,
    /// The symbols are all there are: those of one file.
    one_file: bool,
    /// To be selected once it is listed.
    select: Option<usize>,
    /// What is listed, with the matched parts of each name.
    listed: [Vec<Listed>; 2],
    _ask: Task<()>,
}

type Listed = (Hit, Vec<Range<usize>>);

impl EventEmitter<Chosen> for Search {}

impl Search {
    pub fn new(scan: &Scan, clients: Vec<Client>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            state: cx.new(|cx| CommandState::new(window, cx)),
            files: files(scan),
            clients,
            symbols: Vec::new(),
            one_file: false,
            select: None,
            listed: Default::default(),
            _ask: Task::ready(()),
        }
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
            files: Vec::new(),
            clients: Vec::new(),
            symbols: Vec::new(),
            one_file: true,
            select: None,
            listed: Default::default(),
            _ask,
        }
    }

    /// Lists files as they are given, with the second one selected: the first
    /// is the one that is open.
    pub fn recent(paths: Vec<PathBuf>, base: &Path, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let symbols: Vec<_> = paths.into_iter().map(|path| file(path, base)).collect();
        let mut this = Self {
            state: cx.new(|cx| CommandState::new(window, cx)),
            files: Vec::new(),
            clients: Vec::new(),
            select: (symbols.len() > 1).then_some(1),
            symbols,
            one_file: true,
            listed: Default::default(),
            _ask: Task::ready(()),
        };
        this.list("");
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }

    fn look_for(&mut self, typed: &str, window: &mut Window, cx: &mut Context<Self>) {
        let typed = typed.trim().to_string();
        self.list(&typed);
        cx.notify();
        if self.one_file {
            return;
        }
        let clients = if typed.is_empty() { Vec::new() } else { self.clients.clone() };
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
            [rank_symbols(typed, &self.symbols), rank_files(typed, &self.files)]
        };
    }

    fn choose(&mut self, index: IndexPath, cx: &mut Context<Self>) {
        if let Some((hit, _)) = self.listed.get(index.section).and_then(|list| list.get(index.row)) {
            cx.emit(Chosen(hit.clone()));
        }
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
        let recent = self.symbols.first().is_some_and(|hit| hit.kind == Kind::File);
        let quiet = cx.theme().muted_foreground;
        let marked = cx.theme().primary;
        let [symbols, files] = &self.listed;
        let group = |label: &'static str, list: &[Listed]| {
            CommandGroup::new().label(label).items(list.iter().map(|hit| item(hit, quiet, marked)))
        };
        let typed = !self.state.read(cx).query(cx).trim().is_empty();
        let palette = Command::new(&self.state)
            .filterable(false)
            .bordered(false)
            .placeholder(if recent {
                "Search recent files"
            } else if one_file {
                "Search this file"
            } else if !self.clients.is_empty() {
                "Search types, members and files"
            } else {
                "Search files (C# support is not ready yet)"
            })
            // Both groups are always there, so that a late answer about
            // symbols leaves a selected file selected.
            .group(group(if recent { "Recent files" } else if one_file { "In this file" } else { "Types and members" }, symbols))
            .when(!one_file, |list| list.group(group("Files", files)))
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
            .capture_action(|_: &Cancel, window, cx| {
                cx.stop_propagation();
                window.close_dialog(cx);
            })
            .child(palette)
    }
}

fn item((hit, ranges): &Listed, quiet: Hsla, marked: Hsla) -> CommandItem {
    let (hit, ranges) = (hit.clone(), ranges.clone());
    let icon = match hit.kind {
        Kind::Type => icons::TYPE,
        Kind::Method => icons::METHOD,
        Kind::Member => icons::PROPERTY,
        Kind::File => icons::file(std::path::Path::new(hit.name.as_ref())),
    };
    CommandItem::new().label(hit.name.clone()).child(move |_, _| {
        let style = HighlightStyle {
            color: Some(marked),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let name = StyledText::new(hit.name.clone())
            .with_highlights(ranges.iter().map(|range| (range.clone(), style)));
        div()
            .flex()
            .w_full()
            .items_center()
            .gap_2()
            .whitespace_nowrap()
            .pl(rems(hit.depth as f32))
            .child(icon)
            .child(div().flex_none().child(name))
            .child(div().min_w_0().truncate().text_color(quiet).child(hit.note.clone()))
    })
}

/// Every file of a solution, once.
pub fn paths(scan: &Scan) -> Vec<PathBuf> {
    fn collect(nodes: &[Node], into: &mut Vec<PathBuf>) {
        for node in nodes {
            match node {
                Node::Dir { children, .. } => collect(children, into),
                Node::File(path) => into.push(path.clone()),
            }
        }
    }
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
        path,
        at: None,
        kind: Kind::File,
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
                kind: kind(&symbol["kind"]),
                depth: 0,
            })
        })
        .collect()
}

/// From the numbers of LSP's `SymbolKind`.
fn kind(number: &Value) -> Kind {
    match number.as_u64() {
        Some(5 | 10 | 11 | 23) => Kind::Type,
        Some(6 | 9 | 12 | 25) => Kind::Method,
        _ => Kind::Member,
    }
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
            kind: kind(&symbol["kind"]),
            depth,
        });
    });
    (hits, around)
}

/// The whole tree, or the best matches with what they are in.
fn rank_members(typed: &str, members: &[Hit]) -> Vec<Listed> {
    if typed.is_empty() {
        let plain = |hit: &Hit| match hit.kind {
            Kind::File => hit.clone(),
            _ => Hit { note: SharedString::default(), ..hit.clone() },
        };
        return members.iter().map(|hit| (plain(hit), Vec::new())).collect();
    }
    let mut ranked: Vec<_> = members
        .iter()
        .filter_map(|hit| {
            // Not the types behind the name.
            let name = match hit.kind {
                Kind::File => &hit.name,
                _ => hit.name.split(['(', '<', '[']).next()?.split(" : ").next()?,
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
fn rank_symbols(typed: &str, symbols: &[Hit]) -> Vec<Listed> {
    let mut ranked = rank(typed.rsplit('.').next().unwrap_or(typed), symbols.iter());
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
            kind: Kind::File,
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
        assert_eq!(found[2].kind, Kind::Type);
        assert_eq!(names(&rank_symbols("Greeter.gr", &found[..2])), ["Greet"]);
    }
}
