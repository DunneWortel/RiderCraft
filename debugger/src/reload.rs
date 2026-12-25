//! Compares a running program with a newly compiled version of it, and makes
//! the changes in the form in which the runtime takes them.
//!
//! Tokens of the new version mean nothing to the program: everything is
//! found again there by what it is, or added at the end of its tables.

mod details;

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    hash::Hash,
    rc::Rc,
};

use anyhow::{Context as _, Result, bail};

use crate::{
    body::{self, Header},
    il::instructions,
    metadata::{Column, Image, Metadata, Reader, Sig, Signature, columns, row_of, table::*, table_of, token},
    model::{self, Extent, Model, Row},
    names::{Made, plain},
    pdb::{Pdb, View},
    units::size_of,
};

pub use details::{USUAL, allowed};
use details::{called, is_generic};

pub type Bodies = HashMap<u32, Rc<[u8]>>;

/// The names of the variables in methods that were changed.
pub type Slots = HashMap<u32, Rc<Vec<String>>>;

/// The program as it is after the edits so far.
pub struct Program<'a> {
    pub meta: &'a Metadata,
    pub image: Image<'a>,
    pub pdb: &'a Pdb,
    /// The bodies that are not those of the image.
    pub bodies: &'a Bodies,
    pub slots: &'a Slots,
    pub edits: u32,
    /// The id of the last edit.
    pub last: [u8; 16],
    /// What the runtime says it can change.
    pub allowed: &'a str,
}

/// What an edit makes of the program.
pub struct Update {
    /// What the runtime gets. Empty if only lines have moved.
    pub metadata: Vec<u8>,
    pub code: Vec<u8>,
    /// All of the metadata, if there is more now.
    pub whole: Option<Metadata>,
    pub pdb: Pdb,
    pub bodies: Bodies,
    pub slots: Slots,
    /// Where the statements of changed methods are now.
    pub moves: HashMap<u32, Vec<(u32, u32)>>,
    /// Methods that are not what they were, or gone.
    pub replaced: HashSet<u32>,
    pub id: [u8; 16],
    pub changed: usize,
    pub added: usize,
}

/// Compares, given the newly compiled assembly and its symbols.
pub fn compare(program: &Program, image: Image, pdb: Pdb) -> Result<Update> {
    let meta = image.metadata()?;
    let model = Model::of(program.meta);
    let mut edit = Edit {
        since: model.extent(),
        model,
        program,
        was: Side::new(program.meta, program.image.clone(), Some(program.bodies)),
        new: Side::new(&meta, image, None),
        map: HashMap::new(),
        added: HashSet::new(),
        hoisted: HashMap::new(),
        changes: Vec::new(),
        described: HashSet::new(),
    };
    edit.types()?;
    edit.methods()?;
    edit.fields()?;
    edit.modifiers()?;
    edit.associations()?;
    let mut code = vec![0; 4];
    edit.rest(&mut code)?;
    edit.finish(pdb, code)
}

/// One of the two versions.
struct Side<'a> {
    meta: &'a Metadata,
    image: Image<'a>,
    bodies: Option<&'a Bodies>,
    /// The types in each type, and in none.
    nested: HashMap<u32, Vec<u32>>,
    /// By type: which numbers in made names stand for a method.
    places: HashMap<u32, BTreeMap<String, Vec<u32>>>,
    texts: RefCell<HashMap<u32, Rc<str>>>,
}

/// What stays the same of a name, whatever the numbers in it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    name: String,
    of: String,
    /// Which one of the methods with the same name.
    rank: usize,
    signature: Vec<u8>,
}

impl<'a> Side<'a> {
    fn new(meta: &'a Metadata, image: Image<'a>, bodies: Option<&'a Bodies>) -> Self {
        let mut side =
            Self { meta, image, bodies, nested: HashMap::new(), places: HashMap::new(), texts: RefCell::default() };
        for of in (1..=meta.rows(TYPE_DEF)).map(|row| token(TYPE_DEF, row)) {
            side.nested.entry(meta.outer(of).unwrap_or(0)).or_default().push(of);
            let mut found = Vec::new();
            if let Some(outer) = meta.outer(of)
                && let Some(made) = side.made(of)
            {
                found.extend(made.method().map(|method| (side.home(outer), made.of, method)));
            }
            for method in meta.methods(of) {
                if let Some(made) = Made::read(meta.method_name(method)) {
                    found.extend(made.method().map(|method| (side.home(of), made.of, method)));
                }
            }
            for (home, name, method) in found.into_iter().filter(|(_, name, _)| !name.is_empty()) {
                let all = side.places.entry(home).or_default().entry(name).or_default();
                if let Err(at) = all.binary_search(&method) {
                    all.insert(at, method);
                }
            }
        }
        side
    }

    fn nested(&self, of: u32) -> &[u32] {
        self.nested.get(&of).map_or(&[], |types| types)
    }

