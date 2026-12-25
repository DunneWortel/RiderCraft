//! Requests written in `.http` and `.rest` files: reading them, filling in their variables, and sending.

mod send;
mod show;
mod values;

pub use send::{Answer, agent, ciphers, prepare, send};
#[cfg(test)]
pub use send::serve;
pub use show::{formatted, language, size};
pub use values::{Values, environments};

use std::{ops::Range, path::Path};

use crate::paint::{Ink, Inks, holes, lines};

const METHODS: [&str; 9] = ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT"];
/// What goes over other connections than a request and its answer.
const OTHERS: [&str; 3] = ["GRAPHQL", "GRPC", "WEBSOCKET"];

/// One request of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Request {
    pub name: Option<String>,
    /// The line with its address, and all that are its own.
    pub row: usize,
    pub rows: Range<usize>,
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<Part>,
    /// What stands after `@` in its comments, such as `no-redirect`.
    pub marks: Vec<String>,
    /// Where its answer is written, and whether over what is there.
    pub output: Option<(String, bool)>,
    /// It has scripts, which are not run.
    pub scripts: bool,
}

/// A part of what is sent.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    /// A file, whose variables may be filled in.
    File { path: String, filled: bool },
}

impl Request {
    /// What it is called in lists.
    pub fn title(&self) -> String {
        self.name.clone().unwrap_or_else(|| format!("{} {}", self.method, self.target))
    }

    pub fn marked(&self, mark: &str) -> bool {
        self.marks.iter().any(|one| one.split_whitespace().next() == Some(mark))
    }

    /// What stands behind a mark, as in `@timeout 600`.
    pub fn mark(&self, mark: &str) -> Option<&str> {
        self.marks.iter().find_map(|one| one.strip_prefix(mark)?.strip_prefix(' ')).map(str::trim)
    }
}

/// What a file of requests holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct File {
    pub requests: Vec<Request>,
    /// Set in the file itself, in order.
    pub variables: Vec<(String, String)>,
}

/// What a line is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Line {
    /// Between requests.
    Rule,
    Comment,
    Variable,
    Start,
    /// More of the address.
    More,
    Header,
    Blank,
    Body,
    /// A file to send.
    Source,
    Script,
    Output,
    /// An answer of before, that others' tools note here.
    Old,
}

fn is_comment(line: &str) -> bool {
    line.starts_with('#') || line.starts_with("//")
}

/// Goes through the lines and says what each is.
fn sort(text: &str) -> Vec<(usize, &str, Line)> {
    #[derive(PartialEq)]
    enum At {
        Before,
        Head,
        Body,
    }
    let (mut at, mut script) = (At::Before, false);
    let sorted = lines(text).map(|(start, line)| {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let bare = line.trim();
        if script {
            script = !bare.ends_with("%}");
            return (start, line, Line::Script);
        }
        if line.starts_with("###") {
            at = At::Before;
            return (start, line, Line::Rule);
        }
        let opens = |sign: &str| bare.strip_prefix(sign).is_some_and(|rest| rest.trim_start().starts_with("{%"));
        if opens("<") || opens(">") {
            script = !bare.ends_with("%}");
            return (start, line, Line::Script);
        }
        let kind = match at {
            At::Before if bare.is_empty() => Line::Blank,
            At::Before if is_comment(bare) => Line::Comment,
            At::Before if bare.starts_with('@') => Line::Variable,
            // A script to run before the request.
            At::Before if bare.starts_with("< ") => Line::Script,
            At::Before => {
                at = At::Head;
                Line::Start
            }
            At::Head if bare.is_empty() => {
                at = At::Body;
                Line::Blank
            }
            At::Head if is_comment(bare) => Line::Comment,
            At::Head if line.starts_with([' ', '\t']) || bare.starts_with(['?', '&']) => Line::More,
            At::Head if bare.starts_with("> ") => Line::Script,
            At::Head => Line::Header,
            At::Body if line.starts_with("< ") || line.starts_with("<@") => Line::Source,
            At::Body if line.starts_with(">>") => Line::Output,
            At::Body if line.starts_with("<> ") => Line::Old,
            At::Body if line.starts_with("> ") => Line::Script,
            At::Body => Line::Body,
        };
        (start, line, kind)
    });
    sorted.collect()
}

/// The method and the address of a line that starts a request.
fn split_start(line: &str) -> (&str, &str) {
    let line = line.trim();
    let first = line.split_whitespace().next().unwrap_or_default();
    let word = !first.is_empty() && first.bytes().all(|byte| byte.is_ascii_uppercase() || byte == b'-');
    let (method, rest) = match word && (METHODS.contains(&first) || OTHERS.contains(&first) || first.len() < line.len()) {
        true => (first, line[first.len()..].trim()),
        false => ("GET", line),
    };
    let rest = match rest.rsplit_once(char::is_whitespace) {
        Some((address, version)) if version.starts_with("HTTP/") => address.trim_end(),
        _ => rest,
    };
    (method, rest)
}

