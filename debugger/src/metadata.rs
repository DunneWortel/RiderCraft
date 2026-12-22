//! Reads .NET metadata (ECMA-335, part II): the tables of an assembly, and
//! those of a portable PDB, which has the same format.

use std::{collections::HashMap, ops::Range, sync::OnceLock};

use anyhow::{Context as _, Result, bail, ensure};

use crate::model::LISTS;

pub mod table {
    pub const MODULE: u8 = 0x00;
    pub const TYPE_REF: u8 = 0x01;
    pub const TYPE_DEF: u8 = 0x02;
    pub const FIELD: u8 = 0x04;
    pub const METHOD: u8 = 0x06;
    pub const PARAM: u8 = 0x08;
    pub const INTERFACE_IMPL: u8 = 0x09;
    pub const MEMBER_REF: u8 = 0x0A;
    pub const CONSTANT: u8 = 0x0B;
    pub const CUSTOM_ATTRIBUTE: u8 = 0x0C;
    pub const FIELD_MARSHAL: u8 = 0x0D;
    pub const DECL_SECURITY: u8 = 0x0E;
    pub const CLASS_LAYOUT: u8 = 0x0F;
    pub const FIELD_LAYOUT: u8 = 0x10;
    pub const STANDALONE_SIG: u8 = 0x11;
    pub const EVENT_MAP: u8 = 0x12;
    pub const EVENT: u8 = 0x14;
    pub const PROPERTY_MAP: u8 = 0x15;
    pub const PROPERTY: u8 = 0x17;
    pub const METHOD_SEMANTICS: u8 = 0x18;
    pub const METHOD_IMPL: u8 = 0x19;
    pub const MODULE_REF: u8 = 0x1A;
    pub const TYPE_SPEC: u8 = 0x1B;
    pub const IMPL_MAP: u8 = 0x1C;
    pub const FIELD_RVA: u8 = 0x1D;
    pub const ENC_LOG: u8 = 0x1E;
    pub const ENC_MAP: u8 = 0x1F;
    pub const ASSEMBLY: u8 = 0x20;
    pub const ASSEMBLY_REF: u8 = 0x23;
    pub const EXPORTED_TYPE: u8 = 0x27;
    pub const NESTED_CLASS: u8 = 0x29;
    pub const GENERIC_PARAM: u8 = 0x2A;
    pub const METHOD_SPEC: u8 = 0x2B;
    pub const GENERIC_CONSTRAINT: u8 = 0x2C;
    pub const DOCUMENT: u8 = 0x30;
    pub const METHOD_DEBUG: u8 = 0x31;
    pub const LOCAL_SCOPE: u8 = 0x32;
    pub const LOCAL_VARIABLE: u8 = 0x33;
    pub const LOCAL_CONSTANT: u8 = 0x34;
    pub const IMPORT_SCOPE: u8 = 0x35;
    pub const STATE_MACHINE: u8 = 0x36;
    pub const CUSTOM_DEBUG: u8 = 0x37;
}
use table::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Column {
    U16,
    U32,
    Str,
    Guid,
    Blob,
    Row(u8),
    Coded(&'static Coded),
}
use Column::*;

/// A reference into one of several tables: the low bits say which.
#[derive(Debug, PartialEq)]
pub struct Coded {
    pub bits: u8,
    pub tables: &'static [u8],
}

const NONE: u8 = 0xFF;
pub static TYPE_DEF_OR_REF: Coded = Coded { bits: 2, tables: &[2, 1, 0x1B] };
static HAS_CONSTANT: Coded = Coded { bits: 2, tables: &[4, 8, 0x17] };
static HAS_ATTRIBUTE: Coded = Coded {
    bits: 5,
    tables: &[
        6, 4, 1, 2, 8, 9, 0xA, 0, 0xE, 0x17, 0x14, 0x11, 0x1A, 0x1B, 0x20, 0x23, 0x26, 0x27, 0x28, 0x2A, 0x2C, 0x2B,
    ],
};
static HAS_MARSHAL: Coded = Coded { bits: 1, tables: &[4, 8] };
static HAS_SECURITY: Coded = Coded { bits: 2, tables: &[2, 6, 0x20] };
static MEMBER_PARENT: Coded = Coded { bits: 3, tables: &[2, 1, 0x1A, 6, 0x1B] };
static HAS_SEMANTICS: Coded = Coded { bits: 1, tables: &[0x14, 0x17] };
static METHOD_DEF_OR_REF: Coded = Coded { bits: 1, tables: &[6, 0xA] };
static MEMBER_FORWARDED: Coded = Coded { bits: 1, tables: &[4, 6] };
static IMPLEMENTATION: Coded = Coded { bits: 2, tables: &[0x26, 0x23, 0x27] };
static ATTRIBUTE_TYPE: Coded = Coded { bits: 3, tables: &[NONE, NONE, 6, 0xA, NONE] };
static RESOLUTION_SCOPE: Coded = Coded { bits: 2, tables: &[0, 0x1A, 0x23, 1] };
static TYPE_OR_METHOD: Coded = Coded { bits: 1, tables: &[2, 6] };
static HAS_DEBUG_INFO: Coded = Coded {
    bits: 5,
    tables: &[
        6, 4, 1, 2, 8, 9, 0xA, 0, 0xE, 0x17, 0x14, 0x11, 0x1A, 0x1B, 0x20, 0x23, 0x26, 0x27, 0x28, 0x2A, 0x2C, 0x2B,
        0x30, 0x32, 0x33, 0x34, 0x35,
    ],
};

/// The columns of every table, by its number.
pub fn columns(table: u8) -> &'static [Column] {
    match table {
        0x00 => const { &[U16, Str, Guid, Guid, Guid] },
        0x01 => const { &[Coded(&RESOLUTION_SCOPE), Str, Str] },
        0x02 => const { &[U32, Str, Str, Coded(&TYPE_DEF_OR_REF), Row(4), Row(6)] },
        0x03 => const { &[Row(4)] },
        0x04 => const { &[U16, Str, Blob] },
        0x05 => const { &[Row(6)] },
        0x06 => const { &[U32, U16, U16, Str, Blob, Row(8)] },
        0x07 => const { &[Row(8)] },
        0x08 => const { &[U16, U16, Str] },
        0x09 => const { &[Row(2), Coded(&TYPE_DEF_OR_REF)] },
        0x0A => const { &[Coded(&MEMBER_PARENT), Str, Blob] },
        0x0B => const { &[U16, Coded(&HAS_CONSTANT), Blob] },
        0x0C => const { &[Coded(&HAS_ATTRIBUTE), Coded(&ATTRIBUTE_TYPE), Blob] },
        0x0D => const { &[Coded(&HAS_MARSHAL), Blob] },
        0x0E => const { &[U16, Coded(&HAS_SECURITY), Blob] },
        0x0F => const { &[U16, U32, Row(2)] },
        0x10 => const { &[U32, Row(4)] },
        0x11 => const { &[Blob] },
        0x12 => const { &[Row(2), Row(0x14)] },
        0x13 => const { &[Row(0x14)] },
        0x14 => const { &[U16, Str, Coded(&TYPE_DEF_OR_REF)] },
        0x15 => const { &[Row(2), Row(0x17)] },
        0x16 => const { &[Row(0x17)] },
        0x17 => const { &[U16, Str, Blob] },
        0x18 => const { &[U16, Row(6), Coded(&HAS_SEMANTICS)] },
        0x19 => const { &[Row(2), Coded(&METHOD_DEF_OR_REF), Coded(&METHOD_DEF_OR_REF)] },
        0x1A => const { &[Str] },
        0x1B => const { &[Blob] },
        0x1C => const { &[U16, Coded(&MEMBER_FORWARDED), Str, Row(0x1A)] },
        0x1D => const { &[U32, Row(4)] },
        0x1E => const { &[U32, U32] },
        0x1F => const { &[U32] },
        0x20 => const { &[U32, U16, U16, U16, U16, U32, Blob, Str, Str] },
        0x21 => const { &[U32] },
        0x22 => const { &[U32, U32, U32] },
        0x23 => const { &[U16, U16, U16, U16, U32, Blob, Str, Str, Blob] },
        0x24 => const { &[U32, Row(0x23)] },
        0x25 => const { &[U32, U32, U32, Row(0x23)] },
        0x26 => const { &[U32, Str, Blob] },
        0x27 => const { &[U32, U32, Str, Str, Coded(&IMPLEMENTATION)] },
        0x28 => const { &[U32, U32, Str, Coded(&IMPLEMENTATION)] },
        0x29 => const { &[Row(2), Row(2)] },
        0x2A => const { &[U16, U16, Coded(&TYPE_OR_METHOD), Str] },
        0x2B => const { &[Coded(&METHOD_DEF_OR_REF), Blob] },
        0x2C => const { &[Row(0x2A), Coded(&TYPE_DEF_OR_REF)] },
        0x30 => const { &[Blob, Guid, Blob, Guid] },
        0x31 => const { &[Row(0x30), Blob] },
        0x32 => const { &[Row(6), Row(0x35), Row(0x33), Row(0x34), U32, U32] },
        0x33 => const { &[U16, U16, Str] },
        0x34 => const { &[Str, Blob] },
        0x35 => const { &[Row(0x35), Blob] },
        0x36 => const { &[Row(6), Row(6)] },
        0x37 => const { &[Coded(&HAS_DEBUG_INFO), Guid, Blob] },
        _ => const { &[] },
    }
}

