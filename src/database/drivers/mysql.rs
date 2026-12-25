use std::{path::PathBuf, sync::Arc};

use anyhow::Result;
use mysql::{
    Conn, Error, OptsBuilder, SslOpts, Value,
    consts::{ColumnFlags, ColumnType},
    prelude::Queryable as _,
};

use super::{PATIENCE, Session, Stopper};
use crate::database::{Cell, Outcome, Secure, Source, Table};

struct MySql {
    connection: Conn,
    /// To connect again, to stop what runs here.
    options: OptsBuilder,
    closed: bool,
}

pub fn connect(source: &Source, password: Option<&str>) -> Result<Box<dyn Session>> {
    let options = OptsBuilder::new()
        .ip_or_hostname(Some(&source.host))
        .tcp_port(source.port)
        .user(Some(&source.user))
        .pass(password)
        .db_name((!source.database.is_empty()).then_some(&source.database))
        .prefer_socket(false)
        .tcp_connect_timeout(Some(PATIENCE));
    let any = SslOpts::default().with_danger_accept_invalid_certs(true).with_danger_skip_domain_validation(true);
    let ways: Vec<Option<SslOpts>> = match source.secure {
        Secure::Off => vec![None],
        Secure::IfPossible => vec![Some(any), None],
        Secure::Checked => vec![Some(SslOpts::default().with_root_cert_path(None::<PathBuf>))],
    };
    let count = ways.len();
    for (at, way) in ways.into_iter().enumerate() {
        let options = options.clone().ssl_opts(way);
        match Conn::new(options.clone()) {
            Ok(connection) => return Ok(Box::new(MySql { connection, options, closed: false })),
            // Only a server without encryption is asked again without it.
            Err(Error::DriverError(mysql::DriverError::TlsNotSupported)) if at + 1 < count => {}
            Err(error) => return Err(plain(error)),
        }
    }
    unreachable!("the last way returns")
}

fn plain(error: Error) -> anyhow::Error {
    match error {
        Error::MySqlError(error) => anyhow::anyhow!("{}", error.message),
        error => error.into(),
    }
}

impl MySql {
    fn ask(&mut self, sql: &str, limit: usize) -> Result<Vec<Outcome>, Error> {
        let mut result = self.connection.query_iter(sql)?;
        let mut found = Vec::new();
        while let Some(mut set) = result.iter() {
            let columns = set.columns().as_ref().to_vec();
            if columns.is_empty() {
                found.push(Outcome::Changed(set.affected_rows()));
                set.by_ref().try_for_each(|row| row.map(drop))?;
                continue;
            }
            let names = columns.iter().map(|column| column.name_str().into_owned()).collect();
            let mut table = Table { columns: names, ..Default::default() };
            for row in set.by_ref() {
                let row = row?;
                if table.rows.len() >= limit {
                    table.more = true;
                    continue;
                }
                let cells = row.unwrap().into_iter().zip(&columns);
                table.rows.push(cells.map(|(value, column)| cell(value, column.column_type(), column.flags(), column.character_set())).collect());
            }
            found.push(Outcome::Rows(table));
        }
        Ok(found)
    }
}

impl Session for MySql {
    fn run(&mut self, sql: &str, limit: usize) -> Result<Vec<Outcome>> {
        self.ask(sql, limit).map_err(|error| {
            self.closed = !matches!(error, Error::MySqlError(_));
            plain(error)
        })
    }

    fn stopper(&self) -> Stopper {
        let (id, options) = (self.connection.connection_id(), self.options.clone());
        Arc::new(move || {
            if let Ok(mut connection) = Conn::new(options.clone()) {
                _ = connection.query_drop(format!("kill query {id}"));
            }
        })
    }

    fn closed(&self) -> bool {
        self.closed
    }
}

/// The number of the character set of what is no text.
const BINARY: u16 = 63;

fn cell(value: Value, sort: ColumnType, flags: ColumnFlags, characters: u16) -> Cell {
    use ColumnType::*;
    let bytes = match value {
        Value::NULL => return Cell::Null,
        Value::Bytes(bytes) => bytes,
        other => return Cell::Text(other.as_sql(true)),
    };
    let number = [
        MYSQL_TYPE_TINY, MYSQL_TYPE_SHORT, MYSQL_TYPE_INT24, MYSQL_TYPE_LONG, MYSQL_TYPE_LONGLONG, MYSQL_TYPE_FLOAT,
        MYSQL_TYPE_DOUBLE, MYSQL_TYPE_DECIMAL, MYSQL_TYPE_NEWDECIMAL, MYSQL_TYPE_YEAR,
    ];
    let texts = [
        MYSQL_TYPE_STRING, MYSQL_TYPE_VAR_STRING, MYSQL_TYPE_VARCHAR, MYSQL_TYPE_BLOB, MYSQL_TYPE_TINY_BLOB,
        MYSQL_TYPE_MEDIUM_BLOB, MYSQL_TYPE_LONG_BLOB, MYSQL_TYPE_GEOMETRY,
    ];
    let binary = flags.contains(ColumnFlags::BINARY_FLAG) && characters == BINARY && texts.contains(&sort);
    if sort == MYSQL_TYPE_BIT {
        return Cell::Number(bytes.iter().fold(0u64, |number, byte| number << 8 | *byte as u64).to_string());
    }
    match String::from_utf8(bytes) {
        Ok(text) if number.contains(&sort) => Cell::Number(text),
        Ok(text) if !binary => Cell::Text(text),
        Ok(text) => Cell::Bytes(text.into_bytes()),
        Err(error) => Cell::Bytes(error.into_bytes()),
    }
}

#[cfg(test)]
mod tests {
    use mysql::{
        Value,
        consts::{ColumnFlags, ColumnType},
    };

    use super::cell;
    use crate::database::Cell;

    #[test]
    fn values_have_the_type_of_their_column() {
        let bytes = |text: &[u8]| Value::Bytes(text.to_vec());
        let (none, binary) = (ColumnFlags::empty(), ColumnFlags::BINARY_FLAG);
        let sort = ColumnType::MYSQL_TYPE_NEWDECIMAL;
        assert_eq!(cell(bytes(b"1.50"), sort, binary, 63), Cell::Number("1.50".into()));
        assert_eq!(cell(bytes(&[1, 0]), ColumnType::MYSQL_TYPE_BIT, none, 63), Cell::Number("256".into()));
        assert_eq!(cell(bytes(b"ab"), ColumnType::MYSQL_TYPE_BLOB, binary, 63), Cell::Bytes(vec![97, 98]));
        assert_eq!(cell(bytes(b"ab"), ColumnType::MYSQL_TYPE_BLOB, none, 255), Cell::Text("ab".into()));
        assert_eq!(cell(bytes(b"2024-01-02"), ColumnType::MYSQL_TYPE_DATE, binary, 63), Cell::Text("2024-01-02".into()));
        assert_eq!(cell(Value::NULL, sort, none, 63), Cell::Null);
    }
}