    fn name(&self, of: u32) -> &'a str {
        self.meta.string(TYPE_DEF, row_of(of), 1)
    }

    /// A type's made name. The one of a class for variables does not say
    /// which method it is for, but those in it do.
    fn made(&self, of: u32) -> Option<Made> {
        let mut made = Made::read(self.name(of))?;
        if made.of.is_empty() {
            let mut inside = self.meta.methods(of).filter_map(|method| Made::read(self.meta.method_name(method)));
            made.of = inside.find(|made| !made.of.is_empty()).map_or(String::new(), |made| made.of);
        }
        Some(made)
    }

    fn is_made(&self, of: u32) -> bool {
        self.name(of).starts_with('<')
    }

    /// The type in the code around a made one.
    fn home(&self, mut of: u32) -> u32 {
        while self.is_made(of)
            && let Some(outer) = self.meta.outer(of)
        {
            of = outer;
        }
        of
    }

    /// The method a number stands for.
    fn place(&self, home: u32, of: &str, number: u32) -> (String, usize) {
        let places = self.places.get(&home);
        let rank = |all: &Vec<u32>| all.iter().position(|n| *n == number);
        if let Some(rank) = places.and_then(|places| places.get(of)).and_then(rank) {
            return (of.to_string(), rank);
        }
        let mut all = places.into_iter().flatten();
        all.find_map(|(of, all)| Some((of.clone(), rank(all)?))).unwrap_or((of.to_string(), number as usize))
    }

    fn key(&self, name: &str, made: Option<&Made>, home: u32, signature: &[u8]) -> Key {
        let signature = signature.to_vec();
        match made {
            Some(made) => {
                let (of, rank) = match made.method() {
                    Some(number) => self.place(home, &made.of, number),
                    None => (String::new(), 0),
                };
                Key { name: made.stem.clone(), of, rank, signature }
            }
            None => Key { name: name.to_string(), of: String::new(), rank: 0, signature },
        }
    }

    fn type_key(&self, of: u32) -> (Key, Option<u32>) {
        let made = self.made(of);
        let home = self.meta.outer(of).map_or(0, |outer| self.home(outer));
        let mut key = self.key(self.name(of), made.as_ref(), home, &[]);
        key.name.insert_str(0, &format!("{}.", self.meta.string(TYPE_DEF, row_of(of), 2)));
        if key.name.contains("AnonymousType") {
            self.meta.fields(of).for_each(|field| key.name.push_str(self.meta.field_name(field)));
        }
        (key, made.and_then(|made| made.number()))
    }

    fn method_key(&self, method: u32, signature: &[u8]) -> (Key, Option<u32>) {
        let name = self.meta.method_name(method);
        let made = Made::read(name);
        let home = self.home(self.meta.owner_of_method(method));
        let mut key = self.key(name, made.as_ref(), home, signature);
        // A lambda can be another one, but a method of the source cannot.
        key.signature.extend((made.is_some() && Edit::is_async(self, method)).then_some(1));
        (key, made.and_then(|made| made.number()))
    }

    fn whole_body(&self, method: u32) -> &[u8] {
        match self.bodies.and_then(|bodies| bodies.get(&method)) {
            Some(body) => body,
            None => self.image.whole_body(self.meta, method).0,
        }
    }

    // What things are, without tokens and numbers

    fn type_text(&self, of: u32) -> String {
        match table_of(of) {
            TYPE_SPEC => self.kind_text(&Sig::read(&mut Reader(self.meta.blob(TYPE_SPEC, row_of(of), 0)))),
            _ => plain(&self.meta.type_name(of)),
        }
    }

    fn kind_text(&self, kind: &Sig) -> String {
        match kind {
            Sig::Prim(kind) => format!("{kind:x}"),
            Sig::Named { token, args, .. } => {
                let args: Vec<String> = args.iter().map(|arg| self.kind_text(arg)).collect();
                format!("{}({})", self.type_text(*token), args.join(","))
            }
            Sig::Array(of, rank) => format!("{}[{rank}]", self.kind_text(of)),
            Sig::Ref(of) => format!("{}&", self.kind_text(of)),
            Sig::Pointer(of) => format!("{}*", self.kind_text(of)),
            Sig::TypeParameter(number) => format!("!{number}"),
            Sig::MethodParameter(number) => format!("!!{number}"),
            Sig::Function => "function".into(),
        }
    }

    fn token_text(&self, of: u32) -> String {
        let (meta, row) = (self.meta, row_of(of));
        match table_of(of) {
            0x70 => meta.user_string(row).iter().map(|byte| format!("{byte:02x}")).collect(),
            FIELD => format!("{}::{}", self.type_text(meta.owner_of_field(of)), plain(meta.field_name(of))),
            METHOD => format!("{}::{}", self.type_text(meta.owner_of_method(of)), plain(meta.method_name(of))),
            MEMBER_REF => {
                let parent = meta.coded(MEMBER_REF, row, 0);
                let blob = meta.blob(MEMBER_REF, row, 2);
                let kinds = match blob.first() {
                    Some(6) | None => String::new(),
                    _ => Signature::read(blob).params.iter().map(|kind| self.kind_text(kind)).collect(),
                };
                format!("{}::{}{kinds}", self.token_text(parent), meta.string(MEMBER_REF, row, 1))
            }
            METHOD_SPEC => {
                let mut reader = Reader(meta.blob(METHOD_SPEC, row, 1));
                reader.u8();
                let args: Vec<_> = (0..reader.compressed()).map(|_| self.kind_text(&Sig::read(&mut reader))).collect();
                format!("{}({})", self.token_text(meta.coded(METHOD_SPEC, row, 0)), args.join(","))
            }
            TYPE_DEF | TYPE_REF | TYPE_SPEC => self.type_text(of),
            _ => String::new(),
        }
    }

    fn body_text(&self, method: u32) -> Rc<str> {
        if let Some(known) = self.texts.borrow().get(&method) {
            return known.clone();
        }
        let code = body::code_or_none(self.whole_body(method));
        let mut text = String::new();
        for found in instructions(code) {
            let what = match (found.token(code), found.code) {
                (Some(token), _) => self.token_text(token),
                // Variables and jumps have other numbers when others come.
                (_, 0x06..=0x0D | 0x11..=0x13 | 0xFE0C..=0xFE0E) => {
                    text.push_str("variable;");
                    continue;
                }
                (_, 0x2B..=0x45 | 0xDD | 0xDE) => String::new(),
                _ => format!("{:?}", &code[found.operand.clone()]),
            };
            text.push_str(&format!("{:x} {what};", found.code));
        }
        let text: Rc<str> = text.into();
        self.texts.borrow_mut().insert(method, text.clone());
        text
    }

    fn fields_text(&self, of: u32) -> String {
        let fields = self.meta.fields(of);
        let mut all: Vec<String> = fields
            .map(|field| {
                format!("{} {}", plain(self.meta.field_name(field)), self.kind_text(&self.meta.field_type(field)))
            })
            .collect();
        all.sort();
        all.join(";")
    }

    fn bodies_text(&self, of: u32) -> String {
        self.meta.methods(of).map(|method| self.body_text(method).to_string()).collect()
    }

    /// Where a state machine stops and goes on: a running one can only go on
    /// in code that has the same.
    fn stops_text(&self, of: u32) -> String {
        let mut text = String::new();
        for method in self.meta.methods(of).filter(|method| self.meta.method_name(*method) == "MoveNext") {
            let code = body::code_or_none(self.whole_body(method));
            for found in instructions(code) {
                let what = found.token(code).map(|token| self.token_text(token)).unwrap_or_default();
                if what.contains("::GetAwaiter") {
                    text.push_str(&what);
                } else if found.code == 0x7D && what.ends_with("<>__state") {
                    text.push(';');
                }
            }
        }
        text
    }

    fn is_struct(&self, of: u32) -> bool {
        let base = self.meta.coded(TYPE_DEF, row_of(of), 3);
        row_of(base) != 0 && matches!(self.type_text(base).as_str(), "System.ValueType" | "System.Enum")
    }

    fn interfaces_text(&self, of: u32) -> Vec<String> {
        let mut all: Vec<_> = self.meta.interfaces(of).map(|interface| self.type_text(interface)).collect();
        all.sort();
        all
    }
}

