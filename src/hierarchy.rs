//! Who calls a member, or which types a type comes from, as a tree that is asked for bit by bit.

use std::path::PathBuf;

use lsp_types::Position;
use serde_json::{Value, json};

use crate::lsp;

/// Which way a tree goes from what it starts with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Way {
    Callers,
    Callees,
    /// What a type is made from.
    Bases,
    /// What is made from a type.
    Derived,
}

impl Way {
    /// Whether it goes through types and not through calls.
    pub fn of_types(self) -> bool {
        matches!(self, Self::Bases | Self::Derived)
    }

    /// What the server is asked for the item at the start.
    pub fn start(self) -> &'static str {
        match self.of_types() {
            true => "textDocument/prepareTypeHierarchy",
            false => "textDocument/prepareCallHierarchy",
        }
    }

    /// What the server is asked for what is below an item.
    pub fn below(self) -> &'static str {
        match self {
            Self::Callers => "callHierarchy/incomingCalls",
            Self::Callees => "callHierarchy/outgoingCalls",
            Self::Bases => "typeHierarchy/supertypes",
            Self::Derived => "typeHierarchy/subtypes",
        }
    }

    /// Where an answer has its item. The answer is the item itself without one.
    fn key(self) -> Option<&'static str> {
        match self {
            Self::Callers => Some("from"),
            Self::Callees => Some("to"),
            Self::Bases | Self::Derived => None,
        }
    }
}

/// A member or type in the tree.
#[derive(Debug)]
pub struct Node {
    pub name: String,
    /// Where it belongs to, such as its class.
    pub detail: String,
    /// The number that the protocol has for methods, classes and so on.
    pub kind: u64,
    pub path: PathBuf,
    /// Where its name is.
    pub at: Position,
    /// Where the calls are that connect it with the node above.
    pub calls: Vec<Position>,
    /// The file of those calls.
    calls_in: PathBuf,
    /// The call to go to next.
    turn: usize,
    /// It is also further up, so going on would not end.
    pub again: bool,
    pub open: bool,
    /// The server was asked what is below.
    pub waiting: bool,
    /// What is below, once the server told.
    below: Option<Vec<usize>>,
    above: Option<usize>,
    item: Value,
}

impl Node {
    fn read(item: &Value) -> Option<Self> {
        let path = lsp::path(item["uri"].as_str()?)?;
        Some(Self {
            name: item["name"].as_str()?.to_string(),
            detail: item["detail"].as_str().unwrap_or_default().to_string(),
            kind: item["kind"].as_u64().unwrap_or_default(),
            at: serde_json::from_value(item["selectionRange"]["start"].clone()).ok()?,
            calls: Vec::new(),
            calls_in: path.clone(),
            path,
            turn: 0,
            again: false,
            open: false,
            waiting: false,
            below: None,
            above: None,
            item: item.clone(),
        })
    }

    fn is(&self, other: &Self) -> bool {
        (&self.path, self.at, &self.name) == (&other.path, other.at, &other.name)
    }

    /// Whether there is something below, as far as is known.
    pub fn opens(&self) -> bool {
        !self.again && self.below.as_ref().is_none_or(|below| !below.is_empty())
    }
}

/// The tree. The first node is where it starts.
#[derive(Debug)]
pub struct Hierarchy {
    pub way: Way,
    pub nodes: Vec<Node>,
}

impl Hierarchy {
    /// `items` is what the server answered for the cursor.
    pub fn new(way: Way, items: &Value) -> Option<Self> {
        Some(Self { way, nodes: vec![Node::read(items.get(0)?)?] })
    }

    /// The same start, looked at another way or again.
    pub fn again(&self, way: Way) -> Self {
        Self { way, nodes: Node::read(&self.nodes[0].item).into_iter().collect() }
    }

    /// What to ask the server for what is below a node, or nothing if that is known.
    pub fn ask(&mut self, index: usize) -> Option<(&'static str, Value)> {
        let node = &mut self.nodes[index];
        if node.waiting || node.again || node.below.is_some() {
            return None;
        }
        node.waiting = true;
        Some((self.way.below(), json!({ "item": node.item })))
    }

