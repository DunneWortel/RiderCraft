//! Metadata that can be added to, and written: whole, or only what was added.

use std::collections::HashMap;

use anyhow::Result;

use crate::metadata::{Column, Metadata, Reader, TABLES, TYPE_DEF_OR_REF, columns, row_of, table::*, table_of, token};

pub type Row = Vec<u32>;

/// Tables with a column that says where a row's members start: which table,
/// which column, whose members, and the table that can put those in another
/// order than their own.
pub const LISTS: [(u8, usize, u8, u8); 5] = [
    (TYPE_DEF, 4, FIELD, 0x03),
    (TYPE_DEF, 5, METHOD, 0x05),
    (METHOD, 5, PARAM, 0x07),
    (EVENT_MAP, 1, EVENT, 0x13),
    (PROPERTY_MAP, 1, PROPERTY, 0x16),
];

/// Tables of which rows with the same content are the same thing.
const REFERENCES: [u8; 7] = [TYPE_REF, MEMBER_REF, STANDALONE_SIG, MODULE_REF, TYPE_SPEC, ASSEMBLY_REF, METHOD_SPEC];

pub struct Model {
    pub tables: Vec<Vec<Row>>,
    /// The rows that belong to one, by their table and its row.
    pub members: HashMap<(u8, u32), Vec<u32>>,
    pub strings: Vec<u8>,
    pub blobs: Vec<u8>,
    pub texts: Vec<u8>,
    pub guids: Vec<u8>,
    known_strings: HashMap<Vec<u8>, u32>,
    known_blobs: HashMap<Vec<u8>, u32>,
    known_texts: HashMap<Vec<u8>, u32>,
    known_rows: HashMap<(u8, Row), u32>,
}

/// How much of a model there was before something was added.
pub struct Extent {
    pub rows: Vec<u32>,
    strings: usize,
    blobs: usize,
    texts: usize,
    guids: usize,
}

impl Model {
    pub fn of(meta: &Metadata) -> Self {
        let mut strings = meta.heap(&meta.strings).to_vec();
        // The runtime does not count the padding either.
        while strings.ends_with(&[0, 0]) {
            strings.pop();
        }
        let mut model = Self {
            tables: Vec::with_capacity(TABLES),
            members: HashMap::new(),
            strings,
            blobs: meta.heap(&meta.blobs).to_vec(),
            texts: meta.heap(&meta.user_strings).to_vec(),
            guids: meta.heap(&meta.guids).to_vec(),
            known_strings: HashMap::new(),
            known_blobs: HashMap::new(),
            known_texts: HashMap::new(),
            known_rows: HashMap::new(),
        };
        for heap in [&mut model.strings, &mut model.blobs, &mut model.texts] {
            if heap.is_empty() {
                heap.push(0);
            }
        }
        for table in 0..TABLES as u8 {
            let columns = columns(table);
            let mut rows = Vec::with_capacity(meta.rows(table) as usize);
            for row in 1..=meta.rows(table) {
                let cells: Row = (0..columns.len()).map(|column| meta.cell(table, row, column)).collect();
                for (cell, column) in cells.iter().zip(columns) {
                    match column {
                        Column::Str => {
                            let text = meta.string_at(*cell).as_bytes();
                            if !model.known_strings.contains_key(text) {
                                model.known_strings.insert(text.to_vec(), *cell);
                            }
                        }
                        Column::Blob => {
                            let blob = meta.blob_at(*cell);
                            if !model.known_blobs.contains_key(blob) {
                                model.known_blobs.insert(blob.to_vec(), *cell);
                            }
                        }
                        _ => {}
                    }
                }
                rows.push(cells);
            }
            model.tables.push(rows);
        }
        let mut reader = Reader(model.texts.get(1..).unwrap_or_default());
        while !reader.is_empty() {
            let at = (model.texts.len() - reader.0.len()) as u32;
            let length = reader.compressed() as usize;
            let text = reader.bytes(length);
            // What is empty is padding.
            if !text.is_empty() {
                model.known_texts.entry(text.to_vec()).or_insert(at);
            }
        }
        for (parent, column, child, _) in LISTS {
            for row in 1..=meta.rows(parent) {
                let members: Vec<u32> = meta.span(parent, row, column, child).collect();
                if !members.is_empty() {
                    model.members.insert((child, row), members);
                }
            }
        }
        for table in REFERENCES {
            for row in 1..=meta.rows(table) {
                let mut cells = model.tables[table as usize][row as usize - 1].clone();
                for (cell, column) in cells.iter_mut().zip(columns(table)) {
                    match column {
                        Column::Str => *cell = model.known_strings[meta.string_at(*cell).as_bytes()],
                        Column::Blob => *cell = model.known_blobs[meta.blob_at(*cell)],
                        _ => {}
                    }
                }
                model.known_rows.entry((table, identity(table, &cells))).or_insert(row);
            }
        }
        model
    }