/// `name = value`, as after an `@`.
fn split_variable(line: &str) -> Option<(&str, &str)> {
    let (name, value) = line.trim().strip_prefix('@')?.split_once('=')?;
    Some((name.trim(), value.trim()))
}

/// Reads a file of requests. What makes no sense in it is left out.
pub fn read(text: &str) -> File {
    let mut file = File::default();
    let mut now: Option<Request> = None;
    let (mut name, mut marks, mut begun, mut scripts) = (None, Vec::new(), 0, false);
    let sorted = sort(text);
    let count = sorted.len();
    for (row, (_, line, kind)) in sorted.into_iter().enumerate() {
        match kind {
            Line::Rule => {
                file.requests.extend(now.take().map(|request| finish(request, row)));
                let title = line.trim_start_matches('#').trim();
                (name, marks, begun, scripts) = (Some(title.to_string()).filter(|title| !title.is_empty()), Vec::new(), row, false);
            }
            Line::Comment => {
                let said = line.trim().trim_start_matches(['#', '/']).trim();
                if let Some(mark) = said.strip_prefix('@') {
                    let marks = now.as_mut().map_or(&mut marks, |request| &mut request.marks);
                    match mark.strip_prefix("name").map(|rest| rest.trim_start_matches([' ', '=']).trim()) {
                        Some(given) if !given.is_empty() => match &mut now {
                            Some(request) => request.name = Some(given.to_string()),
                            None => name = Some(given.to_string()),
                        },
                        _ => marks.push(mark.trim().to_string()),
                    }
                }
            }
            Line::Variable => {
                file.variables.extend(split_variable(line).map(|(name, value)| (name.to_string(), value.to_string())));
            }
            Line::Start => {
                let (method, target) = split_start(line);
                now = Some(Request {
                    name: name.take(),
                    row,
                    rows: begun..row,
                    method: method.to_string(),
                    target: target.to_string(),
                    marks: std::mem::take(&mut marks),
                    scripts,
                    ..Request::default()
                });
            }
            Line::Script => match &mut now {
                Some(request) => request.scripts = true,
                None => scripts = true,
            },
            _ => {
                if let Some(request) = &mut now {
                    add(request, line, kind);
                }
            }
        }
    }
    file.requests.extend(now.map(|request| finish(request, count)));
    file
}

/// Adds a line to the request it belongs to.
fn add(request: &mut Request, line: &str, kind: Line) {
    match kind {
        Line::More => request.target.push_str(line.trim()),
        Line::Header => {
            if let Some((name, value)) = line.split_once(':') {
                request.headers.push((name.trim().to_string(), value.trim().to_string()));
            }
        }
        Line::Body => match request.body.last_mut() {
            Some(Part::Text(text)) => {
                text.push('\n');
                text.push_str(line);
            }
            _ => request.body.push(Part::Text(line.to_string())),
        },
        Line::Source => {
            let filled = line.starts_with("<@");
            // An encoding may stand between, as in `<@latin1 ./file`.
            let path = line.trim_start_matches(['<', '@']);
            let path = if filled && !path.starts_with(' ') { path.split_once(' ').map_or("", |(_, path)| path) } else { path };
            request.body.push(Part::File { path: path.trim().to_string(), filled });
        }
        Line::Output => {
            let path = line.trim_start_matches('>');
            let over = path.starts_with('!');
            request.output = Some((path.trim_start_matches('!').trim().to_string(), over));
        }
        _ => {}
    }
}

/// Ends a request before `row`, without the empty lines at the end of its body.
fn finish(mut request: Request, row: usize) -> Request {
    if let Some(Part::Text(text)) = request.body.last_mut() {
        text.truncate(text.trim_end().len());
    }
    request.body.retain(|part| *part != Part::Text(String::new()));
    request.rows.end = row;
    request
}