/// Finds what is the same in two versions: first by name, then those of the
/// same name by what is in them, then by their order.
fn pair<K: Eq + Hash>(
    new: Vec<(u32, (K, Option<u32>))>,
    old: Vec<(u32, (K, Option<u32>))>,
    levels: &[&dyn Fn(bool, u32) -> String],
) -> Vec<(u32, u32)> {
    let mut groups: HashMap<K, (Vec<u32>, Vec<(Option<u32>, u32)>)> = HashMap::new();
    for (of, (key, number)) in old {
        let (_, group) = groups.entry(key).or_default();
        // An edit has put a later one in its place.
        group.retain(|(other, _)| *other != number);
        group.push((number, of));
    }
    for (of, (key, _)) in new {
        if let Some((group, _)) = groups.get_mut(&key) {
            group.push(of);
        }
    }
    let mut found = Vec::new();
    for (mut new, old) in groups.into_values() {
        let mut old: Vec<u32> = old.into_iter().map(|(_, of)| of).collect();
        if new.len() > 1 || old.len() > 1 {
            for level in levels {
                let mut texts: Vec<_> = old.iter().map(|of| level(false, *of)).collect();
                new.retain(|of| {
                    let text = level(true, *of);
                    let Some(at) = texts.iter().position(|other| *other == text) else {
                        return true;
                    };
                    texts.remove(at);
                    found.push((*of, old.remove(at)));
                    false
                });
            }
        }
        found.extend(new.into_iter().zip(old));
    }
    found
}

struct Edit<'a> {
    program: &'a Program<'a>,
    was: Side<'a>,
    new: Side<'a>,
    /// The program, with what comes in.
    model: Model,
    since: Extent,
    /// The program's tokens, by those of the new version.
    map: HashMap<u32, u32>,
    /// Which of the program's tokens are new.
    added: HashSet<u32>,
    hoisted: HashMap<u32, Vec<(u32, u32)>>,
    /// Rows that say something else now, but for those of methods.
    changes: Vec<(u32, Row)>,
    /// The types and members they are about.
    described: HashSet<u32>,
}

fn restart<T>(what: impl std::fmt::Display) -> Result<T> {
    bail!("{what} needs a restart")
}

