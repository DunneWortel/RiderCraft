//! Reads portable PDBs: which code belongs to which line, and what the
//! variables are called.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};

use crate::{
    metadata::{Image, Metadata, Reader, Sig, Symbols, row_of, table::*, token},
    model::type_token,
    units::{prim, size_of},
};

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
const TUPLE_NAMES: [u8; 16] =
    [0x71, 0xDF, 0x9F, 0xED, 0x79, 0x88, 0x47, 0x47, 0x8E, 0xD3, 0xFE, 0x5E, 0xDE, 0x3C, 0xE7, 0x10];
const HOISTED_SCOPES: [u8; 16] =
    [0x1E, 0xA6, 0xA9, 0x6D, 0xC7, 0xF8, 0x74, 0x48, 0xBE, 0x62, 0x68, 0xBC, 0x56, 0x30, 0xDF, 0x71];

/// What the variables of a method are for that have no name.
const SLOTS: [u8; 16] =
    [0xA8, 0x52, 0x5F, 0x75, 0xC5, 0x91, 0xBE, 0x45, 0xB4, 0xB8, 0x20, 0x95, 0x71, 0xE5, 0x52, 0xBD];

/// How a program that was changed while it ran calls what its newest PDB is
/// about.
#[derive(Default)]
pub struct View {
    /// The tokens in the program, by those in the PDB.
    pub tokens: HashMap<u32, u32>,
    /// The methods the other way round.
    pub methods: HashMap<u32, u32>,
    /// By the program's method: where each instruction is, by where it is
    /// for the PDB, if that differs.
    pub offsets: HashMap<u32, Vec<(u32, u32)>>,
    /// The variables of a method, by their numbers in the PDB.
    pub slots: HashMap<u32, Vec<u32>>,
    /// The numbers in the names of the fields that keep variables.
    pub hoisted: HashMap<u32, Vec<(u32, u32)>>,
}

impl View {
    fn offset(&self, method: u32, offset: u32) -> u32 {
        self.offsets.get(&method).map_or(offset, |offsets| moved(offsets, offset))
    }
}

/// Where an offset is after instructions have moved.
pub fn moved(offsets: &[(u32, u32)], offset: u32) -> u32 {
    match offsets.partition_point(|(from, _)| *from <= offset).checked_sub(1) {
        Some(at) => offsets[at].1 + (offset - offsets[at].0),
        None => offset,
    }
}

/// The file and the line, from 1, where a method of an assembly starts.
pub fn source(assembly: &Path, method: u32) -> Option<(PathBuf, u32)> {
    let data = std::fs::read(assembly).ok()?;
    let (pdb, _) = Pdb::find(assembly, &Image::parse(&data, false).ok()?.symbols())?;
    let first = pdb.line_at(method, 0)?;
    Some((pdb.document(first.document)?.to_path_buf(), first.line))
}

pub struct Pdb {
    metadata: Metadata,
    pub documents: Vec<PathBuf>,
    /// The methods with code of a document.
    by_document: HashMap<u32, Vec<u32>>,
    points: HashMap<u32, Vec<Point>>,
    view: Option<View>,
}

impl Pdb {
    /// The symbols of an assembly: inside it, beside it, or where it was built.
    ///
    /// Also says which file that is.
    pub fn find(assembly: &Path, symbols: &Symbols) -> Option<(Self, PathBuf)> {
        if let Some(embedded) = &symbols.embedded {
            return Some((Self::parse(embedded.clone()).ok()?, assembly.into()));
        }
        let named = symbols.path.rsplit(['/', '\\']).next().filter(|name| !name.is_empty());
        let beside = named.map(|name| assembly.with_file_name(name));
        let places = [beside, Some(assembly.with_extension("pdb")), Some(PathBuf::from(&symbols.path))];
        places.into_iter().flatten().find_map(|path| Some((Self::read(&path, symbols).ok()?, path)))
    }

    /// The symbols in a file, if they belong to the assembly that says `symbols`.
    pub fn read(path: &Path, symbols: &Symbols) -> Result<Self> {
        let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let pdb = Self::parse(data)?;
        ensure!(pdb.metadata.pdb_id() == symbols.id, "{} belongs to another build", path.display());
        Ok(pdb)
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
        Ok(Self { metadata, documents, by_document, points, view: None })
    }

    /// Answers for the program's tokens and offsets from now on.
    pub fn seen_as(mut self, view: View) -> Self {
        let method = |method: &u32| view.tokens.get(method).copied();
        let points = self.points.into_iter().filter_map(|(of, mut points)| {
            let of = method(&of)?;
            points.iter_mut().for_each(|point| point.offset = view.offset(of, point.offset));
            Some((of, points))
        });
        self.points = points.collect();
        for methods in self.by_document.values_mut() {
            *methods = methods.iter().filter_map(method).collect();
        }
        self.view = Some(view);
        self
    }