pub const TABLES: usize = 0x38;

pub fn token(table: u8, row: u32) -> u32 {
    (table as u32) << 24 | row
}

pub fn table_of(token: u32) -> u8 {
    (token >> 24) as u8
}

pub fn row_of(token: u32) -> u32 {
    token & 0xFF_FFFF
}

/// A place in bytes that is read from front to back. Reads past the end are 0.
#[derive(Clone)]
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn bytes(&mut self, count: usize) -> &'a [u8] {
        let (taken, rest) = self.0.split_at(count.min(self.0.len()));
        self.0 = rest;
        taken
    }

    fn number<const N: usize>(&mut self) -> [u8; N] {
        self.bytes(N).try_into().unwrap_or([0; N])
    }

    pub fn u8(&mut self) -> u8 {
        self.number::<1>()[0]
    }

    pub fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.number())
    }

    pub fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.number())
    }

    pub fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.number())
    }

    pub fn compressed(&mut self) -> u32 {
        let first = self.u8() as u32;
        if first & 0x80 == 0 {
            first
        } else if first & 0x40 == 0 {
            (first & 0x3F) << 8 | self.u8() as u32
        } else {
            let rest = [self.u8(), self.u8(), self.u8()];
            (first & 0x1F) << 24 | (rest[0] as u32) << 16 | (rest[1] as u32) << 8 | rest[2] as u32
        }
    }

    /// The sign is in the lowest bit of the number that is stored.
    pub fn signed(&mut self) -> i32 {
        let before = self.0.len();
        let raw = self.compressed();
        let size = before - self.0.len();
        let value = (raw >> 1) as i32;
        match (raw & 1, size) {
            (0, _) => value,
            (_, 1) => value - 0x40,
            (_, 2) => value - 0x2000,
            _ => value - 0x1000_0000,
        }
    }

    pub fn type_token(&mut self) -> u32 {
        let coded = self.compressed();
        let tables = TYPE_DEF_OR_REF.tables;
        tables.get(coded as usize & 3).map_or(0, |table| token(*table, coded >> 2))
    }

    /// A string as attributes store it.
    pub fn text(&mut self) -> Option<String> {
        if self.0.first() == Some(&0xFF) {
            self.u8();
            return None;
        }
        let length = self.compressed() as usize;
        Some(String::from_utf8_lossy(self.bytes(length)).into_owned())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Clone, Default)]
