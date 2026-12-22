//! Search everywhere: types, members and files in one list.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    time::Duration,
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IndexPath, Sizable as _,
    command::{Command, CommandGroup, CommandItem, CommandState},
    input::Position,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    Context, Entity, EventEmitter, FontWeight, HighlightStyle, Hsla, SharedString, StyledText, Task,
    Window, div,
};
use serde_json::{Value, json};

use crate::{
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
    client: Option<Client>,
    symbols: Vec<Hit>,
    /// What is listed, with the matched parts of each name.
    listed: [Vec<Listed>; 2],
    _ask: Task<()>,
}

type Listed = (Hit, Vec<Range<usize>>);

impl EventEmitter<Chosen> for Search {}

impl Search {
    pub fn new(scan: &Scan, client: Option<Client>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            state: cx.new(|cx| CommandState::new(window, cx)),
            files: files(scan),
            client,
            symbols: Vec::new(),
            listed: Default::default(),
            _ask: Task::ready(()),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }

    fn look_for(&mut self, typed: &str, window: &mut Window, cx: &mut Context<Self>) {
        let typed = typed.trim().to_string();
        self.list(&typed);
        cx.notify();
        let client = self.client.clone().filter(|_| !typed.is_empty());
        let state = self.state.clone();
        state.update(cx, |state, cx| state.set_loading(client.is_some(), window, cx));
        let Some(client) = client else {
            self._ask = Task::ready(());
            return;
        };
        // Replacing the task drops the question about what was typed before.
        self._ask = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(ASK_DELAY).await;
            let answer = client.request("workspace/symbol", json!({ "query": typed })).await;
            this.update_in(cx, |this, window, cx| {
                match answer {
                    Ok(answer) => this.symbols = symbols(&answer),
                    Err(error) => log::warn!("searching for {typed}: {error:#}"),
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
        self.listed = if typed.is_empty() {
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quiet = cx.theme().muted_foreground;
        let marked = cx.theme().primary;
        let [symbols, files] = &self.listed;
        let group = |label: &'static str, list: &[Listed]| {
            CommandGroup::new().label(label).items(list.iter().map(|hit| item(hit, quiet, marked)))
        };
        let typed = !self.state.read(cx).query(cx).trim().is_empty();
        Command::new(&self.state)
            .filterable(false)
            .bordered(false)
            .placeholder(if self.client.is_some() {
                "Search types, members and files"
            } else {
                "Search files (C# support is not ready yet)"
            })
            // Both groups are always there, so that a late answer about
            // symbols leaves a selected file selected.
            .group(group("Types and members", symbols))
            .group(group("Files", files))
            .empty(move |_, _, _| {
                div().py_4().text_center().text_color(quiet).when(typed, |e| e.child("Nothing found"))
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
            })
    }
}

fn item((hit, ranges): &Listed, quiet: Hsla, marked: Hsla) -> CommandItem {
    let (hit, ranges) = (hit.clone(), ranges.clone());
    let icon = match hit.kind {
        Kind::Type => IconName::Box,
        Kind::Method => IconName::SquareFunction,
        Kind::Member => IconName::Tag,
        Kind::File => IconName::File,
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
            .child(Icon::new(icon.clone()).small().text_color(quiet))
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
        .map(|path| Hit {
            name: file_name(&path).into(),
            note: folder(&path, base).into(),
            path,
            at: None,
            kind: Kind::File,
        })
        .collect()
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
                // The numbers are LSP's SymbolKind.
                kind: match symbol["kind"].as_u64()? {
                    5 | 10 | 11 | 23 => Kind::Type,
                    6 | 9 | 12 => Kind::Method,
                    _ => Kind::Member,
                },
            })
        })
        .collect()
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
