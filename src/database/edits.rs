//! The SQL behind a table's data: reading a page of it and changing its rows.

use super::{Cell, Kind, catalog::Entry};

/// One row that was changed by hand. A value that is missing is `NULL`.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// What was filled in; the database fills in the rest.
    Added(Vec<(String, Option<String>)>),
    Changed { at: Vec<(String, Cell)>, values: Vec<(String, Option<String>)> },
    Deleted { at: Vec<(String, Cell)> },
}

/// The rows of a table from `skip`, in an order that stays the same, with what
/// tells them apart in front if the table does not show it.
pub fn page(kind: Kind, entry: &Entry, sorted: Option<(&str, bool)>, count: usize, skip: usize) -> String {
    let order = order(kind, entry, sorted);
    let end = match kind {
        Kind::SqlServer => format!("offset {skip} rows fetch next {count} rows only"),
        _ => format!("limit {count} offset {skip}"),
    };
    format!("{} {order} {end}", select(kind, entry))
}

/// All rows of a table.
pub fn whole(kind: Kind, entry: &Entry, sorted: Option<(&str, bool)>) -> String {
    let columns = names(kind, entry.columns.iter().map(|column| column.name.as_str()));
    format!("select {columns} from {} {}", kind.table(&entry.schema, &entry.name), order(kind, entry, sorted))
}

fn select(kind: Kind, entry: &Entry) -> String {
    let hidden = entry.identity(kind).into_iter().filter(|name| entry.column(name).is_none()).collect::<Vec<_>>();
    let shown = entry.columns.iter().map(|column| column.name.as_str());
    let columns = names(kind, hidden.iter().map(String::as_str).chain(shown));
    format!("select {columns} from {}", kind.table(&entry.schema, &entry.name))
}

fn names<'a>(kind: Kind, names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<_> = names.map(|name| kind.quote(name)).collect();
    if names.is_empty() { "*".into() } else { names.join(", ") }
}

fn order(kind: Kind, entry: &Entry, sorted: Option<(&str, bool)>) -> String {
    let first = sorted.map(|(name, down)| kind.quote(name) + if down { " desc" } else { "" });
    let rest = entry.identity(kind).into_iter().filter(|name| sorted.is_none_or(|(sorted, _)| sorted != name));
    let by: Vec<_> = first.into_iter().chain(rest.map(|name| kind.quote(&name))).collect();
    match by.is_empty() {
        false => format!("order by {}", by.join(", ")),
        // SQL Server has no pages without an order.
        true if kind == Kind::SqlServer => "order by (select null)".into(),
        true => String::new(),
    }
}

/// One statement for each change; each of them changes exactly one row.
pub fn statements(kind: Kind, entry: &Entry, changes: &[Change]) -> Vec<String> {
    let table = kind.table(&entry.schema, &entry.name);
    let sort = |name: &str| entry.column(name).map_or("", |column| &column.sort);
    let value = |(name, value): &(String, Option<String>)| written(kind, sort(name), value.as_deref());
    let one = |change: &Change| match change {
        Change::Added(values) if values.is_empty() => match kind {
            Kind::MySql => format!("insert into {table} () values ()"),
            _ => format!("insert into {table} default values"),
        },
        Change::Added(values) => {
            let columns = names(kind, values.iter().map(|(name, _)| name.as_str()));
            let values: Vec<_> = values.iter().map(value).collect();
            format!("insert into {table} ({columns}) values ({})", values.join(", "))
        }
        Change::Changed { at, values } => {
            let set = values.iter().map(|one| format!("{} = {}", kind.quote(&one.0), value(one)));
            format!("update {table} set {} where {}", set.collect::<Vec<_>>().join(", "), place(kind, at))
        }
        Change::Deleted { at } => format!("delete from {table} where {}", place(kind, at)),
    };
    changes.iter().map(one).collect()
}