pub struct Table {
    pub rows: u32,
    row_size: usize,
    start: usize,
    /// Where each column is in a row, and whether it takes four bytes.
    columns: Vec<(usize, bool)>,
}

/// Which member comes at each place, and the place of each member.
struct Order {
    rows: Vec<u32>,
    places: Vec<u32>,
}

pub struct Metadata {
    data: Vec<u8>,
    pub tables: Vec<Table>,
    pub strings: Range<usize>,
    pub blobs: Range<usize>,
    pub guids: Range<usize>,
    pub user_strings: Range<usize>,
    /// The `#Pdb` stream: an id of 20 bytes, then what the assembly holds.
    pdb: Range<usize>,
    /// Members that are not in the order of their owners, by their table.
    orders: HashMap<u8, Order>,
    types: OnceLock<HashMap<String, u32>>,
    outer: OnceLock<HashMap<u32, u32>>,
    attributes: OnceLock<HashMap<u32, Vec<u32>>>,
}

impl Metadata {
    pub fn parse(data: Vec<u8>) -> Result<Self> {
        ensure!(data.starts_with(b"BSJB"), "no metadata");
        let mut reader = Reader(&data);
        reader.bytes(12);
        let version = reader.u32() as usize;
        reader.bytes(version + 2);
        let mut streams = HashMap::new();
        for _ in 0..reader.u16() {
            let (start, size) = (reader.u32() as usize, reader.u32() as usize);
            let end = reader.0.iter().position(|b| *b == 0).context("a stream has no name")?;
            let name = String::from_utf8_lossy(reader.bytes(end)).into_owned();
            reader.bytes(4 - end % 4);
            ensure!(start + size <= data.len(), "a stream is cut off");
            streams.insert(name, start..start + size);
        }
        let stream = |name: &str| streams.get(name).cloned().unwrap_or(0..0);
        let main = streams.get("#~").or(streams.get("#-")).context("no tables")?.clone();
        let pdb = stream("#Pdb");

        let mut rows = [0u32; TABLES + 8];
        if !pdb.is_empty() {
            let mut reader = Reader(&data[pdb.clone()]);
            reader.bytes(24);
            let present = reader.u64();
            for table in (0..64).filter(|table| present >> table & 1 == 1) {
                rows[table] = reader.u32();
            }
        }
        let mut reader = Reader(&data[main.clone()]);
        reader.bytes(6);
        let heaps = reader.u8();
        reader.bytes(1);
        let present = reader.u64();
        reader.bytes(8);
        for table in (0..64).filter(|table| present >> table & 1 == 1) {
            rows[table] = reader.u32();
        }
        // An uncompressed heap has one more number.
        if heaps & 0x40 != 0 {
            reader.bytes(4);
        }
        let mut start = main.end - reader.0.len();
        let minimal = heaps & 0x20 != 0;
        let mut tables = Vec::with_capacity(TABLES);
        for number in 0..TABLES {
            let mut table = Table { start, ..Table::default() };
            for column in columns(number as u8) {
                let wide = match column {
                    U16 => false,
                    U32 => true,
                    _ if minimal => true,
                    Str => heaps & 1 != 0,
                    Guid => heaps & 2 != 0,
                    Blob => heaps & 4 != 0,
                    Row(to) => rows[*to as usize] >= 1 << 16,
                    Coded(coded) => {
                        let most = coded.tables.iter().filter(|t| **t != NONE).map(|t| rows[*t as usize]).max();
                        most.unwrap_or(0) >= 1 << (16 - coded.bits)
                    }
                };
                table.columns.push((table.row_size, wide));
                table.row_size += if wide { 4 } else { 2 };
            }
            if present >> number & 1 == 1 {
                table.rows = rows[number];
                start += table.rows as usize * table.row_size;
            }
            tables.push(table);
        }
        if start > main.end {
            bail!("the tables are cut off");
        }
        let mut meta = Self {
            strings: stream("#Strings"),
            blobs: stream("#Blob"),
            guids: stream("#GUID"),
            user_strings: stream("#US"),
            pdb,
            tables,
            types: OnceLock::new(),
            outer: OnceLock::new(),
            attributes: OnceLock::new(),
            orders: HashMap::new(),
            data,
        };
        for (_, _, members, order) in LISTS {
            let rows: Vec<u32> = (1..=meta.rows(order)).map(|row| meta.cell(order, row, 0)).collect();
            if !rows.is_empty() {
                let mut places = vec![0; meta.rows(members) as usize + 1];
                for (place, row) in (1..).zip(&rows) {
                    if let Some(at) = places.get_mut(*row as usize) {
                        *at = place;
                    }
                }
                meta.orders.insert(members, Order { rows, places });
            }
        }
        Ok(meta)
    }

