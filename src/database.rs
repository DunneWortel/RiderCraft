//! Databases: where they are, what is in them, and what SQL gives back.

mod catalog;
mod complete;
mod draft;
mod drivers;
mod edits;
mod export;
mod secrets;
mod sql;

pub use catalog::{Catalog, Entry, KeySort, read_catalog};
pub use complete::{Offered, complete};
pub use draft::{Draft, Shown};
pub use drivers::{Session, Stopper, connect, submit};
pub use edits::{Change, page, statements as submitted, whole};
pub use export::{csv, json};
pub use secrets::{forget, forget_typed, keep, password, remembers};
pub use sql::{inks, statement_at, statements};

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum Kind {
    #[default]
    Sqlite,
    Postgres,
    SqlServer,
    MySql,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Sqlite, Kind::Postgres, Kind::SqlServer, Kind::MySql];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Sqlite => "SQLite",
            Kind::Postgres => "PostgreSQL",
            Kind::SqlServer => "SQL Server",
            Kind::MySql => "MySQL",
        }
    }

    pub fn port(self) -> u16 {
        match self {
            Kind::Sqlite => 0,
            Kind::Postgres => 5432,
            Kind::SqlServer => 1433,
            Kind::MySql => 3306,
        }
    }

    /// A name as SQL has it, whatever is in it.
    pub fn quote(self, name: &str) -> String {
        match self {
            Kind::Sqlite | Kind::Postgres => format!("\"{}\"", name.replace('"', "\"\"")),
            Kind::SqlServer => format!("[{}]", name.replace(']', "]]")),
            Kind::MySql => format!("`{}`", name.replace('`', "``")),
        }
    }

    /// A name as someone would write it: in quotes only where it has to be.
    pub fn name(self, name: &str) -> String {
        let plain = |c: char| c == '_' || c.is_ascii_digit() || c.is_ascii_lowercase();
        // Postgres makes names without quotes small.
        let fits = name.chars().all(|c| plain(c) || self != Kind::Postgres && c.is_ascii_alphabetic());
        let starts = name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic());
        if fits && starts && !sql::is_keyword(name) { name.to_string() } else { self.quote(name) }
    }

    /// A table's whole name.
    pub fn table(self, schema: &str, table: &str) -> String {
        format!("{}.{}", self.quote(schema), self.quote(table))
    }

    /// `text` as a value in SQL, whatever the server's settings about `\` are.
    pub fn text(self, text: &str) -> String {
        let doubled = text.replace('\'', "''");
        match self {
            Kind::Postgres if text.contains('\\') => format!("E'{}'", doubled.replace('\\', "\\\\")),
            Kind::MySql if text.contains('\\') => format!("CONVERT(X'{}' USING utf8mb4)", hex(text.as_bytes())),
            Kind::SqlServer => format!("N'{doubled}'"),
            _ => format!("'{doubled}'"),
        }
    }

    pub fn bytes(self, bytes: &[u8]) -> String {
        match self {
            Kind::Sqlite | Kind::MySql => format!("X'{}'", hex(bytes)),
            Kind::Postgres => format!("'\\x{}'::bytea", hex(bytes)),
            Kind::SqlServer => format!("0x{}", hex(bytes)),
        }
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

/// How much the way to a server is protected.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum Secure {
    Off,
    /// When the server can, whoever signed its certificate.
    #[default]
    IfPossible,
    /// Always, with a certificate that is trusted.
    Checked,
}

impl Secure {
    pub const ALL: [Secure; 3] = [Secure::Off, Secure::IfPossible, Secure::Checked];

    pub fn label(self) -> &'static str {
        match self {
            Secure::Off => "Not encrypted",
            Secure::IfPossible => "Encrypted, any certificate",
            Secure::Checked => "Encrypted, trusted certificate",
        }
    }
}

/// Where a database is, and as whom to go there. The password is not here.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Source {
    /// Stays the same when it is renamed.
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// Of SQLite.
    pub file: PathBuf,
    /// Of SQL Server also `machine\instance`.
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    /// As who is signed in to Windows.
    pub windows: bool,
    pub secure: Secure,
    /// Whether the password is kept by the system.
    pub remember: bool,
}

impl Source {
    pub fn new(kind: Kind) -> Self {
        let id = uuid::Uuid::new_v4().to_string();
        Self { id, kind, host: "localhost".into(), port: kind.port(), remember: true, ..Default::default() }
    }

    pub fn needs_password(&self) -> bool {
        self.kind != Kind::Sqlite && !self.windows
    }

    /// What it is called while it has no name of its own.
    pub fn title(&self) -> String {
        let database = if self.database.is_empty() { self.kind.label() } else { &self.database };
        match self.kind {
            _ if !self.name.is_empty() => self.name.clone(),
            Kind::Sqlite => self.file.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            _ => format!("{database}@{}", self.host),
        }
    }
}

/// Whether a file has SQL in it.
pub fn is_file(path: &Path) -> bool {
    path.extension().is_some_and(|end| end.eq_ignore_ascii_case("sql"))
}

/// One value of a row.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Bool(bool),
    /// As the database writes it, so nothing is lost.
    Number(String),
    Text(String),
    Bytes(Vec<u8>),
}

impl Cell {
    /// As it stands in the grid.
    pub fn shown(&self) -> String {
        match self {
            Cell::Null => "NULL".into(),
            Cell::Bool(on) => on.to_string(),
            Cell::Number(text) | Cell::Text(text) => text.clone(),
            Cell::Bytes(bytes) => format!("0x{}", hex(bytes)),
        }
    }

    /// As text that someone may change; nothing for no value.
    pub fn text(&self) -> Option<String> {
        (*self != Cell::Null).then(|| self.shown())
    }
}

/// Rows, as far as they were read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    /// Whether there are more.
    pub more: bool,
}

/// What a statement did.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Rows(Table),
    Changed(u64),
}

#[cfg(test)]
mod tests {
    use super::{Kind, Source};

    #[test]
    fn names_and_values_cannot_leave_their_quotes() {
        assert_eq!(Kind::Sqlite.quote("a\"b"), "\"a\"\"b\"");
        assert_eq!(Kind::SqlServer.table("dbo", "a]b"), "[dbo].[a]]b]");
        assert_eq!(Kind::MySql.quote("a`b"), "`a``b`");
        assert_eq!(Kind::Sqlite.text("it's\\"), "'it''s\\'");
        assert_eq!(Kind::Postgres.text("it's\\"), "E'it''s\\\\'");
        assert_eq!(Kind::MySql.text("\\"), "CONVERT(X'5C' USING utf8mb4)");
        assert_eq!(Kind::SqlServer.text("é'"), "N'é'''");
        assert_eq!(Kind::Postgres.bytes(&[1, 255]), "'\\x01FF'::bytea");
    }

    #[test]
    fn names_have_quotes_only_where_they_must() {
        assert_eq!(Kind::Postgres.name("users"), "users");
        assert_eq!(Kind::Postgres.name("Users"), "\"Users\"");
        assert_eq!(Kind::SqlServer.name("Users"), "Users");
        assert_eq!(Kind::SqlServer.name("order"), "[order]");
        assert_eq!(Kind::MySql.name("a b"), "`a b`");
    }

    #[test]
    fn what_is_kept_has_no_password() {
        let source = Source { user: "ann".into(), ..Source::new(Kind::Postgres) };
        let kept = serde_json::to_string(&source).unwrap();
        assert!(!kept.contains("password"), "{kept}");
        assert_eq!(serde_json::from_str::<Source>(&kept).unwrap(), source);
        assert_eq!(source.title(), "PostgreSQL@localhost");
    }
}