impl Edit<'_> {
    fn add(&mut self, table: u8, row: Row, from: u32) -> u32 {
        let of = token(table, self.model.add(table, row));
        self.map.insert(from, of);
        self.added.insert(of);
        of
    }

    /// The name something new gets. Its numbers follow the program's, and
    /// nothing there is called the same.
    fn fresh(&self, made: &Made, home: u32, taken: &HashSet<&str>) -> String {
        let method = made.method().map(|number| {
            let (of, rank) = self.new.place(home, &made.of, number);
            let old = self.map.get(&home).and_then(|home| self.was.places.get(home));
            old.and_then(|places| places.get(&of)?.get(rank)).copied().unwrap_or(number)
        });
        let name = made.with(method, None, None);
        match taken.contains(name.as_str()) {
            true => made.with(method, None, Some(self.program.edits + 1)),
            false => name,
        }
    }

    // What there is

    fn types(&mut self) -> Result<()> {
        let mut found = HashMap::new();
        let mut work = vec![(0, 0)];
        while let Some((new, old)) = work.pop() {
            let keys = |side: &Side, of: u32| side.nested(of).iter().map(|of| (*of, side.type_key(*of))).collect();
            let side = |new: bool| if new { &self.new } else { &self.was };
            let whole = |new: bool, of: u32| side(new).fields_text(of) + &side(new).bodies_text(of);
            let fields = |new: bool, of: u32| side(new).fields_text(of);
            for (new, old) in pair(keys(&self.new, new), keys(&self.was, old), &[&whole, &fields]) {
                if self.new.is_made(new) {
                    if !self.fits(new, old) {
                        continue;
                    }
                } else {
                    self.check(new, old)?;
                }
                found.insert(new, old);
                work.push((new, old));
            }
        }
        for from in (1..=self.new.meta.rows(TYPE_DEF)).map(|row| token(TYPE_DEF, row)) {
            if let Some(old) = found.get(&from) {
                self.map.insert(from, *old);
                continue;
            }
            self.needs("NewTypeDefinition", || format!("adding {}", called(self.new.meta, from)))?;
            let outer = self.new.meta.outer(from);
            let name = match self.new.made(from) {
                Some(made) => {
                    let around = outer.map_or(Some(0), |outer| self.map.get(&outer).copied());
                    let around = around.map_or(&[][..], |outer| self.was.nested(outer));
                    let taken = around.iter().map(|of| self.was.name(*of)).collect();
                    self.fresh(&made, outer.map_or(0, |outer| self.new.home(outer)), &taken)
                }
                None => self.new.name(from).to_string(),
            };
            let name = self.model.string(&name);
            self.add(TYPE_DEF, vec![0, name, 0, 0, 0, 0], from);
        }
        for from in (1..=self.new.meta.rows(TYPE_DEF)).map(|row| token(TYPE_DEF, row)) {
            let of = self.map[&from];
            if self.added.contains(&of) {
                let cells = self.row(TYPE_DEF, row_of(from))?;
                let row = &mut self.model.tables[TYPE_DEF as usize][row_of(of) as usize - 1];
                (row[0], row[2], row[3]) = (cells[0], cells[2], cells[3]);
            }
        }
        Ok(())
    }

    /// Whether a made type can take the place of another, of which there may
    /// be objects.
    fn fits(&self, new: u32, old: u32) -> bool {
        let fields = |side: &Side, of: u32| -> HashMap<String, String> {
            let meta = side.meta;
            meta.fields(of).map(|f| (meta.field_name(f).to_string(), side.kind_text(&meta.field_type(f)))).collect()
        };
        let before = fields(&self.was, old);
        let is_counted = |name: &str| Made::read(name).is_some_and(|made| made.number().is_some());
        let same =
            |(name, kind): (&String, &String)| is_counted(name) || before.get(name).is_none_or(|before| before == kind);
        fields(&self.new, new).iter().all(same)
            && self.new.is_struct(new) == self.was.is_struct(old)
            && (!self.new.is_struct(new) || self.new.fields_text(new) == self.was.fields_text(old))
            && (!Made::read(self.new.name(new)).is_some_and(|made| made.is_machine())
                || self.new.stops_text(new) == self.was.stops_text(old))
    }

    fn check(&self, new: u32, old: u32) -> Result<()> {
        let base = |side: &Side, of: u32| side.type_text(side.meta.coded(TYPE_DEF, row_of(of), 3));
        let name = called(self.new.meta, new);
        if base(&self.new, new) != base(&self.was, old) {
            return restart(format!("changing what {name} derives from"));
        }
        if self.new.interfaces_text(new) != self.was.interfaces_text(old) {
            return restart(format!("changing the interfaces of {name}"));
        }
        Ok(())
    }

    fn methods(&mut self) -> Result<()> {
        for from in (1..=self.new.meta.rows(TYPE_DEF)).map(|row| token(TYPE_DEF, row)) {
            let (new, was) = (self.new.meta, self.was.meta);
            let of = self.map[&from];
            let is_new = self.added.contains(&of);
            let mut signatures = HashMap::new();
            for method in new.methods(from) {
                signatures.insert(method, self.signature(new.blob(METHOD, row_of(method), 4))?);
            }
            let mut taken = HashSet::new();
            if !is_new {
                let keys = new.methods(from).map(|m| (m, self.new.method_key(m, &signatures[&m]))).collect();
                let old = was.methods(of);
                let old = old.map(|m| (m, self.was.method_key(m, was.blob(METHOD, row_of(m), 4)))).collect();
                let text = |new: bool, m: u32| if new { &self.new } else { &self.was }.body_text(m).to_string();
                let found = pair(keys, old, &[&text]);
                let kept: HashSet<u32> = found.iter().map(|(_, old)| *old).collect();
                self.map.extend(found);
                taken.extend(was.methods(of).map(|m| was.method_name(m)));
                let mut gone = was.methods(of).filter(|m| !kept.contains(m) && was.method_flags(*m) & 0x40 != 0);
                if !self.new.is_made(from)
                    && let Some(gone) = gone.next()
                {
                    return restart(format!("removing or changing {}", called(was, gone)));
                }
            }
            for method in new.methods(from).filter(|method| !self.map.contains_key(method)).collect::<Vec<_>>() {
                let (name, row) = (new.method_name(method), row_of(method));
                let what = || format!("adding {}", called(new, method));
                if !is_new {
                    self.needs("AddMethodToExistingType", what)?;
                    if is_generic(new, method) {
                        self.needs("GenericAddMethodToExistingType", what)?;
                    }
                    // The runtime says it can, and ends the program when a
                    // type made of this one after the change calls it.
                    if is_generic(new, from) {
                        return restart(what());
                    }
                }
                if !is_new
                    && !self.new.is_made(from)
                    && (new.method_flags(method) & 0x40 != 0 || new.is_interface(from))
                {
                    return restart(what());
                }
                let name = match Made::read(name) {
                    Some(made) => self.fresh(&made, self.new.home(from), &taken),
                    None => name.to_string(),
                };
                let name = self.model.string(&name);
                let signature = self.model.blob(&signatures[&method]);
                let cells = vec![0, new.cell(METHOD, row, 1), new.cell(METHOD, row, 2), name, signature, 0];
                let at = self.add(METHOD, cells, method);
                self.model.members.entry((METHOD, row_of(of))).or_default().push(row_of(at));
            }
        }
        Ok(())
    }

    fn fields(&mut self) -> Result<()> {
        for from in (1..=self.new.meta.rows(TYPE_DEF)).map(|row| token(TYPE_DEF, row)) {
            let (new, was) = (self.new.meta, self.was.meta);
            let of = self.map[&from];
            let is_new = self.added.contains(&of);
            // The program's fields that are not taken yet, by what they are.
            let mut old: HashMap<(String, Vec<u8>), Vec<u32>> = HashMap::new();
            let mut names = HashSet::new();
            let mut last = 0;
            if !is_new {
                for field in was.fields(of) {
                    let (name, made) = (was.field_name(field), Made::read(was.field_name(field)));
                    names.insert(name);
                    let counted = made.filter(|made| made.method().is_none() && made.number().is_some());
                    last = last.max(counted.as_ref().and_then(|made| made.number()).unwrap_or(0));
                    let stem = counted.map_or(name.to_string(), |made| made.stem);
                    let key = (stem, was.blob(FIELD, row_of(field), 2).to_vec());
                    old.entry(key).or_default().push(field);
                }
            }
            let mut numbers = Vec::new();
            for field in new.fields(from) {
                let signature = self.signature(new.blob(FIELD, row_of(field), 2))?;
                let made = Made::read(new.field_name(field));
                let mut name = new.field_name(field).to_string();
                let mut stem = name.clone();
                let mut number = None;
                match &made {
                    // A lambda's object goes with the lambda.
                    Some(made) if made.method().is_some() => {
                        let lambda = new.methods(from).find(|method| {
                            let other = Made::read(new.method_name(*method));
                            other.is_some_and(|other| other.method().is_some() && other.numbers() == made.numbers())
                        });
                        if let Some(lambda) = lambda {
                            let lambda = self.name_of(METHOD, self.map[&lambda], 3);
                            let numbers = Made::read(&lambda).map(|made| made.numbers().to_string());
                            name = format!("<>9__{}", numbers.unwrap_or_default());
                            stem = name.clone();
                        }
                    }
                    Some(made) if made.number().is_some() => {
                        number = made.number();
                        stem = made.stem.clone();
                    }
                    _ => {}
                }
                let known = old.get_mut(&(stem, signature.clone())).filter(|known| !known.is_empty());
                let at = match known.map(|known| known.remove(0)) {
                    Some(known) => {
                        self.map.insert(field, known);
                        known
                    }
                    None => {
                        let full = called(new, field);
                        let is_static = new.field_flags(field) & 0x10 != 0;
                        if !is_new {
                            let what = || format!("adding {full}");
                            let kind = if is_static { "Static" } else { "Instance" };
                            self.needs(&format!("Add{kind}FieldToExistingType"), what)?;
                            if is_generic(new, field) {
                                self.needs("GenericAddFieldToExistingType", what)?;
                            }
                        }
                        if !is_new && !self.new.is_made(from) {
                            let laid_out = new.type_flags(from) & 0x18 != 0;
                            if !is_static && (self.new.is_struct(from) || laid_out) {
                                return restart(format!("adding {full}"));
                            }
                            if names.contains(name.as_str()) {
                                return restart(format!("changing the type of {full}"));
                            }
                        }
                        if !is_new && number.is_some() {
                            last += 1;
                            name = made.map_or(name, |made| made.with(None, Some(last), None));
                        }
                        let cells = vec![new.field_flags(field), self.model.string(&name), self.model.blob(&signature)];
                        let at = self.add(FIELD, cells, field);
                        self.model.members.entry((FIELD, row_of(of))).or_default().push(row_of(at));
                        at
                    }
                };
                // Those three kinds are counted together, for their scopes.
                if let Some(number) = number
                    && let Some(now) = Made::read(&self.name_of(FIELD, at, 1)).and_then(|made| made.number())
                    && [">5__", ">8__", ">s__"].iter().any(|kind| new.field_name(field).contains(kind))
                {
                    numbers.push((number, now));
                }
            }
            if !is_new && !numbers.is_empty() {
                let mut methods = new.methods(from);
                if let Some(code) = methods.find(|method| new.method_name(*method) == "MoveNext") {
                    self.hoisted.insert(self.map[&code], numbers);
                }
            }
        }
        Ok(())
    }

    fn name_of(&self, table: u8, of: u32, column: usize) -> String {
        let at = self.model.tables[table as usize][row_of(of) as usize - 1][column] as usize;
        let text = &self.model.strings[at..];
        String::from_utf8_lossy(&text[..text.iter().position(|b| *b == 0).unwrap_or(text.len())]).into_owned()
    }

    /// Properties and events.
    fn associations(&mut self) -> Result<()> {
        for (map, table) in [(PROPERTY_MAP, PROPERTY), (EVENT_MAP, EVENT)] {
            let (new, was) = (self.new.meta, self.was.meta);
            for row in 1..=new.rows(map) {
                let of = self.map[&token(TYPE_DEF, new.cell(map, row, 0))];
                let mut into = (1..=was.rows(map)).find(|row| was.cell(map, *row, 0) == row_of(of));
                let mut old: Vec<u32> = into.map(|into| was.span(map, into, 1, table).collect()).unwrap_or_default();
                for from in new.span(map, row, 1, table) {
                    let cells = self.row(table, from)?;
                    let same = |old: &u32| self.model.tables[table as usize][*old as usize - 1][1..] == cells[1..];
                    if let Some(at) = old.iter().position(same) {
                        self.map.insert(token(table, from), token(table, old.remove(at)));
                        continue;
                    }
                    let into = *into.get_or_insert_with(|| self.model.add(map, vec![row_of(of), 0]));
                    let at = self.add(table, cells, token(table, from));
                    self.model.members.entry((table, into)).or_default().push(row_of(at));
                }
            }
        }
        Ok(())
    }

    /// The rows that say more about what is new.
    fn rest(&mut self, code: &mut Vec<u8>) -> Result<()> {
        let new = self.new.meta;
        self.parameters()?;
        const OWNERS: [(u8, usize); 14] = [
            (GENERIC_PARAM, 2),
            (INTERFACE_IMPL, 0),
            (GENERIC_CONSTRAINT, 0),
            (CONSTANT, 1),
            (CUSTOM_ATTRIBUTE, 0),
            (FIELD_MARSHAL, 0),
            (DECL_SECURITY, 1),
            (CLASS_LAYOUT, 2),
            (FIELD_LAYOUT, 1),
            (METHOD_SEMANTICS, 2),
            (METHOD_IMPL, 0),
            (IMPL_MAP, 1),
            (FIELD_RVA, 1),
            (NESTED_CLASS, 0),
        ];
        for (table, owner) in OWNERS {
            for row in 1..=new.rows(table) {
                let refers = |column: usize| match columns(table)[column] {
                    Column::Row(to) => token(to, new.cell(table, row, column)),
                    _ => new.coded(table, row, column),
                };
                let is_new = |of: u32| self.map.get(&of).is_some_and(|of| self.added.contains(of));
                if !is_new(refers(owner)) && !(table == METHOD_SEMANTICS && is_new(refers(1))) {
                    continue;
                }
                let mut cells = self.row(table, row)?;
                if table == FIELD_RVA {
                    let field = refers(1);
                    self.needs("AddFieldRva", || "adding a list of constants".into())?;
                    let size = match new.field_type(field) {
                        Sig::Named { token, .. } => {
                            let mut layouts = 1..=new.rows(CLASS_LAYOUT);
                            let layout = layouts.find(|row| new.cell(CLASS_LAYOUT, *row, 2) == row_of(token));
                            new.cell(CLASS_LAYOUT, layout.context("data without a size")?, 1) as usize
                        }
                        Sig::Prim(kind) => size_of(kind),
                        _ => bail!("data of an unknown size"),
                    };
                    let data = self.new.image.at(new.cell(FIELD_RVA, row, 0)).get(..size).context("data is cut off")?;
                    code.resize(code.len().next_multiple_of(8), 0);
                    cells[0] = code.len() as u32;
                    code.extend(data);
                }
                self.add(table, cells, token(table, row));
            }
        }
        self.descriptions()
    }

    // Tokens

    /// The program's token for one of the new version.
    fn token(&mut self, of: u32) -> Result<u32> {
        let (table, row) = (table_of(of), row_of(of));
        if let Some(known) = self.map.get(&of) {
            return Ok(*known);
        }
        let found = match table {
            0x70 => 0x7000_0000 | self.model.text(self.new.meta.user_string(row)),
            MODULE | ASSEMBLY => return Ok(of),
            _ if row == 0 => return Ok(of),
            _ if Model::is_reference(table) => {
                let cells = self.row(table, row)?;
                token(table, self.model.refer(table, cells))
            }
            _ => bail!("{of:x} is not known"),
        };
        self.map.insert(of, found);
        Ok(found)
    }

    fn signature(&mut self, blob: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(blob.len());
        if !blob.is_empty() {
            model::signature(&mut Reader(blob), &mut out, &mut |of| self.token(of))?;
        }
        Ok(out)
    }

    /// A row of the new version with what the program calls the same.
    fn row(&mut self, table: u8, row: u32) -> Result<Row> {
        let meta = self.new.meta;
        let mut cells = Vec::new();
        for (at, column) in columns(table).iter().enumerate() {
            let cell = meta.cell(table, row, at);
            cells.push(match column {
                Column::U16 | Column::U32 => cell,
                Column::Guid => 0,
                Column::Str => self.model.string(meta.string_at(cell)),
                Column::Blob => {
                    let blob = meta.blob_at(cell);
                    let blob = match (table, at) {
                        (TYPE_SPEC, _) => {
                            let mut out = Vec::new();
                            model::kind_of_value(&mut Reader(blob), &mut out, &mut |of| self.token(of))?;
                            out
                        }
                        (FIELD | MEMBER_REF | PROPERTY, 2) | (METHOD, 4) | (STANDALONE_SIG, 0) | (METHOD_SPEC, 1) => {
                            self.signature(blob)?
                        }
                        _ => blob.to_vec(),
                    };
                    self.model.blob(&blob)
                }
                // Where members start is kept elsewhere.
                Column::Row(FIELD | METHOD | PARAM | EVENT | PROPERTY) if matches!(table, TYPE_DEF | METHOD) => 0,
                Column::Row(to) => row_of(self.token(token(*to, cell))?),
                Column::Coded(coded) => {
                    let of = self.token(meta.coded(table, row, at))?;
                    let kind = coded.tables.iter().position(|table| *table == table_of(of)).unwrap_or(0);
                    row_of(of) << coded.bits | kind as u32
                }
            });
        }
        if table == CUSTOM_ATTRIBUTE {
            self.attribute(row, &mut cells);
        }
        Ok(cells)
    }

    // Code

    /// The variables a method gets: those it has stay where they are, since
    /// it may be running. Returns their numbers by those of the new version,
    /// their names, and the token of their types.
    fn variables(&mut self, pdb: &Pdb, from: u32, of: u32) -> Result<(Vec<u32>, Vec<String>, u32)> {
        let (new, was) = (self.new.meta, self.program.meta);
        let header = Header::of(self.new.whole_body(from));
        let old = match self.added.contains(&of) {
            true => 0,
            false => Header::of(self.was.whole_body(of)).locals,
        };
        let mut kinds = |blob: &[u8], own: bool| -> Result<Vec<Vec<u8>>> {
            let mut reader = Reader(blob);
            reader.u8();
            let count = reader.compressed();
            (0..count)
                .map(|_| {
                    let mut out = Vec::new();
                    let change: &mut dyn FnMut(u32) -> Result<u32> =
                        if own { &mut |of| self.token(of) } else { &mut |of| Ok(of) };
                    model::kind_of_value(&mut reader, &mut out, change)?;
                    Ok(out)
                })
                .collect()
        };
        let coming = kinds(new.blob(STANDALONE_SIG, row_of(header.locals), 0), true)?;
        let before = kinds(was.blob(STANDALONE_SIG, row_of(old), 0), false)?;
        if coming.is_empty() && before.is_empty() {
            return Ok((Vec::new(), Vec::new(), 0));
        }
        let names = |names: HashMap<u32, String>, count: usize| -> Vec<String> {
            (0..count as u32).map(|slot| names.get(&slot).cloned().unwrap_or("#".into())).collect()
        };
        let mut all = match self.program.slots.get(&of) {
            Some(known) => known.to_vec(),
            None if before.is_empty() => Vec::new(),
            None => names(self.program.pdb.slot_names(of), before.len()),
        };
        let mut free = vec![true; before.len()];
        let mut result = before.clone();
        let mut slots = Vec::new();
        for (kind, name) in coming.iter().zip(names(pdb.slot_names(from), coming.len())) {
            let known = (0..before.len()).find(|at| free[*at] && all[*at] == name && before[*at] == *kind);
            slots.push(match known {
                Some(at) => {
                    free[at] = false;
                    at as u32
                }
                None => {
                    all.push(name);
                    result.push(kind.clone());
                    result.len() as u32 - 1
                }
            });
        }
        if result.len() == before.len() {
            return Ok((slots, all, old));
        }
        let mut signature = vec![7];
        model::compress(result.len() as u32, &mut signature);
        signature.extend(result.concat());
        let signature = self.model.blob(&signature);
        Ok((slots, all, token(STANDALONE_SIG, self.model.refer(STANDALONE_SIG, vec![signature]))))
    }

    fn finish(mut self, pdb: Pdb, mut code: Vec<u8>) -> Result<Update> {
        let mut bodies = self.program.bodies.clone();
        let mut slots = self.program.slots.clone();
        let mut view = View { hoisted: std::mem::take(&mut self.hoisted), ..View::default() };
        let mut moves = HashMap::new();
        let mut changed: Vec<(u32, Row)> = Vec::new();
        for from in (1..=self.new.meta.rows(METHOD)).map(|row| token(METHOD, row)) {
            let of = self.map[&from];
            view.methods.insert(of, from);
            if self.new.meta.cell(METHOD, row_of(from), 0) == 0 {
                continue;
            }
            let is_new = self.added.contains(&of);
            let (numbers, names, locals) = self.variables(&pdb, from, of)?;
            let whole = self.new.whole_body(from).to_vec();
            let body = body::rewrite(&whole, locals, &numbers, &mut |of| self.token(of))
                .with_context(|| format!("rewriting {}", self.new.meta.method_name(from)))?;
            if body.offsets.iter().any(|(before, after)| before != after) {
                view.offsets.insert(of, body.offsets);
            }
            if numbers.iter().zip(0..).any(|(slot, at)| *slot != at) {
                view.slots.insert(of, numbers);
            }
            let before = self.was.whole_body(of);
            if !is_new && body::same(before, &body.whole) {
                continue;
            }
            if !is_new && is_generic(self.new.meta, from) {
                self.needs("GenericUpdateMethod", || format!("changing {}", called(self.new.meta, from)))?;
            }
            code.resize(code.len().next_multiple_of(4), 0);
            let row = &mut self.model.tables[METHOD as usize][row_of(of) as usize - 1];
            if is_new {
                row[0] = code.len() as u32;
            } else {
                let mut row = row.clone();
                (row[0], row[5]) = (code.len() as u32, 0);
                changed.push((of, row));
                let mut points = pdb.points(from).to_vec();
                if let Some(offsets) = view.offsets.get(&of) {
                    points.iter_mut().for_each(|point| point.offset = crate::pdb::moved(offsets, point.offset));
                }
                let old = (body::code_or_none(before), self.program.pdb.points(of));
                moves.insert(of, body::moves(old, (body::code(&body.whole), &points)));
            }
            code.extend(&body.whole);
            bodies.insert(of, body.whole.into());
            slots.insert(of, Rc::new(names));
        }
        for of in pdb.types() {
            self.token(of)?;
        }
        changed.sort();

        let added = self.added.iter().filter(|of| matches!(table_of(**of), TYPE_DEF | METHOD | FIELD)).count();
        let old = self.program.pdb.methods();
        let mut replaced: HashSet<u32> = old.filter(|of| !view.methods.contains_key(of)).collect();
        replaced.extend(changed.iter().map(|(of, _)| *of));
        let mut id = self.new.meta.guid(MODULE, 1, 2);
        id[15] ^= self.program.edits as u8 + 1;

        let (mut metadata, mut whole) = (Vec::new(), None);
        let count = self.described.iter().filter(|of| changed.iter().all(|(method, _)| method != *of)).count();
        let count = changed.len() + count;
        changed.append(&mut self.changes);
        changed.sort();
        let is_changed = count > 0 || !self.added.is_empty();
        if is_changed {
            let module = vec![
                self.program.edits + 1,
                self.model.tables[MODULE as usize][0][1],
                self.model.guid(self.program.meta.guid(MODULE, 1, 2)),
                self.model.guid(id),
                if self.program.edits == 0 { 0 } else { self.model.guid(self.program.last) },
            ];
            self.model.round_up(&self.since);
            metadata = self.model.delta(&self.since, module, &changed, &self.log(&changed));
            // The places in the change mean nothing in the image.
            for row in &mut self.model.tables[METHOD as usize][self.since.rows[METHOD as usize] as usize..] {
                row[0] = 0;
            }
            whole = Some(Metadata::parse(self.model.whole(&[]))?);
        }
        view.tokens = self.map;
        if !is_changed {
            // What only the symbols mention did not get there.
            let rows = &self.since.rows;
            view.tokens.retain(|_, of| rows.get(table_of(*of) as usize).is_some_and(|rows| row_of(*of) <= *rows));
        }
        Ok(Update {
            metadata,
            code: if is_changed { code } else { Vec::new() },
            whole,
            pdb: pdb.seen_as(view),
            bodies,
            slots,
            moves,
            replaced,
            id,
            changed: count,
            added,
        })
    }

    /// The order in which the runtime takes the changes in. A new member
    /// comes after its owner.
    fn log(&self, changed: &[(u32, Row)]) -> Vec<(u32, u32)> {
        const ORDER: [u8; 29] = [
            ASSEMBLY_REF,
            MODULE_REF,
            MEMBER_REF,
            METHOD_SPEC,
            TYPE_REF,
            TYPE_SPEC,
            STANDALONE_SIG,
            TYPE_DEF,
            EVENT_MAP,
            PROPERTY_MAP,
            EVENT,
            FIELD,
            METHOD,
            PROPERTY,
            PARAM,
            CONSTANT,
            CUSTOM_ATTRIBUTE,
            DECL_SECURITY,
            CLASS_LAYOUT,
            FIELD_LAYOUT,
            FIELD_MARSHAL,
            METHOD_SEMANTICS,
            METHOD_IMPL,
            IMPL_MAP,
            FIELD_RVA,
            NESTED_CLASS,
            GENERIC_PARAM,
            INTERFACE_IMPL,
            GENERIC_CONSTRAINT,
        ];
        let mut log = Vec::new();
        for table in ORDER {
            log.extend(changed.iter().filter(|(of, _)| table_of(*of) == table).map(|(of, _)| (*of, 0)));
            let owner = match table {
                METHOD => Some((TYPE_DEF, 1)),
                FIELD => Some((TYPE_DEF, 2)),
                PARAM => Some((METHOD, 3)),
                PROPERTY => Some((PROPERTY_MAP, 4)),
                EVENT => Some((EVENT_MAP, 5)),
                _ => None,
            };
            let parents = owner.map(|owner| (owner, self.model.parents(table)));
            for row in self.since.rows[table as usize] + 1..=self.model.tables[table as usize].len() as u32 {
                if let Some(((owner, what), parents)) = &parents {
                    log.push((token(*owner, parents.get(&row).copied().unwrap_or(0)), *what));
                }
                log.push((token(table, row), 0));
            }
        }
        log
    }
}
