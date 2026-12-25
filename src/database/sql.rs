//! Reading SQL as far as colours, single statements and completion need it.

use std::ops::Range;

use super::Kind;
use crate::paint::{Ink, Inks};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Sort {
    Word,
    /// A name in quotes.
    Quoted,
    Text,
    Number,
    Comment,
    Variable,
    Sign,
}

pub type Token = (Range<usize>, Sort);

const KEYWORDS: &str = "add all alter analyze and any as asc authorization autoincrement auto_increment backup begin \
    between by call cascade case cast check close collate column commit conflict constraint convert create cross \
    current_date current_time current_timestamp current_user cursor database deallocate declare default deferred \
    delete desc describe distinct do drop each else elseif end escape except exec execute exists explain fetch \
    filter first for force foreign from full function generated go grant group having identity if ignore ilike \
    immediate in index inner insert intersect into is isnull join key language last lateral left like limit local \
    loop materialized merge natural next no not notnull nothing null nulls of off offset on only open or order \
    outer output over partition pragma primary print procedure raise range recursive references reindex release \
    rename replace restrict return returning returns revoke right rollback row rows savepoint schema select \
    sequence set show some table temp temporary then ties to top tran transaction trigger truncate union unique \
    update use using vacuum values view virtual when where while window with without work";

const TYPES: &str = "bigint bigserial binary bit blob bool boolean bytea char character clob date datetime datetime2 \
    datetimeoffset decimal double enum float image int integer interval json jsonb longblob longtext mediumint \
    mediumtext money nchar ntext numeric nvarchar precision real rowversion serial smalldatetime smallint \
    smallmoney smallserial text time timestamp timestamptz timetz tinyblob tinyint tinytext uniqueidentifier uuid \
    varbinary varchar varying xml year";

pub fn is_keyword(word: &str) -> bool {
    has(KEYWORDS, word)
}

fn has(words: &str, word: &str) -> bool {
    words.split_ascii_whitespace().any(|known| known.eq_ignore_ascii_case(word))
}

pub fn keywords() -> impl Iterator<Item = &'static str> {
    KEYWORDS.split_ascii_whitespace()
}

fn is_word(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphanumeric()
}

/// Where what opened with `close` ends, if two of them stand for one.
fn quoted(text: &str, from: usize, close: char, slashes: bool) -> usize {
    let mut chars = text[from..].char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if slashes && c == '\\' {
            chars.next();
        } else if c == close {
            match chars.peek() {
                Some((_, next)) if *next == close => {
                    chars.next();
                }
                _ => return from + at + c.len_utf8(),
            }
        }
    }
    text.len()
}

/// The end of a comment, which may have others in it.
fn comment(text: &str, from: usize, nested: bool) -> usize {
    let (mut at, mut depth) = (from + 2, 1);
    let bytes = text.as_bytes();
    while at + 1 < bytes.len() {
        match &bytes[at..at + 2] {
            b"*/" => (depth, at) = (depth - 1, at + 2),
            b"/*" if nested => (depth, at) = (depth + 1, at + 2),
            _ => at += 1,
        }
        if depth == 0 {
            return at;
        }
    }
    text.len()
}

/// Everything in `text` but the space. Without a `kind`, what most of them do.
pub fn tokens(text: &str, kind: Option<Kind>) -> Vec<Token> {
    let (mut found, mut at) = (Vec::new(), 0);
    let mysql = kind == Some(Kind::MySql);
    while let Some(c) = text[at..].chars().next() {
        let (rest, start) = (&text[at..], at);
        let after = |count: usize| rest[count..].chars().next();
        let line = || start + rest.find('\n').unwrap_or(rest.len());
        let run = |from: usize, fits: fn(char) -> bool| {
            start + from + rest[from..].find(|c| !fits(c)).unwrap_or(rest.len() - from)
        };
        let sort = match c {
            c if c.is_whitespace() => {
                at += c.len_utf8();
                continue;
            }
            '-' if rest.starts_with("--") => (line(), Sort::Comment),
            '#' if mysql => (line(), Sort::Comment),
            '/' if rest.starts_with("/*") => {
                (comment(text, at, matches!(kind, Some(Kind::Postgres | Kind::SqlServer))), Sort::Comment)
            }
            '\'' => (quoted(text, at + 1, '\'', mysql), Sort::Text),
            '"' if mysql => (quoted(text, at + 1, '"', true), Sort::Text),
            '"' => (quoted(text, at + 1, '"', false), Sort::Quoted),
            '`' => (quoted(text, at + 1, '`', false), Sort::Quoted),
            '[' if matches!(kind, None | Some(Kind::SqlServer | Kind::Sqlite)) => {
                (quoted(text, at + 1, ']', false), Sort::Quoted)
            }
            // The body of a function in Postgres: `$$…$$` or `$name$…$name$`.
            '$' if matches!(kind, None | Some(Kind::Postgres))
                && let Some(tag) = tag(rest) =>
            {
                let end = rest[tag.len()..].find(tag).map_or(rest.len(), |end| end + 2 * tag.len());
                (start + end, Sort::Text)
            }
            '@' | '$' | ':' if after(1).is_some_and(|c| is_word(c) || c == '@') && !text[..at].ends_with(':') => {
                (run(1, |c| is_word(c) || c == '@'), Sort::Variable)
            }
            c if c.is_ascii_digit() => {
                let mut end = run(0, |c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
                let exponent = text[start..end].ends_with(['e', 'E']) && !rest.starts_with("0x");
                if exponent && text[end..].starts_with(['+', '-']) {
                    end = end + 1 + text[end + 1..].find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len() - end - 1);
                }
                (end, Sort::Number)
            }
            c if is_word(c) => {
                let end = run(0, is_word);
                let word = &text[start..end];
                // `N'…'`, `E'…'` and `X'…'` are texts.
                if text[end..].starts_with('\'') && ["n", "e", "x", "b"].iter().any(|one| word.eq_ignore_ascii_case(one)) {
                    let slashes = mysql || kind != Some(Kind::SqlServer) && word.eq_ignore_ascii_case("e");
                    (quoted(text, end + 1, '\'', slashes), Sort::Text)
                } else {
                    (end, Sort::Word)
                }
            }
            c => (at + c.len_utf8(), Sort::Sign),
        };
        at = sort.0;
        found.push((start..at, sort.1));
    }
    found
}

