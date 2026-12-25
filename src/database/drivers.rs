//! Talking to each kind of database, all in the same way.

mod mysql;
mod postgres;
mod sql_server;
mod sqlite;

use std::{sync::Arc, time::Duration};

use anyhow::{Context as _, Result, bail};

use super::{Kind, Outcome, Source};

/// How long to wait for a server that does not answer.
const PATIENCE: Duration = Duration::from_secs(15);

/// A connection that stays open. It waits for its answers, so it does not
/// belong in the thread of the window.
pub trait Session: Send {
    /// Runs one statement and reads at most `limit` rows of each result.
    fn run(&mut self, sql: &str, limit: usize) -> Result<Vec<Outcome>>;

    /// What ends a statement that runs, from another thread.
    fn stopper(&self) -> Stopper;

    /// Whether it broke, so that a new one is needed.
    fn closed(&self) -> bool;
}

pub type Stopper = Arc<dyn Fn() + Send + Sync>;

pub fn connect(source: &Source, password: Option<&str>) -> Result<Box<dyn Session>> {
    let place = format!("{}:{}", source.host, source.port);
    match source.kind {
        Kind::Sqlite => sqlite::connect(&source.file).with_context(|| format!("Could not open {}", source.file.display())),
        Kind::Postgres => postgres::connect(source, password).with_context(|| format!("Could not connect to {place}")),
        Kind::SqlServer => sql_server::connect(source, password).with_context(|| format!("Could not connect to {place}")),
        Kind::MySql => mysql::connect(source, password).with_context(|| format!("Could not connect to {place}")),
    }
}