fn place(kind: Kind, at: &[(String, Cell)]) -> String {
    let one = |(name, cell): &(String, Cell)| {
        let name = kind.quote(name);
        match cell {
            Cell::Null => format!("{name} is null"),
            Cell::Bool(on) if kind == Kind::Postgres => format!("{name} = {on}"),
            Cell::Bool(on) => format!("{name} = {}", *on as u8),
            Cell::Number(text) if is_number(text) => format!("{name} = {text}"),
            Cell::Number(text) | Cell::Text(text) => format!("{name} = {}", kind.text(text)),
            Cell::Bytes(bytes) => format!("{name} = {}", kind.bytes(bytes)),
        }
    };
    at.iter().map(one).collect::<Vec<_>>().join(" and ")
}

/// What someone typed, as SQL for a column of the type `sort`.
fn written(kind: Kind, sort: &str, text: Option<&str>) -> String {
    let Some(text) = text else { return "null".into() };
    let sort = sort.to_ascii_lowercase();
    let is = |names: &[&str]| names.iter().any(|name| sort.starts_with(name));
    let numbers = ["int", "bigint", "smallint", "tinyint", "mediumint", "numeric", "decimal", "real", "double", "float", "bit", "money"];
    if is(&numbers) && kind != Kind::Postgres {
        if is_number(text) {
            return text.into();
        }
        if ["true", "false"].contains(&text) && kind != Kind::Sqlite {
            return (text == "true").then_some("1").unwrap_or("0").into();
        }
    }
    let binary = ["binary", "varbinary", "blob", "tinyblob", "mediumblob", "longblob", "bytea", "image"];
    match text.strip_prefix("0x").and_then(unhex) {
        Some(bytes) if is(&binary) => kind.bytes(&bytes),
        _ => kind.text(text),
    }
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let fits = text.len() % 2 == 0 && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    fits.then(|| (0..text.len()).step_by(2).filter_map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok()).collect())
}

/// Whether a text can stand in SQL as a number, and does nothing else there.
fn is_number(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    digits.starts_with(|c: char| c.is_ascii_digit())
        && digits.chars().all(|c| c.is_ascii_digit() || ".eE+-".contains(c))
        && text.parse::<f64>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::{Change, page, statements, whole};
    use crate::database::{Cell, Entry, Kind, catalog::{Column, Key}};

    fn entry() -> Entry {
        let column = |name: &str, sort: &str| Column { name: name.into(), sort: sort.into(), ..Default::default() };
        Entry {
            schema: "s".into(),
            name: "t".into(),
            columns: vec![column("id", "int"), column("name", "varchar(10)"), column("data", "varbinary(5)")],
            keys: vec![Key { columns: vec!["id".into()], ..Default::default() }],
            ..Default::default()
        }
    }

    #[test]
    fn pages_have_an_order_that_stays() {
        let select = "select [id], [name], [data] from [s].[t] order by";
        let expected = format!("{select} [name] desc, [id] offset 500 rows fetch next 100 rows only");
        assert_eq!(page(Kind::SqlServer, &entry(), Some(("name", true)), 100, 500), expected);
        let loose = Entry { keys: Vec::new(), ..entry() };
        let expected = "select \"rowid\", \"id\", \"name\", \"data\" from \"s\".\"t\" order by \"rowid\" limit 2 offset 0";
        assert_eq!(page(Kind::Sqlite, &loose, None, 2, 0), expected);
        assert_eq!(whole(Kind::MySql, &loose, None).trim(), "select `id`, `name`, `data` from `s`.`t`");
    }

    #[test]
    fn changes_say_which_row_they_mean() {
        let at = vec![("id".to_string(), Cell::Number("7".into()))];
        let some = |name: &str, text: &str| (name.to_string(), Some(text.to_string()));
        let changes = [
            Change::Added(vec![some("id", "1"), some("name", "1"), some("data", "0x01ff")]),
            Change::Added(vec![]),
            Change::Changed { at: at.clone(), values: vec![some("id", "1; drop"), ("name".into(), None)] },
            Change::Deleted { at },
        ];
        let expected = [
            "insert into `s`.`t` (`id`, `name`, `data`) values (1, '1', X'01FF')",
            "insert into `s`.`t` () values ()",
            "update `s`.`t` set `id` = '1; drop', `name` = null where `id` = 7",
            "delete from `s`.`t` where `id` = 7",
        ];
        assert_eq!(statements(Kind::MySql, &entry(), &changes), expected);
    }
}