fn tag(text: &str) -> Option<&str> {
    let end = text[1..].find('$')? + 1;
    let name = &text[1..end];
    let fits = !name.starts_with(|c: char| c.is_ascii_digit()) && name.chars().all(|c| c == '_' || c.is_alphanumeric());
    fits.then(|| &text[..=end])
}

pub fn inks(text: &str, kind: Option<Kind>) -> Inks {
    let tokens = tokens(text, kind);
    let ink = |(at, (range, sort)): (usize, &Token)| {
        let word = &text[range.clone()];
        let ink = match sort {
            Sort::Word if is_keyword(word) => Ink::Keyword,
            Sort::Word if text[range.end..].starts_with('(') => Ink::Name,
            Sort::Word if has(TYPES, word) && !text[..range.start].ends_with('.') => Ink::Keyword,
            Sort::Word | Sort::Sign | Sort::Quoted => return None,
            Sort::Text => Ink::Text,
            Sort::Number => Ink::Number,
            Sort::Comment => Ink::Comment,
            Sort::Variable => Ink::Variable,
        };
        // The part after a `.` is a name, whatever it is called.
        let named = *sort == Sort::Word && at > 0 && &text[tokens[at - 1].0.clone()] == ".";
        (!named || ink == Ink::Name).then(|| (range.clone(), ink))
    };
    tokens.iter().enumerate().filter_map(ink).collect()
}

/// The statements in a text, without what ends them.
pub fn statements(text: &str, kind: Option<Kind>) -> Vec<Range<usize>> {
    let tokens: Vec<_> = tokens(text, kind).into_iter().filter(|(_, sort)| *sort != Sort::Comment).collect();
    let (mut found, mut start, mut last, mut depth) = (Vec::new(), None, 0, 0usize);
    // What MySQL's own tool calls the end of a statement.
    let mut ends = String::from(";");
    let is = |at: usize, words: &[&str]| {
        tokens.get(at).is_some_and(|(range, sort)| {
            *sort == Sort::Word && words.iter().any(|word| text[range.clone()].eq_ignore_ascii_case(word))
        })
    };
    let mut skip = 0;
    for (at, (range, sort)) in tokens.iter().enumerate() {
        if range.start < skip {
            continue;
        }
        let rest = &text[range.start..];
        let line = rest.lines().next().unwrap_or_default();
        let first = text[..range.start].rfind('\n').map_or(0, |at| at + 1);
        let alone = text[first..range.start].trim().is_empty();
        let mut end = |to: usize, start: &mut Option<usize>| {
            if let Some(start) = start.take() {
                found.push(start..to);
            }
        };
        if kind == Some(Kind::MySql) && alone && is(at, &["delimiter"]) {
            end(last, &mut start);
            ends = line["delimiter".len()..].trim().to_string();
            ends = if ends.is_empty() { ";".into() } else { ends };
            (skip, depth) = (range.start + line.len(), 0);
            continue;
        }
        // `GO` stands alone on its line, but for how often.
        let go = alone && is(at, &["go"]) && line.trim().len() <= 2 || line.to_lowercase().starts_with("go --") && alone;
        if go && matches!(kind, None | Some(Kind::SqlServer)) {
            end(last, &mut start);
            (skip, depth) = (range.start + line.len(), 0);
            continue;
        }
        if rest.starts_with(&ends) && (depth == 0 || ends != ";") {
            end(last, &mut start);
            (skip, depth) = (range.start + ends.len(), 0);
            continue;
        }
        if *sort == Sort::Word {
            // `BEGIN` alone starts a transaction, and before anything else a block.
            const PLAIN: [&str; 8] = ["tran", "transaction", "work", "deferred", "immediate", "exclusive", "isolation", "read"];
            let block = is(at, &["begin"])
                && tokens.get(at + 1).is_some_and(|(next, _)| &text[next.clone()] != ";")
                && !is(at + 1, &PLAIN);
            if block || is(at, &["case"]) && !(at > 0 && is(at - 1, &["end"])) {
                depth += 1;
            } else if is(at, &["end"]) && !is(at + 1, &["if", "loop", "while", "repeat"]) {
                depth = depth.saturating_sub(1);
            }
        }
        start.get_or_insert(range.start);
        last = range.end;
    }
    if let Some(start) = start {
        found.push(start..last);
    }
    found
}

