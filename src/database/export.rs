//! Rows as text for other programs.

use serde_json::{Map, Value};

use super::{Cell, Table};

/// With a line of names on top. No value is empty, and an empty text `""`.
pub fn csv(table: &Table) -> String {
    let quoted = |text: &str| match text.is_empty() || text.contains([',', '"', '\n', '\r']) || text.trim() != text {
        true => format!("\"{}\"", text.replace('"', "\"\"")),
        false => text.to_string(),
    };
    let line = |cells: Vec<String>| cells.join(",") + "\r\n";
    let names = line(table.columns.iter().map(|name| quoted(name)).collect());
    let rows = table.rows.iter().map(|row| line(row.iter().map(|cell| cell.text().map(|text| quoted(&text)).unwrap_or_default()).collect()));
    std::iter::once(names).chain(rows).collect()
}

/// A list of objects, whose numbers are written as they came.
pub fn json(table: &Table) -> String {
    let value = |cell: &Cell| match cell {
        Cell::Null => Value::Null,
        Cell::Bool(on) => Value::Bool(*on),
        Cell::Number(text) => match serde_json::from_str::<Value>(text) {
            // One that would be rounded stays whole as a text.
            Ok(Value::Number(number)) if number.to_string() == *text => Value::Number(number),
            _ => Value::String(text.clone()),
        },
        cell => Value::String(cell.shown()),
    };
    // Two columns may have one name.
    let mut names: Vec<String> = Vec::new();
    for column in &table.columns {
        let more = (2..).map(|count| format!("{column}_{count}"));
        let name = std::iter::once(column.clone()).chain(more).find(|name| !names.contains(name));
        names.extend(name);
    }
    let row = |row: &Vec<Cell>| Value::Object(names.iter().cloned().zip(row.iter().map(value)).collect::<Map<_, _>>());
    let rows: Vec<Value> = table.rows.iter().map(row).collect();
    serde_json::to_string_pretty(&rows).expect("plain values") + "\n"
}

#[cfg(test)]
mod tests {
    use super::{csv, json};
    use crate::database::{Cell, Table};

    fn table() -> Table {
        let text = |text: &str| Cell::Text(text.into());
        Table {
            columns: vec!["id".into(), "name".into(), "name".into()],
            rows: vec![
                vec![Cell::Number("1".into()), text("a, \"b\"\nc"), Cell::Null],
                vec![Cell::Number("12345678901234567890.123".into()), text(""), Cell::Bytes(vec![10])],
            ],
            more: false,
        }
    }

    #[test]
    fn values_with_commas_are_in_quotes() {
        let expected = "id,name,name\r\n1,\"a, \"\"b\"\"\nc\",\r\n12345678901234567890.123,\"\",0x0A\r\n";
        assert_eq!(csv(&table()), expected);
    }

    #[test]
    fn json_keeps_numbers_and_every_column() {
        let read: serde_json::Value = serde_json::from_str(&json(&table())).unwrap();
        assert_eq!(read[0], serde_json::json!({ "id": 1, "name": "a, \"b\"\nc", "name_2": null }));
        assert_eq!(read[1]["id"], "12345678901234567890.123");
    }
}