    pub fn extent(&self) -> Extent {
        Extent {
            rows: self.tables.iter().map(|rows| rows.len() as u32).collect(),
            strings: self.strings.len(),
            blobs: self.blobs.len(),
            texts: self.texts.len(),
            guids: self.guids.len(),
        }
    }

    pub fn string(&mut self, text: &str) -> u32 {
        if text.is_empty() {
            return 0;
        }
        *self.known_strings.entry(text.as_bytes().to_vec()).or_insert_with(|| {
            let at = self.strings.len() as u32;
            self.strings.extend(text.as_bytes());
            self.strings.push(0);
            at
        })
    }

    pub fn blob(&mut self, data: &[u8]) -> u32 {
        if data.is_empty() {
            return 0;
        }
        *self.known_blobs.entry(data.to_vec()).or_insert_with(|| append(&mut self.blobs, data))
    }

    /// Text of a `ldstr` instruction.
    pub fn text(&mut self, data: &[u8]) -> u32 {
        *self.known_texts.entry(data.to_vec()).or_insert_with(|| append(&mut self.texts, data))
    }

    pub fn guid(&mut self, guid: [u8; 16]) -> u32 {
        self.guids.extend(guid);
        self.guids.len() as u32 / 16
    }

    pub fn add(&mut self, table: u8, row: Row) -> u32 {
        self.tables[table as usize].push(row);
        self.tables[table as usize].len() as u32
    }

    /// Finds a row with the same content, or adds it.
    pub fn refer(&mut self, table: u8, row: Row) -> u32 {
        let key = (table, identity(table, &row));
        if let Some(known) = self.known_rows.get(&key) {
            return *known;
        }
        let added = self.add(table, row);
        self.known_rows.insert(key, added);
        added
    }

    pub fn is_reference(table: u8) -> bool {
        REFERENCES.contains(&table)
    }

    /// The row a member belongs to.
    pub fn parents(&self, child: u8) -> HashMap<u32, u32> {
        let lists = self.members.iter().filter(|((table, _), _)| *table == child);
        lists.flat_map(|((_, parent), rows)| rows.iter().map(|row| (*row, *parent))).collect()
    }

    /// Everything, as metadata.
    pub fn whole(&self, pdb_id: &[u8]) -> Vec<u8> {
        let mut tables = self.tables.clone();
        for (parent, column, child, order) in LISTS {
            let mut members = Vec::new();
            for (row, cells) in (1..).zip(&mut tables[parent as usize]) {
                cells[column] = members.len() as u32 + 1;
                members.extend(self.members.get(&(child, row)).into_iter().flatten().map(|member| vec![*member]));
            }
            tables[order as usize] = members;
        }
        // Properties look for their methods here.
        tables[METHOD_SEMANTICS as usize].sort_by_key(|row| row[2]);
        let mut pdb = Vec::new();
        if !pdb_id.is_empty() {
            pdb.extend(pdb_id);
            pdb.resize(32, 0);
        }
        write(&tables, [&self.strings, &self.texts, &self.guids, &self.blobs], &pdb)
    }

    /// Fills the heaps up, so that the runtime agrees on where the next ones
    /// go on.
    pub fn round_up(&mut self, since: &Extent) {
        // Ends in a single zero: it does not count more of them.
        let missing = 4 - (self.strings.len() - since.strings) % 4;
        let missing = if missing == 1 { 5 } else { missing };
        self.strings.extend(std::iter::repeat_n(b'-', missing - 1));
        self.strings.push(0);
        for (heap, before) in [(&mut self.blobs, since.blobs), (&mut self.texts, since.texts)] {
            let missing = 4 - (heap.len() - before) % 4;
            heap.extend(std::iter::repeat_n(0, missing));
        }
    }

