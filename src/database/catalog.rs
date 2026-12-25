//! What is in a database: its schemas, tables, columns, keys and indexes.

use anyhow::Result;

use super::{Cell, Kind, Outcome, Session};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    pub schemas: Vec<Schema>,
    /// The schema of names that say none.
    pub home: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Schema {
    pub name: String,
    pub tables: Vec<Entry>,
}

/// A table or a view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub schema: String,
    pub name: String,
    pub view: bool,
    pub columns: Vec<Column>,
    pub keys: Vec<Key>,
    pub indexes: Vec<Index>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Column {
    pub name: String,
    /// Its type, as the database writes it.
    pub sort: String,
    pub nullable: bool,
    pub default: Option<String>,
    /// Whether only the database fills it in.
    pub fixed: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum KeySort {
    #[default]
    Primary,
    Foreign,
    Unique,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Key {
    pub name: String,
    pub sort: KeySort,
    pub columns: Vec<String>,
    /// Of a foreign key: the schema, the table and its columns.
    pub to: Option<(String, String, Vec<String>)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Index {
    pub name: String,
    pub unique: bool,
    pub columns: Vec<String>,
}

impl Catalog {
    pub fn entry(&self, schema: &str, table: &str) -> Option<&Entry> {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        let schema = self.schemas.iter().find(|found| same(&found.name, schema))?;
        let exact = schema.tables.iter().find(|entry| entry.name == table);
        exact.or_else(|| schema.tables.iter().find(|entry| same(&entry.name, table)))
    }

    fn table(&mut self, schema: &str, table: &str) -> &mut Entry {
        let at = self.schemas.iter().position(|found| found.name == schema).unwrap_or_else(|| {
            self.schemas.push(Schema { name: schema.into(), ..Default::default() });
            self.schemas.len() - 1
        });
        let tables = &mut self.schemas[at].tables;
        let at = tables.iter().rposition(|entry| entry.name == table).unwrap_or_else(|| {
            tables.push(Entry { schema: schema.into(), name: table.into(), ..Default::default() });
            tables.len() - 1
        });
        &mut tables[at]
    }

    fn known(&self, schema: &str, table: &str) -> bool {
        self.schemas.iter().any(|found| found.name == schema && found.tables.iter().any(|entry| entry.name == table))
    }

    /// Schema, table, whether it is a view, column, type, whether it may be
    /// empty, default, whether it is fixed.
    fn add_columns(&mut self, rows: &[Vec<Cell>]) {
        for row in rows {
            let entry = self.table(&word(row, 0), &word(row, 1));
            entry.view = yes(row, 2);
            entry.columns.push(Column {
                name: word(row, 3),
                sort: word(row, 4),
                nullable: yes(row, 5),
                default: row.get(6).and_then(Cell::text),
                fixed: yes(row, 7),
            });
        }
    }

    /// Schema, table, key, its first letter, column, and what it points to.
    fn add_keys(&mut self, rows: &[Vec<Cell>]) {
        for row in rows {
            if !self.known(&word(row, 0), &word(row, 1)) {
                continue;
            }
            let keys = &mut self.table(&word(row, 0), &word(row, 1)).keys;
            let name = word(row, 2);
            if keys.last().is_none_or(|key| key.name != name) {
                let sort = match word(row, 3).chars().next() {
                    Some('P') => KeySort::Primary,
                    Some('F') => KeySort::Foreign,
                    _ => KeySort::Unique,
                };
                let to = (sort == KeySort::Foreign).then(|| (word(row, 5), word(row, 6), Vec::new()));
                keys.push(Key { name, sort, to, ..Default::default() });
            }
            let key = keys.last_mut().expect("one was just added");
            key.columns.push(word(row, 4));
            if let Some((_, _, columns)) = &mut key.to {
                columns.push(word(row, 7));
            }
        }
    }

    /// Schema, table, index, whether it is unique, column.
    fn add_indexes(&mut self, rows: &[Vec<Cell>]) {
        for row in rows {
            if !self.known(&word(row, 0), &word(row, 1)) {
                continue;
            }
            let indexes = &mut self.table(&word(row, 0), &word(row, 1)).indexes;
            let name = word(row, 2);
            if indexes.last().is_none_or(|index| index.name != name) {
                indexes.push(Index { name, unique: yes(row, 3), ..Default::default() });
            }
            indexes.last_mut().expect("one was just added").columns.push(word(row, 4));
        }
    }
}

impl Entry {
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|column| column.name == name)
    }

    pub fn primary(&self) -> &[String] {
        self.keys.iter().find(|key| key.sort == KeySort::Primary).map_or(&[], |key| &key.columns)
    }

    /// What tells its rows apart. SQLite has a hidden number for that when
    /// there is no key; without either, rows cannot be changed.
    pub fn identity(&self, kind: Kind) -> Vec<String> {
        if !self.primary().is_empty() || self.view || kind != Kind::Sqlite {
            return self.primary().to_vec();
        }
        let free = |name: &&str| !self.columns.iter().any(|column| column.name.eq_ignore_ascii_case(name));
        ["rowid", "_rowid_", "oid"].iter().copied().find(free).map(String::from).into_iter().collect()
    }
}

fn word(row: &[Cell], at: usize) -> String {
    row.get(at).and_then(Cell::text).unwrap_or_default()
}

fn yes(row: &[Cell], at: usize) -> bool {
    matches!(word(row, at).to_ascii_lowercase().as_str(), "1" | "t" | "true" | "yes")
}

fn ask(session: &mut dyn Session, sql: &str) -> Result<Vec<Vec<Cell>>> {
    let outcomes = session.run(sql, usize::MAX)?;
    let rows = outcomes.into_iter().find_map(|outcome| match outcome {
        Outcome::Rows(table) => Some(table.rows),
        Outcome::Changed(_) => None,
    });
    Ok(rows.unwrap_or_default())
}

pub fn read_catalog(session: &mut dyn Session, kind: Kind) -> Result<Catalog> {
    let mut catalog = Catalog::default();
    let [home, columns, keys, indexes] = match kind {
        Kind::Sqlite => {
            sqlite(session, &mut catalog)?;
            return Ok(catalog);
        }
        Kind::Postgres => POSTGRES,
        Kind::SqlServer => SQL_SERVER,
        Kind::MySql => MYSQL,
    };
    catalog.home = ask(session, home)?.first().map(|row| word(row, 0)).unwrap_or_default();
    let columns = ask(session, columns)?;
    catalog.add_columns(&columns);
    let keys = ask(session, keys)?;
    catalog.add_keys(&keys);
    let indexes = ask(session, indexes)?;
    catalog.add_indexes(&indexes);
    Ok(catalog)
}

/// SQLite is asked table by table, so that one broken view spoils nothing.
fn sqlite(session: &mut dyn Session, catalog: &mut Catalog) -> Result<()> {
    catalog.home = "main".into();
    let tables = "select name, type = 'view' from sqlite_schema where type in ('table', 'view') \
        and name not like 'sqlite\\_%' escape '\\' order by name collate nocase";
    for table in ask(session, tables)? {
        let name = word(&table, 0);
        let text = Kind::Sqlite.text(&name);
        catalog.table("main", &name).view = yes(&table, 1);
        let columns = format!(
            "select 'main', {text}, {}, name, type, \"notnull\" = 0, dflt_value, hidden in (2, 3) \
             from pragma_table_xinfo({text}) where hidden <> 1 order by cid",
            yes(&table, 1) as u8
        );
        let Ok(columns) = ask(session, &columns) else { continue };
        catalog.add_columns(&columns);
        let keys = format!(
            "select 'main', {text}, 'primary key', 'P', name, null, null, null from (select * from \
             pragma_table_xinfo({text}) where pk > 0 order by pk)"
        );
        catalog.add_keys(&ask(session, &keys)?);
        let keys = format!(
            "select 'main', {text}, 'foreign key ' || (id + 1), 'F', \"from\", 'main', \"table\", \"to\" \
             from pragma_foreign_key_list({text}) order by id, seq"
        );
        catalog.add_keys(&ask(session, &keys)?);
        let indexes = |unique: &str| {
            format!(
                "select 'main', {text}, l.name, {unique}, coalesce(i.name, '(expression)') from \
                 pragma_index_list({text}) l join pragma_index_info(l.name) i"
            )
        };
        let unique = indexes("'U'") + " where l.origin = 'u' order by l.seq, i.seqno";
        catalog.add_keys(&ask(session, &unique)?);
        let indexes = indexes("l.\"unique\"") + " where l.origin = 'c' order by l.seq, i.seqno";
        catalog.add_indexes(&ask(session, &indexes)?);
    }
    // A foreign key may leave out the columns it points to: the primary key.
    let primary: Vec<_> = catalog.schemas.iter().flat_map(|schema| &schema.tables).map(|entry| (entry.name.clone(), entry.primary().to_vec())).collect();
    let entries = catalog.schemas.iter_mut().flat_map(|schema| &mut schema.tables);
    for (_, table, columns) in entries.flat_map(|entry| &mut entry.keys).filter_map(|key| key.to.as_mut()) {
        if columns.iter().all(String::is_empty) {
            let found = primary.iter().find(|(name, _)| name.eq_ignore_ascii_case(table));
            *columns = found.map(|(_, columns)| columns.clone()).unwrap_or_default();
        }
    }
    Ok(())
}

const POSTGRES: [&str; 4] = [
    "select current_schema()",
    "select n.nspname, c.relname, c.relkind in ('v', 'm'), a.attname, format_type(a.atttypid, a.atttypmod), \
        not a.attnotnull, pg_get_expr(d.adbin, d.adrelid), a.attgenerated <> '' or a.attidentity = 'a' \
     from pg_class c join pg_namespace n on n.oid = c.relnamespace \
     join pg_attribute a on a.attrelid = c.oid and a.attnum > 0 and not a.attisdropped \
     left join pg_attrdef d on d.adrelid = c.oid and d.adnum = a.attnum \
     where c.relkind in ('r', 'p', 'v', 'm', 'f') and n.nspname <> 'information_schema' and n.nspname !~ '^pg_' \
     order by n.nspname, c.relname, a.attnum",
    "select n.nspname, c.relname, k.conname, upper(k.contype::text), a.attname, tn.nspname, t.relname, ta.attname \
     from pg_constraint k join pg_class c on c.oid = k.conrelid join pg_namespace n on n.oid = c.relnamespace \
     cross join lateral unnest(k.conkey) with ordinality as u(num, at) \
     join pg_attribute a on a.attrelid = c.oid and a.attnum = u.num \
     left join pg_class t on t.oid = k.confrelid left join pg_namespace tn on tn.oid = t.relnamespace \
     left join pg_attribute ta on ta.attrelid = k.confrelid and ta.attnum = k.confkey[u.at] \
     where k.contype in ('p', 'f', 'u') and n.nspname !~ '^pg_' \
     order by n.nspname, c.relname, k.contype = 'f', k.conname, u.at",
    "select n.nspname, c.relname, i.relname, x.indisunique, pg_get_indexdef(x.indexrelid, u.at::int, true) \
     from pg_index x join pg_class i on i.oid = x.indexrelid join pg_class c on c.oid = x.indrelid \
     join pg_namespace n on n.oid = c.relnamespace cross join lateral generate_series(1, x.indnkeyatts) as u(at) \
     where n.nspname !~ '^pg_' order by n.nspname, c.relname, i.relname, u.at",
];

const SQL_SERVER: [&str; 4] = [
    "select schema_name()",
    "select s.name, o.name, case when o.type = 'V' then 1 else 0 end, c.name, t.name + case \
        when t.name in ('varchar', 'char', 'varbinary', 'binary') then \
            '(' + case c.max_length when -1 then 'max' else cast(c.max_length as varchar(10)) end + ')' \
        when t.name in ('nvarchar', 'nchar') then \
            '(' + case c.max_length when -1 then 'max' else cast(c.max_length / 2 as varchar(10)) end + ')' \
        when t.name in ('decimal', 'numeric') then \
            '(' + cast(c.precision as varchar(10)) + ',' + cast(c.scale as varchar(10)) + ')' \
        when t.name in ('datetime2', 'datetimeoffset', 'time') then '(' + cast(c.scale as varchar(10)) + ')' \
        else '' end, c.is_nullable, d.definition, \
        case when c.is_identity = 1 or c.is_computed = 1 or t.name = 'timestamp' then 1 else 0 end \
     from sys.objects o join sys.schemas s on s.schema_id = o.schema_id \
     join sys.columns c on c.object_id = o.object_id join sys.types t on t.user_type_id = c.user_type_id \
     left join sys.default_constraints d on d.object_id = c.default_object_id \
     where o.type in ('U', 'V') and o.is_ms_shipped = 0 order by s.name, o.name, c.column_id",
    "select x.sch, x.tab, x.name, x.sort, x.col, x.tosch, x.totab, x.tocol from ( \
        select s.name sch, o.name tab, k.name name, case k.type when 'PK' then 'P' else 'U' end sort, c.name col, \
            null tosch, null totab, null tocol, ic.key_ordinal at \
        from sys.key_constraints k join sys.objects o on o.object_id = k.parent_object_id \
        join sys.schemas s on s.schema_id = o.schema_id \
        join sys.index_columns ic on ic.object_id = o.object_id and ic.index_id = k.unique_index_id \
        join sys.columns c on c.object_id = o.object_id and c.column_id = ic.column_id where ic.is_included_column = 0 \
        union all \
        select s.name, o.name, k.name, 'F', c.name, ts.name, t.name, tc.name, kc.constraint_column_id \
        from sys.foreign_keys k join sys.objects o on o.object_id = k.parent_object_id \
        join sys.schemas s on s.schema_id = o.schema_id \
        join sys.foreign_key_columns kc on kc.constraint_object_id = k.object_id \
        join sys.columns c on c.object_id = o.object_id and c.column_id = kc.parent_column_id \
        join sys.objects t on t.object_id = k.referenced_object_id join sys.schemas ts on ts.schema_id = t.schema_id \
        join sys.columns tc on tc.object_id = t.object_id and tc.column_id = kc.referenced_column_id \
     ) x order by x.sch, x.tab, case x.sort when 'P' then 0 when 'U' then 1 else 2 end, x.name, x.at",
    "select s.name, o.name, i.name, i.is_unique, c.name from sys.indexes i \
     join sys.objects o on o.object_id = i.object_id join sys.schemas s on s.schema_id = o.schema_id \
     join sys.index_columns ic on ic.object_id = o.object_id and ic.index_id = i.index_id \
     join sys.columns c on c.object_id = o.object_id and c.column_id = ic.column_id \
     where i.type > 0 and i.is_hypothetical = 0 and o.is_ms_shipped = 0 and ic.is_included_column = 0 \
     order by s.name, o.name, i.name, ic.key_ordinal",
];

const MYSQL: [&str; 4] = [
    "select database()",
    "select c.table_schema, c.table_name, t.table_type like '%VIEW', c.column_name, c.column_type, \
        c.is_nullable = 'YES', c.column_default, c.generation_expression <> '' \
     from information_schema.columns c join information_schema.tables t \
        on t.table_schema = c.table_schema and t.table_name = c.table_name \
     where c.table_schema not in ('information_schema', 'mysql', 'performance_schema', 'sys') \
     order by c.table_schema, c.table_name, c.ordinal_position",
    "select k.table_schema, k.table_name, k.constraint_name, c.constraint_type, k.column_name, \
        k.referenced_table_schema, k.referenced_table_name, k.referenced_column_name \
     from information_schema.key_column_usage k join information_schema.table_constraints c \
        on c.constraint_schema = k.constraint_schema and c.table_name = k.table_name \
        and c.constraint_name = k.constraint_name \
     where k.table_schema not in ('information_schema', 'mysql', 'performance_schema', 'sys') \
     order by k.table_schema, k.table_name, c.constraint_type = 'FOREIGN KEY', k.constraint_name, k.ordinal_position",
    "select table_schema, table_name, index_name, non_unique = 0, coalesce(column_name, '(expression)') \
     from information_schema.statistics \
     where table_schema not in ('information_schema', 'mysql', 'performance_schema', 'sys') \
     order by table_schema, table_name, index_name, seq_in_index",
];

#[cfg(test)]
mod tests {
    use anyhow::{Result, bail};

    use super::{KeySort, read_catalog};
    use crate::database::{Cell, Kind, Outcome, Session, Stopper, Table};

    /// A server that knows the answers.
    struct Fake(Vec<Vec<Vec<Option<&'static str>>>>);

    impl Session for Fake {
        fn run(&mut self, _: &str, _: usize) -> Result<Vec<Outcome>> {
            if self.0.is_empty() {
                bail!("asked too much");
            }
            let cell = |cell: Option<&str>| cell.map_or(Cell::Null, |text| Cell::Text(text.into()));
            let rows = self.0.remove(0).into_iter().map(|row| row.into_iter().map(cell).collect()).collect();
            Ok(vec![Outcome::Rows(Table { rows, ..Default::default() })])
        }

        fn stopper(&self) -> Stopper {
            std::sync::Arc::new(|| ())
        }

        fn closed(&self) -> bool {
            false
        }
    }

    #[test]
    fn what_a_server_tells_becomes_tables() {
        for kind in [Kind::Postgres, Kind::SqlServer, Kind::MySql] {
            let some = |row: &[&'static str]| row.iter().map(|text| (*text != "-").then_some(*text)).collect::<Vec<_>>();
            let columns = vec![
                some(&["shop", "orders", "f", "id", "int", "0", "-", "1"]),
                some(&["shop", "orders", "f", "user", "text", "t", "'x'", "0"]),
                some(&["shop", "recent", "true", "id", "int", "1", "-", "f"]),
            ];
            let keys = vec![
                some(&["shop", "orders", "pk", "PRIMARY", "id", "-", "-", "-"]),
                some(&["shop", "orders", "fk", "FOREIGN KEY", "user", "people", "users", "id"]),
                some(&["other", "hidden", "pk", "P", "id", "-", "-", "-"]),
            ];
            let indexes = vec![
                some(&["shop", "orders", "both", "0", "id"]),
                some(&["shop", "orders", "both", "0", "user"]),
                some(&["shop", "orders", "one", "1", "user"]),
            ];
            let mut fake = Fake(vec![vec![some(&["shop"])], columns, keys, indexes]);
            let catalog = read_catalog(&mut fake, kind).unwrap();
            assert_eq!((catalog.home.as_str(), catalog.schemas.len(), catalog.schemas[0].tables.len()), ("shop", 1, 2));
            let orders = catalog.entry("SHOP", "Orders").unwrap();
            assert_eq!(orders.primary(), ["id"]);
            assert_eq!(orders.keys[1].sort, KeySort::Foreign);
            assert_eq!(orders.keys[1].to, Some(("people".into(), "users".into(), vec!["id".into()])));
            assert_eq!(orders.indexes[0].columns, ["id", "user"]);
            assert!(orders.indexes[1].unique && orders.columns[0].fixed && !orders.columns[0].nullable);
            assert_eq!(orders.columns[1].default.as_deref(), Some("'x'"));
            assert!(catalog.entry("shop", "recent").unwrap().view);
            assert!(catalog.entry("shop", "recent").unwrap().identity(kind).is_empty());
        }
    }
}
