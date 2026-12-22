//! The loaded assemblies, and the types in them.

use std::{
    cell::{OnceCell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context as _, Result, bail, ensure};

use crate::{
    body::{self, Header},
    com::{self, Interface as _},
    engine::Spot,
    metadata::{Image, Metadata, Reader, Sig, Signature, row_of, table::*, table_of},
    pdb::{Pdb, Point},
    reload::{Bodies, Slots, Update},
};

pub mod prim {
    pub const VOID: u8 = 0x01;
    pub const BOOL: u8 = 0x02;
    pub const CHAR: u8 = 0x03;
    pub const I1: u8 = 0x04;
    pub const U1: u8 = 0x05;
    pub const I2: u8 = 0x06;
    pub const U2: u8 = 0x07;
    pub const I4: u8 = 0x08;
    pub const U4: u8 = 0x09;
    pub const I8: u8 = 0x0A;
    pub const U8: u8 = 0x0B;
    pub const R4: u8 = 0x0C;
    pub const R8: u8 = 0x0D;
    pub const STRING: u8 = 0x0E;
    pub const INTPTR: u8 = 0x18;
    pub const UINTPTR: u8 = 0x19;
    pub const OBJECT: u8 = 0x1C;
}
use prim::*;

const PRIMS: [(u8, &str, &str); 18] = [
    (VOID, "void", "System.Void"),
    (BOOL, "bool", "System.Boolean"),
    (CHAR, "char", "System.Char"),
    (I1, "sbyte", "System.SByte"),
    (U1, "byte", "System.Byte"),
    (I2, "short", "System.Int16"),
    (U2, "ushort", "System.UInt16"),
    (I4, "int", "System.Int32"),
    (U4, "uint", "System.UInt32"),
    (I8, "long", "System.Int64"),
    (U8, "ulong", "System.UInt64"),
    (R4, "float", "System.Single"),
    (R8, "double", "System.Double"),
    (STRING, "string", "System.String"),
    (0x16, "System.TypedReference", "System.TypedReference"),
    (INTPTR, "nint", "System.IntPtr"),
    (UINTPTR, "nuint", "System.UIntPtr"),
    (OBJECT, "object", "System.Object"),
];

/// The type a C# keyword stands for.
pub fn keyword(name: &str) -> Option<Ty> {
    PRIMS.iter().find(|(_, short, _)| *short == name).map(|(kind, ..)| Ty::Prim(*kind))
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Prim(u8),
    Class {
        unit: usize,
        token: u32,
        value: bool,
        args: Vec<Ty>,
    },
    /// Rank 0 is `T[]`.
    Array(Box<Ty>, u32),
    Ref(Box<Ty>),
    Pointer(Box<Ty>),
    Var(u32),
    MVar(u32),
    Function,
    /// In an assembly that is not loaded.
    Missing(String),
}

impl Ty {
    pub fn is_value(&self) -> bool {
        match self {
            Ty::Prim(kind) => !matches!(*kind, STRING | OBJECT),
            Ty::Class { value, .. } => *value,
            Ty::Pointer(_) | Ty::Function => true,
            _ => false,
        }
    }

    pub fn args(&self) -> &[Ty] {
        match self {
            Ty::Class { args, .. } => args,
            _ => &[],
        }
    }

    /// Puts types in the place of type parameters.
    pub fn with(&self, class: &[Ty], method: &[Ty]) -> Ty {
        match self {
            Ty::Var(at) => class.get(*at as usize).unwrap_or(self).clone(),
            Ty::MVar(at) => method.get(*at as usize).unwrap_or(self).clone(),
            Ty::Class { unit, token, value, args } => Ty::Class {
                unit: *unit,
                token: *token,
                value: *value,
                args: args.iter().map(|arg| arg.with(class, method)).collect(),
            },
            Ty::Array(of, rank) => Ty::Array(Box::new(of.with(class, method)), *rank),
            Ty::Ref(of) => Ty::Ref(Box::new(of.with(class, method))),
            Ty::Pointer(of) => Ty::Pointer(Box::new(of.with(class, method))),
            _ => self.clone(),
        }
    }

    pub fn is_open(&self) -> bool {
        match self {
            Ty::Var(_) | Ty::MVar(_) => true,
            Ty::Class { args, .. } => args.iter().any(Ty::is_open),
            Ty::Array(of, _) | Ty::Ref(of) | Ty::Pointer(of) => of.is_open(),
            _ => false,
        }
    }

    pub fn unref(&self) -> &Ty {
        match self {
            Ty::Ref(of) => of,
            _ => self,
        }
    }
}

/// A loaded module.
#[derive(Clone)]
pub struct Unit {
    pub com: com::Module,
    pub base: u64,
    pub path: PathBuf,
    /// The assembly's name.
    pub name: String,
    /// What is known about the newest code.
    pub pdb: Option<Rc<Pdb>>,
    /// The file that is from.
    pub pdb_path: Option<PathBuf>,
    pub loaded: bool,
    data: Rc<[u8]>,
    metadata: OnceCell<Rc<Metadata>>,
    /// The code that has come instead of that in the file.
    pub bodies: Rc<Bodies>,
    pub slots: Slots,
    /// How often the runtime was given other code.
    pub edits: u32,
    /// The id of the last such edit.
    pub last: [u8; 16],
    /// What was before each edit, for methods that still run old code.
    past: Rc<Vec<Past>>,
}

#[derive(Clone)]
struct Past {
    /// Versions of a method below this one were before the edit.
    version: u32,
    replaced: HashSet<u32>,
    pdb: Option<Rc<Pdb>>,
    bodies: Rc<Bodies>,
    /// Where the statements went.
    moves: HashMap<u32, Vec<(u32, u32)>>,
}

impl Unit {
    pub fn load(module: com::Module, process: &com::Process) -> Result<Self> {
        if module.is_dynamic()? != 0 {
            bail!("made at run time");
        }
        let path = PathBuf::from(module.name()?);
        let base = module.base()?;
        let data = match module.is_in_memory()? {
            0 => std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
            _ => {
                let mut data = vec![0; module.size()? as usize];
                let read = process.read_memory(base, data.len() as u32, data.as_mut_ptr())?;
                data.truncate(read);
                data
            }
        };
        let image = Image::parse(&data, false)?;
        let (pdb, pdb_path) = Pdb::find(&path, &image.symbols()).map(|(pdb, path)| (Rc::new(pdb), path)).unzip();
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let mut unit = Self {
            com: module,
            base,
            path,
            name,
            pdb,
            pdb_path,
            loaded: true,
            data: data.into(),
            metadata: OnceCell::new(),
            bodies: Rc::default(),
            slots: Slots::new(),
            edits: 0,
            last: [0; 16],
            past: Rc::default(),
        };
        if unit.pdb.is_some() || unit.name.contains(['<', ' ']) || unit.name.is_empty() {
            // The file may be called something else than the assembly.
            unit.metadata.set(Rc::new(image_metadata(&unit.data)?)).ok();
            unit.name = unit.meta().string(ASSEMBLY, 1, 7).to_string();
        }
        Ok(unit)
    }

    pub fn meta(&self) -> &Metadata {
        self.metadata.get_or_init(|| {
            let read = image_metadata(&self.data).unwrap_or_else(|error| {
                log::warn!("{}: {error:#}", self.path.display());
                Metadata::empty()
            });
            Rc::new(read)
        })
    }

    /// Whether its sources are on this computer.
    pub fn is_here(&self) -> bool {
        self.pdb.as_ref().is_some_and(|pdb| pdb.documents.iter().any(|path| path.is_file()))
    }

    /// The assembly's version.
    pub fn version(&self) -> String {
        [1, 2, 3, 4].map(|part| self.meta().cell(ASSEMBLY, 1, part).to_string()).join(".")
    }

    pub fn app_domain(&self) -> com::Result<String> {
        self.com.assembly()?.app_domain()?.name()
    }

    /// The module with symbols from a file, or from wherever they are.
    pub fn with_symbols(&self, file: Option<&Path>) -> Result<Self> {
        ensure!(self.past.is_empty(), "{} was changed while it ran", self.name);
        let symbols = self.image().symbols();
        let (pdb, path) = match file {
            Some(file) => (Pdb::read(file, &symbols)?, file.into()),
            None => {
                Pdb::find(&self.path, &symbols).with_context(|| format!("No symbols of {} were found", self.name))?
            }
        };
        Ok(Self { pdb: Some(Rc::new(pdb)), pdb_path: Some(path), ..self.clone() })
    }

    pub fn image(&self) -> Image<'_> {
        Image::parse(&self.data, false).expect("it was read before")
    }

    /// What was before the code that a spot is in was changed, if it was.
    fn past(&self, spot: &Spot) -> Option<&Past> {
        self.past.iter().find(|past| spot.version < past.version && past.replaced.contains(&spot.method))
    }

    pub fn is_old(&self, spot: &Spot) -> bool {
        self.past(spot).is_some()
    }

    /// The statement a spot is at, in the sources as they are now.
    pub fn shown(&self, spot: &Spot) -> Option<(&Path, Point)> {
        let (mut pdb, mut point) = (self.symbols(spot)?, spot.point?);
        if self.is_old(spot)
            && let Some(offset) = self.moved(&Spot { offset: point.offset, ..spot.clone() })
        {
            pdb = self.pdb.as_deref()?;
            point = pdb.line_at(spot.method, offset)?;
        }
        Some((pdb.document(point.document)?, point))
    }

    /// What is known about the code that a spot is in.
    pub fn symbols(&self, spot: &Spot) -> Option<&Pdb> {
        match self.past(spot) {
            Some(past) => past.pdb.as_deref(),
            None => self.pdb.as_deref(),
        }
    }

    /// A method's code with its header.
    pub fn whole_body(&self, spot: &Spot) -> &[u8] {
        let bodies = self.past(spot).map_or(&self.bodies, |past| &past.bodies);
        match bodies.get(&spot.method) {
            Some(body) => body,
            None => self.image().whole_body(self.meta(), spot.method).0,
        }
    }

    /// A method's instructions.
    pub fn code(&self, spot: &Spot) -> &[u8] {
        body::code_or_none(self.whole_body(spot))
    }

    /// The signature of a method's local variables.
    pub fn locals(&self, spot: &Spot) -> &[u8] {
        match row_of(Header::of(self.whole_body(spot)).locals) {
            0 => &[],
            row => self.meta().blob(STANDALONE_SIG, row, 0),
        }
    }

    /// Where a statement of old code is in the newest.
    pub fn moved(&self, spot: &Spot) -> Option<u32> {
        let mut offset = spot.offset;
        let edits = self.past.iter().filter(|past| spot.version < past.version);
        for past in edits.filter(|past| past.replaced.contains(&spot.method)) {
            offset = past.moves.get(&spot.method)?.iter().find(|(from, _)| *from == offset)?.1;
        }
        Some(offset)
    }

    /// The module after an edit.
    pub fn changed(&self, update: Update) -> Self {
        let mut past = self.past.to_vec();
        past.push(Past {
            version: self.edits + 2,
            replaced: update.replaced,
            pdb: self.pdb.clone(),
            bodies: self.bodies.clone(),
            moves: update.moves,
        });
        let is_real = update.whole.is_some();
        let metadata = OnceCell::new();
        if let Some(meta) = update.whole.map(Rc::new).or_else(|| self.metadata.get().cloned()) {
            let _ = metadata.set(meta);
        }
        Self {
            com: self.com.clone(),
            base: self.base,
            path: self.path.clone(),
            name: self.name.clone(),
            pdb: Some(Rc::new(update.pdb)),
            pdb_path: self.pdb_path.clone(),
            loaded: self.loaded,
            data: self.data.clone(),
            metadata,
            bodies: Rc::new(update.bodies),
            slots: update.slots,
            edits: self.edits + is_real as u32,
            last: if is_real { update.id } else { self.last },
            past: Rc::new(past),
        }
    }
}