    /// Takes what the server answered about a node.
    pub fn fill(&mut self, index: usize, answer: &Value) {
        let mut found: Vec<Node> = Vec::new();
        for one in answer.as_array().into_iter().flatten() {
            let item = self.way.key().map_or(one, |key| &one[key]);
            let Some(mut node) = Node::read(item) else { continue };
            let places = one["fromRanges"].as_array().into_iter().flatten();
            node.calls = places.filter_map(|place| serde_json::from_value(place["start"].clone()).ok()).collect();
            // Calls stand in what calls.
            if self.way == Way::Callees {
                node.calls_in = self.nodes[index].path.clone();
            }
            // A project built for several frameworks reports each once for each.
            match found.iter_mut().find(|other| other.is(&node)) {
                Some(other) => other.calls.extend(node.calls),
                None => found.push(node),
            }
        }
        for node in &mut found {
            node.calls.sort();
            node.calls.dedup();
            node.above = Some(index);
            node.again = self.line_up(index).any(|above| self.nodes[above].is(node));
        }
        let first = self.nodes.len();
        self.nodes.extend(found);
        let below = (first..self.nodes.len()).collect();
        let node = &mut self.nodes[index];
        (node.waiting, node.open, node.below) = (false, true, Some(below));
    }

    /// Has a node be asked for again after the server could not answer.
    pub fn fail(&mut self, index: usize) {
        self.nodes[index].waiting = false;
    }

    /// A node and all that are above it.
    fn line_up(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(Some(index), |index| self.nodes[*index].above)
    }

    /// The nodes that show, from the top, and how deep each is.
    pub fn rows(&self) -> Vec<(usize, usize)> {
        let (mut rows, mut next) = (Vec::new(), vec![(0, 0)]);
        while let Some((index, depth)) = next.pop() {
            rows.push((index, depth));
            let node = &self.nodes[index];
            if node.open {
                next.extend(node.below.iter().flatten().rev().map(|below| (*below, depth + 1)));
            }
        }
        rows
    }

    /// The next of the calls that a node is for, or its declaration if it is for none.
    pub fn go(&mut self, index: usize) -> (PathBuf, Position) {
        let node = &mut self.nodes[index];
        if node.calls.is_empty() {
            return (node.path.clone(), node.at);
        }
        let at = node.calls[node.turn % node.calls.len()];
        node.turn = (node.turn + 1) % node.calls.len();
        (node.calls_in.clone(), at)
    }
}

#[cfg(test)]
mod tests {
    use lsp_types::Position;
    use serde_json::{Value, json};

    use super::{Hierarchy, Way};
    use crate::lsp;

    fn file(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(name)
    }

    fn item(name: &str, row: u32) -> Value {
        let range = json!({ "start": { "line": row, "character": 4 }, "end": { "line": row, "character": 9 } });
        let uri = lsp::uri(&file(&format!("{name}.cs"))).unwrap();
        json!({ "name": name, "kind": 6, "detail": "App", "uri": uri, "range": range, "selectionRange": range })
    }

    fn call(key: &str, name: &str, rows: &[u32]) -> Value {
        let at = |row: &u32| json!({ "start": { "line": row, "character": 1 }, "end": { "line": row, "character": 2 } });
        json!({ key: item(name, 1), "fromRanges": rows.iter().map(at).collect::<Vec<_>>() })
    }

    fn shown(tree: &Hierarchy) -> Vec<String> {
        tree.rows().iter().map(|(index, depth)| format!("{}{}", " ".repeat(*depth), tree.nodes[*index].name)).collect()
    }

    #[test]
    fn grows_as_it_is_asked() {
        let mut tree = Hierarchy::new(Way::Callers, &json!([item("Area", 1)])).unwrap();
        let (method, params) = tree.ask(0).unwrap();
        assert_eq!((method, &params["item"]["name"]), ("callHierarchy/incomingCalls", &json!("Area")));
        assert!(tree.ask(0).is_none(), "it is asked for already");
        tree.fill(0, &json!([call("from", "Draw", &[7, 3]), call("from", "Print", &[5]), call("from", "Draw", &[3])]));
        assert_eq!(shown(&tree), ["Area", " Draw", " Print"]);
        assert!(tree.ask(0).is_none());

        // The calls one after another, then the first again.
        let rows: Vec<_> = (0..3).map(|_| tree.go(1)).collect();
        let at = |row| (file("Draw.cs"), Position::new(row, 1));
        assert_eq!(rows, [at(3), at(7), at(3)]);

        // What calls itself ends there.
        assert!(tree.ask(1).is_some());
        tree.fill(1, &json!([call("from", "Area", &[2])]));
        assert_eq!(shown(&tree), ["Area", " Draw", "  Area", " Print"]);
        assert!(tree.nodes[3].again && !tree.nodes[3].opens() && tree.ask(3).is_none());

        tree.ask(2).unwrap();
        tree.fill(2, &Value::Null);
        assert!(!tree.nodes[2].opens());
        tree.nodes[0].open = false;
        assert_eq!(shown(&tree), ["Area"]);
    }