    pub fn heap(&self, range: &Range<usize>) -> &[u8] {
        &self.data[range.clone()]
    }

    pub fn rows(&self, table: u8) -> u32 {
        self.tables[table as usize].rows
    }

    /// A cell, rows counted from 1. What is not there is 0.
    pub fn cell(&self, table: u8, row: u32, column: usize) -> u32 {
        let table = &self.tables[table as usize];
        if row == 0 || row > table.rows {
            return 0;
        }
        let (offset, wide) = table.columns[column];
        let at = table.start + (row as usize - 1) * table.row_size + offset;
        match wide {
            true => u32::from_le_bytes(self.data[at..at + 4].try_into().unwrap()),
            false => u16::from_le_bytes(self.data[at..at + 2].try_into().unwrap()) as u32,
        }
    }

    /// A cell that refers to one of several tables, as a token.
    pub fn coded(&self, table: u8, row: u32, column: usize) -> u32 {
        let Coded(coded) = columns(table)[column] else {
            return 0;
        };
        let value = self.cell(table, row, column);
        let to = coded.tables.get(value as usize & ((1 << coded.bits) - 1));
        to.filter(|t| **t != NONE).map_or(0, |to| token(*to, value >> coded.bits))
    }

    pub fn string(&self, table: u8, row: u32, column: usize) -> &str {
        self.string_at(self.cell(table, row, column))
    }

    pub fn string_at(&self, at: u32) -> &str {
        let heap = &self.data[self.strings.clone()];
        let rest = heap.get(at as usize..).unwrap_or_default();
        let end = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
        std::str::from_utf8(&rest[..end]).unwrap_or_default()
    }

    pub fn blob(&self, table: u8, row: u32, column: usize) -> &[u8] {
        self.blob_at(self.cell(table, row, column))
    }

    pub fn blob_at(&self, at: u32) -> &[u8] {
        let heap = &self.data[self.blobs.clone()];
        let mut reader = Reader(heap.get(at as usize..).unwrap_or_default());
        let length = reader.compressed() as usize;
        reader.bytes(length)
    }

    pub fn guid(&self, table: u8, row: u32, column: usize) -> [u8; 16] {
        let at = self.cell(table, row, column) as usize;
        let heap = &self.data[self.guids.clone()];
        at.checked_sub(1)
            .and_then(|at| heap.get(at * 16..at * 16 + 16))
            .map_or([0; 16], |guid| guid.try_into().unwrap())
    }

    /// Text of a `ldstr` instruction.
    pub fn user_string(&self, at: u32) -> &[u8] {
        let heap = &self.data[self.user_strings.clone()];
        let mut reader = Reader(heap.get(at as usize..).unwrap_or_default());
        let length = reader.compressed() as usize;
        reader.bytes(length)
    }

    pub fn pdb_id(&self) -> &[u8] {
        self.data[self.pdb.clone()].get(..20).unwrap_or_default()
    }

    /// The rows another table has for one: from the row it names up to the
    /// next one's.
    pub fn span(&self, table: u8, row: u32, column: usize, to: u8) -> std::vec::IntoIter<u32> {
        let order = self.orders.get(&to);
        let start = self.cell(table, row, column);
        let end = match row < self.rows(table) {
            true => self.cell(table, row + 1, column),
            false => order.map_or(self.rows(to), |order| order.rows.len() as u32) + 1,
        };
        let places = start..end.max(start);
        let rows: Vec<u32> = match order {
            Some(order) => places.filter_map(|place| order.rows.get(place as usize - 1).copied()).collect(),
            None => places.collect(),
        };
        rows.into_iter()
    }

