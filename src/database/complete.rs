//! What may come next in a statement: names of the schema, and keywords.

use std::ops::Range;

use super::{
    Kind,
    catalog::{Catalog, Entry},
    sql::{self, Sort, Token},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Offered {
    Column,
    Alias,
    Table,
    View,
    Schema,
    Keyword,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub name: String,
    /// What is written, with quotes where they must be.
    pub text: String,
    pub sort: Offered,
    pub detail: String,
}

/// A table that a statement speaks of, and how it calls it.
struct Used<'a> {
    called: String,
    entry: Option<&'a Entry>,
}

/// What fits at `at`, and what of the text it takes the place of.
pub fn complete(text: &str, at: usize, kind: Kind, catalog: &Catalog) -> (Range<usize>, Vec<Offer>) {
    let nothing = (at..at, Vec::new());
    let range = sql::statements(text, Some(kind)).into_iter().rfind(|range| range.start <= at);
    let ended = |end: usize| end < at && sql::tokens(&text[end..at], Some(kind)).iter().any(|(_, sort)| *sort != Sort::Comment);
    // With what follows a statement that nothing ends yet.
    let range = range.filter(|range| !ended(range.end)).map(|range| range.start..range.end.max(at));
    let start = range.as_ref().map_or(at, |range| range.start);
    let part = &text[range.unwrap_or(at..at)];
    let at = at - start;
    let tokens: Vec<Token> = sql::tokens(part, Some(kind));
    let within = |(range, sort): &&Token| range.start < at && (at < range.end || at == range.end && *sort != Sort::Sign);
    let typed = match tokens.iter().find(within) {
        Some((range, Sort::Word)) => range.start..at,
        Some((range, Sort::Quoted)) if at == range.end && range.len() < 2 => range.start..at,
        Some(_) => return nothing,
        None => at..at,
    };
    let before: Vec<&Token> = tokens.iter().filter(|(range, sort)| range.end <= typed.start && *sort != Sort::Comment).collect();
    let word = |token: &Token| bare(&part[token.0.clone()]);
    let used = used(part, &tokens, catalog);
    let mut offers = Vec::new();
    if before.last().is_some_and(|token| &part[token.0.clone()] == ".") {
        let Some(owner) = before.len().checked_sub(2).map(|at| word(before[at])) else { return nothing };
        let same = |name: &str| name.eq_ignore_ascii_case(&owner);
        match used.iter().find(|used| used.entry.is_some() && same(&used.called)) {
            Some(used) => offers.extend(used.entry.into_iter().flat_map(|entry| columns(entry, kind))),
            None => {
                let schema = catalog.schemas.iter().filter(|schema| same(&schema.name));
                offers.extend(schema.flat_map(|schema| &schema.tables).map(|entry| table(entry, false, kind, catalog)));
                offers.extend(catalog.entry(&catalog.home, &owner).into_iter().flat_map(|entry| columns(entry, kind)));
            }
        }
    } else {
        let tables = || catalog.schemas.iter().flat_map(|schema| &schema.tables).map(|entry| table(entry, true, kind, catalog));
        let schemas = catalog.schemas.iter().map(|schema| offer(&schema.name, Offered::Schema, "schema", kind));
        if after_from(part, &before) {
            offers.extend(tables().chain(schemas));
        } else {
            offers.extend(used.iter().filter_map(|used| used.entry).flat_map(|entry| columns(entry, kind)));
            let alias = |used: &Used| offer(&used.called, Offered::Alias, used.entry.map_or("", |entry| &entry.name), kind);
            offers.extend(used.iter().map(alias));
            offers.extend(sql::keywords().map(|word| Offer {
                name: word.into(),
                text: word.into(),
                sort: Offered::Keyword,
                detail: String::new(),
            }));
            offers.extend(tables().chain(schemas));
        }
    }
    let typed_text = part[typed.clone()].trim_start_matches(['"', '`', '[']).to_lowercase();
    offers.retain(|offer| fits(&offer.name.to_lowercase(), &typed_text));
    let mut seen = std::collections::HashSet::new();
    offers.retain(|offer| seen.insert((offer.name.to_lowercase(), offer.text.to_lowercase())));
    offers.sort_by_key(|offer| !offer.name.to_lowercase().starts_with(&typed_text));
    (typed.start + start..at + start, offers)
}

/// Whether the letters of `typed` are in `name`, in this order.
fn fits(name: &str, typed: &str) -> bool {
    let mut letters = name.chars();
    typed.chars().all(|letter| letters.any(|c| c == letter))
}

/// A name without its quotes.
fn bare(name: &str) -> String {
    let inside = |open: char, close: char| Some(name.strip_prefix(open)?.strip_suffix(close)?.replace(&format!("{close}{close}"), &close.to_string()));
    [('"', '"'), ('`', '`'), ('[', ']')].into_iter().find_map(|(open, close)| inside(open, close)).unwrap_or_else(|| name.into())
}

fn offer(name: &str, sort: Offered, detail: &str, kind: Kind) -> Offer {
    Offer { name: name.into(), text: kind.name(name), sort, detail: detail.into() }
}