    /// The row the PDB has for a method.
    fn row(&self, method: u32) -> u32 {
        row_of(match &self.view {
            Some(view) => view.methods.get(&method).copied().unwrap_or(0),
            None => method,
        })
    }

    /// The program's token for one of the PDB.
    fn token(&self, of: u32) -> u32 {
        match &self.view {
            Some(view) => view.tokens.get(&of).copied().unwrap_or(0),
            None => of,
        }
    }

    fn offset(&self, method: u32, offset: u32) -> u32 {
        self.view.as_ref().map_or(offset, |view| view.offset(method, offset))
    }

    /// All types it mentions, as it calls them itself.
    pub fn types(&self) -> Vec<u32> {
        let pdb = &self.metadata;
        let mut found = Vec::new();
        for row in 1..=pdb.rows(LOCAL_CONSTANT) {
            let mut reader = Reader(pdb.blob(LOCAL_CONSTANT, row, 1));
            let kind = Sig::read(&mut reader);
            found.extend(kind.tokens());
            found.extend(enum_of(&kind, &mut reader));
        }
        for row in 1..=pdb.rows(IMPORT_SCOPE) {
            found.extend(self.read_imports(row).iter().filter_map(|import| match import {
                Import::Type(of) | Import::TypeAlias(_, of) => Some(*of),
                _ => None,
            }));
        }
        found
    }

    /// What tells the variables of a method apart, by their number: a name,
    /// or what the compiler needs them for.
    pub fn slot_names(&self, method: u32) -> HashMap<u32, String> {
        let pdb = &self.metadata;
        let mut found = HashMap::new();
        let mut reader = Reader(self.debug_info(method, SLOTS).unwrap_or_default());
        if reader.0.first() == Some(&0xFF) {
            reader.u8();
            reader.compressed();
        }
        let mut slot = 0;
        while !reader.is_empty() {
            let kind = reader.u8();
            if kind != 0 {
                reader.compressed();
                if kind & 0x80 != 0 {
                    reader.compressed();
                }
                found.insert(slot, format!("#{}", kind & 0x3F));
            }
            slot += 1;
        }
        for scope in self.scopes_of(method) {
            for row in self.owned(scope, 2, LOCAL_VARIABLE) {
                found.insert(pdb.cell(LOCAL_VARIABLE, row, 1), pdb.string(LOCAL_VARIABLE, row, 2).to_string());
            }
        }
        found
    }

    pub fn document(&self, document: u32) -> Option<&Path> {
        self.documents.get((document as usize).checked_sub(1)?).map(|path| &**path)
    }