    // Types

    pub fn type_flags(&self, of: u32) -> u32 {
        self.cell(TYPE_DEF, row_of(of), 0)
    }

    pub fn is_interface(&self, of: u32) -> bool {
        self.type_flags(of) & 0x20 != 0
    }

    pub fn fields(&self, of: u32) -> impl DoubleEndedIterator<Item = u32> + use<> {
        self.span(TYPE_DEF, row_of(of), 4, FIELD).map(|row| token(FIELD, row))
    }

    pub fn methods(&self, of: u32) -> impl DoubleEndedIterator<Item = u32> + use<> {
        self.span(TYPE_DEF, row_of(of), 5, METHOD).map(|row| token(METHOD, row))
    }

    /// The type a method belongs to.
    pub fn owner_of_method(&self, method: u32) -> u32 {
        self.owner(row_of(method), 5, METHOD)
    }

    pub fn owner_of_field(&self, field: u32) -> u32 {
        self.owner(row_of(field), 4, FIELD)
    }

    fn owner(&self, row: u32, column: usize, table: u8) -> u32 {
        let order = self.orders.get(&table);
        let row = order.map_or(row, |order| order.places.get(row as usize).copied().unwrap_or(0));
        // The first type whose members start after it, less one.
        let (mut low, mut high) = (1, self.rows(TYPE_DEF) + 1);
        while low < high {
            let middle = (low + high) / 2;
            match self.cell(TYPE_DEF, middle, column) <= row {
                true => low = middle + 1,
                false => high = middle,
            }
        }
        token(TYPE_DEF, low - 1)
    }

    pub fn properties(&self, of: u32) -> impl Iterator<Item = u32> + use<> {
        let maps = 1..=self.rows(PROPERTY_MAP);
        let map = maps.into_iter().find(|row| self.cell(PROPERTY_MAP, *row, 0) == row_of(of));
        let rows = map.map(|row| self.span(PROPERTY_MAP, row, 1, PROPERTY));
        rows.into_iter().flatten().map(|row| token(PROPERTY, row))
    }

    /// A property's `get` (2) or `set` (1) method.
    pub fn accessor(&self, property: u32, kind: u32) -> Option<u32> {
        // Sorted by what they belong to.
        let wanted = row_of(property) << 1 | 1;
        let rows = self.rows(METHOD_SEMANTICS);
        let (mut low, mut high) = (1, rows + 1);
        while low < high {
            let middle = (low + high) / 2;
            match self.cell(METHOD_SEMANTICS, middle, 2) < wanted {
                true => low = middle + 1,
                false => high = middle,
            }
        }
        (low..=rows)
            .take_while(|row| self.cell(METHOD_SEMANTICS, *row, 2) == wanted)
            .find(|row| self.cell(METHOD_SEMANTICS, *row, 0) == kind)
            .map(|row| token(METHOD, self.cell(METHOD_SEMANTICS, row, 1)))
    }

