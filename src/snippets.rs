//! Live templates: short names that become code with places to fill in.

use std::ops::Range;

use serde::{Deserialize, Serialize};

/// Where in a file a template makes sense.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    #[default]
    Statement,
    Member,
    Type,
    Anywhere,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snippet {
    pub name: String,
    pub about: String,
    pub place: Place,
    /// `$1` and `${1:text}` are filled in, in their order; those with the same
    /// number together. The cursor ends at `$0`. `$CLASS` is the type around
    /// it, `$FILE` the name of the file. Without a body the name is not used.
    pub body: String,
}

const BUILT_IN: &[(&str, &str, Place, &str)] = &[
    ("cw", "Console.WriteLine", Place::Statement, "Console.WriteLine($1);$0"),
    ("do", "do … while loop", Place::Statement, "do\n{\n    $0\n} while (${1:true});"),
    ("else", "else block", Place::Statement, "else\n{\n    $0\n}"),
    ("for", "Counting loop", Place::Statement, "for (int ${1:i} = 0; $1 < ${2:length}; $1++)\n{\n    $0\n}"),
    ("foreach", "Loop over a collection", Place::Statement, "foreach (var ${1:item} in ${2:collection})\n{\n    $0\n}"),
    ("forr", "Counting loop, backwards", Place::Statement, "for (int ${1:i} = ${2:length} - 1; $1 >= 0; $1--)\n{\n    $0\n}"),
    ("if", "if statement", Place::Statement, "if (${1:true})\n{\n    $0\n}"),
    ("ifn", "Returns when something is null", Place::Statement, "if (${1:value} is null)\n{\n    return$0;\n}"),
    ("lock", "lock statement", Place::Statement, "lock (${1:this})\n{\n    $0\n}"),
    ("switch", "switch statement", Place::Statement, "switch (${1:value})\n{\n    case ${2:0}:\n        $0\n        break;\n    default:\n        break;\n}"),
    ("thr", "throw new …", Place::Statement, "throw new ${1:InvalidOperationException}($2);$0"),
    ("try", "try … catch", Place::Statement, "try\n{\n    $0\n}\ncatch (${1:Exception} ${2:e})\n{\n    Console.WriteLine($2);\n    throw;\n}"),
    ("tryf", "try … finally", Place::Statement, "try\n{\n    $1\n}\nfinally\n{\n    $0\n}"),
    ("using", "using statement", Place::Statement, "using (${1:var resource = null})\n{\n    $0\n}"),
    ("while", "while loop", Place::Statement, "while (${1:true})\n{\n    $0\n}"),
    ("ctor", "Constructor", Place::Member, "public $CLASS($1)\n{\n    $0\n}"),
    ("fact", "xUnit test", Place::Member, "[Fact]\npublic void ${1:Test}()\n{\n    $0\n}"),
    ("prop", "Property", Place::Member, "public ${1:int} ${2:MyProperty} { get; set; }$0"),
    ("propfull", "Property with a field", Place::Member, "private ${1:int} ${2:_myProperty};\n\npublic $1 ${3:MyProperty}\n{\n    get => $2;\n    set => $2 = value;\n}$0"),
    ("propg", "Property that only this type can set", Place::Member, "public ${1:int} ${2:MyProperty} { get; private set; }$0"),
    ("propi", "Property that is set once", Place::Member, "public ${1:int} ${2:MyProperty} { get; init; }$0"),
    ("psvm", "The Main method", Place::Member, "public static void Main(string[] args)\n{\n    $0\n}"),
    ("test", "NUnit test", Place::Member, "[Test]\npublic void ${1:Test}()\n{\n    $0\n}"),
    ("class", "Class", Place::Type, "class ${1:$FILE}\n{\n    $0\n}"),
    ("enum", "Enumeration", Place::Type, "enum ${1:$FILE}\n{\n    $0\n}"),
    ("interface", "Interface", Place::Type, "interface ${1:$FILE}\n{\n    $0\n}"),
    ("record", "Record", Place::Type, "record ${1:$FILE}($2);$0"),
    ("struct", "Struct", Place::Type, "struct ${1:$FILE}\n{\n    $0\n}"),
];

