//! Reads portable PDBs: which code belongs to which line, and what the
//! variables are called.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};

use crate::metadata::{Metadata, Reader, Sig, Symbols, row_of, table::*, token};

/// Code from `offset` on belongs to these lines. Lines and columns count
/// from 1; a hidden point has line 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub offset: u32,
    pub document: u32,
    pub line: u32,
    pub column: u32,
    pub end_line: u32,
    pub end_column: u32,
}

impl Point {
    pub fn is_hidden(&self) -> bool {
        self.line == 0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    pub name: String,
    pub slot: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Constant {
    pub name: String,
    pub kind: Sig,
    pub value: Vec<u8>,
}

/// An `await` that has to wait: where the method leaves, and where it goes on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Await {
    pub leaves: u32,
    pub resumes: u32,
    pub method: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Import {
    Namespace(String),
    /// `using static`
    Type(u32),
    Alias(String, String),
    TypeAlias(String, u32),
}

const ASYNC_STEPPING: [u8; 16] =
    [0xC5, 0x2A, 0xFD, 0x54, 0x25, 0xE9, 0x1A, 0x40, 0x9C, 0x2A, 0xF9, 0x4F, 0x17, 0x10, 0x72, 0xF8];
const HOISTED_SCOPES: [u8; 16] =
    [0x1E, 0xA6, 0xA9, 0x6D, 0xC7, 0xF8, 0x74, 0x48, 0xBE, 0x62, 0x68, 0xBC, 0x56, 0x30, 0xDF, 0x71];

pub struct Pdb {
    pub metadata: Metadata,
    pub documents: Vec<PathBuf>,
    /// The methods with code of a document.
    by_document: HashMap<u32, Vec<u32>>,
    points: HashMap<u32, Vec<Point>>,
}

impl Pdb {
    /// The symbols of an assembly: inside it, beside it, or where it was built.
    pub fn find(assembly: &Path, symbols: Symbols) -> Option<Self> {
        if let Some(embedded) = symbols.embedded {
            return Self::parse(embedded).ok();
        }
        let named = symbols.path.rsplit(['/', '\\']).next().filter(|name| !name.is_empty());
        let beside = named.map(|name| assembly.with_file_name(name));
        let places = [beside, Some(assembly.with_extension("pdb")), Some(PathBuf::from(&symbols.path))];
        places.into_iter().flatten().find_map(|path| {
            let pdb = Self::parse(std::fs::read(&path).ok()?).ok()?;
            (pdb.metadata.pdb_id() == symbols.id).then_some(pdb)
        })
    }

    pub fn parse(data: Vec<u8>) -> Result<Self> {
        let metadata = Metadata::parse(data).context("reading symbols")?;
        ensure!(!metadata.pdb_id().is_empty(), "not a portable PDB");
        let documents = (1..=metadata.rows(DOCUMENT)).map(|row| document(&metadata, row).into()).collect();
        let mut points = HashMap::new();
        let mut by_document: HashMap<u32, Vec<u32>> = HashMap::new();
        for row in 1..=metadata.rows(METHOD_DEBUG) {
            let blob = metadata.blob(METHOD_DEBUG, row, 1);
            if blob.is_empty() {
                continue;
            }
            let method = token(METHOD, row);
            let found = sequence(blob, metadata.cell(METHOD_DEBUG, row, 0));
            let mut seen: Vec<u32> = found.iter().filter(|p| !p.is_hidden()).map(|p| p.document).collect();
            seen.sort();
            seen.dedup();
            for document in seen {
                by_document.entry(document).or_default().push(method);
            }
            points.insert(method, found);
        }
        Ok(Self { metadata, documents, by_document, points })
    }

    pub fn document(&self, document: u32) -> Option<&Path> {
        self.documents.get((document as usize).checked_sub(1)?).map(|path| &**path)
    }

    /// A method's points, in the order of its code.
    pub fn points(&self, method: u32) -> &[Point] {
        self.points.get(&method).map_or(&[], |points| points)
    }

    /// The point an offset belongs to, and where the next one starts. Hidden
    /// code after a statement does not count as part of it.
    pub fn point_at(&self, method: u32, offset: u32) -> Option<(Point, Option<u32>)> {
        let points = self.points(method);
        let index = points.partition_point(|point| point.offset <= offset).checked_sub(1)?;
        Some((points[index], points.get(index + 1).map(|next| next.offset)))
    }

    /// The point that says which line an offset is on: for hidden code, the
    /// one before it.
    pub fn line_at(&self, method: u32, offset: u32) -> Option<Point> {
        let points = self.points(method);
        let end = points.partition_point(|point| point.offset <= offset);
        let before = points[..end].iter().rev().find(|point| !point.is_hidden());
        before.or(points.iter().find(|point| !point.is_hidden())).copied()
    }

    /// Where a breakpoint on a line goes: the statement that starts there, or
    /// is around it, or comes next in the same method. The same statement can
    /// be in several methods.
    pub fn places(&self, document: u32, line: u32) -> Vec<(u32, Point)> {
        let methods = self.by_document.get(&document).into_iter().flatten();
        let points: Vec<(u32, Point)> = methods
            .flat_map(|method| self.points(*method).iter().map(|point| (*method, *point)))
            .filter(|(_, point)| point.document == document && !point.is_hidden())
            .collect();
        let starts = points.iter().filter(|(_, p)| p.line == line).min_by_key(|(_, p)| (p.column, p.offset));
        let around = || {
            let around = points.iter().filter(|(_, p)| p.line < line && line <= p.end_line);
            around.min_by_key(|(_, p)| (p.end_line - p.line, p.offset))
        };
        let next = || {
            let next = points.iter().filter(|(_, p)| p.line > line).min_by_key(|(_, p)| (p.line, p.column))?;
            // Only within a method: a comment before it belongs to nothing.
            let first = self.points(next.0).iter().filter(|p| !p.is_hidden()).map(|p| p.line).min()?;
            (first < line).then_some(next)
        };
        let Some((_, found)) = starts.or_else(around).or_else(next).copied() else {
            return Vec::new();
        };
        let mut places: Vec<(u32, Point)> = Vec::new();
        for (method, point) in &points {
            // `finally` blocks are there twice: once is enough for each method.
            let same = (point.line, point.column, point.end_line, point.end_column)
                == (found.line, found.column, found.end_line, found.end_column);
            if same && !places.iter().any(|(m, _)| m == method) {
                places.push((*method, *point));
            }
        }
        places
    }

    /// The local scopes around an offset, innermost first. Those of a method
    /// are sorted by where they start.
    fn scopes(&self, method: u32, offset: u32) -> Vec<u32> {
        let pdb = &self.metadata;
        let rows = pdb.rows(LOCAL_SCOPE);
        let (mut low, mut high) = (1, rows + 1);
        while low < high {
            let middle = (low + high) / 2;
            match pdb.cell(LOCAL_SCOPE, middle, 0) < row_of(method) {
                true => low = middle + 1,
                false => high = middle,
            }
        }
        let mut found: Vec<u32> = (low..=rows)
            .take_while(|row| pdb.cell(LOCAL_SCOPE, *row, 0) == row_of(method))
            .filter(|row| {
                let start = pdb.cell(LOCAL_SCOPE, *row, 4);
                offset >= start && offset < start + pdb.cell(LOCAL_SCOPE, *row, 5)
            })
            .collect();
        found.reverse();
        found
    }

    /// The variables in scope, innermost first.
    pub fn locals(&self, method: u32, offset: u32) -> Vec<Local> {
        let pdb = &self.metadata;
        let mut found = Vec::new();
        for scope in self.scopes(method, offset) {
            for row in self.owned(scope, 2, LOCAL_VARIABLE) {
                if pdb.cell(LOCAL_VARIABLE, row, 0) & 1 == 0 {
                    let name = pdb.string(LOCAL_VARIABLE, row, 2).to_string();
                    found.push(Local { name, slot: pdb.cell(LOCAL_VARIABLE, row, 1) });
                }
            }
        }
        found
    }

    pub fn constants(&self, method: u32, offset: u32) -> Vec<Constant> {
        let pdb = &self.metadata;
        let mut found = Vec::new();
        for scope in self.scopes(method, offset) {
            for row in self.owned(scope, 3, LOCAL_CONSTANT) {
                let mut reader = Reader(pdb.blob(LOCAL_CONSTANT, row, 1));
                let kind = Sig::read(&mut reader);
                let name = pdb.string(LOCAL_CONSTANT, row, 0).to_string();
                found.push(Constant { name, kind, value: reader.0.to_vec() });
            }
        }
        found
    }

    fn owned(&self, scope: u32, column: usize, table: u8) -> std::ops::Range<u32> {
        let pdb = &self.metadata;
        let start = pdb.cell(LOCAL_SCOPE, scope, column);
        let end = match scope < pdb.rows(LOCAL_SCOPE) {
            true => pdb.cell(LOCAL_SCOPE, scope + 1, column),
            false => pdb.rows(table) + 1,
        };
        start..end.max(start)
    }

    /// What `using` brings in where a method is.
    pub fn imports(&self, method: u32) -> Vec<Import> {
        let pdb = &self.metadata;
        let rows = 1..=pdb.rows(LOCAL_SCOPE);
        let scope = rows.into_iter().find(|row| pdb.cell(LOCAL_SCOPE, *row, 0) == row_of(method));
        let mut import = scope.map_or(0, |scope| pdb.cell(LOCAL_SCOPE, scope, 1));
        let mut found = Vec::new();
        while import != 0 {
            let mut reader = Reader(pdb.blob(IMPORT_SCOPE, import, 1));
            let name = |at| String::from_utf8_lossy(pdb.blob_at(at)).into_owned();
            while !reader.is_empty() {
                match reader.compressed() {
                    1 => found.push(Import::Namespace(name(reader.compressed()))),
                    2 => {
                        reader.compressed();
                        found.push(Import::Namespace(name(reader.compressed())));
                    }
                    3 => found.push(Import::Type(reader.type_token())),
                    4 => {
                        reader.compressed();
                        reader.compressed();
                    }
                    5 => drop(reader.compressed()),
                    6 => {
                        reader.compressed();
                        reader.compressed();
                    }
                    7 => found.push(Import::Alias(name(reader.compressed()), name(reader.compressed()))),
                    8 => {
                        let alias = name(reader.compressed());
                        reader.compressed();
                        found.push(Import::Alias(alias, name(reader.compressed())));
                    }
                    9 => found.push(Import::TypeAlias(name(reader.compressed()), reader.type_token())),
                    _ => break,
                }
            }
            import = pdb.cell(IMPORT_SCOPE, import, 0);
        }
        found
    }

    /// The method a state machine's `MoveNext` was made from.
    pub fn kickoff(&self, method: u32) -> Option<u32> {
        let pdb = &self.metadata;
        let mut rows = 1..=pdb.rows(STATE_MACHINE);
        let row = rows.find(|row| pdb.cell(STATE_MACHINE, *row, 0) == row_of(method))?;
        Some(token(METHOD, pdb.cell(STATE_MACHINE, row, 1)))
    }

    /// The method with the code of one that only starts a state machine.
    pub fn machine_code(&self, kickoff: u32) -> Option<u32> {
        let pdb = &self.metadata;
        let mut rows = 1..=pdb.rows(STATE_MACHINE);
        let row = rows.find(|row| pdb.cell(STATE_MACHINE, *row, 1) == row_of(kickoff))?;
        Some(token(METHOD, pdb.cell(STATE_MACHINE, row, 0)))
    }

    fn debug_info(&self, method: u32, kind: [u8; 16]) -> Option<&[u8]> {
        let pdb = &self.metadata;
        let rows = 1..=pdb.rows(CUSTOM_DEBUG);
        let mut rows = rows.filter(|row| pdb.coded(CUSTOM_DEBUG, *row, 0) == method);
        rows.find(|row| pdb.guid(CUSTOM_DEBUG, *row, 1) == kind).map(|row| pdb.blob(CUSTOM_DEBUG, row, 2))
    }

    pub fn awaits(&self, method: u32) -> Vec<Await> {
        let mut reader = Reader(self.debug_info(method, ASYNC_STEPPING).unwrap_or_default());
        reader.u32();
        let mut found = Vec::new();
        while !reader.is_empty() {
            let (leaves, resumes) = (reader.u32(), reader.u32());
            found.push(Await { leaves, resumes, method: token(METHOD, reader.compressed()) });
        }
        found
    }

    /// Where the variables that a state machine keeps in fields are in scope,
    /// by the number in the fields' names less one.
    pub fn hoisted(&self, method: u32) -> Vec<(u32, u32)> {
        let mut reader = Reader(self.debug_info(method, HOISTED_SCOPES).unwrap_or_default());
        let mut found = Vec::new();
        while !reader.is_empty() {
            let start = reader.u32();
            found.push((start, start + reader.u32()));
        }
        found
    }
}

/// A path is stored as its parts, which many share.
fn document(pdb: &Metadata, row: u32) -> String {
    let mut reader = Reader(pdb.blob(DOCUMENT, row, 0));
    let separator = reader.u8();
    let mut path = String::new();
    let mut first = true;
    while !reader.is_empty() {
        if !first && separator != 0 {
            path.push(separator as char);
        }
        first = false;
        path.push_str(&String::from_utf8_lossy(pdb.blob_at(reader.compressed())));
    }
    path
}

fn sequence(blob: &[u8], document: u32) -> Vec<Point> {
    let mut reader = Reader(blob);
    reader.compressed();
    let mut document = document;
    if document == 0 {
        document = reader.compressed();
    }
    let mut points: Vec<Point> = Vec::new();
    let (mut line, mut column) = (None, 0);
    let mut offset = 0;
    while !reader.is_empty() {
        let delta = reader.compressed();
        if delta == 0 && !points.is_empty() {
            document = reader.compressed();
            continue;
        }
        offset += delta;
        let lines = reader.compressed();
        let columns = match lines {
            0 => reader.compressed() as i32,
            _ => reader.signed(),
        };
        let mut point = Point { offset, document, line: 0, column: 0, end_line: 0, end_column: 0 };
        if lines != 0 || columns != 0 {
            let start = match line {
                None => (reader.compressed(), reader.compressed()),
                Some(line) => {
                    let line: u32 = line;
                    (line.wrapping_add_signed(reader.signed()), u32::wrapping_add_signed(column, reader.signed()))
                }
            };
            (line, column) = (Some(start.0), start.1);
            (point.line, point.column) = start;
            point.end_line = start.0 + lines;
            point.end_column = start.1.wrapping_add_signed(columns);
        }
        points.push(point);
    }
    points
}