    #[test]
    fn calls_stand_in_what_calls() {
        let tree = Hierarchy::new(Way::Callers, &json!([item("Area", 1)])).unwrap();
        let mut tree = tree.again(Way::Callees);
        assert_eq!(tree.ask(0).unwrap().0, "callHierarchy/outgoingCalls");
        tree.fail(0);
        assert!(tree.ask(0).is_some(), "it can be asked for again");
        tree.fill(0, &json!([call("to", "Side", &[9])]));
        assert_eq!(tree.go(1), (file("Area.cs"), Position::new(9, 1)));
        assert_eq!((tree.nodes[1].path.clone(), tree.nodes[1].at), (file("Side.cs"), Position::new(1, 4)));
        assert!(Hierarchy::new(Way::Callees, &Value::Null).is_none());
    }

    #[test]
    fn types_are_answered_without_calls() {
        let mut tree = Hierarchy::new(Way::Bases, &json!([item("Dot", 1)])).unwrap();
        assert_eq!(tree.ask(0).unwrap().0, "typeHierarchy/supertypes");
        tree.fill(0, &json!([item("Shape", 2), item("IShape", 3)]));
        assert_eq!(shown(&tree), ["Dot", " Shape", " IShape"]);
        assert_eq!(tree.go(2), (file("IShape.cs"), Position::new(3, 4)));
        assert_eq!(tree.again(Way::Derived).ask(0).unwrap().0, "typeHierarchy/subtypes");
    }
}

/// What Roslyn really answers.
#[cfg(test)]
mod server {
    use futures::StreamExt as _;
    use serde_json::json;

    use super::{Hierarchy, Way};
    use crate::{
        csharp::{self, Buffer},
        lsp::{self, Client, Event},
    };

    const CODE: &str = "namespace N;
interface IShape { int Area(); }
class Dot : IShape {
    public int Area() => Twice(1) + Twice(2);
    int Twice(int x) => x * 2;
    public int Side { get => Twice(3); }
    public Dot() { Twice(4); }
}
class Fat : Dot { int M() => Area(); }
";

    #[test]
    #[ignore = "starts the C# language server"]
    fn roslyn_fills_the_tree() {
        let dir = std::env::temp_dir().join(format!("ridercraft-hierarchy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (project, path) = (dir.join("App.csproj"), dir.join("Shape.cs"));
        let framework = "<PropertyGroup><TargetFramework>net11.0</TargetFramework></PropertyGroup>";
        std::fs::write(&project, format!(r#"<Project Sdk="Microsoft.NET.Sdk">{framework}</Project>"#)).unwrap();
        std::fs::write(&path, CODE).unwrap();
        futures::executor::block_on(async {
            let language = lsp::Language::CSharp;
            let (client, mut events) =
                Client::start(language, &language.installed().unwrap(), &project, &[]).await.unwrap();
            while events.next().await.unwrap() != Event::Loaded {}
            let text = ropey::Rope::from_str(CODE);
            let _buffer = Buffer::open(client.clone(), lsp::uri(&path).unwrap(), &text);
            let below = async |way: Way, word: &str| {
                let at = csharp::to_utf16(&text, CODE.find(word).unwrap());
                let start = json!({ "textDocument": { "uri": lsp::uri(&path).unwrap() }, "position": at });
                let mut tree = Hierarchy::new(way, &client.request(way.start(), start).await.unwrap()).unwrap();
                let (method, params) = tree.ask(0).unwrap();
                tree.fill(0, &client.request(method, params).await.unwrap());
                let mut names: Vec<_> = tree.nodes.iter().map(|node| (node.name.clone(), node.calls.len())).collect();
                names[1..].sort();
                names
            };
            let named = |names: &[(&str, usize)]| -> Vec<_> {
                names.iter().map(|(name, calls)| (name.to_string(), *calls)).collect()
            };
            let callers = below(Way::Callers, "Twice(int").await;
            assert_eq!(callers, named(&[("Dot.Twice(int)", 0), ("Dot.Area()", 2), ("Dot.Dot()", 1), ("Dot.Side", 1)]));
            let callees = below(Way::Callees, "Area() =>").await;
            assert_eq!(callees, named(&[("Dot.Area()", 0), ("Dot.Twice(int)", 2)]));
            // Inside a member the type around it is meant.
            assert_eq!(below(Way::Bases, "Area() =>").await, named(&[("Dot", 0), ("IShape", 0)]));
            assert_eq!(below(Way::Derived, "Dot :").await, named(&[("Dot", 0), ("Fat", 0)]));
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