/// Those that come with the program, changed and followed by `own`.
pub fn all(own: &[Snippet]) -> Vec<Snippet> {
    let built_in = BUILT_IN.iter().map(|(name, about, place, body)| Snippet {
        name: name.to_string(),
        about: about.to_string(),
        place: *place,
        body: body.to_string(),
    });
    let mut all: Vec<_> = built_in.map(|one| own.iter().find(|o| o.name == one.name).cloned().unwrap_or(one)).collect();
    for one in own {
        if !all.iter().any(|known| known.name == one.name) {
            all.push(one.clone());
        }
    }
    all
}

/// How many of `all` come with the program.
pub fn built_in() -> usize {
    BUILT_IN.len()
}

/// What of `all` is not as it came.
pub fn own(all: &[Snippet]) -> Vec<Snippet> {
    let built_in = self::all(&[]);
    all.iter().filter(|one| !one.name.is_empty() && !built_in.contains(one)).cloned().collect()
}

/// A template as it goes into a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expansion {
    pub name: String,
    pub about: String,
    pub text: String,
    /// The places to fill in, in their order, each as often as it occurs. The
    /// last one is where the cursor ends.
    pub stops: Vec<Vec<Range<usize>>>,
}

/// What can be written at `at`, where a word starts.
pub fn offered(own: &[Snippet], text: &str, at: usize, file: &str) -> Vec<Expansion> {
    let Some(scope) = Scope::at(text, at) else { return Vec::new() };
    let line = text[..at].rfind('\n').map_or(0, |end| end + 1);
    let indent: String = text[line..].chars().take_while(|c| matches!(c, ' ' | '\t')).collect();
    let class = scope.class.as_deref().unwrap_or(file);
    let fits = |one: &Snippet| !one.body.is_empty() && !one.name.is_empty() && scope.allows(one.place);
    all(own).iter().filter(|one| fits(one)).map(|one| one.expand(&indent, class, file)).collect()
}

/// A text with places to fill in that did not come from a template.
pub fn fill_in(name: &str, body: &str) -> Expansion {
    Snippet { name: name.into(), body: body.into(), ..Snippet::default() }.expand("", "", "")
}

