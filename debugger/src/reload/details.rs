//! What is said about types and members beside their code: modifiers,
//! attributes, parameters, constants. Some of it the runtime takes while the
//! program runs, and for the rest there is a message that names it.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;

use super::{Edit, Side, restart};
use crate::{
    metadata::{Column, Metadata, Reader, columns, row_of, table::*, table_of, token},
    model::{self, Row},
    names::Made,
    units::made::backing,
};

/// Attributes that the runtime only looks at when it loads something.
const AT_LOAD: [&str; 3] = [
    "System.ThreadStaticAttribute",
    "System.Runtime.CompilerServices.InlineArrayAttribute",
    "System.Runtime.InteropServices.UnmanagedCallersOnlyAttribute",
];

/// A method that the runtime itself can suspend.
const ASYNC: u32 = 0x2000;

/// What a type or member is called in a message: a property for its parts,
/// and for a lambda the method it is in.
pub(super) fn called(meta: &Metadata, of: u32) -> String {
    let (owner, name) = match table_of(of) {
        METHOD => (meta.owner_of_method(of), meta.method_name(of)),
        FIELD => (meta.owner_of_field(of), meta.field_name(of)),
        PARAM => {
            let methods = 1..=meta.rows(METHOD);
            let found = methods.map(|row| token(METHOD, row)).find(|m| meta.parameter_rows(*m).any(|p| p == row_of(of)));
            return found.map_or(String::new(), |method| called(meta, method));
        }
        PROPERTY | EVENT => return meta.string(table_of(of), row_of(of), 1).to_string(),
        TYPE_DEF => {
            return match Made::read(meta.string(TYPE_DEF, row_of(of), 1)).and(meta.outer(of)) {
                Some(outer) => called(meta, outer),
                None => meta.type_name(of).replace('+', "."),
            };
        }
        _ => return "the assembly".into(),
    };
    let is_special = table_of(of) == METHOD && meta.method_flags(of) & 0x800 != 0;
    let accessor = || ["get_", "set_", "add_", "remove_"].iter().find_map(|start| name.strip_prefix(start));
    let made = || Made::read(name).map(|made| made.of).filter(|of| !of.is_empty());
    let owner = called(meta, owner);
    match name {
        ".ctor" | ".cctor" => format!("the constructor of {owner}"),
        _ => match backing(name).or(accessor().filter(|_| is_special)) {
            Some(property) => format!("{owner}.{property}"),
            None => format!("{owner}.{}", made().unwrap_or(name.to_string())),
        },
    }
}

fn is_made(meta: &Metadata, of: u32) -> bool {
    let within = match table_of(of) {
        METHOD if meta.method_name(of).starts_with('<') => return true,
        FIELD if meta.field_name(of).starts_with('<') => return true,
        METHOD => meta.owner_of_method(of),
        FIELD => meta.owner_of_field(of),
        _ => of,
    };
    meta.string(TYPE_DEF, row_of(within), 1).starts_with('<')
}

/// The row that a row of a table belongs to.
fn owner(meta: &Metadata, table: u8, row: u32, column: usize) -> u32 {
    match columns(table)[column] {
        Column::Row(to) => token(to, meta.cell(table, row, column)),
        _ => meta.coded(table, row, column),
    }
}

impl Side<'_> {
    /// What the rows of a table say about each of their owners.
    fn said(&self, table: u8, column: usize) -> HashMap<u32, Vec<String>> {
        let meta = self.meta;
        let mut said: HashMap<u32, Vec<String>> = HashMap::new();
        for row in 1..=meta.rows(table) {
            let mut text = String::new();
            for (at, kind) in columns(table).iter().enumerate().filter(|(at, _)| *at != column) {
                text += &match kind {
                    Column::Str => meta.string(table, row, at).to_string(),
                    Column::Blob => format!("{:?}", meta.blob(table, row, at)),
                    Column::Row(MODULE_REF) => meta.string(MODULE_REF, meta.cell(table, row, at), 0).to_string(),
                    _ => meta.cell(table, row, at).to_string(),
                };
                text.push(' ');
            }
            said.entry(owner(meta, table, row, column)).or_default().push(text);
        }
        said
    }

    /// The type parameters of types and methods, with what they have to be.
    fn type_parameters(&self) -> HashMap<u32, Vec<String>> {
        let meta = self.meta;
        let mut limits: HashMap<u32, Vec<String>> = HashMap::new();
        for row in 1..=meta.rows(GENERIC_CONSTRAINT) {
            let of = self.type_text(meta.coded(GENERIC_CONSTRAINT, row, 1));
            limits.entry(meta.cell(GENERIC_CONSTRAINT, row, 0)).or_default().push(of);
        }
        let mut all: HashMap<u32, Vec<String>> = HashMap::new();
        for row in 1..=meta.rows(GENERIC_PARAM) {
            let mut limits = limits.remove(&row).unwrap_or_default();
            limits.sort();
            let (number, flags) = (meta.cell(GENERIC_PARAM, row, 0), meta.cell(GENERIC_PARAM, row, 1));
            all.entry(meta.coded(GENERIC_PARAM, row, 2)).or_default().push(format!("{number} {flags} {limits:?}"));
        }
        all.values_mut().for_each(|all| all.sort());
        all
    }
}