    pub fn interfaces(&self, of: u32) -> impl Iterator<Item = u32> + '_ {
        (1..=self.rows(INTERFACE_IMPL))
            .filter(move |row| self.cell(INTERFACE_IMPL, *row, 0) == row_of(of))
            .map(|row| self.coded(INTERFACE_IMPL, row, 1))
    }

    pub fn outer(&self, of: u32) -> Option<u32> {
        let outer = self.outer.get_or_init(|| {
            (1..=self.rows(NESTED_CLASS))
                .map(|row| (self.cell(NESTED_CLASS, row, 0), self.cell(NESTED_CLASS, row, 1)))
                .collect()
        });
        outer.get(&row_of(of)).map(|row| token(TYPE_DEF, *row))
    }

    /// `Namespace.Outer+Inner`, with the marks for type parameters.
    pub fn type_name(&self, of: u32) -> String {
        let (table, row) = (table_of(of), row_of(of));
        let (name, space, outer) = match table {
            TYPE_DEF => (self.string(table, row, 1), self.string(table, row, 2), self.outer(of)),
            TYPE_REF => {
                let scope = self.coded(table, row, 0);
                let outer = (table_of(scope) == TYPE_REF && row_of(scope) != 0).then_some(scope);
                (self.string(table, row, 1), self.string(table, row, 2), outer)
            }
            EXPORTED_TYPE => {
                let scope = self.coded(table, row, 4);
                let outer = (table_of(scope) == EXPORTED_TYPE && row_of(scope) != 0).then_some(scope);
                (self.string(table, row, 2), self.string(table, row, 3), outer)
            }
            _ => return String::new(),
        };
        match outer {
            Some(outer) => format!("{}+{name}", self.type_name(outer)),
            None if space.is_empty() => name.to_string(),
            None => format!("{space}.{name}"),
        }
    }

    /// Finds a type that is defined here by its full name.
    pub fn find_type(&self, name: &str) -> Option<u32> {
        self.all_types().get(name).copied()
    }

    pub fn all_types(&self) -> &HashMap<String, u32> {
        self.types.get_or_init(|| {
            (1..=self.rows(TYPE_DEF)).map(|row| token(TYPE_DEF, row)).map(|t| (self.type_name(t), t)).collect()
        })
    }

    /// Which assembly a type was moved to, if this one only points there.
    pub fn forwarded(&self, name: &str) -> Option<&str> {
        let row = (1..=self.rows(EXPORTED_TYPE)).find(|row| self.type_name(token(EXPORTED_TYPE, *row)) == name)?;
        let mut to = self.coded(EXPORTED_TYPE, row, 4);
        while table_of(to) == EXPORTED_TYPE {
            to = self.coded(EXPORTED_TYPE, row_of(to), 4);
        }
        (table_of(to) == ASSEMBLY_REF).then(|| self.string(ASSEMBLY_REF, row_of(to), 6))
    }

    // Members

    pub fn method_name(&self, method: u32) -> &str {
        self.string(METHOD, row_of(method), 3)
    }

    pub fn method_flags(&self, method: u32) -> u32 {
        self.cell(METHOD, row_of(method), 2)
    }

    pub fn is_static(&self, method: u32) -> bool {
        self.method_flags(method) & 0x10 != 0
    }

    pub fn method_signature(&self, method: u32) -> Signature {
        Signature::read(self.blob(METHOD, row_of(method), 4))
    }

    /// The parameters' names, by position from 1.
    pub fn parameter_names(&self, method: u32) -> HashMap<u32, &str> {
        let rows = self.span(METHOD, row_of(method), 5, PARAM);
        rows.map(|row| (self.cell(PARAM, row, 1), self.string(PARAM, row, 2))).collect()
    }

    pub fn parameter_rows(&self, method: u32) -> std::vec::IntoIter<u32> {
        self.span(METHOD, row_of(method), 5, PARAM)
    }

    pub fn field_name(&self, field: u32) -> &str {
        self.string(FIELD, row_of(field), 1)
    }

    pub fn field_flags(&self, field: u32) -> u32 {
        self.cell(FIELD, row_of(field), 0)
    }

    pub fn field_type(&self, field: u32) -> Sig {
        let mut reader = Reader(self.blob(FIELD, row_of(field), 2));
        reader.u8();
        Sig::read(&mut reader)
    }

    pub fn property_name(&self, property: u32) -> &str {
        self.string(PROPERTY, row_of(property), 1)
    }

    /// The value of a constant field or a parameter's default.
    pub fn constant(&self, of: u32) -> Option<(u8, &[u8])> {
        let row = (1..=self.rows(CONSTANT)).find(|row| self.coded(CONSTANT, *row, 1) == of)?;
        Some((self.cell(CONSTANT, row, 0) as u8, self.blob(CONSTANT, row, 2)))
    }

    /// The type parameters' names of a type or a method.
    pub fn generic_names(&self, of: u32) -> Vec<&str> {
        let mut found: Vec<_> = (1..=self.rows(GENERIC_PARAM))
            .filter(|row| self.coded(GENERIC_PARAM, *row, 2) == of)
            .map(|row| (self.cell(GENERIC_PARAM, row, 0), self.string(GENERIC_PARAM, row, 3)))
            .collect();
        found.sort();
        found.into_iter().map(|(_, name)| name).collect()
    }

    /// The attributes of something: the full name of each one's type, and
    /// what it was given.
    pub fn attributes(&self, of: u32) -> Vec<(String, &[u8])> {
        let all = self.attributes.get_or_init(|| {
            let mut all: HashMap<u32, Vec<u32>> = HashMap::new();
            for row in 1..=self.rows(CUSTOM_ATTRIBUTE) {
                all.entry(self.coded(CUSTOM_ATTRIBUTE, row, 0)).or_default().push(row);
            }
            all
        });
        let rows = all.get(&of).into_iter().flatten();
        rows.map(|row| {
            let constructor = self.coded(CUSTOM_ATTRIBUTE, *row, 1);
            let kind = match table_of(constructor) {
                METHOD => self.owner_of_method(constructor),
                _ => self.coded(MEMBER_REF, row_of(constructor), 0),
            };
            (self.type_name(kind), self.blob(CUSTOM_ATTRIBUTE, *row, 2))
        })
        .collect()
    }

    pub fn has_attribute(&self, of: u32, name: &str) -> bool {
        self.attributes(of).iter().any(|(kind, _)| kind == name)
    }
}

/// A type in a signature. The tokens are those of the module it is in.
#[derive(Clone, Debug, PartialEq)]
pub enum Sig {
    /// An element type that stands for itself, from `void` to `object`.
    Prim(u8),
    Named {
        token: u32,
        value: bool,
        args: Vec<Sig>,
    },
    /// Rank 0 is an array with one dimension that starts at 0.
    Array(Box<Sig>, u32),
    Ref(Box<Sig>),
    Pointer(Box<Sig>),
    TypeParameter(u32),
    MethodParameter(u32),
    Function,
}