/// Runs statements that change one row each: all of them, or none.
pub fn submit(session: &mut dyn Session, kind: Kind, statements: &[String]) -> Result<()> {
    let start = if kind == Kind::SqlServer { "begin transaction" } else { "begin" };
    session.run(start, 0)?;
    let all = statements.iter().try_for_each(|statement| {
        let done = session.run(statement, 0).with_context(|| statement.clone())?;
        match done.last() {
            Some(Outcome::Changed(1)) => Ok(()),
            Some(Outcome::Changed(0)) => bail!("This row is not there any more, or it is the same already:\n{statement}"),
            _ => bail!("This would change more than one row:\n{statement}"),
        }
    });
    match all.and_then(|()| session.run("commit", 0).map(drop)) {
        Ok(()) => Ok(()),
        Err(error) => {
            // The connection may be gone, which undoes everything as well.
            _ = session.run("rollback", 0);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Duration};

    use super::{connect, submit};
    use crate::database::{Cell, Change, Kind, Outcome, Secure, Session, Source, Table, page, read_catalog, submitted};

    fn rows(session: &mut dyn Session, sql: &str) -> Table {
        match session.run(sql, 100).unwrap().pop() {
            Some(Outcome::Rows(table)) => table,
            other => panic!("{other:?}"),
        }
    }

    fn sqlite(folder: &tempfile::TempDir) -> Box<dyn Session> {
        let file = folder.path().join("a.db");
        std::fs::write(&file, "").unwrap();
        connect(&Source { file, ..Source::new(Kind::Sqlite) }, None).unwrap()
    }

    #[test]
    fn sqlite_runs_statements() {
        let folder = tempfile::tempdir().unwrap();
        let mut session = sqlite(&folder);
        assert_eq!(session.run("create table t (a integer, b)", 0).unwrap(), [Outcome::Changed(0)]);
        assert_eq!(session.run("insert into t values (1, 'x'), (2, x'00ff'), (null, 1.0)", 0).unwrap(), [Outcome::Changed(3)]);
        assert_eq!(session.run("create index i on t (a)", 0).unwrap(), [Outcome::Changed(0)]);
        let table = rows(&mut *session, "select * from t order by rowid");
        let number = |text: &str| Cell::Number(text.into());
        assert_eq!(table.columns, ["a", "b"]);
        assert_eq!(table.rows[0], [number("1"), Cell::Text("x".into())]);
        assert_eq!(table.rows[1], [number("2"), Cell::Bytes(vec![0, 255])]);
        assert_eq!(table.rows[2], [Cell::Null, number("1.0")]);
        let Some(Outcome::Rows(some)) = session.run("select * from t", 2).unwrap().pop() else { panic!() };
        assert_eq!((some.rows.len(), some.more, table.more), (2, true, false));
        let error = session.run("select missing", 1).unwrap_err();
        assert!(format!("{error:#}").contains("no such column: missing"), "{error:#}");
        assert!(!session.closed());
    }

    #[test]
    fn a_file_that_is_missing_is_not_made() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("none.db");
        assert!(connect(&Source { file: file.clone(), ..Source::new(Kind::Sqlite) }, None).is_err());
        assert!(!file.exists());
    }

    #[test]
    fn sqlite_stops_when_asked() {
        let folder = tempfile::tempdir().unwrap();
        let mut session = sqlite(&folder);
        let stop = session.stopper();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stop();
        });
        let endless = "with recursive n(i) as (select 1 union all select i + 1 from n) select count(*) from n";
        assert!(session.run(endless, 1).is_err());
        assert_eq!(rows(&mut *session, "select 1").rows.len(), 1);
    }

    #[test]
    fn sqlite_tells_what_it_has() {
        let folder = tempfile::tempdir().unwrap();
        let mut session = sqlite(&folder);
        for sql in [
            "create table \"some users\" (id integer primary key, name text not null default 'x', mail unique, half as (id / 2))",
            "create table orders (a, b, u integer references \"some users\", primary key (b, a)) without rowid",
            "create table loose (rowid text, x)",
            "create index by_u on orders (u, a)",
            "create view v as select id from \"some users\"",
            "create view broken as select * from gone",
        ] {
            session.run(sql, 0).unwrap();
        }
        let catalog = read_catalog(&mut *session, Kind::Sqlite).unwrap();
        let users = catalog.entry("main", "some users").unwrap();
        assert_eq!(users.primary(), ["id"]);
        assert_eq!(users.columns[1].default.as_deref(), Some("'x'"));
        assert!(!users.columns[1].nullable && users.columns[3].fixed);
        assert!(users.keys.iter().any(|key| key.columns == ["mail"]));
        let orders = catalog.entry("main", "orders").unwrap();
        assert_eq!(orders.primary(), ["b", "a"]);
        assert_eq!(orders.keys[1].to, Some(("main".into(), "some users".into(), vec!["id".into()])));
        assert_eq!(orders.indexes[0].columns, ["u", "a"]);
        assert_eq!(catalog.entry("main", "loose").unwrap().identity(Kind::Sqlite), ["_rowid_"]);
        assert!(catalog.entry("main", "v").unwrap().view && catalog.entry("main", "broken").unwrap().view);
    }

    #[test]
    fn changes_are_made_together_or_not_at_all() {
        let folder = tempfile::tempdir().unwrap();
        let mut session = sqlite(&folder);
        session.run("create table t (name text unique)", 0).unwrap();
        session.run("insert into t values ('a'), ('b')", 0).unwrap();
        let catalog = read_catalog(&mut *session, Kind::Sqlite).unwrap();
        let entry = catalog.entry("main", "t").unwrap().clone();
        let table = rows(&mut *session, &page(Kind::Sqlite, &entry, None, 10, 0));
        assert_eq!(table.columns, ["rowid", "name"]);
        let at = |row: usize| vec![("rowid".to_string(), table.rows[row][0].clone())];
        let text = |text: &str| vec![("name".to_string(), Some(text.to_string()))];
        let good = [
            Change::Changed { at: at(0), values: text("it's") },
            Change::Deleted { at: at(1) },
            Change::Added(text("c")),
        ];
        submit(&mut *session, Kind::Sqlite, &submitted(Kind::Sqlite, &entry, &good)).unwrap();
        let names = |session: &mut dyn Session| -> Vec<String> {
            rows(session, "select name from t order by name").rows.iter().map(|row| row[0].shown()).collect()
        };
        assert_eq!(names(&mut *session), ["c", "it's"]);
        let bad = [Change::Added(text("d")), Change::Added(text("c"))];
        assert!(submit(&mut *session, Kind::Sqlite, &submitted(Kind::Sqlite, &entry, &bad)).is_err());
        let gone = [Change::Added(text("d")), Change::Deleted { at: vec![("rowid".into(), Cell::Number("99".into()))] }];
        assert!(submit(&mut *session, Kind::Sqlite, &submitted(Kind::Sqlite, &entry, &gone)).is_err());
        assert_eq!(names(&mut *session), ["c", "it's"]);
    }

    /// `kind` in the place where a test server is, from the environment:
    /// `RIDERCRAFT_POSTGRES=user:password@host:port/database` and so on.
    fn real(kind: Kind, name: &str) -> (Source, String) {
        let place = std::env::var(name).unwrap_or_else(|_| panic!("{name} says where the server is"));
        let url = url::Url::parse(&format!("db://{place}")).unwrap();
        let source = Source {
            host: url.host_str().unwrap().into(),
            port: url.port().unwrap_or(kind.port()),
            database: url.path().trim_start_matches('/').into(),
            user: url.username().into(),
            secure: Secure::IfPossible,
            file: PathBuf::new(),
            ..Source::new(kind)
        };
        (source, url.password().unwrap_or_default().into())
    }

    fn round(kind: Kind, name: &str, number: &str) {
        let (source, password) = real(kind, name);
        let mut session = connect(&source, Some(&password)).unwrap();
        _ = session.run("drop table ridercraft_test", 0);
        let create = format!("create table ridercraft_test (id {number} primary key, name varchar(50), at decimal(10, 2))");
        session.run(&create, 0).unwrap();
        let catalog = read_catalog(&mut *session, kind).unwrap();
        let entry = catalog.entry(&catalog.home, "ridercraft_test").unwrap().clone();
        assert_eq!(entry.primary(), ["id"]);
        let text = |name: &str, text: &str| (name.to_string(), Some(text.to_string()));
        let added = [
            Change::Added(vec![text("id", "1"), text("name", "it's a \\ é"), text("at", "1.50")]),
            Change::Added(vec![text("id", "2")]),
        ];
        submit(&mut *session, kind, &submitted(kind, &entry, &added)).unwrap();
        let table = rows(&mut *session, &page(kind, &entry, None, 1, 0));
        let expected = [Cell::Number("1".into()), Cell::Text("it's a \\ é".into()), Cell::Number("1.50".into())];
        assert_eq!(table.rows, [expected]);
        assert_eq!(rows(&mut *session, "select name from ridercraft_test where id = 2").rows, [[Cell::Null]]);
        session.run("drop table ridercraft_test", 0).unwrap();
    }

    #[test]
    #[ignore = "needs a PostgreSQL server to test with"]
    fn a_real_postgres() {
        round(Kind::Postgres, "RIDERCRAFT_POSTGRES", "int");
    }

    #[test]
    #[ignore = "needs a MySQL server to test with"]
    fn a_real_mysql() {
        round(Kind::MySql, "RIDERCRAFT_MYSQL", "int");
    }

    #[test]
    #[ignore = "needs a SQL Server to test with"]
    fn a_real_sql_server() {
        round(Kind::SqlServer, "RIDERCRAFT_SQL_SERVER", "int");
    }
}