impl Edit<'_> {
    pub(super) fn can(&self, what: &str) -> bool {
        self.program.allowed.split_whitespace().any(|known| known == what)
    }

    /// Whether the runtime of this program can do something.
    pub(super) fn needs(&self, what: &str, doing: impl FnOnce() -> String) -> Result<()> {
        if self.can(what) { Ok(()) } else { restart(doing()) }
    }

    /// Types, methods and fields of the source that were there before, by
    /// the new version's tokens.
    fn kept(&self, table: u8) -> Vec<(u32, u32)> {
        let all = (1..=self.new.meta.rows(table)).map(|row| token(table, row));
        let kept = all.filter(|from| !is_made(self.new.meta, *from)).map(|from| (from, self.map[&from]));
        kept.filter(|(_, of)| !self.added.contains(of)).collect()
    }

    /// Finds what the runtime cannot change in what is there.
    pub(super) fn modifiers(&self) -> Result<()> {
        let (new, was) = (self.new.meta, self.was.meta);
        // Whether something runs early, and has security, says no modifier.
        const FLAGS: [(u8, usize, u32); 3] =
            [(TYPE_DEF, 0, !0x0014_0000), (METHOD, 2, 0xFFFF & !0x4000), (FIELD, 0, 0x77)];
        for (table, column, mask) in FLAGS {
            for (from, of) in self.kept(table) {
                let differ = new.cell(table, row_of(from), column) ^ was.cell(table, row_of(of), column);
                if differ & mask != 0 {
                    return restart(format!("changing the modifiers of {}", called(new, from)));
                }
            }
        }
        for (from, of) in self.kept(METHOD) {
            let (now, before) = (new.cell(METHOD, row_of(from), 1), was.cell(METHOD, row_of(of), 1));
            match now ^ before {
                0 => {}
                differ if differ & ASYNC != 0 => {
                    let how = if now & ASYNC != 0 { "async" } else { "not async any more" };
                    return restart(format!("making {} {how}", called(new, from)));
                }
                _ => return restart(format!("changing how {} is compiled", called(new, from))),
            }
        }
        let (now, before) = (self.new.type_parameters(), self.was.type_parameters());
        for (from, of) in [TYPE_DEF, METHOD].into_iter().flat_map(|table| self.kept(table)) {
            if now.get(&from) != before.get(&of) {
                return restart(format!("changing the type parameters of {}", called(new, from)));
            }
        }
        const NATIVE: [(u8, usize, &str); 5] = [
            (CLASS_LAYOUT, 2, "the layout"),
            (FIELD_LAYOUT, 1, "the place"),
            (FIELD_MARSHAL, 0, "the native form"),
            (IMPL_MAP, 1, "the native function"),
            (DECL_SECURITY, 1, "the permissions"),
        ];
        for (table, column, what) in NATIVE {
            let (now, before) = (self.new.said(table, column), self.was.said(table, column));
            for (from, of) in [TYPE_DEF, METHOD, FIELD].into_iter().flat_map(|table| self.kept(table)) {
                if now.get(&from) != before.get(&of) {
                    return restart(format!("changing {what} of {}", called(new, from)));
                }
            }
        }
        Ok(())
    }

    /// A lambda has a name of its own, so one that waits is another one.
    pub(super) fn is_async(side: &Side, method: u32) -> bool {
        side.meta.cell(METHOD, row_of(method), 1) & ASYNC != 0
    }

    fn put(&mut self, of: u32, cells: Row, about: u32) {
        self.model.tables[table_of(of) as usize][row_of(of) as usize - 1] = cells.clone();
        self.changes.push((of, cells));
        self.described.insert(about);
    }

    /// Parameters are found by their places.
    pub(super) fn parameters(&mut self) -> Result<()> {
        let new = self.new.meta;
        for method in (1..=new.rows(METHOD)).map(|row| token(METHOD, row)) {
            let of = self.map[&method];
            let before = self.model.members.get(&(PARAM, row_of(of))).cloned().unwrap_or_default();
            for param in new.parameter_rows(method) {
                let place = new.cell(PARAM, param, 1);
                let old = before.iter().find(|row| self.model.tables[PARAM as usize][**row as usize - 1][1] == place);
                if let Some(old) = old.copied() {
                    self.map.insert(token(PARAM, param), token(PARAM, old));
                    let cells = self.row(PARAM, param)?;
                    let same = self.model.tables[PARAM as usize][old as usize - 1] == cells;
                    // Only what looks at the program from inside sees it.
                    if !same && self.can("UpdateParameters") {
                        self.put(token(PARAM, old), cells, of);
                    }
                    continue;
                }
                if !self.added.contains(&of) && !self.can("UpdateParameters") {
                    continue;
                }
                let cells = self.row(PARAM, param)?;
                let at = self.add(PARAM, cells, token(PARAM, param));
                self.model.members.entry((PARAM, row_of(of))).or_default().push(row_of(at));
                self.described.extend((!self.added.contains(&of)).then_some(of));
            }
        }
        Ok(())
    }

    /// The attributes and constants of what was there before.
    pub(super) fn descriptions(&mut self) -> Result<()> {
        for (table, column) in [(CONSTANT, 1), (CUSTOM_ATTRIBUTE, 0)] {
            self.descriptions_in(table, column)?;
        }
        Ok(())
    }

    fn descriptions_in(&mut self, table: u8, column: usize) -> Result<()> {
        const HAVE: [u8; 7] = [TYPE_DEF, METHOD, FIELD, PARAM, PROPERTY, EVENT, ASSEMBLY];
        let (new, was) = (self.new.meta, self.was.meta);
        // By owner: the new rows, and the rows there are.
        let mut all: BTreeMap<u32, (Vec<Row>, Vec<(u32, Row)>)> = BTreeMap::new();
        let mut names = HashMap::new();
        for row in 1..=new.rows(table) {
            let from = owner(new, table, row, column);
            let of = if table_of(from) == ASSEMBLY { Some(from) } else { self.map.get(&from).copied() };
            let Some(of) = of.filter(|of| HAVE.contains(&table_of(*of)) && !self.added.contains(of)) else { continue };
            if table_of(of) == ASSEMBLY && is_about_the_build(new, row) {
                continue;
            }
            names.insert(of, from);
            let cells = self.row(table, row)?;
            all.entry(of).or_default().0.push(cells);
        }
        let mut known: HashSet<u32> = self.map.values().copied().filter(|of| !self.added.contains(of)).collect();
        known.insert(token(ASSEMBLY, 1));
        for row in 1..=was.rows(table) {
            let of = owner(was, table, row, column);
            if !known.contains(&of) || !HAVE.contains(&table_of(of)) {
                continue;
            }
            if table_of(of) == ASSEMBLY && is_about_the_build(was, row) {
                continue;
            }
            let mut cells = self.model.tables[table as usize][row as usize - 1].clone();
            cells[2] = self.model.blob(was.blob(table, row, 2));
            all.entry(of).or_default().1.push((row, cells));
        }
        for (of, (mut coming, mut there)) in all {
            coming.retain(|cells| match there.iter().position(|(_, other)| other == cells) {
                Some(at) => {
                    there.remove(at);
                    false
                }
                None => true,
            });
            if coming.is_empty() && there.is_empty() {
                continue;
            }
            let name = || names.get(&of).map_or_else(|| called(was, of), |from| called(new, *from));
            if table == CONSTANT && table_of(of) == FIELD && is_seen_outside(was, of) {
                return restart(format!("changing the value of {}, which other assemblies have copied,", name()));
            }
            if table == CUSTOM_ATTRIBUTE {
                self.needs("ChangeCustomAttributes", || format!("changing the attributes of {}", name()))?;
                let kinds = coming.iter().chain(there.iter().map(|(_, cells)| cells));
                if let Some(kind) = kinds.map(|cells| self.attribute_name(cells[1])).find(|k| AT_LOAD.contains(&&**k)) {
                    let short = kind.rsplit('.').next().unwrap_or(&kind).trim_end_matches("Attribute");
                    return restart(format!("changing [{short}] of {}", name()));
                }
            }
            let about = match table_of(of) {
                PARAM => self.model.parents(PARAM).get(&row_of(of)).map_or(of, |row| token(METHOD, *row)),
                _ => of,
            };
            let mut there = there.into_iter();
            for cells in coming {
                match there.next() {
                    Some((row, _)) => self.put(token(table, row), cells, about),
                    None => {
                        self.model.add(table, cells);
                        self.described.insert(about);
                    }
                }
            }
            // One that belongs to nothing is gone.
            for (row, _) in there {
                let gone = if table == CONSTANT { vec![0x12, 0, 0] } else { vec![0, 3, 0] };
                self.put(token(table, row), gone, about);
            }
        }
        Ok(())
    }

    /// The type of an attribute, by the cell that says how it is made.
    fn attribute_name(&self, cell: u32) -> String {
        let row = (cell >> 3) as usize;
        if row == 0 || cell & 7 != 3 {
            return String::new();
        }
        let parent = self.model.tables[MEMBER_REF as usize][row - 1][0];
        if parent & 7 != 1 {
            return String::new();
        }
        let of = token(TYPE_REF, parent >> 3);
        format!("{}.{}", self.name_of(TYPE_REF, of, 2), self.name_of(TYPE_REF, of, 1))
    }

    /// An attribute that names a made type gets the name it has here.
    pub(super) fn attribute(&mut self, row: u32, cells: &mut Row) {
        let new = self.new.meta;
        let constructor = new.coded(CUSTOM_ATTRIBUTE, row, 1);
        let is_it = table_of(constructor) == MEMBER_REF
            && new.type_name(new.coded(MEMBER_REF, row_of(constructor), 0)).ends_with("StateMachineAttribute");
        if !is_it {
            return;
        }
        let mut reader = Reader(new.blob(CUSTOM_ATTRIBUTE, row, 2));
        reader.u16();
        let Some(name) = reader.text() else { return };
        let Some(of) = new.find_type(&name).and_then(|from| self.path(from)) else { return };
        let mut blob = vec![1, 0];
        model::compress(of.len() as u32, &mut blob);
        blob.extend(of.as_bytes());
        blob.extend(reader.0);
        cells[2] = self.model.blob(&blob);
    }

    /// The name of a type with those around it, as the program has it.
    fn path(&self, from: u32) -> Option<String> {
        let of = *self.map.get(&from)?;
        let name = self.name_of(TYPE_DEF, of, 1);
        if let Some(outer) = self.new.meta.outer(from) {
            return Some(format!("{}+{name}", self.path(outer)?));
        }
        let space = self.name_of(TYPE_DEF, of, 2);
        Some(if space.is_empty() { name } else { format!("{space}.{name}") })
    }
}