impl Sig {
    pub fn read(reader: &mut Reader) -> Self {
        match reader.u8() {
            kind @ (0x01..=0x0E | 0x16 | 0x18 | 0x19 | 0x1C) => Sig::Prim(kind),
            0x0F => Sig::Pointer(Box::new(Self::read(reader))),
            0x10 => Sig::Ref(Box::new(Self::read(reader))),
            kind @ (0x11 | 0x12) => Sig::Named { token: reader.type_token(), value: kind == 0x11, args: Vec::new() },
            0x13 => Sig::TypeParameter(reader.compressed()),
            0x1E => Sig::MethodParameter(reader.compressed()),
            0x14 => {
                let of = Self::read(reader);
                let rank = reader.compressed();
                for _ in 0..reader.compressed() {
                    reader.compressed();
                }
                for _ in 0..reader.compressed() {
                    reader.signed();
                }
                Sig::Array(Box::new(of), rank)
            }
            0x15 => {
                let value = reader.u8() == 0x11;
                let token = reader.type_token();
                let args = (0..reader.compressed()).map(|_| Self::read(reader)).collect();
                Sig::Named { token, value, args }
            }
            0x1D => Sig::Array(Box::new(Self::read(reader)), 0),
            0x1B => {
                Signature::read_from(reader);
                Sig::Function
            }
            // Modifiers name a type that does not matter here.
            0x1F | 0x20 => {
                reader.type_token();
                Self::read(reader)
            }
            // `pinned` and the end of the fixed parameters
            0x45 | 0x41 => Self::read(reader),
            _ => Sig::Prim(0x01),
        }
    }
}

impl Sig {
    /// The same with other tokens.
    pub fn with(&self, change: &dyn Fn(u32) -> u32) -> Self {
        let inside = |of: &Sig| Box::new(of.with(change));
        match self {
            Sig::Named { token, value, args } => Sig::Named {
                token: change(*token),
                value: *value,
                args: args.iter().map(|arg| arg.with(change)).collect(),
            },
            Sig::Array(of, rank) => Sig::Array(inside(of), *rank),
            Sig::Ref(of) => Sig::Ref(inside(of)),
            Sig::Pointer(of) => Sig::Pointer(inside(of)),
            _ => self.clone(),
        }
    }