fn image_metadata(data: &[u8]) -> Result<Metadata> {
    Image::parse(data, false)?.metadata()
}

/// A method of a type whose parameters are known.
#[derive(Clone, Debug)]
pub struct Method {
    pub unit: usize,
    pub token: u32,
    /// The type it is declared in.
    pub owner: Ty,
    pub signature: Rc<Shape>,
}

/// A method's signature with the class's parameters filled in.
#[derive(Debug, PartialEq)]
pub struct Shape {
    pub is_static: bool,
    pub generics: u32,
    pub returns: Ty,
    pub params: Vec<Ty>,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub unit: usize,
    pub token: u32,
    pub owner: Ty,
    pub name: String,
    pub ty: Ty,
    pub flags: u32,
}

impl Field {
    pub fn is_static(&self) -> bool {
        self.flags & 0x10 != 0
    }

    pub fn is_const(&self) -> bool {
        self.flags & 0x40 != 0
    }
}

#[derive(Clone, Debug)]
pub struct Property {
    pub unit: usize,
    pub token: u32,
    pub owner: Ty,
    pub name: String,
    pub getter: Option<Method>,
    pub setter: Option<Method>,
}

#[derive(Default)]
pub struct Units {
    pub all: Vec<Rc<Unit>>,
    resolved: RefCell<HashMap<(usize, u32), Ty>>,
}

