//! What the usages of a symbol do with it, and the tree they are listed in.

use std::{
    cell::RefCell,
    collections::HashSet,
    ops::Range,
    path::{Path, PathBuf},
};

use tree_sitter::{Node, Parser, Tree};

/// What a place does with the symbol, in the order of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Invocation,
    Write,
    ReadWrite,
    Read,
    New,
    Base,
    Attribute,
    Type,
    TypeArgument,
    Check,
    /// `Console` in `Console.WriteLine()`.
    Static,
    NamedArgument,
    Nameof,
    Using,
    Documentation,
    Comment,
    Other,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Kind::Invocation => "Invocations",
            Kind::Write => "Write accesses",
            Kind::ReadWrite => "Read/write accesses",
            Kind::Read => "Read accesses",
            Kind::New => "Object creations",
            Kind::Base => "Base types",
            Kind::Attribute => "Attributes",
            Kind::Type => "Type references",
            Kind::TypeArgument => "Type arguments",
            Kind::Check => "Type checks and casts",
            Kind::Static => "Static member accesses",
            Kind::NamedArgument => "Named arguments",
            Kind::Nameof => "nameof expressions",
            Kind::Using => "Using directives",
            Kind::Documentation => "Documentation comments",
            Kind::Comment => "Comments",
            Kind::Other => "Other usages",
        }
    }

    /// Only a type is used like this.
    fn is_of_type(self) -> bool {
        matches!(self, Kind::New | Kind::Base | Kind::Attribute | Kind::Type | Kind::TypeArgument | Kind::Check)
    }
}

pub fn parse(source: &str) -> Option<Tree> {
    thread_local! {
        static PARSER: RefCell<Parser> = RefCell::new({
            let mut parser = Parser::new();
            parser.set_language(&tree_sitter_c_sharp::LANGUAGE.into()).expect("the grammar fits the library");
            parser
        });
    }
    PARSER.with_borrow_mut(|parser| parser.parse(source, None))
}

fn has(node: Node, field: &str, child: Node) -> bool {
    node.child_by_field_name(field) == Some(child)
}

/// If a node has a word or sign of its own, such as `out` or `++`.
fn says(node: Node, sign: &str) -> bool {
    (0..node.child_count()).filter_map(|at| node.child(at as u32)).any(|child| child.kind() == sign)
}

/// If the name is all that `parent` stands for, as in `(name)` and `a.name`.
fn stands_for(parent: Node, node: Node) -> bool {
    match parent.kind() {
        "generic_name" => node.kind() == "identifier",
        "qualified_name" | "alias_qualified_name" | "member_access_expression" | "member_binding_expression" => {
            has(parent, "name", node)
        }
        "conditional_access_expression" => !has(parent, "condition", node),
        "parenthesized_expression" | "nullable_type" | "array_type" | "pointer_type" | "ref_type" | "scoped_type" => {
            true
        }
        "postfix_unary_expression" => says(parent, "!"),
        // `(a, b) = (1, 2)`
        "argument" => parent.parent().is_some_and(|tuple| tuple.kind() == "tuple_expression" && written(tuple)),
        "tuple_expression" => written(parent),
        _ => false,
    }
}

/// If a node is what an assignment changes, on its own or in a tuple.
fn written(node: Node) -> bool {
    let Some(parent) = node.parent() else { return false };
    match parent.kind() {
        "assignment_expression" => has(parent, "left", node),
        "argument" | "tuple_expression" => written(parent),
        _ => false,
    }
}

/// What the name at `at`, in bytes, is used for.
pub fn kind(tree: &Tree, source: &str, at: Range<usize>) -> Kind {
    let Some(mut node) = tree.root_node().descendant_for_byte_range(at.start, at.end) else { return Kind::Other };
    if node.kind() == "comment" {
        let text = &source[node.byte_range()];
        let documents = text.starts_with("///") || text.starts_with("/**");
        return if documents { Kind::Documentation } else { Kind::Comment };
    }
    let mut above = node;
    while let Some(parent) = above.parent() {
        match parent.kind() {
            "using_directive" => return Kind::Using,
            "invocation_expression" if !has(parent, "function", above) => {
                let function = parent.child_by_field_name("function").map(|function| &source[function.byte_range()]);
                if function == Some("nameof") {
                    return Kind::Nameof;
                }
            }
            _ => {}
        }
        above = parent;
    }
    while let Some(parent) = node.parent().filter(|parent| stands_for(*parent, node)) {
        node = parent;
    }
    let Some(parent) = node.parent() else { return Kind::Other };
    match parent.kind() {
        "invocation_expression" if has(parent, "function", node) => Kind::Invocation,
        "attribute" => Kind::Attribute,
        "base_list" | "primary_constructor_base_type" => Kind::Base,
        "object_creation_expression" if has(parent, "type", node) => Kind::New,
        "assignment_expression" if has(parent, "left", node) => match says(parent, "=") {
            true => Kind::Write,
            false => Kind::ReadWrite,
        },
        // `person with { Name = "" }`
        "with_initializer" if parent.child(0) == Some(node) => Kind::Write,
        "prefix_unary_expression" | "postfix_unary_expression" if says(parent, "++") || says(parent, "--") => {
            Kind::ReadWrite
        }
        "argument" if has(parent, "name", node) => Kind::NamedArgument,
        "argument" if says(parent, "out") => Kind::Write,
        "argument" if says(parent, "ref") => Kind::ReadWrite,
        "type_argument_list" => Kind::TypeArgument,
        "cast_expression" | "declaration_pattern" | "recursive_pattern" | "type_pattern" if has(parent, "type", node) => {
            Kind::Check
        }
        "type_pattern" => Kind::Check,
        "as_expression" | "is_expression" if has(parent, "right", node) => Kind::Check,
        "explicit_interface_specifier" | "qualified_name" => Kind::Type,
        _ if has(parent, "type", node) || has(parent, "returns", node) => Kind::Type,
        _ => Kind::Read,
    }
}