    pub fn tokens(&self) -> Vec<u32> {
        match self {
            Sig::Named { token, args, .. } => {
                std::iter::once(*token).chain(args.iter().flat_map(|arg| arg.tokens())).collect()
            }
            Sig::Array(of, _) | Sig::Ref(of) | Sig::Pointer(of) => of.tokens(),
            _ => Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Signature {
    pub has_this: bool,
    pub generics: u32,
    pub returns: Sig,
    pub params: Vec<Sig>,
}

impl Signature {
    pub fn read(blob: &[u8]) -> Self {
        Self::read_from(&mut Reader(blob))
    }

    fn read_from(reader: &mut Reader) -> Self {
        let kind = reader.u8();
        let generics = if kind & 0x10 != 0 { reader.compressed() } else { 0 };
        let count = reader.compressed();
        let returns = Sig::read(reader);
        let params = (0..count).map(|_| Sig::read(reader)).collect();
        Self { has_this: kind & 0x20 != 0, generics, returns, params }
    }
}

/// An assembly file: its sections, and where its metadata is.
#[derive(Clone)]
pub struct Image<'a> {
    pub data: &'a [u8],
    sections: Vec<[u32; 4]>,
    directories: Vec<(u32, u32)>,
    /// Loaded into memory, where sections are at their final places.
    mapped: bool,
}

/// What an assembly says about its symbols.
#[derive(Default)]
pub struct Symbols {
    /// The id of the PDB that belongs to it: a GUID and a stamp.
    pub id: Vec<u8>,
    pub path: String,
    pub embedded: Option<Vec<u8>>,
    /// Whether it is a portable PDB: the kind that can be read here.
    pub portable: bool,
    /// How the PDB was hashed, and what came out.
    pub hash: Option<(String, Vec<u8>)>,
}

impl Symbols {
    /// What symbol servers call the PDB.
    pub fn key(&self) -> Option<String> {
        let id = self.id.get(..16).filter(|_| self.portable)?;
        // The first parts of a GUID are numbers.
        let order = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
        let id: String = order.iter().map(|at| format!("{:02x}", id[*at])).collect();
        Some(id + "ffffffff")
    }

    /// The hash as servers want to have it.
    pub fn checksum(&self) -> Option<String> {
        let (how, hash) = self.hash.as_ref()?;
        Some(format!("{how}:{}", hash.iter().map(|byte| format!("{byte:02x}")).collect::<String>()))
    }
}

impl<'a> Image<'a> {
    pub fn parse(data: &'a [u8], mapped: bool) -> Result<Self> {
        ensure!(data.starts_with(b"MZ"), "not an assembly");
        let at = |offset: usize| Reader(data.get(offset..).unwrap_or_default());
        let header = at(0x3C).u32() as usize;
        ensure!(at(header).u32() == 0x4550, "not an assembly");
        let sections = at(header + 6).u16();
        let optional = at(header + 20).u16() as usize;
        let start = header + 24;
        let wide = at(start).u16() == 0x20B;
        let mut directories = at(start + if wide { 108 } else { 92 });
        let count = directories.u32().min(16);
        let directories = (0..count).map(|_| (directories.u32(), directories.u32())).collect();
        let mut table = at(start + optional);
        let sections = (0..sections)
            .map(|_| {
                table.bytes(8);
                let (size, address, raw_size, raw) = (table.u32(), table.u32(), table.u32(), table.u32());
                table.bytes(16);
                [address, size.max(raw_size), raw, raw_size]
            })
            .collect();
        Ok(Self { data, sections, directories, mapped })
    }

    /// The bytes from a virtual address on.
    pub fn at(&self, address: u32) -> &'a [u8] {
        let offset = match self.mapped {
            true => Some(address),
            false => {
                let section = self.sections.iter().find(|s| address >= s[0] && address - s[0] < s[1]);
                section.map(|s| address - s[0] + s[2])
            }
        };
        offset.and_then(|offset| self.data.get(offset as usize..)).unwrap_or_default()
    }

    pub fn metadata(&self) -> Result<Metadata> {
        let (address, _) = *self.directories.get(14).filter(|d| d.0 != 0).context("not a .NET assembly")?;
        let mut header = Reader(self.at(address));
        header.bytes(8);
        let (address, size) = (header.u32(), header.u32() as usize);
        Metadata::parse(self.at(address).get(..size).context("the metadata is cut off")?.to_vec())
    }

    pub fn symbols(&self) -> Symbols {
        let mut symbols = Symbols::default();
        let Some((address, size)) = self.directories.get(6).copied() else {
            return symbols;
        };
        let mut entries = Reader(self.at(address));
        for _ in 0..size / 28 {
            entries.bytes(4);
            let stamp = entries.u32();
            let (_, minor) = (entries.u16(), entries.u16());
            let (kind, size, address, raw) = (entries.u32(), entries.u32() as usize, entries.u32(), entries.u32());
            let data = match self.mapped {
                true => self.at(address),
                false => self.data.get(raw as usize..).unwrap_or_default(),
            };
            let Some(data) = data.get(..size) else {
                continue;
            };
            let mut reader = Reader(data);
            match (kind, reader.u32()) {
                (2, 0x5344_5352) => {
                    symbols.id = [reader.bytes(16), &stamp.to_le_bytes()].concat();
                    symbols.portable = minor == 0x504D;
                    reader.bytes(4);
                    let end = reader.0.iter().position(|b| *b == 0).unwrap_or(reader.0.len());
                    symbols.path = String::from_utf8_lossy(&reader.0[..end]).into_owned();
                }
                (17, 0x4244_504D) => {
                    reader.bytes(4);
                    symbols.embedded = miniz_oxide::inflate::decompress_to_vec(reader.0).ok();
                }
                (19, _) => {
                    if let Some(end) = data.iter().position(|byte| *byte == 0) {
                        let how = String::from_utf8_lossy(&data[..end]).into_owned();
                        symbols.hash = Some((how, data[end + 1..].to_vec()));
                    }
                }
                _ => {}
            }
        }
        symbols
    }

    /// A method's body with its header, and the instructions in it.
    pub fn whole_body(&self, metadata: &Metadata, method: u32) -> (&'a [u8], &'a [u8]) {
        let address = metadata.cell(METHOD, row_of(method), 0);
        if address == 0 {
            return (&[], &[]);
        }
        let data = self.at(address);
        let first = Reader(data).u8();
        if first & 3 == 2 {
            let size = first as usize >> 2;
            return (data.get(..size + 1).unwrap_or_default(), data.get(1..size + 1).unwrap_or_default());
        }
        let mut reader = Reader(data);
        let flags = reader.u16();
        reader.bytes(2);
        let size = reader.u32() as usize;
        let code = data.get(12..12 + size).unwrap_or_default();
        let mut end = 12 + size;
        // Tables of `try` blocks follow, each at a multiple of four.
        let mut more = flags & 8 != 0;
        while more {
            end = end.next_multiple_of(4);
            let mut section = Reader(data.get(end..).unwrap_or_default());
            let kind = section.u8();
            let length = section.u8() as usize | (section.u16() as usize) << 8;
            end += if kind & 0x40 != 0 { length } else { length & 0xFF }.max(4);
            more = kind & 0x80 != 0;
        }
        (data.get(..end).unwrap_or_default(), code)
    }
}

impl Metadata {
    /// Stands for metadata that could not be read.
    pub fn empty() -> Self {
        Self {
            data: Vec::new(),
            tables: (0..TABLES).map(|_| Table::default()).collect(),
            strings: 0..0,
            blobs: 0..0,
            guids: 0..0,
            user_strings: 0..0,
            pdb: 0..0,
            orders: HashMap::new(),
            types: OnceLock::new(),
            outer: OnceLock::new(),
            attributes: OnceLock::new(),
        }
    }
}