impl Snippet {
    fn expand(&self, indent: &str, class: &str, file: &str) -> Expansion {
        let newline = format!("\n{indent}");
        let body = self.body.replace("\r\n", "\n");
        let body = if indent.contains('\t') { body.replace("    ", "\t") } else { body };
        let body = body.replace("$CLASS", class).replace("$FILE", file).replace('\n', &newline);

        // `None` is one that takes the text of the first with its number.
        let mut found: Vec<(usize, u32, Option<String>)> = Vec::new();
        let mut plain = String::new();
        let mut rest = body.as_str();
        while let Some(at) = rest.find('$') {
            plain.push_str(&rest[..at]);
            rest = &rest[at + 1..];
            let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
            let bare = digits(rest);
            if let Ok(number) = rest[..bare].parse() {
                found.push((plain.len(), number, None));
                rest = &rest[bare..];
                continue;
            }
            let inner = rest.strip_prefix('{').and_then(|inner| Some((inner, inner.find('}')?)));
            let stop = inner.and_then(|(inner, end)| {
                let (number, text) = inner[..end].split_once(':').unwrap_or((&inner[..end], ""));
                Some((number.parse().ok()?, text, &inner[end + 1..]))
            });
            match stop {
                Some((number, text, after)) => {
                    found.push((plain.len(), number, Some(text.to_string())));
                    rest = after;
                }
                // As in `$"text"`.
                None => plain.push('$'),
            }
        }
        plain.push_str(rest);

        let mut text = String::new();
        let mut done = 0;
        let mut stops: Vec<(u32, Range<usize>)> = Vec::new();
        for (at, number, own) in &found {
            text.push_str(&plain[done..*at]);
            done = *at;
            let first = || found.iter().filter(|other| other.1 == *number).find_map(|other| other.2.as_deref());
            let start = text.len();
            text.push_str(own.as_deref().or_else(first).unwrap_or(""));
            stops.push((*number, start..text.len()));
        }
        text.push_str(&plain[done..]);
        if !stops.iter().any(|(number, _)| *number == 0) {
            stops.push((0, text.len()..text.len()));
        }
        // The end comes last.
        stops.sort_by_key(|(number, range)| (number.wrapping_sub(1), range.start));
        let mut groups: Vec<(u32, Vec<Range<usize>>)> = Vec::new();
        for (number, range) in stops {
            match groups.last_mut() {
                Some((last, group)) if *last == number => group.push(range),
                _ => groups.push((number, vec![range])),
            }
        }
        Expansion {
            name: self.name.clone(),
            about: self.about.clone(),
            text,
            stops: groups.into_iter().map(|(_, group)| group).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Block {
    /// Around everything, or in a namespace.
    Types,
    Type,
    Values,
    Code,
}

/// What a place in a file is part of.
#[derive(Debug)]
struct Scope {
    block: Block,
    /// Statements can stand beside the types.
    top: bool,
    /// Whether a statement can start here, or the declaration of a member.
    statement: bool,
    declaration: bool,
    class: Option<String>,
}

const MODIFIERS: &[&str] = &[
    "public", "private", "protected", "internal", "static", "sealed", "abstract", "partial", "readonly", "unsafe",
    "file", "new", "virtual", "override", "required",
];

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

/// The end of the string that starts at `at`, with what stands in front of
/// its quotes. `None` if there is none.
fn string_end(text: &[u8], at: usize) -> Option<usize> {
    let marks = text[at..].iter().take_while(|c| matches!(c, b'$' | b'@')).count();
    let (holes, verbatim) = (text[at..at + marks].contains(&b'$'), text[at..at + marks].contains(&b'@'));
    let mut i = at + marks;
    let quotes = text[i..].iter().take_while(|c| **c == b'"').count();
    if quotes == 0 {
        return None;
    }
    if quotes >= 3 && !verbatim {
        i += quotes;
        while i < text.len() {
            let run = text[i..].iter().take_while(|c| **c == b'"').count();
            if run >= quotes {
                return Some(i + run);
            }
            i += run.max(1);
        }
        return Some(text.len());
    }
    i += 1;
    let mut depth = 0;
    while i < text.len() {
        match text[i] {
            b'"' if depth > 0 => {
                i = string_end(text, i).unwrap_or(i + 1);
                continue;
            }
            b'"' if verbatim && text.get(i + 1) == Some(&b'"') => i += 1,
            b'"' => return Some(i + 1),
            b'\\' if !verbatim => i += 1,
            b'{' if holes && depth == 0 && text.get(i + 1) == Some(&b'{') => i += 1,
            b'{' if holes => depth += 1,
            b'}' if depth > 0 => depth -= 1,
            // It was not finished.
            b'\n' if !verbatim => return Some(i),
            _ => {}
        }
        i += 1;
    }
    Some(text.len())
}

impl Scope {
    /// `None` in comments and strings.
    fn at(source: &str, at: usize) -> Option<Self> {
        let text = source.as_bytes();
        let mut blocks: Vec<(Block, Option<&str>)> = Vec::new();
        // The words since the last brace or semicolon.
        let mut words: Vec<&str> = Vec::new();
        let mut last = b'\0';
        let mut namespace = false;
        let mut fresh_line = true;
        let mut i = 0;
        while i < at {
            let line_end = || text[i..].iter().position(|c| *c == b'\n').map_or(text.len(), |end| i + end);
            let skipped = match text[i] {
                b'/' if text.get(i + 1) == Some(&b'/') => Some(line_end()),
                b'#' if fresh_line => Some(line_end()),
                b'/' if text.get(i + 1) == Some(&b'*') => {
                    Some(source[i + 2..].find("*/").map_or(text.len(), |end| i + 2 + end + 2))
                }
                _ => None,
            };
            if let Some(end) = skipped {
                // Also right behind a comment that ends with its line.
                if at < end || at == end && text[i..end].ends_with(b"*/") == false {
                    return None;
                }
                i = end;
                continue;
            }
            match text[i] {
                b'"' | b'$' | b'@' if string_end(text, i).is_some() => {
                    let end = string_end(text, i)?;
                    if at < end {
                        return None;
                    }
                    (i, last) = (end, b'"');
                    continue;
                }
                b'\'' => {
                    let escaped = text.get(i + 1) == Some(&b'\\');
                    let from = (i + if escaped { 3 } else { 2 }).min(text.len());
                    let end = text[from..].iter().take(8).position(|c| *c == b'\'').map_or(i + 1, |end| from + end + 1);
                    if at < end {
                        return None;
                    }
                    (i, last) = (end, b'"');
                    continue;
                }
                b'{' => {
                    let outer = blocks.last().map_or(Block::Types, |(block, _)| *block);
                    blocks.push(if matches!(outer, Block::Types | Block::Type) {
                        Self::opened(&words)
                    } else {
                        (Block::Code, None)
                    });
                    words.clear();
                }
                b'}' => {
                    blocks.pop();
                    words.clear();
                }
                b';' => {
                    namespace |= blocks.is_empty() && words.contains(&"namespace");
                    words.clear();
                }
                c if is_word(c) => {
                    let end = i + text[i..].iter().take_while(|c| is_word(**c)).count();
                    if at < end {
                        return None;
                    }
                    words.push(&source[i..end]);
                    (i, last, fresh_line) = (end, b'a', false);
                    continue;
                }
                _ => {}
            }
            if text[i] == b'\n' {
                fresh_line = true;
            } else if !text[i].is_ascii_whitespace() {
                (last, fresh_line) = (text[i], false);
            }
            i += 1;
        }
        let word = words.last().filter(|_| last == b'a').copied();
        let starts = matches!(last, b'\0' | b'{' | b'}' | b';');
        Some(Self {
            block: blocks.last().map_or(Block::Types, |(block, _)| *block),
            top: blocks.is_empty() && !namespace,
            statement: starts || matches!(last, b')' | b':') || matches!(word, Some("else" | "do")),
            declaration: starts || last == b']' || word.is_some_and(|word| MODIFIERS.contains(&word)),
            class: blocks.iter().rev().find_map(|(_, name)| *name).map(str::to_string),
        })
    }

    /// What a brace behind `words` starts.
    fn opened<'a>(words: &[&'a str]) -> (Block, Option<&'a str>) {
        if words.contains(&"namespace") {
            return (Block::Types, None);
        }
        // `where T : class` says nothing about the type itself.
        let words = words.split(|word| *word == "where").next().unwrap_or_default();
        let kinds = ["class", "struct", "interface", "record", "enum"];
        let Some(at) = words.iter().position(|word| kinds.contains(word)) else { return (Block::Code, None) };
        let block = if words[at] == "enum" { Block::Values } else { Block::Type };
        (block, words[at..].iter().find(|word| !kinds.contains(word)).copied())
    }

    fn allows(&self, place: Place) -> bool {
        match place {
            Place::Anywhere => true,
            Place::Statement => self.statement && (self.block == Block::Code || self.block == Block::Types && self.top),
            Place::Member => self.declaration && self.block == Block::Type,
            Place::Type => self.declaration && matches!(self.block, Block::Type | Block::Types),
        }
    }
}

/// The places of a template that was just written, until the last is reached.
pub struct Filling {
    stops: Vec<Vec<Range<usize>>>,
    at: usize,
}

impl Filling {
    pub fn new(expansion: Expansion, start: usize) -> Self {
        let moved = |range: Range<usize>| range.start + start..range.end + start;
        Self { stops: expansion.stops.into_iter().map(|group| group.into_iter().map(moved).collect()).collect(), at: 0 }
    }