impl Units {
    pub fn add(&mut self, unit: Unit) -> usize {
        self.all.push(Rc::new(unit));
        // What was missing may be there now.
        self.resolved.get_mut().retain(|_, ty| !matches!(ty, Ty::Missing(_)));
        self.all.len() - 1
    }

    /// The number stays taken.
    pub fn unload(&mut self, at: usize) {
        let old = &self.all[at];
        let gone = Unit {
            com: old.com.clone(),
            base: 0,
            path: old.path.clone(),
            name: old.name.clone(),
            pdb: None,
            pdb_path: None,
            loaded: false,
            data: old.data.clone(),
            metadata: OnceCell::new(),
            bodies: Rc::default(),
            slots: Slots::new(),
            edits: 0,
            last: [0; 16],
            past: Rc::default(),
        };
        self.all[at] = Rc::new(gone);
        self.forget_types();
    }

    /// Its tokens stay, but types may have come.
    pub fn change(&mut self, at: usize, unit: Unit) {
        self.all[at] = Rc::new(unit);
        self.forget_types();
    }

    pub fn forget_types(&mut self) {
        self.resolved.get_mut().clear();
    }

    pub fn meta(&self, unit: usize) -> &Metadata {
        self.all[unit].meta()
    }

    pub fn by_base(&self, base: u64) -> Option<usize> {
        self.all.iter().rposition(|unit| unit.base == base && unit.loaded)
    }