/// The colours of a file of requests.
pub fn inks(text: &str) -> Inks {
    let mut found = Inks::new();
    for (start, line, kind) in sort(text) {
        let mut add = |range: Range<usize>, ink| {
            if !range.is_empty() {
                found.push((start + range.start..start + range.end, ink));
            }
        };
        let end = line.len();
        let head = end - line.trim_start().len();
        let base = match kind {
            Line::Rule | Line::Comment | Line::Old | Line::Script => {
                add(0..end, Ink::Comment);
                continue;
            }
            Line::Variable => {
                let sign = line.find('=').unwrap_or(end);
                add(0..sign, Ink::Variable);
                (sign + 1).min(end)..end
            }
            Line::Start => {
                let first = line.split_whitespace().next().unwrap_or_default().len();
                let (_, target) = split_start(line);
                // Without a method, all of it is the address.
                let from = if !target.is_empty() && line.trim().starts_with(target) { head } else { head + first };
                add(head..from, Ink::Keyword);
                from..end
            }
            Line::Header => {
                let sign = line.find(':').unwrap_or(end);
                add(head..sign, Ink::Name);
                sign..sign
            }
            Line::Source | Line::Output => {
                let sign = line.find(' ').unwrap_or(end);
                add(0..sign, Ink::Keyword);
                sign..end
            }
            Line::More => head..end,
            Line::Body | Line::Blank => 0..0,
        };
        // What is not covered by a variable has the colour of the line.
        let mut from = base.start;
        for hole in holes(line).into_iter().filter(|hole| hole.start >= base.start) {
            if !base.is_empty() {
                add(from..hole.start, Ink::Text);
            }
            add(hole.clone(), Ink::Variable);
            from = hole.end;
        }
        if !base.is_empty() {
            add(from..base.end, Ink::Text);
        }
    }
    found
}

pub fn is_file(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("http") || extension.eq_ignore_ascii_case("rest"))
}

#[cfg(test)]
mod tests {
    use super::{Part, inks, read};
    use crate::paint::Ink;

    const FILE: &str = "@host = localhost:5000
@url=http://{{host}}

### All of them
GET {{url}}/items
    ?page=1
    &size=20
Accept: application/json

###
# @name add
// @no-redirect
# @timeout 5
POST {{url}}/items HTTP/1.1
Content-Type: application/json
# a note

{
  \"name\": \"a\"

}

> {%
  client.log(response.body);
%}
>>! ./out.json

### From a file

PUT {{url}}/file

< ./body.bin
<@ ./body.json
###
https://example.org/plain
";

    #[test]
    fn reads_requests() {
        let file = read(FILE);
        assert_eq!(file.variables, [("host".into(), "localhost:5000".into()), ("url".into(), "http://{{host}}".into())]);
        let [all, add, put, plain] = &file.requests[..] else { panic!("{:?}", file.requests) };
        assert_eq!((all.title().as_str(), all.row, all.rows.clone()), ("All of them", 4, 3..9));
        assert_eq!((all.method.as_str(), all.target.as_str()), ("GET", "{{url}}/items?page=1&size=20"));
        assert_eq!(all.headers, [("Accept".into(), "application/json".into())]);
        assert!(all.body.is_empty());
        assert_eq!((add.name.as_deref(), add.target.as_str()), (Some("add"), "{{url}}/items"));
        assert!(add.marked("no-redirect") && add.scripts && !all.scripts);
        assert_eq!(add.mark("timeout"), Some("5"));
        assert_eq!(add.body, [Part::Text("{\n  \"name\": \"a\"\n\n}".into())]);
        assert_eq!(add.output, Some(("./out.json".into(), true)));
        assert_eq!(put.body, [
            Part::File { path: "./body.bin".into(), filled: false },
            Part::File { path: "./body.json".into(), filled: true },
        ]);
        assert_eq!((plain.method.as_str(), plain.target.as_str()), ("GET", "https://example.org/plain"));
    }

    #[test]
    fn colours_what_it_reads() {
        let text = "# note\nPOST http://{{host}}/a\nAccept: {{type}}\n\n{\"a\": {{b}}}";
        let seen: Vec<_> = inks(text).into_iter().map(|(range, ink)| (&text[range], ink)).collect();
        assert_eq!(seen, [
            ("# note", Ink::Comment),
            ("POST", Ink::Keyword),
            (" http://", Ink::Text),
            ("{{host}}", Ink::Variable),
            ("/a", Ink::Text),
            ("Accept", Ink::Name),
            ("{{type}}", Ink::Variable),
            ("{{b}}", Ink::Variable),
        ]);
    }

    #[test]
    fn odd_files_do_no_harm() {
        for text in ["", "###", "\n\n", "GET", "@", "@a", "{{", "GET {{\n:\n\n<", "> {%", "é = ü\n\n<@é", "\r\n###\r\n"] {
            read(text);
            for (range, _) in inks(text) {
                assert!(text.get(range).is_some());
            }
        }
        assert_eq!(read("GET http://a\r\nB: c\r\n\r\nd\r\n").requests[0].body, [Part::Text("d".into())]);
    }
}