fn columns(entry: &Entry, kind: Kind) -> impl Iterator<Item = Offer> {
    entry.columns.iter().map(move |column| offer(&column.name, Offered::Column, &format!("{} ({})", column.sort, entry.name), kind))
}

/// With its schema in front, unless names without one are looked for there.
fn table(entry: &Entry, whole: bool, kind: Kind, catalog: &Catalog) -> Offer {
    let sort = if entry.view { Offered::View } else { Offered::Table };
    let mut offer = offer(&entry.name, sort, &entry.schema, kind);
    if whole && entry.schema != catalog.home {
        offer.text = format!("{}.{}", kind.name(&entry.schema), offer.text);
    }
    offer
}

/// Whether a table has to come next.
fn after_from(part: &str, before: &[&Token]) -> bool {
    const TABLES: [&str; 6] = ["from", "join", "update", "into", "table", "describe"];
    let is = |token: &Token, words: &[&str]| words.iter().any(|word| part[token.0.clone()].eq_ignore_ascii_case(word));
    match before.last() {
        Some(last) if is(last, &[","]) => {
            // `from a, |`, but not `select a, |`.
            let clause = before.iter().rev().find(|token| token.1 == Sort::Word && sql::is_keyword(&part[token.0.clone()]) && !is(token, &["as"]));
            clause.is_some_and(|clause| is(clause, &["from", "join"]))
        }
        Some(last) => is(last, &TABLES),
        None => false,
    }
}

/// The tables that a statement names after `from` and its like.
fn used<'a>(part: &str, tokens: &[Token], catalog: &'a Catalog) -> Vec<Used<'a>> {
    let tokens: Vec<&Token> = tokens.iter().filter(|(_, sort)| *sort != Sort::Comment).collect();
    let text = |at: usize| tokens.get(at).map_or("", |token| &part[token.0.clone()]);
    let is = |at: usize, words: &[&str]| words.iter().any(|word| text(at).eq_ignore_ascii_case(word));
    let named = |at: usize| match tokens.get(at) {
        Some((_, Sort::Quoted)) => true,
        Some((range, Sort::Word)) => !sql::is_keyword(&part[range.clone()]),
        _ => false,
    };
    let (mut found, mut at) = (Vec::new(), 0);
    while at < tokens.len() {
        let starts = is(at, &["from", "join", "update", "into"]);
        at += 1;
        while starts && named(at) {
            let mut path = vec![bare(text(at))];
            at += 1;
            while text(at) == "." && named(at + 1) {
                path.push(bare(text(at + 1)));
                at += 2;
            }
            let name = path.pop().unwrap_or_default();
            let entry = catalog.entry(path.last().unwrap_or(&catalog.home), &name);
            at += is(at, &["as"]) as usize;
            let called = if named(at) { bare(text(at)) } else { name };
            at += named(at) as usize;
            found.push(Used { called, entry });
            if text(at) != "," {
                break;
            }
            at += 1;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::{Offered, complete};
    use crate::database::{
        Kind,
        catalog::{Catalog, Column, Entry, Schema},
    };

    fn catalog() -> Catalog {
        let entry = |schema: &str, name: &str, columns: &[&str]| Entry {
            schema: schema.into(),
            name: name.into(),
            columns: columns.iter().map(|name| Column { name: (*name).into(), ..Default::default() }).collect(),
            ..Default::default()
        };
        let users = entry("public", "users", &["id", "Name"]);
        let orders = entry("shop", "orders", &["id", "total"]);
        Catalog {
            schemas: vec![
                Schema { name: "public".into(), tables: vec![users] },
                Schema { name: "shop".into(), tables: vec![orders] },
            ],
            home: "public".into(),
        }
    }

    /// What is written for each offer at the `|`.
    fn offers(text: &str) -> Vec<String> {
        let at = text.find('|').unwrap();
        let (_, offers) = complete(&text.replace('|', ""), at, Kind::Postgres, &catalog());
        offers.into_iter().filter(|offer| offer.sort != Offered::Keyword).map(|offer| offer.text).collect()
    }

    #[test]
    fn tables_come_after_from() {
        assert_eq!(offers("select 1; select * from |"), ["users", "shop.orders", "public", "shop"]);
        assert_eq!(offers("select * from shop.|"), ["orders"]);
        assert_eq!(offers("select * from users u, o|"), ["shop.orders", "shop"]);
    }

    #[test]
    fn columns_come_from_the_tables_of_the_statement() {
        assert_eq!(offers("select u.| from users as u join shop.orders o on 1 = 1"), ["id", "\"Name\""]);
        assert_eq!(offers("select o.to| from users as u join shop.orders o on 1 = 1"), ["total"]);
        assert_eq!(offers("select n| from users; select * from shop.orders"), ["\"Name\""]);
        assert_eq!(offers("update \"users\" set na|"), ["\"Name\""]);
    }

    #[test]
    fn texts_and_comments_stay_as_they_are() {
        assert_eq!(offers("select 'a|' from users"), [""; 0]);
        assert_eq!(offers("select 1 -- fr|"), [""; 0]);
        let (range, offers) = complete("sel", 3, Kind::Sqlite, &catalog());
        assert_eq!((range, offers[0].name.as_str()), (0..3, "select"));
    }
}