    pub fn of_module(&self, module: &com::Module) -> Option<usize> {
        self.by_base(module.base().ok()?)
    }

    pub fn core(&self) -> Option<usize> {
        self.all.iter().position(|unit| unit.name == "System.Private.CoreLib")
    }

    // Finding types

    pub fn named(&self, unit: usize, token: u32, args: Vec<Ty>) -> Ty {
        let meta = self.meta(unit);
        if args.is_empty() && Some(unit) == self.core() {
            let row = row_of(token);
            if meta.string(TYPE_DEF, row, 2) == "System" {
                let name = meta.string(TYPE_DEF, row, 1);
                let prim = PRIMS.iter().find(|(.., long)| &long[7..] == name);
                if let Some((kind, ..)) = prim {
                    return Ty::Prim(*kind);
                }
            }
        }
        Ty::Class { unit, token, value: self.is_struct(unit, token), args }
    }

    fn is_struct(&self, unit: usize, of: u32) -> bool {
        let meta = self.meta(unit);
        let base = meta.coded(TYPE_DEF, row_of(of), 3);
        if row_of(base) == 0 {
            return false;
        }
        match meta.type_name(base).as_str() {
            "System.ValueType" => meta.type_name(of) != "System.Enum",
            "System.Enum" => true,
            _ => false,
        }
    }

    /// A type by its full name as in metadata: `System.Collections.Generic.List`1`.
    pub fn find(&self, name: &str) -> Option<(usize, u32)> {
        let core = self.core();
        let mut order: Vec<usize> = (0..self.all.len()).filter(|at| self.all[*at].loaded).collect();
        order.sort_by_key(|at| (Some(*at) != core, self.all[*at].pdb.is_none()));
        order.into_iter().find_map(|unit| Some((unit, self.meta(unit).find_type(name)?)))
    }

    pub fn find_ty(&self, name: &str, args: Vec<Ty>) -> Result<Ty> {
        let (unit, token) = self.find(name).with_context(|| format!("the type {name} is not loaded"))?;
        Ok(self.named(unit, token, args))
    }

    fn resolve_ref(&self, unit: usize, of: u32) -> Ty {
        if let Some(known) = self.resolved.borrow().get(&(unit, of)) {
            return known.clone();
        }
        let meta = self.meta(unit);
        let name = meta.type_name(of);
        let mut scope = of;
        while table_of(scope) == TYPE_REF {
            scope = meta.coded(TYPE_REF, row_of(scope), 0);
        }
        let mut found = None;
        if table_of(scope) == ASSEMBLY_REF {
            let mut assembly = meta.string(ASSEMBLY_REF, row_of(scope), 6).to_string();
            for _ in 0..4 {
                let Some(at) = self.all.iter().rposition(|u| u.loaded && u.name.eq_ignore_ascii_case(&assembly)) else {
                    break;
                };
                if let Some(token) = self.meta(at).find_type(&name) {
                    found = Some((at, token));
                    break;
                }
                match self.meta(at).forwarded(&name) {
                    Some(to) => assembly = to.to_string(),
                    None => break,
                }
            }
        }
        let ty = match found.or_else(|| self.find(&name)) {
            Some((unit, token)) => self.named(unit, token, Vec::new()),
            None => Ty::Missing(name),
        };
        self.resolved.borrow_mut().insert((unit, of), ty.clone());
        ty
    }

    pub fn resolve(&self, unit: usize, sig: &Sig) -> Ty {
        match sig {
            Sig::Prim(kind) => Ty::Prim(*kind),
            Sig::Array(of, rank) => Ty::Array(Box::new(self.resolve(unit, of)), *rank),
            Sig::Ref(of) => Ty::Ref(Box::new(self.resolve(unit, of))),
            Sig::Pointer(of) => Ty::Pointer(Box::new(self.resolve(unit, of))),
            Sig::TypeParameter(at) => Ty::Var(*at),
            Sig::MethodParameter(at) => Ty::MVar(*at),
            Sig::Function => Ty::Function,
            Sig::Named { token, args, .. } => {
                let args: Vec<Ty> = args.iter().map(|arg| self.resolve(unit, arg)).collect();
                match self.resolve_token(unit, *token) {
                    Ty::Class { unit, token, value, .. } => Ty::Class { unit, token, value, args },
                    other => other,
                }
            }
        }
    }

    /// A type definition, reference or specification.
    pub fn resolve_token(&self, unit: usize, of: u32) -> Ty {
        match table_of(of) {
            TYPE_DEF => self.named(unit, of, Vec::new()),
            TYPE_REF => self.resolve_ref(unit, of),
            TYPE_SPEC => {
                let sig = Sig::read(&mut Reader(self.meta(unit).blob(TYPE_SPEC, row_of(of), 0)));
                self.resolve(unit, &sig)
            }
            _ => Ty::Missing(String::new()),
        }
    }

