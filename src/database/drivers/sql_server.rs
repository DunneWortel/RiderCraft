use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Result, anyhow, bail};
use futures::TryStreamExt as _;
use jiff::{ToSpan as _, civil};
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, QueryItem, SqlBrowser as _};
use tokio::{
    net::TcpStream,
    runtime::{Builder, Runtime},
    sync::Notify,
    time::timeout,
};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt as _};

use super::{PATIENCE, Session, Stopper};
use crate::database::{Cell, Outcome, Secure, Source, Table};

struct SqlServer {
    client: Client<Compat<TcpStream>>,
    runtime: Runtime,
    stop: Arc<Notify>,
    closed: Arc<AtomicBool>,
}

fn config(source: &Source, password: Option<&str>) -> Result<Config> {
    let mut config = Config::new();
    let (host, instance) = source.host.split_once('\\').unwrap_or((&source.host, ""));
    config.host(host);
    match instance {
        "" => config.port(source.port),
        // Which port that is, the machine tells.
        instance => config.instance_name(instance),
    }
    if !source.database.is_empty() {
        config.database(&source.database);
    }
    config.application_name("RiderCraft");
    config.authentication(match source.windows {
        #[cfg(windows)]
        true => AuthMethod::Integrated,
        #[cfg(not(windows))]
        true => bail!("Signing in as the user of Windows works only on Windows"),
        false => AuthMethod::sql_server(&source.user, password.unwrap_or_default()),
    });
    match source.secure {
        // The password is always encrypted.
        Secure::Off => config.encryption(EncryptionLevel::Off),
        Secure::IfPossible => config.encryption(EncryptionLevel::On),
        Secure::Checked => config.encryption(EncryptionLevel::Required),
    }
    if source.secure != Secure::Checked {
        config.trust_cert();
    }
    Ok(config)
}

pub fn connect(source: &Source, password: Option<&str>) -> Result<Box<dyn Session>> {
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let config = config(source, password)?;
    let named = source.host.contains('\\');
    let client = runtime.block_on(async {
        let connect = async {
            let stream = match named {
                true => TcpStream::connect_named(&config).await?,
                false => TcpStream::connect(config.get_addr()).await?,
            };
            stream.set_nodelay(true)?;
            Client::connect(config, stream.compat_write()).await.map_err(plain)
        };
        timeout(PATIENCE, connect).await.map_err(|_| anyhow!("The server does not answer"))?
    })?;
    Ok(Box::new(SqlServer { client, runtime, stop: Arc::default(), closed: Arc::default() }))
}

fn plain(error: tiberius::error::Error) -> anyhow::Error {
    match error {
        tiberius::error::Error::Server(told) => anyhow!("{} (line {})", told.message(), told.line()),
        error => error.into(),
    }
}

/// Whether a statement changes rows and says nothing about how many.
fn counts(sql: &str) -> bool {
    let first = sql.trim_start().split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or_default();
    ["insert", "update", "delete", "merge"].iter().any(|word| first.eq_ignore_ascii_case(word))
}

async fn ask(client: &mut Client<Compat<TcpStream>>, sql: &str, limit: usize) -> Result<Vec<Outcome>> {
    let counted = counts(sql);
    let sql = if counted { format!("{sql}\n;select cast(@@rowcount as bigint)") } else { sql.into() };
    let mut items = client.simple_query(sql).await.map_err(plain)?;
    let mut tables: Vec<Table> = Vec::new();
    while let Some(item) = items.try_next().await.map_err(plain)? {
        match item {
            QueryItem::Metadata(about) => {
                let columns = about.columns().iter().map(|column| column.name().to_string()).collect();
                tables.push(Table { columns, ..Default::default() });
            }
            QueryItem::Row(row) => {
                let Some(table) = tables.last_mut() else { continue };
                if table.rows.len() < limit.max(1) {
                    table.rows.push(row.cells().map(|(_, data)| cell(data)).collect());
                } else {
                    table.more = true;
                }
            }
        }
    }
    let count = if counted { tables.pop().and_then(|table| table.rows.first()?.first()?.text()?.parse().ok()) } else { None };
    Ok(tables.into_iter().map(Outcome::Rows).chain(count.map(Outcome::Changed)).collect())
}

impl Session for SqlServer {
    fn run(&mut self, sql: &str, limit: usize) -> Result<Vec<Outcome>> {
        if self.closed() {
            bail!("The connection is closed");
        }
        let (client, stop) = (&mut self.client, self.stop.clone());
        let done = self.runtime.block_on(async {
            tokio::select! {
                done = ask(client, sql, limit) => Some(done),
                _ = stop.notified() => None,
            }
        });
        // Half an answer is still on its way, so nothing more can be asked.
        let Some(done) = done else {
            self.closed.store(true, Ordering::Relaxed);
            bail!("Stopped; the connection was closed");
        };
        if let Err(error) = &done
            && error.downcast_ref::<tiberius::error::Error>().is_some()
        {
            self.closed.store(true, Ordering::Relaxed);
        }
        done
    }

