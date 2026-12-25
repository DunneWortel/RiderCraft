//! What was changed in a table's rows by hand and is not submitted yet.

use std::collections::{BTreeMap, BTreeSet};

use super::{Cell, Change};

/// The rows that were read come first; the ones that were added follow them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    /// By row and column. A value that is missing is `NULL`.
    edited: BTreeMap<(usize, usize), Option<String>>,
    added: Vec<BTreeMap<usize, Option<String>>>,
    deleted: BTreeSet<usize>,
}

/// How a cell stands with what was changed.
#[derive(Clone, Debug, PartialEq)]
pub enum Shown {
    /// As it was read.
    Same,
    Edited(Option<String>),
    /// Of a new row, and not filled in: the database does that.
    Open,
}

impl Draft {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn added(&self) -> usize {
        self.added.len()
    }

    pub fn is_deleted(&self, row: usize) -> bool {
        self.deleted.contains(&row)
    }

    /// A new row, after all others.
    pub fn add(&mut self) {
        self.added.push(BTreeMap::new());
    }

    pub fn shown(&self, row: usize, column: usize, rows: &[Vec<Cell>]) -> Shown {
        let found = match row.checked_sub(rows.len()) {
            Some(new) => self.added.get(new).and_then(|cells| cells.get(&column)),
            None => self.edited.get(&(row, column)),
        };
        match found {
            Some(value) => Shown::Edited(value.clone()),
            None if row >= rows.len() => Shown::Open,
            None => Shown::Same,
        }
    }

    /// What a cell would be, as text.
    pub fn text(&self, row: usize, column: usize, rows: &[Vec<Cell>]) -> Option<String> {
        match self.shown(row, column, rows) {
            Shown::Edited(value) => value,
            Shown::Open => None,
            Shown::Same => rows[row].get(column).and_then(Cell::text),
        }
    }

    pub fn set(&mut self, row: usize, column: usize, value: Option<String>, rows: &[Vec<Cell>]) {
        if let Some(new) = row.checked_sub(rows.len()) {
            if let Some(cells) = self.added.get_mut(new) {
                cells.insert(column, value);
            }
        } else if rows[row].get(column).and_then(Cell::text) == value {
            self.edited.remove(&(row, column));
        } else {
            self.edited.insert((row, column), value);
        }
    }

    /// Marks a row to be deleted, or not any more. A new one is just gone.
    pub fn delete(&mut self, row: usize, rows: &[Vec<Cell>]) {
        match row.checked_sub(rows.len()) {
            Some(new) if new < self.added.len() => drop(self.added.remove(new)),
            Some(_) => {}
            None if !self.deleted.remove(&row) => drop(self.deleted.insert(row)),
            None => {}
        }
    }

    /// What has to be done, with rows told apart by the columns in `identity`.
    /// Deleting goes first, so that a new row can take the place of an old one.
    pub fn changes(&self, columns: &[String], rows: &[Vec<Cell>], identity: &[String]) -> Vec<Change> {
        let at = |row: usize| -> Vec<(String, Cell)> {
            let cell = |name: &String| rows[row][columns.iter().position(|one| one == name).unwrap_or(0)].clone();
            identity.iter().map(|name| (name.clone(), cell(name))).collect()
        };
        let named = |(column, value): (&usize, &Option<String>)| (columns[*column].clone(), value.clone());
        let mut edited: BTreeMap<usize, Vec<_>> = BTreeMap::new();
        for ((row, column), value) in self.edited.iter().filter(|((row, _), _)| !self.deleted.contains(row)) {
            edited.entry(*row).or_default().push(named((column, value)));
        }
        let deleted = self.deleted.iter().map(|row| Change::Deleted { at: at(*row) });
        let edited = edited.into_iter().map(|(row, values)| Change::Changed { at: at(row), values });
        let added = self.added.iter().map(|cells| Change::Added(cells.iter().map(named).collect()));
        deleted.chain(edited).chain(added).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{Draft, Shown};
    use crate::database::{Cell, Change};

    fn rows() -> Vec<Vec<Cell>> {
        let row = |id: &str, name: &str| vec![Cell::Number(id.into()), Cell::Text(name.into())];
        vec![row("1", "Ann"), row("2", "Bob"), row("3", "Cid")]
    }

    #[test]
    fn a_draft_becomes_one_change_a_row() {
        let (rows, columns) = (rows(), ["id".to_string(), "name".to_string()]);
        let mut draft = Draft::default();
        draft.set(0, 1, Some("Eve".into()), &rows);
        draft.set(1, 1, None, &rows);
        draft.delete(1, &rows);
        draft.add();
        draft.set(3, 1, Some("Dan".into()), &rows);
        let id = |id: &str| vec![("id".to_string(), Cell::Number(id.into()))];
        let name = |name: &str| vec![("name".to_string(), Some(name.to_string()))];
        assert_eq!(draft.changes(&columns, &rows, &columns[..1]), [
            Change::Deleted { at: id("2") },
            Change::Changed { at: id("1"), values: name("Eve") },
            Change::Added(name("Dan")),
        ]);
    }

    #[test]
    fn going_back_leaves_nothing_to_do() {
        let rows = rows();
        let mut draft = Draft::default();
        draft.set(0, 1, Some("Eve".into()), &rows);
        assert_eq!(draft.text(0, 1, &rows).as_deref(), Some("Eve"));
        draft.set(0, 1, Some("Ann".into()), &rows);
        draft.delete(2, &rows);
        assert!(draft.is_deleted(2));
        draft.delete(2, &rows);
        draft.add();
        assert_eq!((draft.shown(3, 0, &rows), draft.shown(0, 0, &rows)), (Shown::Open, Shown::Same));
        draft.delete(3, &rows);
        assert!(draft.is_empty(), "{draft:?}");
    }
}