    // What a type is

    /// Where a type is defined. Arrays and simple types have one too.
    pub fn definition(&self, ty: &Ty) -> Option<(usize, u32)> {
        match ty {
            Ty::Class { unit, token, .. } => Some((*unit, *token)),
            Ty::Prim(kind) => {
                let (.., name) = PRIMS.iter().find(|(k, ..)| k == kind)?;
                let core = self.core()?;
                Some((core, self.meta(core).find_type(name)?))
            }
            Ty::Array(..) => {
                let core = self.core()?;
                Some((core, self.meta(core).find_type("System.Array")?))
            }
            _ => None,
        }
    }

    pub fn full_name(&self, ty: &Ty) -> String {
        self.definition(ty).map_or(String::new(), |(unit, token)| self.meta(unit).type_name(token))
    }

    pub fn base(&self, ty: &Ty) -> Option<Ty> {
        if let Ty::Array(..) = ty {
            let (unit, token) = self.definition(ty)?;
            return Some(self.named(unit, token, Vec::new()));
        }
        let (unit, of) = self.definition(ty)?;
        let base = self.meta(unit).coded(TYPE_DEF, row_of(of), 3);
        (row_of(base) != 0).then(|| self.resolve_token(unit, base).with(ty.args(), &[]))
    }

    /// The type itself, then what it derives from.
    pub fn line(&self, ty: &Ty) -> Vec<Ty> {
        let mut line = vec![ty.clone()];
        while line.len() < 100
            && let Some(base) = self.base(&line[line.len() - 1])
        {
            line.push(base);
        }
        line
    }

    /// Every interface a type has, also through others.
    pub fn interfaces(&self, ty: &Ty) -> Vec<Ty> {
        let mut found: Vec<Ty> = Vec::new();
        let mut open = self.line(ty);
        if let Ty::Array(of, 0) = ty {
            for name in ["IList`1", "IReadOnlyList`1"] {
                open.extend(self.find_ty(&format!("System.Collections.Generic.{name}"), vec![(**of).clone()]).ok());
            }
            found.extend(open[2.min(open.len())..].to_vec());
        }
        while let Some(next) = open.pop() {
            let Some((unit, token)) = self.definition(&next) else {
                continue;
            };
            for of in self.meta(unit).interfaces(token) {
                let interface = self.resolve_token(unit, of).with(next.args(), &[]);
                if !found.contains(&interface) {
                    found.push(interface.clone());
                    open.push(interface);
                }
            }
        }
        found
    }