    /// What was added, with other rows that were changed, the way the
    /// runtime takes it.
    pub fn delta(&self, since: &Extent, module: Row, changed: &[(u32, Row)], log: &[(u32, u32)]) -> Vec<u8> {
        let mut tables: Vec<Vec<Row>> = vec![Vec::new(); TABLES];
        let mut map = Vec::new();
        for table in 1..TABLES as u8 {
            let before = since.rows[table as usize];
            let changed = changed.iter().filter(|(of, _)| table_of(*of) == table);
            let all = &self.tables[table as usize];
            let added =
                (before + 1..).zip(&all[before as usize..]).map(|(row, cells)| (token(table, row), cells.clone()));
            for (of, cells) in changed.cloned().chain(added) {
                map.push(vec![of]);
                tables[table as usize].push(cells);
            }
        }
        tables[MODULE as usize] = vec![module];
        tables[ENC_LOG as usize] = log.iter().map(|(of, what)| vec![*of, *what]).collect();
        tables[ENC_MAP as usize] = map;
        let mut guids = vec![0; since.guids];
        guids.extend(&self.guids[since.guids..]);
        let heaps = [&self.strings[since.strings..], &self.texts[since.texts..], &guids, &self.blobs[since.blobs..]];
        write(&tables, heaps, &[])
    }
}

/// What makes a row the same as another.
fn identity(table: u8, cells: &[u32]) -> Row {
    match table {
        // An assembly is the same one in another version.
        ASSEMBLY_REF => vec![cells[6], cells[7]],
        _ => cells.to_vec(),
    }
}