    /// What to select now.
    pub fn now(&self) -> &[Range<usize>] {
        &self.stops[self.at]
    }

    /// Whether nothing is left to fill in.
    pub fn done(&self) -> bool {
        self.at + 1 == self.stops.len()
    }

    /// Whether the cursor is still where it was put.
    pub fn holds(&self, cursor: usize) -> bool {
        self.now().iter().any(|range| (range.start..=range.end).contains(&cursor))
    }

    pub fn step(&mut self, forward: bool) {
        self.at = if forward { (self.at + 1).min(self.stops.len() - 1) } else { self.at.saturating_sub(1) };
    }

    /// Moves along with a change of `old` into something that ends at `end`.
    pub fn follow(&mut self, old: Range<usize>, end: usize) {
        for (at, group) in self.stops.iter_mut().enumerate() {
            for range in group {
                let within = range.start <= old.start && old.end <= range.end;
                if at == self.at && within {
                    range.end = range.end - old.end + end;
                } else if old.end <= range.start {
                    *range = range.start - old.end + end..range.end - old.end + end;
                } else if within {
                    range.end = range.end - old.end + end;
                } else if old.start < range.end {
                    // It was overwritten.
                    *range = old.start.min(range.start)..old.start.min(range.start);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names that are offered at the `|`.
    fn names(text: &str) -> Vec<String> {
        let at = text.find('|').unwrap();
        offered(&[], &text.replace('|', ""), at, "File").into_iter().map(|one| one.name).collect()
    }

    fn has(text: &str, name: &str) -> bool {
        names(text).iter().any(|known| known == name)
    }

    #[test]
    fn places_to_fill_in_are_found() {
        let one = Snippet { body: "for (int ${1:i} = $\"\"; $1 < $2; $1++)\n{\n    $0\n}".into(), ..Default::default() };
        let one = one.expand("  ", "", "");
        assert_eq!(one.text, "for (int i = $\"\"; i < ; i++)\n  {\n      \n  }");
        let texts: Vec<Vec<&str>> =
            one.stops.iter().map(|group| group.iter().map(|range| &one.text[range.clone()]).collect()).collect();
        assert_eq!(texts, [vec!["i", "i", "i"], vec![""], vec![""]]);
        assert_eq!(one.stops[2][0].start, one.text.len() - 4);
    }

    #[test]
    fn a_body_keeps_the_tabs_of_its_file() {
        let one = Snippet { body: "a\n{\n    $0\n}".into(), ..Default::default() };
        assert_eq!(one.expand("\t", "", "").text, "a\n\t{\n\t\t\n\t}");
    }

    #[test]
    fn templates_belong_somewhere() {
        for (text, statement, member, kind) in [
            ("|", true, false, true),
            ("namespace A;\n|", false, false, true),
            ("namespace A { | }", false, false, true),
            ("class A { | }", false, true, true),
            ("class A { public | }", false, true, true),
            ("class A { void B() { | } }", true, false, false),
            ("class A { void B() { if (x) | } }", true, false, false),
            ("class A { void B() { var x = | } }", false, false, false),
            ("class A { void B() { x.| } }", false, false, false),
            ("class A { void B<T>() where T : class { | } }", true, false, false),
            ("class A { string b = $\"{c[\"}\"]} {{\"; | }", false, true, true),
            ("class A { string b = \"\"\"{ \" { \"\"\"; | }", false, true, true),
            ("class A { char b = '{'; char c = '\\''; | }", false, true, true),
            ("class A { // |", false, false, false),
            ("class A { /* { */ | }", false, true, true),
            ("class A { string b = \"| \"; }", false, false, false),
            ("enum A { | }", false, false, false),
            ("#region {\n|", true, false, true),
        ] {
            assert_eq!((has(text, "cw"), has(text, "prop"), has(text, "class")), (statement, member, kind), "{text}");
        }
    }

    #[test]
    fn a_constructor_has_the_name_of_its_type() {
        let text = "record struct Money { class Coin { void A() { } ";
        let found = offered(&[], text, text.len(), "File");
        assert_eq!(found.iter().find(|one| one.name == "ctor").unwrap().text.lines().next(), Some("public Coin()"));
    }

    #[test]
    fn own_templates_come_over_the_others() {
        let cw = Snippet { name: "cw".into(), ..Default::default() };
        let mine = Snippet { name: "mine".into(), body: "x".into(), ..Default::default() };
        let own = [cw, mine];
        let found = offered(&own, "", 0, "");
        assert!(!found.iter().any(|one| one.name == "cw"));
        assert!(found.iter().any(|one| one.name == "mine"));
        assert_eq!(super::own(&all(&own)), own);
    }

    #[test]
    fn places_follow_what_is_typed() {
        let one = Snippet { body: "$1 = ${2:b}; $1;".into(), ..Default::default() };
        let mut filling = Filling::new(one.expand("", "", ""), 10);
        // " = b; ;" with a cursor at both places, first the one in front.
        filling.follow(10..10, 12);
        filling.follow(18..18, 20);
        assert_eq!(filling.now(), [10..12, 18..20]);
        assert!(filling.holds(12) && !filling.holds(14));
        filling.step(true);
        assert_eq!(filling.now(), [15..16]);
        assert!(!filling.done());
        filling.follow(15..16, 19);
        filling.step(true);
        assert!(filling.done());
        assert_eq!(filling.now(), [24..24]);
    }
}