    pub fn is_interface(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Class { unit, token, .. } if self.meta(*unit).is_interface(*token))
    }

    /// Whether a value of one type can be used as the other without a change,
    /// other than putting it in a box.
    pub fn is_a(&self, ty: &Ty, wanted: &Ty) -> bool {
        if ty == wanted || *wanted == Ty::Prim(OBJECT) {
            return true;
        }
        match (ty, wanted) {
            (Ty::Array(of, rank), Ty::Array(to, other)) => rank == other && !of.is_value() && self.is_a(of, to),
            _ if self.is_interface(wanted) => {
                *ty == *wanted || self.interfaces(ty).iter().any(|interface| self.varies(interface, wanted))
            }
            _ => self.line(ty).iter().any(|base| base == wanted || self.varies(base, wanted)),
        }
    }

    /// `IEnumerable<string>` is an `IEnumerable<object>`.
    fn varies(&self, ty: &Ty, wanted: &Ty) -> bool {
        if ty == wanted {
            return true;
        }
        let (Ty::Class { unit, token, args, .. }, Ty::Class { unit: u, token: t, args: wanted, .. }) = (ty, wanted)
        else {
            return false;
        };
        if (unit, token) != (u, t) || args.len() != wanted.len() {
            return false;
        }
        let meta = self.meta(*unit);
        let rows = (1..=meta.rows(GENERIC_PARAM)).filter(|row| meta.coded(GENERIC_PARAM, *row, 2) == *token);
        let kinds: HashMap<u32, u32> =
            rows.map(|row| (meta.cell(GENERIC_PARAM, row, 0), meta.cell(GENERIC_PARAM, row, 1) & 3)).collect();
        args.iter().zip(wanted).enumerate().all(|(at, (arg, wanted))| {
            arg == wanted
                || match kinds.get(&(at as u32)) {
                    Some(1) => !arg.is_value() && self.is_a(arg, wanted),
                    Some(2) => !wanted.is_value() && self.is_a(wanted, arg),
                    _ => false,
                }
        })
    }

    pub fn is_enum(&self, ty: &Ty) -> bool {
        let Ty::Class { unit, token, value: true, .. } = ty else {
            return false;
        };
        let meta = self.meta(*unit);
        meta.type_name(meta.coded(TYPE_DEF, row_of(*token), 3)) == "System.Enum"
    }

    /// The number type of an enum.
    pub fn underlying(&self, ty: &Ty) -> Option<u8> {
        let Ty::Class { unit, token, .. } = ty else {
            return None;
        };
        let meta = self.meta(*unit);
        let field = meta.fields(*token).find(|field| meta.field_flags(*field) & 0x10 == 0)?;
        match meta.field_type(field) {
            Sig::Prim(kind) => Some(kind),
            _ => None,
        }
    }

    pub fn enum_values(&self, ty: &Ty) -> Vec<(String, u64)> {
        let Ty::Class { unit, token, .. } = ty else {
            return Vec::new();
        };
        let meta = self.meta(*unit);
        let constants = meta.fields(*token).filter(|field| meta.field_flags(*field) & 0x40 != 0);
        constants
            .filter_map(|field| {
                let (kind, value) = meta.constant(field)?;
                Some((meta.field_name(field).to_string(), read_bits(kind, value)))
            })
            .collect()
    }

    /// What is in a `T?`.
    pub fn nullable(&self, ty: &Ty) -> Option<Ty> {
        let Ty::Class { value: true, args, .. } = ty else {
            return None;
        };
        (args.len() == 1 && self.full_name(ty) == "System.Nullable`1").then(|| args[0].clone())
    }

    pub fn attributes(&self, ty: &Ty) -> Vec<(String, Vec<u8>)> {
        let Some((unit, token)) = self.definition(ty) else {
            return Vec::new();
        };
        self.meta(unit).attributes(token).into_iter().map(|(name, blob)| (name, blob.to_vec())).collect()
    }

    // Members

    pub fn fields(&self, ty: &Ty) -> Vec<Field> {
        let Some((unit, token)) = self.definition(ty) else {
            return Vec::new();
        };
        let meta = self.meta(unit);
        let field = |field| Field {
            unit,
            token: field,
            owner: ty.clone(),
            name: meta.field_name(field).to_string(),
            ty: self.resolve(unit, &meta.field_type(field)).with(ty.args(), &[]),
            flags: meta.field_flags(field),
        };
        meta.fields(token).map(field).collect()
    }

    pub fn method(&self, ty: &Ty, unit: usize, token: u32) -> Method {
        let meta = self.meta(unit);
        let Signature { generics, returns, params, .. } = meta.method_signature(token);
        let fill = |sig: &Sig| self.resolve(unit, sig).with(ty.args(), &[]);
        let signature = Shape {
            is_static: meta.is_static(token),
            generics,
            returns: fill(&returns),
            params: params.iter().map(fill).collect(),
        };
        Method { unit, token, owner: ty.clone(), signature: Rc::new(signature) }
    }

    /// The methods a type itself declares with a name.
    pub fn methods(&self, ty: &Ty, name: &str) -> Vec<Method> {
        let Some((unit, token)) = self.definition(ty) else {
            return Vec::new();
        };
        let meta = self.meta(unit);
        let found = meta.methods(token).filter(|method| meta.method_name(*method) == name);
        found.map(|method| self.method(ty, unit, method)).collect()
    }

    pub fn properties(&self, ty: &Ty) -> Vec<Property> {
        let Some((unit, token)) = self.definition(ty) else {
            return Vec::new();
        };
        let meta = self.meta(unit);
        let property = |property| Property {
            unit,
            token: property,
            owner: ty.clone(),
            name: meta.property_name(property).to_string(),
            getter: meta.accessor(property, 2).map(|method| self.method(ty, unit, method)),
            setter: meta.accessor(property, 1).map(|method| self.method(ty, unit, method)),
        };
        meta.properties(token).map(property).collect()
    }

    /// The field with that name that is nearest to the type.
    pub fn field(&self, ty: &Ty, name: &str) -> Option<Field> {
        self.line(ty).iter().find_map(|ty| self.fields(ty).into_iter().find(|field| field.name == name))
    }

    pub fn property(&self, ty: &Ty, name: &str) -> Option<Property> {
        self.line(ty).iter().find_map(|ty| self.properties(ty).into_iter().find(|p| p.name == name))
    }

    pub fn nested(&self, ty: &Ty, name: &str) -> Option<Ty> {
        let (unit, token) = self.definition(ty)?;
        let outer = self.meta(unit).type_name(token);
        let found = self.meta(unit).find_type(&format!("{outer}+{name}"))?;
        Some(self.named(unit, found, ty.args().to_vec()))
    }

    // Names

    /// The name as in C#.
    /// How C# writes a type.
    pub fn name(&self, ty: &Ty) -> String {
        self.write(ty, true)
    }

    /// The same without C#'s own words: `System.String` for `string`.
    pub fn long_name(&self, ty: &Ty) -> String {
        self.write(ty, false)
    }

    fn write(&self, ty: &Ty, short: bool) -> String {
        let write = |ty: &Ty| self.write(ty, short);
        match ty {
            Ty::Prim(kind) => {
                let name = PRIMS.iter().find(|(k, ..)| k == kind);
                name.map_or("?", |(_, word, name)| if short { word } else { name }).to_string()
            }
            Ty::Array(..) => {
                // `int[][,]` is an array of `int[,]`.
                let (mut of, mut ranks) = (ty, String::new());
                while let Ty::Array(inner, rank) = of {
                    ranks.push_str(&format!("[{}]", ",".repeat((*rank as usize).saturating_sub(1))));
                    of = inner;
                }
                write(of) + &ranks
            }
            Ty::Ref(of) => format!("ref {}", write(of)),
            Ty::Pointer(of) => format!("{}*", write(of)),
            Ty::Var(at) => format!("T{at}"),
            Ty::MVar(at) => format!("TM{at}"),
            Ty::Function => "delegate*".into(),
            Ty::Missing(name) => name.replace('+', "."),
            Ty::Class { unit, token, args, .. } => {
                let full = self.meta(*unit).type_name(*token);
                let names = |args: &[Ty]| args.iter().map(write).collect::<Vec<_>>().join(", ");
                if short && full == "System.Nullable`1" && args.len() == 1 {
                    return write(&args[0]) + "?";
                }
                if short && full.starts_with("System.ValueTuple`") && args.len() > 1 {
                    return format!("({})", names(args));
                }
                generic_name(&full, args, names)
            }
        }
    }

    /// `T` and such, when nothing is known about the arguments.
    pub fn declared_name(&self, unit: usize, of: u32) -> String {
        let meta = self.meta(unit);
        let params: Vec<Ty> = meta.generic_names(of).into_iter().map(|name| Ty::Missing(name.into())).collect();
        self.name(&Ty::Class { unit, token: of, value: false, args: params })
    }

    // To and from the runtime

    pub fn from_com(&self, ty: &com::Type) -> com::Result<Ty> {
        let element = ty.element()? as u8;
        Ok(match element {
            0x11 | 0x12 => {
                let class = ty.class()?;
                let module = class.module()?;
                let Some(unit) = self.of_module(&module) else {
                    return Ok(Ty::Missing("a type made at run time".into()));
                };
                let args = ty.parameters()?.all::<com::Type>();
                let args = args.iter().map(|arg| self.from_com(arg)).collect::<com::Result<_>>()?;
                self.named(unit, class.token()?, args)
            }
            0x14 => Ty::Array(Box::new(self.from_com(&ty.first_parameter()?)?), ty.rank()?),
            0x1D => Ty::Array(Box::new(self.from_com(&ty.first_parameter()?)?), 0),
            0x10 => Ty::Ref(Box::new(self.from_com(&ty.first_parameter()?)?)),
            0x0F => Ty::Pointer(Box::new(self.from_com(&ty.first_parameter()?)?)),
            0x1B => Ty::Function,
            kind => Ty::Prim(kind),
        })
    }

    pub fn to_com(&self, ty: &Ty, domain: &com::AppDomain) -> Result<com::Type> {
        let compound = |element, rank, of: &Ty| -> Result<com::Type> {
            let of = self.to_com(of, domain)?;
            Ok(domain.cast::<com::AppDomain2>()?.array_or_pointer_type(element, rank, &of)?)
        };
        match ty {
            Ty::Array(of, 0) => compound(0x1D, 1, of),
            Ty::Array(of, rank) => compound(0x14, *rank, of),
            Ty::Ref(of) => compound(0x10, 0, of),
            Ty::Pointer(of) => compound(0x0F, 0, of),
            _ => {
                let (unit, token) = self.definition(ty).with_context(|| format!("{} is not loaded", self.name(ty)))?;
                let args = ty.args().iter().map(|arg| self.to_com(arg, domain)).collect::<Result<Vec<_>>>()?;
                let raw: Vec<_> = args.iter().map(|arg| arg.pointer().raw()).collect();
                let class = self.all[unit].com.class(token)?.cast::<com::Class2>()?;
                let element = if ty.is_value() { 0x11 } else { 0x12 };
                Ok(class.parameterized(element, raw.len() as u32, raw.as_ptr())?)
            }
        }
    }
}