    fn stopper(&self) -> Stopper {
        let stop = self.stop.clone();
        Arc::new(move || stop.notify_waiters())
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

fn day(start: i16, days: i64) -> String {
    let day = civil::date(start, 1, 1).checked_add(days.days());
    day.map(|day| day.to_string()).unwrap_or_default()
}

/// A time of the day from parts of a second, of which there are `parts`.
fn clock(count: u64, parts: u64, digits: usize) -> String {
    let (seconds, rest) = (count / parts, count % parts);
    let time = format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60);
    let ten = 10u64.pow(digits as u32);
    // Rounded, as a part may be a 300th of a second.
    let rest = (rest * ten + parts / 2) / parts;
    if digits == 0 { time } else { format!("{time}.{rest:0digits$}") }
}

fn cell(data: &ColumnData) -> Cell {
    let number = |text: Option<String>| text.map_or(Cell::Null, Cell::Number);
    let text = |text: Option<String>| text.map_or(Cell::Null, Cell::Text);
    let time = |time: tiberius::time::Time| clock(time.increments(), 10u64.pow(time.scale() as u32), time.scale() as usize);
    let both = |at: tiberius::time::DateTime2| format!("{}T{}", day(1, at.date().days() as i64), time(at.time()));
    match data {
        ColumnData::U8(value) => number(value.map(|value| value.to_string())),
        ColumnData::I16(value) => number(value.map(|value| value.to_string())),
        ColumnData::I32(value) => number(value.map(|value| value.to_string())),
        ColumnData::I64(value) => number(value.map(|value| value.to_string())),
        ColumnData::F32(value) => number(value.map(|value| value.to_string())),
        ColumnData::F64(value) => number(value.map(|value| value.to_string())),
        ColumnData::Bit(value) => value.map_or(Cell::Null, Cell::Bool),
        ColumnData::String(value) => text(value.as_ref().map(|value| value.to_string())),
        ColumnData::Guid(value) => text(value.map(|value| value.to_string())),
        ColumnData::Binary(value) => value.as_ref().map_or(Cell::Null, |value| Cell::Bytes(value.to_vec())),
        ColumnData::Numeric(value) => number(value.map(|value| match value.scale() {
            0 => value.value().to_string(),
            _ => value.to_string(),
        })),
        ColumnData::Xml(value) => text(value.as_ref().map(|value| value.to_string())),
        ColumnData::DateTime(value) => text(value.map(|at| {
            format!("{}T{}", day(1900, at.days() as i64), clock(at.seconds_fragments() as u64, 300, 3))
        })),
        ColumnData::SmallDateTime(value) => text(value.map(|at| {
            format!("{}T{}", day(1900, at.days() as i64), clock(at.seconds_fragments() as u64 * 60, 1, 0))
        })),
        ColumnData::Time(value) => text(value.map(time)),
        ColumnData::Date(value) => text(value.map(|date| day(1, date.days() as i64))),
        ColumnData::DateTime2(value) => text(value.map(both)),
        // The server keeps the time of Greenwich, and how far away it is.
        ColumnData::DateTimeOffset(value) => text(value.map(|at| {
            let (utc, offset) = (at.datetime2(), at.offset() as i64);
            let parts = 10i64.pow(utc.time().scale() as u32);
            let local = utc.time().increments() as i64 + offset * 60 * parts;
            let day = day(1, utc.date().days() as i64 + local.div_euclid(86400 * parts));
            let clock = clock(local.rem_euclid(86400 * parts) as u64, parts as u64, utc.time().scale() as usize);
            let sign = if offset < 0 { '-' } else { '+' };
            format!("{day}T{clock}{sign}{:02}:{:02}", offset.abs() / 60, offset.abs() % 60)
        })),
    }
}

#[cfg(test)]
mod tests {
    use tiberius::{
        ColumnData,
        numeric::Numeric,
        time::{Date, DateTime, DateTime2, DateTimeOffset, SmallDateTime, Time},
    };

    use super::{cell, counts};

    #[test]
    fn values_are_written_so_that_the_server_reads_them_again() {
        let shown = |data: ColumnData| cell(&data).shown();
        assert_eq!(shown(ColumnData::Numeric(Some(Numeric::new_with_scale(-150, 2)))), "-1.50");
        assert_eq!(shown(ColumnData::Numeric(Some(Numeric::new_with_scale(7, 0)))), "7");
        // 2024-02-29 is day 45349 since 1900, and 738944 since the year 1.
        assert_eq!(shown(ColumnData::DateTime(Some(DateTime::new(45349, 300 * 3661 + 1)))), "2024-02-29T01:01:01.003");
        assert_eq!(shown(ColumnData::SmallDateTime(Some(SmallDateTime::new(45349, 61)))), "2024-02-29T01:01:00");
        let two = |increments| DateTime2::new(Date::new(738944), Time::new(increments, 1));
        assert_eq!(shown(ColumnData::DateTime2(Some(two(5)))), "2024-02-29T00:00:00.5");
        assert_eq!(shown(ColumnData::DateTimeOffset(Some(DateTimeOffset::new(two(5), -90)))), "2024-02-28T22:30:00.5-01:30");
        assert_eq!(shown(ColumnData::Bit(None)), "NULL");
    }

    #[test]
    fn only_statements_that_change_rows_are_counted() {
        assert!(counts(" Update t set a = 1") && counts("delete\nfrom t"));
        assert!(!counts("select 1") && !counts("create table updates (a int)"));
    }
}