/// Whether code of other assemblies can use a type or field.
fn is_seen_outside(meta: &Metadata, of: u32) -> bool {
    match table_of(of) {
        FIELD => matches!(meta.field_flags(of) & 7, 4..=6) && is_seen_outside(meta, meta.owner_of_field(of)),
        _ => match (meta.type_flags(of) & 7, meta.outer(of)) {
            (2 | 4 | 7, Some(outer)) => is_seen_outside(meta, outer),
            (access, _) => access == 1,
        },
    }
}

/// Versions and the like, which another build changes by itself.
fn is_about_the_build(meta: &Metadata, row: u32) -> bool {
    let constructor = meta.coded(CUSTOM_ATTRIBUTE, row, 1);
    table_of(constructor) == MEMBER_REF
        && meta.type_name(meta.coded(MEMBER_REF, row_of(constructor), 0)).starts_with("System.Reflection.Assembly")
}

/// Whether a type or a method, or the type around it, has type parameters.
pub(super) fn is_generic(meta: &Metadata, of: u32) -> bool {
    match table_of(of) {
        METHOD => meta.blob(METHOD, row_of(of), 4).first().is_some_and(|kind| kind & 0x10 != 0)
            || is_generic(meta, meta.owner_of_method(of)),
        FIELD => is_generic(meta, meta.owner_of_field(of)),
        _ => (1..=meta.rows(GENERIC_PARAM)).any(|row| meta.coded(GENERIC_PARAM, row, 2) == of),
    }
}

/// What a runtime can change that does not say so.
pub const USUAL: &str = "Baseline AddMethodToExistingType AddStaticFieldToExistingType \
    AddInstanceFieldToExistingType NewTypeDefinition ChangeCustomAttributes";

/// What the runtime with this core library says it can change.
pub fn allowed(meta: &Metadata, image: &crate::metadata::Image) -> Option<String> {
    let of = meta.find_type("System.Reflection.Metadata.MetadataUpdater")?;
    let method = meta.methods(of).find(|method| meta.method_name(*method) == "GetCapabilities")?;
    let code = crate::body::code_or_none(image.whole_body(meta, method).0);
    let texts = crate::il::instructions(code).into_iter().filter(|found| found.code == 0x72);
    let mut texts = texts.filter_map(|found| found.token(code)).map(|of| {
        let units = meta.user_string(row_of(of)).chunks_exact(2).map(|unit| u16::from_le_bytes([unit[0], unit[1]]));
        String::from_utf16_lossy(&units.collect::<Vec<_>>())
    });
    texts.find(|text| text.starts_with("Baseline"))
}