    /// The methods it knows the lines of.
    pub fn methods(&self) -> impl Iterator<Item = u32> {
        self.points.keys().copied()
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

    /// The local scopes of a method, sorted by where they start.
    fn scopes_of(&self, method: u32) -> std::ops::Range<u32> {
        let (pdb, method) = (&self.metadata, self.row(method));
        let rows = pdb.rows(LOCAL_SCOPE);
        let first = |wanted: u32| {
            let (mut low, mut high) = (1, rows + 1);
            while low < high {
                let middle = (low + high) / 2;
                match pdb.cell(LOCAL_SCOPE, middle, 0) < wanted {
                    true => low = middle + 1,
                    false => high = middle,
                }
            }
            low
        };
        first(method)..first(method + 1)
    }

    /// The local scopes around an offset, innermost first.
    fn scopes(&self, method: u32, offset: u32) -> Vec<u32> {
        let pdb = &self.metadata;
        let around = |row: &u32| {
            let start = pdb.cell(LOCAL_SCOPE, *row, 4);
            let end = start + pdb.cell(LOCAL_SCOPE, *row, 5);
            offset >= self.offset(method, start) && offset < self.offset(method, end)
        };
        self.scopes_of(method).rev().filter(around).collect()
    }

    /// The variables in scope, innermost first.
    pub fn locals(&self, method: u32, offset: u32) -> Vec<Local> {
        let pdb = &self.metadata;
        let mut found = Vec::new();
        for scope in self.scopes(method, offset) {
            for row in self.owned(scope, 2, LOCAL_VARIABLE) {
                if pdb.cell(LOCAL_VARIABLE, row, 0) & 1 == 0 {
                    let name = pdb.string(LOCAL_VARIABLE, row, 2).to_string();
                    let slot = pdb.cell(LOCAL_VARIABLE, row, 1);
                    let slots = self.view.as_ref().and_then(|view| view.slots.get(&method));
                    let slot = slots.and_then(|slots| slots.get(slot as usize)).copied().unwrap_or(slot);
                    found.push(Local { name, slot });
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
                let mut value = reader.0.to_vec();
                if let Some(of) = enum_of(&kind, &mut reader) {
                    let Sig::Prim(size) = kind else { continue };
                    value.truncate(size_of(size));
                    type_token(self.token(of), &mut value);
                }
                let name = pdb.string(LOCAL_CONSTANT, row, 0).to_string();
                found.push(Constant { name, kind: kind.with(&|of| self.token(of)), value });
            }
        }
        found
    }

    /// What the parts of the tuples in variables are called, by variable.
    pub fn tuple_names(&self, method: u32, offset: u32) -> Vec<(String, Vec<Option<String>>)> {
        let pdb = &self.metadata;
        let mut found = Vec::new();
        for scope in self.scopes(method, offset) {
            for row in self.owned(scope, 2, LOCAL_VARIABLE) {
                let Some(names) = self.info_of(token(LOCAL_VARIABLE, row), TUPLE_NAMES) else { continue };
                let names = names.strip_suffix(&[0]).unwrap_or(names).split(|byte| *byte == 0);
                let names = names.map(|name| Some(String::from_utf8_lossy(name).into_owned()));
                let names = names.map(|name| name.filter(|name| !name.is_empty())).collect();
                found.push((pdb.string(LOCAL_VARIABLE, row, 2).to_string(), names));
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
        let scope = self.scopes_of(method).next();
        let mut import = scope.map_or(0, |scope| pdb.cell(LOCAL_SCOPE, scope, 1));
        let mut found = Vec::new();
        while import != 0 {
            found.extend(self.read_imports(import).into_iter().map(|found| match found {
                Import::Type(of) => Import::Type(self.token(of)),
                Import::TypeAlias(name, of) => Import::TypeAlias(name, self.token(of)),
                other => other,
            }));
            import = pdb.cell(IMPORT_SCOPE, import, 0);
        }
        found
    }

    fn read_imports(&self, import: u32) -> Vec<Import> {
        let pdb = &self.metadata;
        let mut found = Vec::new();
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
        found
    }

    /// The method a state machine's `MoveNext` was made from.
    pub fn kickoff(&self, method: u32) -> Option<u32> {
        let pdb = &self.metadata;
        let mut rows = 1..=pdb.rows(STATE_MACHINE);
        let row = rows.find(|row| pdb.cell(STATE_MACHINE, *row, 0) == self.row(method))?;
        Some(self.token(token(METHOD, pdb.cell(STATE_MACHINE, row, 1))))
    }

    /// The method with the code of one that only starts a state machine.
    pub fn machine_code(&self, kickoff: u32) -> Option<u32> {
        let pdb = &self.metadata;
        let mut rows = 1..=pdb.rows(STATE_MACHINE);
        let row = rows.find(|row| pdb.cell(STATE_MACHINE, *row, 1) == self.row(kickoff))?;
        Some(self.token(token(METHOD, pdb.cell(STATE_MACHINE, row, 0))))
    }

    fn debug_info(&self, method: u32, kind: [u8; 16]) -> Option<&[u8]> {
        self.info_of(token(METHOD, self.row(method)), kind)
    }

    fn info_of(&self, of: u32, kind: [u8; 16]) -> Option<&[u8]> {
        let pdb = &self.metadata;
        let rows = 1..=pdb.rows(CUSTOM_DEBUG);
        let mut rows = rows.filter(|row| pdb.coded(CUSTOM_DEBUG, *row, 0) == of);
        rows.find(|row| pdb.guid(CUSTOM_DEBUG, *row, 1) == kind).map(|row| pdb.blob(CUSTOM_DEBUG, row, 2))
    }

    pub fn awaits(&self, method: u32) -> Vec<Await> {
        let mut reader = Reader(self.debug_info(method, ASYNC_STEPPING).unwrap_or_default());
        reader.u32();
        let mut found = Vec::new();
        while !reader.is_empty() {
            let (leaves, resumes) = (reader.u32(), reader.u32());
            let code = self.token(token(METHOD, reader.compressed()));
            let (leaves, resumes) = (self.offset(method, leaves), self.offset(code, resumes));
            found.push(Await { leaves, resumes, method: code });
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
            let end = start + reader.u32();
            found.push((self.offset(method, start), self.offset(method, end)));
        }
        if let Some(numbers) = self.view.as_ref().and_then(|view| view.hoisted.get(&method)) {
            let before = std::mem::take(&mut found);
            for (from, to) in numbers {
                let scope = before.get(*from as usize - 1).copied().unwrap_or_default();
                found.resize(found.len().max(*to as usize), (0, 0));
                found[*to as usize - 1] = scope;
            }
        }
        found
    }
}

/// The enum that a constant's number belongs to.
fn enum_of(kind: &Sig, value: &mut Reader) -> Option<u32> {
    let Sig::Prim(kind) = kind else { return None };
    if matches!(*kind, prim::STRING | prim::OBJECT) {
        return None;
    }
    value.bytes(size_of(*kind));
    (!value.is_empty()).then(|| value.type_token())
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