/// Works out together what the places say about the symbol: what reads a type
/// is about its static members.
pub fn settle(kinds: &mut [Kind]) {
    if kinds.iter().any(|kind| kind.is_of_type()) {
        kinds.iter_mut().filter(|kind| **kind == Kind::Read).for_each(|kind| *kind = Kind::Static);
    }
}

/// What the tree of usages has levels for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Levels {
    pub kind: bool,
    pub project: bool,
    pub file: bool,
}

impl Default for Levels {
    fn default() -> Self {
        Self { kind: true, project: true, file: true }
    }
}

/// A usage, as the tree has to know it.
#[derive(Clone, Debug)]
pub struct Usage {
    pub kind: Kind,
    pub project: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    Kind(Kind),
    Project(String),
    File(PathBuf),
}

impl Group {
    pub fn title(&self) -> String {
        match self {
            Group::Kind(kind) => kind.title().into(),
            Group::Project(name) if name.is_empty() => "No project".into(),
            Group::Project(name) => name.clone(),
            Group::File(path) => name(path),
        }
    }
}

fn name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// A group with the ones it is in, and how many usages it has.
    Group { path: Vec<Group>, count: usize, folded: bool },
    /// A usage by its place in the list, and how deep it is.
    Usage { index: usize, depth: usize },
}

/// The rows to show, without what is in groups that are folded.
pub fn rows(usages: &[Usage], levels: Levels, folded: &HashSet<Vec<Group>>) -> Vec<Row> {
    let mut rows = Vec::new();
    add(usages, (0..usages.len()).collect(), &levels_of(levels), &mut Vec::new(), folded, &mut rows);
    rows
}

type Level = fn(&Usage) -> Group;

fn levels_of(levels: Levels) -> Vec<Level> {
    let all: [(bool, Level); 3] = [
        (levels.kind, |usage| Group::Kind(usage.kind)),
        (levels.project, |usage| Group::Project(usage.project.clone())),
        (levels.file, |usage| Group::File(usage.path.clone())),
    ];
    all.into_iter().filter(|(on, _)| *on).map(|(_, level)| level).collect()
}