/// Four bytes for whatever refers to something, in the layout that does not
/// depend on how much there is.
fn write(tables: &[Vec<Row>], heaps: [&[u8]; 4], pdb: &[u8]) -> Vec<u8> {
    let mut main = vec![0, 0, 0, 0, 2, 0, 0xA7, 1];
    let present = tables.iter().enumerate().filter(|(_, rows)| !rows.is_empty());
    main.extend(present.clone().fold(0u64, |bits, (table, _)| bits | 1 << table).to_le_bytes());
    main.extend([0; 8]);
    present.clone().for_each(|(_, rows)| main.extend((rows.len() as u32).to_le_bytes()));
    for (table, rows) in present {
        let columns = columns(table as u8);
        for row in rows {
            for (cell, column) in row.iter().zip(columns) {
                match column {
                    Column::U16 => main.extend((*cell as u16).to_le_bytes()),
                    _ => main.extend(cell.to_le_bytes()),
                }
            }
        }
    }
    let [strings, texts, guids, blobs] = heaps;
    let mut streams = vec![("#-", &*main), ("#Strings", strings), ("#US", texts), ("#GUID", guids), ("#Blob", blobs)];
    streams.push(("#JTD", &[]));
    if !pdb.is_empty() {
        streams.insert(0, ("#Pdb", pdb));
    }
    let mut out = b"BSJB\x01\0\x01\0\0\0\0\0\x0C\0\0\0v4.0.30319\0\0\0\0".to_vec();
    out.extend((streams.len() as u16).to_le_bytes());
    let name_size = |name: &str| (name.len() + 1).next_multiple_of(4);
    let mut at = out.len() + streams.iter().map(|(name, _)| 8 + name_size(name)).sum::<usize>();
    for (name, data) in &streams {
        let size = data.len().next_multiple_of(4);
        out.extend((at as u32).to_le_bytes());
        out.extend((size as u32).to_le_bytes());
        let end = out.len() + name_size(name);
        out.extend(name.as_bytes());
        out.resize(end, 0);
        at += size;
    }
    for (_, data) in &streams {
        out.extend(*data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

fn append(heap: &mut Vec<u8>, data: &[u8]) -> u32 {
    let at = heap.len() as u32;
    compress(data.len() as u32, heap);
    heap.extend(data);
    at
}

pub fn compress(number: u32, out: &mut Vec<u8>) {
    match number {
        0..0x80 => out.push(number as u8),
        0x80..0x4000 => out.extend((number as u16 | 0x8000).to_be_bytes()),
        _ => out.extend((number | 0xC000_0000).to_be_bytes()),
    }
}

type Change<'a> = &'a mut dyn FnMut(u32) -> Result<u32>;

/// Copies a signature with other tokens for its types.
pub fn signature(reader: &mut Reader, out: &mut Vec<u8>, change: Change) -> Result<()> {
    let kind = reader.u8();
    out.push(kind);
    let count = match kind & 0xF {
        6 => 1,
        7 | 0xA => number(reader, out),
        8 => 1 + number(reader, out),
        _ => {
            if kind & 0x10 != 0 {
                number(reader, out);
            }
            1 + number(reader, out)
        }
    };
    (0..count).try_for_each(|_| kind_of_value(reader, out, change))
}

/// The same for a single type.
pub fn kind_of_value(reader: &mut Reader, out: &mut Vec<u8>, change: Change) -> Result<()> {
    let kind = reader.u8();
    out.push(kind);
    match kind {
        0x0F | 0x10 | 0x1D | 0x41 | 0x45 => kind_of_value(reader, out, change)?,
        0x11 | 0x12 => named(reader, out, change)?,
        0x13 | 0x1E => drop(number(reader, out)),
        0x14 => {
            kind_of_value(reader, out, change)?;
            number(reader, out);
            for _ in 0..2 {
                for _ in 0..number(reader, out) {
                    number(reader, out);
                }
            }
        }
        0x15 => {
            out.push(reader.u8());
            named(reader, out, change)?;
            for _ in 0..number(reader, out) {
                kind_of_value(reader, out, change)?;
            }
        }
        0x1B => signature(reader, out, change)?,
        0x1F | 0x20 => {
            named(reader, out, change)?;
            kind_of_value(reader, out, change)?;
        }
        _ => {}
    }
    Ok(())
}

fn named(reader: &mut Reader, out: &mut Vec<u8>, change: Change) -> Result<()> {
    type_token(change(reader.type_token())?, out);
    Ok(())
}

pub fn type_token(of: u32, out: &mut Vec<u8>) {
    let kind = TYPE_DEF_OR_REF.tables.iter().position(|table| *table == table_of(of)).unwrap_or(0);
    compress(row_of(of) << 2 | kind as u32, out);
}

/// Copies a number as it is, whatever its sign.
fn number(reader: &mut Reader, out: &mut Vec<u8>) -> u32 {
    let before = reader.0;
    let number = reader.compressed();
    out.extend(&before[..before.len() - reader.0.len()]);
    number
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_read_as_written() {
        for number in [0, 0x7F, 0x80, 0x3FFF, 0x4000, 0x1FFF_FFFF] {
            let mut out = Vec::new();
            compress(number, &mut out);
            let mut reader = Reader(&out);
            assert_eq!(reader.compressed(), number);
            assert!(reader.is_empty());
        }
    }

    #[test]
    fn signatures_get_other_tokens() {
        // int M<T>(List<T>, ref Point[,])
        let blob = [0x10, 1, 2, 8, 0x15, 0x12, 5, 1, 0x1E, 0, 0x10, 0x14, 0x11, 8, 2, 0, 0];
        let mut seen = Vec::new();
        let mut out = Vec::new();
        let mut change = |of| {
            seen.push(of);
            Ok(of + 0x1000)
        };
        signature(&mut Reader(&blob), &mut out, &mut change).unwrap();
        assert_eq!(seen, [token(TYPE_REF, 1), token(TYPE_DEF, 2)]);
        let mut back = Vec::new();
        signature(&mut Reader(&out), &mut back, &mut |of| Ok(of - 0x1000)).unwrap();
        assert_eq!(back, blob);
        assert!(out.len() > blob.len());
    }

    #[test]
    fn what_was_added_is_found_again() {
        let mut model = Model::of(&Metadata::empty());
        let name = model.string("Program");
        model.add(TYPE_DEF, vec![0, name, 0, 0, 0, 0]);
        let name = model.string("Lib");
        model.add(TYPE_DEF, vec![0, name, 0, 0, 0, 0]);
        for (name, of) in [("A", 1), ("B", 2), ("C", 1)] {
            let name = model.string(name);
            let row = model.add(METHOD, vec![0, 0, 0, name, 0, 0]);
            model.members.entry((METHOD, of)).or_default().push(row);
        }
        let since = model.extent();
        model.round_up(&since);
        assert_eq!((model.strings.len() - since.strings) % 4, 0);
        let meta = Metadata::parse(model.whole(&[])).unwrap();
        let program = meta.find_type("Program").unwrap();
        let names: Vec<_> = meta.methods(program).map(|method| meta.method_name(method).to_string()).collect();
        assert_eq!(names, ["A", "C"]);
        assert_eq!(meta.owner_of_method(token(METHOD, 3)), program);
        assert_eq!(meta.type_name(meta.owner_of_method(token(METHOD, 2))), "Lib");
        let again = Model::of(&meta);
        assert_eq!(again.strings, model.strings);
        assert_eq!(again.members, model.members);
    }
}