fn generic_name(full: &str, args: &[Ty], names: impl Fn(&[Ty]) -> String) -> String {
    let mut left = args;
    let mut name = String::new();
    for (at, part) in full.split('+').enumerate() {
        if at > 0 {
            name.push('.');
        }
        let (plain, count) = part.rsplit_once('`').and_then(|(p, n)| Some((p, n.parse().ok()?))).unwrap_or((part, 0));
        name.push_str(plain);
        let (own, rest) = left.split_at(count.min(left.len()));
        left = rest;
        if !own.is_empty() {
            name.push_str(&format!("<{}>", names(own)));
        }
    }
    name
}

/// The bits of a constant, widened to 64 with its sign.
pub fn read_bits(kind: u8, value: &[u8]) -> u64 {
    let mut reader = Reader(value);
    match kind {
        BOOL | U1 => reader.u8() as u64,
        I1 => reader.u8() as i8 as i64 as u64,
        CHAR | U2 => reader.u16() as u64,
        I2 => reader.u16() as i16 as i64 as u64,
        U4 | R4 => reader.u32() as u64,
        I4 => reader.u32() as i32 as i64 as u64,
        _ => reader.u64(),
    }
}

pub fn size_of(kind: u8) -> usize {
    match kind {
        BOOL | I1 | U1 => 1,
        CHAR | I2 | U2 => 2,
        I4 | U4 | R4 => 4,
        _ => 8,
    }
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let plain = |path: &Path| path.to_string_lossy().replace('\\', "/").to_lowercase();
    cfg!(windows) && plain(a) == plain(b)
}