fn add(
    usages: &[Usage], mut of: Vec<usize>, levels: &[Level], path: &mut Vec<Group>, folded: &HashSet<Vec<Group>>,
    rows: &mut Vec<Row>,
) {
    let Some((level, deeper)) = levels.split_first() else {
        let depth = path.len();
        return rows.extend(of.into_iter().map(|index| Row::Usage { index, depth }));
    };
    let order = |usage: &Usage| match level(usage) {
        Group::Kind(kind) => (Some(kind), String::new(), PathBuf::new()),
        Group::Project(name) => (None, name.to_lowercase(), PathBuf::new()),
        Group::File(path) => (None, name(&path).to_lowercase(), path),
    };
    of.sort_by_cached_key(|index| order(&usages[*index]));
    for part in of.chunk_by(|a, b| level(&usages[*a]) == level(&usages[*b])) {
        path.push(level(&usages[part[0]]));
        let closed = folded.contains(path);
        rows.push(Row::Group { path: path.clone(), count: part.len(), folded: closed });
        if !closed {
            add(usages, part.to_vec(), deeper, path, folded, rows);
        }
        path.pop();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{Group, Kind, Levels, Row, Usage, kind, parse, rows, settle};

    /// What each `X` in a piece of code is used for.
    fn kinds(source: &str) -> Vec<Kind> {
        let tree = parse(source).unwrap();
        source.match_indices('X').map(|(at, _)| kind(&tree, source, at..at + 1)).collect()
    }

    fn inside(statement: &str) -> Vec<Kind> {
        kinds(&format!("class A {{ void M() {{ {statement} }} }}"))
    }

    #[test]
    fn members_are_read_written_and_called() {
        for (statement, kind) in [
            ("X();", Kind::Invocation),
            ("this.X<int>(1);", Kind::Invocation),
            ("a?.X();", Kind::Invocation),
            ("var y = X;", Kind::Read),
            ("X.Do();", Kind::Read),
            ("Do(X);", Kind::Read),
            ("Do(a.X + 1);", Kind::Read),
            ("X = 1;", Kind::Write),
            ("a.X = 1;", Kind::Write),
            ("X.y = 1;", Kind::Read),
            ("(X, y) = (1, 2);", Kind::Write),
            ("y = (X, 2);", Kind::Read),
            ("var y = new A { X = 1 };", Kind::Write),
            ("X += 1;", Kind::ReadWrite),
            ("a.X++;", Kind::ReadWrite),
            ("--X;", Kind::ReadWrite),
            ("var y = -X;", Kind::Read),
            ("Do(out X);", Kind::Write),
            ("Do(ref a.X);", Kind::ReadWrite),
            ("Do(X: 1);", Kind::NamedArgument),
            ("Do(nameof(X));", Kind::Nameof),
            ("Do(nameof(a.X));", Kind::Nameof),
            ("Do(X());", Kind::Invocation),
        ] {
            assert_eq!(inside(statement), [kind], "{statement}");
        }
    }

    #[test]
    fn types_are_used_in_many_ways() {
        for (source, kind) in [
            ("using N.X;", Kind::Using),
            ("using Y = N.X;", Kind::Using),
            ("class A : X { }", Kind::Base),
            ("class A : N.X<int>, B { }", Kind::Base),
            ("record A(int b) : X(b);", Kind::Base),
            ("[X] class A { }", Kind::Attribute),
            ("[X(1)] class A { }", Kind::Attribute),
            ("class A { X b; }", Kind::Type),
            ("class A { X? b; }", Kind::Type),
            ("class A { X[] B() => null; }", Kind::Type),
            ("class A { void B(N.X c) { } }", Kind::Type),
            ("class A { X B { get; set; } }", Kind::Type),
            ("class A { List<X> b; }", Kind::TypeArgument),
            ("/// <see cref=\"X\"/>\nclass A { }", Kind::Documentation),
            ("// X\nclass A { }", Kind::Comment),
        ] {
            assert_eq!(kinds(source), [kind], "{source}");
        }
        for (statement, kind) in [
            ("var y = new X();", Kind::New),
            ("var y = new N.X<int> { };", Kind::New),
            ("var y = (X)a;", Kind::Check),
            ("var y = a as X;", Kind::Check),
            ("if (a is X b) { }", Kind::Check),
            ("Do(typeof(X));", Kind::Type),
            ("X y = null;", Kind::Type),
        ] {
            assert_eq!(inside(statement), [kind], "{statement}");
        }
    }

    #[test]
    fn reading_a_type_is_about_its_static_members() {
        let mut found = [Kind::Read, Kind::New, Kind::Nameof];
        settle(&mut found);
        assert_eq!(found, [Kind::Static, Kind::New, Kind::Nameof]);
        let mut found = [Kind::Read, Kind::Write];
        settle(&mut found);
        assert_eq!(found, [Kind::Read, Kind::Write]);
    }

    fn usage(kind: Kind, project: &str, path: &str) -> Usage {
        Usage { kind, project: project.into(), path: path.into() }
    }

    fn show(rows: &[Row]) -> Vec<String> {
        let show = |row: &Row| match row {
            Row::Group { path, count, folded } => {
                let sign = if *folded { "+" } else { "-" };
                format!("{}{sign}{} {count}", " ".repeat(path.len() - 1), path.last().unwrap().title())
            }
            Row::Usage { index, depth } => format!("{}{index}", " ".repeat(*depth)),
        };
        rows.iter().map(show).collect()
    }

    #[test]
    fn groups_fold() {
        let usages = [
            usage(Kind::Read, "App", "a/B.cs"),
            usage(Kind::Read, "App", "a/A.cs"),
            usage(Kind::Invocation, "Lib", "b/C.cs"),
            usage(Kind::Read, "App", "a/B.cs"),
        ];
        let all = Levels::default();
        let mut folded = HashSet::new();
        assert_eq!(
            show(&rows(&usages, all, &folded)),
            [
                "-Invocations 1", " -Lib 1", "  -C.cs 1", "   2", "-Read accesses 3", " -App 3", "  -A.cs 1", "   1",
                "  -B.cs 2", "   0", "   3"
            ]
        );
        folded.insert(vec![Group::Kind(Kind::Read)]);
        assert_eq!(
            show(&rows(&usages, Levels { project: false, ..all }, &folded)),
            ["-Invocations 1", " -C.cs 1", "  2", "+Read accesses 3"]
        );
        let flat = Levels { kind: false, project: false, file: false };
        assert_eq!(show(&rows(&usages, flat, &folded)), ["0", "1", "2", "3"]);
    }
}
