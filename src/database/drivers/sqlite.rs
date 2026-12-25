use std::{path::Path, sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use fallible_iterator::FallibleIterator as _;
use rusqlite::{Batch, Connection, OpenFlags, types::ValueRef};

use super::{Session, Stopper};
use crate::database::{Cell, Outcome, Table};

struct Sqlite(Connection);

pub fn connect(file: &Path) -> Result<Box<dyn Session>> {
    ensure!(file.is_file(), "There is no such file");
    // Without the flag that makes a new file.
    let connection = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    // Another kind of file shows here, and not with the first query.
    connection.query_row("select count(*) from sqlite_schema", [], |_| Ok(()))?;
    Ok(Box::new(Sqlite(connection)))
}

impl Session for Sqlite {
    fn run(&mut self, sql: &str, limit: usize) -> Result<Vec<Outcome>> {
        let mut found = Vec::new();
        let mut batch = Batch::new(&self.0, sql);
        while let Some(mut statement) = batch.next()? {
            if statement.column_count() == 0 {
                let before = self.0.total_changes();
                statement.execute([])?;
                // What does not change rows leaves the last count as it was.
                let changed = if self.0.total_changes() == before { 0 } else { self.0.changes() };
                found.push(Outcome::Changed(changed));
                continue;
            }
            let columns: Vec<String> = statement.column_names().into_iter().map(String::from).collect();
            let count = columns.len();
            let mut table = Table { columns, ..Default::default() };
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                if table.rows.len() >= limit {
                    table.more = true;
                    break;
                }
                table.rows.push((0..count).map(|at| Ok(cell(row.get_ref(at)?))).collect::<Result<_>>()?);
            }
            found.push(Outcome::Rows(table));
        }
        Ok(found)
    }

    fn stopper(&self) -> Stopper {
        let handle = self.0.get_interrupt_handle();
        Arc::new(move || handle.interrupt())
    }

    fn closed(&self) -> bool {
        false
    }
}

fn cell(value: ValueRef) -> Cell {
    match value {
        ValueRef::Null => Cell::Null,
        ValueRef::Integer(number) => Cell::Number(number.to_string()),
        ValueRef::Real(number) => Cell::Number(format!("{number:?}")),
        ValueRef::Text(text) => Cell::Text(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Blob(bytes) => Cell::Bytes(bytes.to_vec()),
    }
}