/// What the compiler's name for a thing means.
pub mod made {
    /// `<name>rest` in two parts.
    pub fn split(name: &str) -> Option<(&str, &str)> {
        // The name can hold such brackets itself: `<<Main>$>d__0`.
        let inner = name.strip_prefix('<')?;
        let mut depth = 1;
        for (at, c) in inner.char_indices() {
            match c {
                '<' => depth += 1,
                '>' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                return Some((&inner[..at], &inner[at + 1..]));
            }
        }
        None
    }

    /// The variable that `<name>5__2` keeps, and the 2.
    pub fn hoisted(field: &str) -> Option<(&str, u32)> {
        let (name, rest) = split(field)?;
        let number = rest.strip_prefix("5__")?.parse().ok()?;
        (!name.is_empty()).then_some((name, number))
    }

    /// `CS$<>8__locals1`, or the field that keeps it.
    pub fn is_closure(name: &str) -> bool {
        name.starts_with("CS$<>8__locals") || name.starts_with("<>8__")
    }

    /// The parameter that `<title>P` keeps.
    pub fn parameter(field: &str) -> Option<&str> {
        split(field).filter(|(name, rest)| !name.is_empty() && *rest == "P").map(|(name, _)| name)
    }

    /// The property that a `<Name>k__BackingField` is for.
    pub fn backing(field: &str) -> Option<&str> {
        split(field).filter(|(_, rest)| *rest == "k__BackingField").map(|(name, _)| name)
    }

    pub fn is_made(name: &str) -> bool {
        name.starts_with('<') || name.starts_with("CS$")
    }

    /// A method's name in the code, given its type's and its own.
    pub fn method(kind: &str, method: &str) -> (Option<String>, String) {
        // The type's last part can be made for a method.
        let (outer, last) = kind.rsplit_once(['+', '.']).unwrap_or(("", kind));
        if let Some((name, rest)) = split(last) {
            if rest.starts_with("d__") && !name.is_empty() {
                let name = local_function(name).unwrap_or(name.to_string());
                return (Some(outer.to_string()), name);
            }
            if name.is_empty() && rest.starts_with("c") {
                let (_, name) = self::method("", method);
                return (Some(outer.to_string()), name);
            }
        }
        if let Some(name) = local_function(method) {
            return (None, name);
        }
        match split(method) {
            Some((name, rest)) if rest.starts_with("b__") => {
                (None, format!("{}.AnonymousMethod", split(name).map_or(name.into(), |_| name.to_string())))
            }
            _ => (None, method.to_string()),
        }
    }

    /// `<Main>g__Fail|0_2` is `Fail`.
    fn local_function(name: &str) -> Option<String> {
        let (_, rest) = split(name)?;
        let name = rest.strip_prefix("g__")?;
        Some(name.split('|').next().unwrap_or(name).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::made;

    #[test]
    fn made_names_are_read_back() {
        assert_eq!(made::hoisted("<sum>5__2"), Some(("sum", 2)));
        assert_eq!(made::hoisted("<>1__state"), None);
        assert_eq!(made::parameter("<title>P"), Some("title"));
        assert_eq!(made::backing("<Name>k__BackingField"), Some("Name"));
        let method = |kind, method| {
            let (outer, name) = made::method(kind, method);
            (outer.unwrap_or("-".into()), name)
        };
        assert_eq!(method("Program+<<Main>$>d__0", "MoveNext"), ("Program".into(), "<Main>$".into()));
        assert_eq!(method("App.Shop+<Load>d__3", "MoveNext"), ("App.Shop".into(), "Load".into()));
        assert_eq!(method("Program", "<<Main>$>g__Fail|0_2"), ("-".into(), "Fail".into()));
        assert_eq!(
            method("App.Shop+<>c__DisplayClass1_0", "<Load>b__0"),
            ("App.Shop".into(), "Load.AnonymousMethod".into())
        );
        assert_eq!(method("App.Shop", "Load"), ("-".into(), "Load".into()));
    }
}