/// The statement that is meant with the cursor at `at`: the one it is in, or
/// the last one before it on its line, or else the next one.
pub fn statement_at(text: &str, kind: Option<Kind>, at: usize) -> Option<Range<usize>> {
    let all = statements(text, kind);
    let inside = all.iter().find(|range| (range.start..=range.end).contains(&at));
    let before = || all.iter().rfind(|range| range.end <= at && !text[range.end..at].contains('\n'));
    let next = || all.iter().find(|range| range.start > at);
    inside.or_else(before).or_else(next).or(all.last()).cloned()
}

#[cfg(test)]
mod tests {
    use super::{inks, statement_at, statements};
    use crate::{database::Kind, paint::Ink};

    fn split(text: &str, kind: Kind) -> Vec<&str> {
        statements(text, Some(kind)).into_iter().map(|range| &text[range]).collect()
    }

    #[test]
    fn statements_end_where_they_end() {
        let text = "select ';' ; -- a; b\nselect 2 /* ; */ from \"a;b\";;\n\nselect 3";
        assert_eq!(split(text, Kind::Sqlite), ["select ';'", "select 2 /* ; */ from \"a;b\"", "select 3"]);
        assert_eq!(split("begin; select 1; end; select 2", Kind::Postgres), ["begin", "select 1", "end", "select 2"]);
        assert_eq!(split("", Kind::Sqlite), [""; 0]);
    }

    #[test]
    fn the_cursor_means_a_statement() {
        let text = "select 1;  \n\nselect 2;\n\n";
        let at = |at: usize| statement_at(text, None, at).map(|range| &text[range]);
        assert_eq!([at(0), at(8), at(10)], [Some("select 1"); 3]);
        assert_eq!([at(12), at(13), at(text.len())], [Some("select 2"); 3]);
        assert_eq!(statement_at(" \n", None, 1), None);
    }

    #[test]
    fn bodies_stay_whole() {
        let trigger = "create trigger t after insert on a begin update a set b = case when 1 then 2 end; select 1; end";
        assert_eq!(split(&format!("{trigger};\nselect 2"), Kind::Sqlite), [trigger, "select 2"]);
        let function = "create function f() returns int as $body$ begin; return 1; end $body$ language plpgsql";
        assert_eq!(split(&format!("{function}; select 1"), Kind::Postgres), [function, "select 1"]);
        let text = "declare @a int = 1\nselect @a\nGO\nselect 2\ngo\n";
        assert_eq!(split(text, Kind::SqlServer), ["declare @a int = 1\nselect @a", "select 2"]);
        let text = "delimiter //\ncreate procedure p() begin if 1 then select 1; end if; select 2; end //\ndelimiter ;\nselect 3;";
        let body = "create procedure p() begin if 1 then select 1; end if; select 2; end";
        assert_eq!(split(text, Kind::MySql), [body, "select 3"]);
    }

    #[test]
    fn each_database_has_its_own_quotes() {
        assert_eq!(split(r"select 'a\'; b'; select 2", Kind::MySql), [r"select 'a\'; b'", "select 2"]);
        assert_eq!(split(r"select 'a\'; select 2", Kind::Postgres), [r"select 'a\'", "select 2"]);
        assert_eq!(split(r"select E'a\'; b'; select 2", Kind::Postgres), [r"select E'a\'; b'", "select 2"]);
        assert_eq!(split("select [a;b]; select 2", Kind::SqlServer), ["select [a;b]", "select 2"]);
        assert_eq!(split("select a[1]; select 2", Kind::Postgres), ["select a[1]", "select 2"]);
    }

    #[test]
    fn sql_has_colours() {
        let text = "SELECT count(*), u.key, @p, 1.5e-3 FROM users -- all\nWHERE name = N'é' and x::text = 'a'";
        let found: Vec<_> = inks(text, None).into_iter().map(|(range, ink)| (&text[range], ink)).collect();
        let expected = [
            ("SELECT", Ink::Keyword),
            ("count", Ink::Name),
            ("@p", Ink::Variable),
            ("1.5e-3", Ink::Number),
            ("FROM", Ink::Keyword),
            ("-- all", Ink::Comment),
            ("WHERE", Ink::Keyword),
            ("N'é'", Ink::Text),
            ("and", Ink::Keyword),
            ("text", Ink::Keyword),
            ("'a'", Ink::Text),
        ];
        assert_eq!(found, expected);
    }
}
