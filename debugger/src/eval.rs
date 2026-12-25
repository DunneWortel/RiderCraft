//! Runs C# expressions: the operators here, the program's own methods in the
//! program.

use std::rc::Rc;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use tree_sitter::{Node, Parser};

use crate::{
    engine::Engine,
    metadata::{Reader, Sig},
    number,
    pdb::Import,
    scene::{FrameRef, Scene},
    units::{Field, Method, Property, Ty, keyword, made, prim::*},
    values::{Kind, Place, Val},
};

mod lambdas;
mod literals;
mod making;
mod names;
mod patterns;
mod queries;

use lambdas::Code;
use making::is_open;
use names::Names;
use queries::Sorted;

/// What a part of an expression can be.
enum Op {
    Val(Val),
    Type(Ty),
    Space(String),
    Methods(Group),
}

/// Methods of one name, before it is known which one is meant.
struct Group {
    this: Option<Val>,
    ty: Ty,
    name: String,
    types: Vec<Ty>,
}

/// What can be assigned to.
enum Target {
    Place(Rc<Place>, Val),
    /// The arguments come before the new value.
    Setter(Method, Vec<Val>),
    /// One of `Eval::vars`.
    Var(usize),
}

#[derive(Clone, Default)]
struct Argument<'t> {
    name: Option<String>,
    val: Option<Val>,
    code: Option<Code<'t>>,
    /// What has no type of its own, with the name `out var name` gives.
    open: Option<(Node<'t>, Option<String>)>,
    /// Whether the method may change it.
    by_ref: bool,
}

struct Eval<'e> {
    engine: &'e mut Engine,
    scene: Rc<Scene>,
    code: &'e str,
    /// Parameters of lambdas and names given in patterns.
    vars: Vec<(String, Val)>,
    /// What `?.` is about.
    receivers: Vec<Val>,
    /// Whether the name that is looked up next is called.
    calling: bool,
    /// What is known about the names of the parts of tuples.
    names: Vec<Names>,
    knows_locals: bool,
    sorted: Option<Sorted>,
    /// Whether numbers that get too big are an error.
    checked: bool,
}

fn parse(code: &str) -> Result<(String, tree_sitter::Tree)> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_c_sharp::LANGUAGE.into())?;
    let code = code.trim().trim_end_matches(';').replace("$exception", "__exception");
    ensure!(!code.is_empty(), "nothing to evaluate");
    let text = format!("var x = {code};");
    let tree = parser.parse(&text, None).context("the expression cannot be read")?;
    ensure!(!tree.root_node().has_error() && tree.root_node().child_count() == 1, "not an expression: {code}");
    Ok((text, tree))
}

/// The expression in `var x = …;`.
fn expression(tree: &tree_sitter::Tree) -> Option<Node<'_>> {
    let mut node = tree.root_node();
    while node.kind() != "variable_declarator" {
        node = node.named_child(node.named_child_count().checked_sub(1)? as u32)?;
    }
    node.child(node.child_count().checked_sub(1)?)
}

fn named<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    node.named_children(&mut node.walk()).filter(|child| child.kind() != "comment").collect()
}

impl Engine {
    pub fn evaluate_in(&mut self, scene: &Rc<Scene>, code: &str) -> Result<Val> {
        let (text, tree) = parse(code)?;
        let node = expression(&tree).context("not an expression")?;
        let mut eval = Eval {
            engine: self,
            scene: scene.clone(),
            code: &text,
            vars: Vec::new(),
            receivers: Vec::new(),
            calling: false,
            names: Vec::new(),
            knows_locals: false,
            sorted: None,
            checked: false,
        };
        eval.val(node)
    }

    pub fn evaluate_here(&mut self, code: &str) -> Result<Val> {
        let (thread, frame) = self.focus.context("the program is running")?;
        let scene = Rc::new(self.scene(thread, &FrameRef::Running(frame))?);
        self.evaluate_in(&scene, code)
    }

    /// Whether the condition of a breakpoint is met.
    pub fn holds(&mut self, code: &str) -> Result<bool> {
        self.evaluate_here(code)?.as_bool().context("it is not a truth value")
    }

    /// Puts values into the message of a breakpoint.
    pub fn fill(&mut self, text: &str) -> String {
        self.fill_with(text, true, |engine, hole, _| {
            let val = engine.evaluate_here(hole)?;
            engine.text_of(&val)
        })
    }

    /// The type of what can be put in a place.
    pub fn type_at(&self, place: &Place, now: &Val) -> Ty {
        let declared = match place {
            Place::Field { field, .. } | Place::Static(field) => Some(field.ty.clone()),
            Place::Target(pointer) => match &pointer.ty {
                Ty::Pointer(to) => Some((**to).clone()),
                _ => None,
            },
            Place::Element { of, .. } => match &of.ty {
                Ty::Array(of, _) => Some((**of).clone()),
                _ => None,
            },
            Place::Slot { .. } if now.ty.is_value() && now.boxed.is_none() => Some(now.ty.clone()),
            Place::Slot { thread, frame, argument, index } => self.slot_type(*thread, *frame, *argument, *index).ok(),
        };
        declared.map_or(now.ty.clone(), |ty| ty.unref().clone())
    }

    fn slot_type(&self, thread: u32, frame: usize, argument: bool, index: u32) -> Result<Ty> {
        let scene = self.scene(thread, &FrameRef::Running(frame))?;
        let spot = self.spot(&self.frame(thread, frame)?)?;
        let unit = &self.units.all[spot.unit];
        let meta = unit.meta();
        let sig = if argument {
            let first = !meta.is_static(spot.method) as u32;
            let index = index.checked_sub(first).context("`this`")? as usize;
            meta.method_signature(spot.method).params.get(index).context("no such parameter")?.clone()
        } else {
            let mut reader = Reader(unit.locals(&spot));
            reader.u8();
            ensure!(index < reader.compressed(), "no such variable");
            let mut read = || {
                while reader.0.first() == Some(&0x45) {
                    reader.u8();
                }
                Sig::read(&mut reader)
            };
            (0..index).for_each(|_| drop(read()));
            read()
        };
        let args: Vec<Ty> = scene.types.into_iter().map(|(_, ty)| ty).collect();
        let count = meta.generic_names(meta.owner_of_method(spot.method)).len().min(args.len());
        Ok(self.units.resolve(spot.unit, &sig).with(&args[..count], &args[count..]))
    }

    /// What a property gives. One without code of its own is only read.
    pub fn get(&mut self, of: Option<&Val>, property: &Property) -> Result<Val> {
        let getter = property.getter.as_ref().with_context(|| format!("{} cannot be read", property.name))?;
        let generated = "System.Runtime.CompilerServices.CompilerGeneratedAttribute";
        if self.units.meta(getter.unit).has_attribute(getter.token, generated) {
            let fields = self.units.fields(&property.owner);
            if let Some(field) = fields.iter().find(|field| made::backing(&field.name) == Some(&property.name)) {
                return match of {
                    Some(of) if !field.is_static() => self.field_of(of, field),
                    _ => self.static_field(field),
                };
            }
        }
        self.call(getter, &[], of.map(std::slice::from_ref).unwrap_or_default())
    }

    // Conversions

    /// How well a value fits a type without being asked to; 0 is best.
    pub fn distance(&self, val: &Val, to: &Ty) -> Option<u32> {
        let to = to.unref();
        let units = &self.units;
        if let Kind::Null = val.kind {
            return match () {
                _ if val.ty == *to => Some(0),
                _ if to.is_value() => units.nullable(to).map(|_| 1),
                _ if val.ty == Ty::Prim(OBJECT) => Some(if *to == Ty::Prim(OBJECT) { 2 } else { 1 }),
                _ => units.is_a(&val.ty, to).then_some(1),
            };
        }
        if val.ty == *to {
            return Some(0);
        }
        if let Some(inner) = units.nullable(to) {
            return self.distance(val, &inner).map(|distance| distance + 1);
        }
        if let (Ty::Prim(from), Ty::Prim(kind), Kind::Bits(bits)) = (&val.ty, to, &val.kind) {
            if let Some(distance) = number::widening(*from, *kind) {
                return Some(distance);
            }
            if val.place.is_none() && *from == I4 && number::is_number(*kind) && number::fits(*from, *bits, *kind) {
                return Some(15);
            }
        }
        if *to == Ty::Prim(OBJECT) {
            return Some(30);
        }
        if !units.is_a(&val.ty, to) {
            let known = self.conversion(val, to, false).is_some();
            return known.then_some(40);
        }
        let line = units.line(&val.ty);
        Some(line.iter().position(|base| base == to).map_or(12, |at| at.min(10) as u32) + val.ty.is_value() as u32 * 10)
    }

    /// A conversion one of the types brings itself.
    fn conversion(&self, val: &Val, to: &Ty, explicit: bool) -> Option<Method> {
        let mut found = Vec::new();
        for ty in [&val.ty, to] {
            for name in ["op_Implicit", "op_Explicit"].into_iter().take(1 + explicit as usize) {
                found.extend(self.units.line(ty).iter().flat_map(|ty| self.units.methods(ty, name)));
            }
        }
        let gives = |method: &Method| method.signature.returns == *to && self.can_run(method);
        let takes = |method: &&Method| {
            let from = &method.signature.params[0];
            match (from, &val.ty) {
                _ if *from == val.ty => true,
                (Ty::Prim(to), Ty::Prim(from)) => number::widening(*from, *to).is_some(),
                _ => !val.ty.is_value() && self.units.is_a(&val.ty, from),
            }
        };
        let found: Vec<Method> = found.into_iter().filter(gives).collect();
        let exact = found.iter().find(|method| method.signature.params[0] == val.ty);
        exact.or(found.iter().find(takes)).cloned()
    }

    /// A value of another type. An explicit cast can do more.
    pub fn convert(&mut self, val: Val, to: &Ty) -> Result<Val> {
        self.convert_as(val, to, false)
    }

    fn convert_as(&mut self, val: Val, to: &Ty, explicit: bool) -> Result<Val> {
        let to = to.unref();
        if val.ty == *to || matches!(to, Ty::Pointer(_) | Ty::Function) {
            return Ok(val);
        }
        if let Some(inner) = self.units.nullable(to) {
            if val.is_null() {
                return self.default_of(to);
            }
            let val = self.convert_as(val, &inner, explicit)?;
            return Ok(self.structure(to, vec![Val::bool(true), val]));
        }
        if self.units.nullable(&val.ty).is_some() && (explicit || !to.is_value()) {
            return match self.nullable_value(&val)? {
                Some(inner) => self.convert_as(inner, to, explicit),
                None if !to.is_value() => Ok(Val::new(to.clone(), Kind::Null)),
                None => {
                    bail!("System.InvalidOperationException: Nullable object must have a value.")
                }
            };
        }
        if val.is_null() {
            ensure!(!to.is_value(), "null cannot be a {}", self.units.name(to));
            return Ok(Val { ty: to.clone(), ..val });
        }
        if let Kind::Bits(bits) = val.kind {
            let kind = |ty: &Ty| match ty {
                Ty::Prim(kind) => Some(*kind),
                Ty::Pointer(_) => Some(UINTPTR),
                ty => self.units.underlying(ty).filter(|_| self.units.is_enum(ty)),
            };
            if let (Some(from), Some(wanted)) = (kind(&val.ty), kind(to))
                && number::is_number(from)
                && number::is_number(wanted)
            {
                // Only 0 becomes an enum without a cast.
                let is_enum = !matches!((&val.ty, to), (Ty::Prim(_), Ty::Prim(_)));
                let free = if is_enum { bits == 0 && from == I4 } else { self.distance(&val, to).is_some() };
                if explicit || free {
                    return Ok(Val::new(to.clone(), Kind::Bits(number::cast(from, bits, wanted))));
                }
            }
        }
        if self.units.is_a(&val.ty, to) {
            return Ok(val);
        }
        if let Some(method) = self.conversion(&val, to, explicit) {
            let val = self.convert_as(val, &method.signature.params[0].clone(), true)?;
            return self.call(&method, &[], &[val]);
        }
        let (from, to) = (self.units.name(&val.ty), self.units.name(to));
        match explicit {
            true => bail!("System.InvalidCastException: a {from} is no {to}"),
            false => bail!("a {from} cannot be used as {to}"),
        }
    }

    /// A struct made here, of its fields in order.
    pub fn structure(&self, ty: &Ty, vals: Vec<Val>) -> Val {
        let fields = self.units.fields(ty).into_iter().filter(|field| !field.is_static());
        Val::new(ty.clone(), Kind::Struct(Rc::new(fields.zip(vals.into_iter().map(Val::loose)).collect())))
    }

    /// Values that only live on the stack cannot go in or out of a call.
    fn can_run(&self, method: &Method) -> bool {
        let is_span = |ty: &Ty| {
            let attribute = "System.Runtime.CompilerServices.IsByRefLikeAttribute";
            let of = self.units.definition(ty.unref()).filter(|_| ty.unref().is_value());
            of.is_some_and(|(unit, token)| self.units.meta(unit).has_attribute(token, attribute))
        };
        let shape = &method.signature;
        !shape.params.iter().chain([&shape.returns]).any(is_span)
    }

    // Collections

    /// What a collection is of.
    pub fn item_type(&self, ty: &Ty) -> Option<Ty> {
        if let Ty::Array(of, 0) = ty {
            return Some((**of).clone());
        }
        let is = |ty: &&Ty| self.units.full_name(ty) == "System.Collections.Generic.IEnumerable`1";
        let own = Some(ty).filter(is).cloned();
        own.or_else(|| self.units.interfaces(ty).iter().find(is).cloned()).map(|ty| ty.args()[0].clone())
    }

    /// All items of a collection, and their type.
    pub fn items_of(&mut self, val: &Val) -> Result<(Ty, Vec<Val>)> {
        if let Kind::Text(text, _) = &val.kind {
            return Ok((Ty::Prim(CHAR), text.iter().map(|unit| Val::bits(CHAR, *unit as u64)).collect()));
        }
        let Some(of) = self.item_type(&val.ty) else {
            let object = Ty::Prim(OBJECT);
            ensure!(!self.units.methods(&val.ty, "GetEnumerator").is_empty(), "not a collection");
            let (walk, mut found) = (self.call_named(val, "GetEnumerator", &[])?, Vec::new());
            while self.call_named(&walk, "MoveNext", &[])?.as_bool() == Some(true) {
                found.push(self.property_of(&walk, "Current")?.loose());
            }
            return Ok((object, found));
        };
        if let Ty::Array(..) = val.ty {
            let (count, ..) = self.array(val)?;
            let items = (0..count).map(|index| self.element(val, index)).collect::<Result<_>>()?;
            return Ok((of, items));
        }
        let mut list = val.clone();
        if self.units.full_name(&val.ty) != "System.Collections.Generic.List`1" {
            let ty = self.units.find_ty("System.Collections.Generic.List`1", vec![of.clone()])?;
            list = self.construct_with(&ty, std::slice::from_ref(val))?;
        }
        let count = self.named_field(&list, "_size")?.as_bits().unwrap_or(0) as u32;
        let items = self.named_field(&list, "_items")?;
        let items = (0..count).map(|index| self.element(&items, index)).collect::<Result<_>>()?;
        Ok((of, items))
    }

    pub fn array_of(&mut self, of: &Ty, items: Vec<Val>) -> Result<Val> {
        let array = self.new_array(of, items.len() as u32)?;
        for (index, item) in items.into_iter().enumerate() {
            let item = self.convert(item, of)?;
            if !item.is_null() {
                self.store(&Place::Element { of: array.clone(), index: index as u32 }, &item)?;
            }
        }
        Ok(array)
    }

    fn construct_with(&mut self, ty: &Ty, args: &[Val]) -> Result<Val> {
        if args.is_empty() && ty.is_value() && self.units.methods(ty, ".ctor").is_empty() {
            return self.default_of(ty);
        }
        let found = self.units.methods(ty, ".ctor");
        let wanted: Vec<Option<&Val>> = args.iter().map(Some).collect();
        let choice = self
            .choose(&found, &wanted, &[])
            .with_context(|| format!("no such constructor of {}", self.units.name(ty)))?;
        let args = self.arrange(&choice, args)?;
        self.construct(&choice.method, &args)
    }

    // Choosing a method

    /// The method that fits the arguments best. A lambda fits none.
    fn choose(&self, methods: &[Method], args: &[Option<&Val>], types: &[Ty]) -> Option<Choice> {
        let mut best: Option<(u32, Choice)> = None;
        for method in methods {
            if !self.can_run(method) {
                continue;
            }
            for spread in [false, true] {
                let Some((cost, choice)) = self.fit(method, args, types, spread) else {
                    continue;
                };
                if best.as_ref().is_none_or(|(least, _)| cost < *least) {
                    best = Some((cost, choice));
                }
            }
        }
        best.map(|(_, choice)| choice)
    }

    fn fit(&self, method: &Method, args: &[Option<&Val>], types: &[Ty], spread: bool) -> Option<(u32, Choice)> {
        let shape = &method.signature;
        let meta = self.units.meta(method.unit);
        let mut params = shape.params.clone();
        let (mut cost, mut optional) = (0, 0);
        if spread {
            let attribute = "System.ParamArrayAttribute";
            let last = params.len() as u32;
            let row = meta.parameter_rows(method.token).find(|row| meta.cell(8, *row, 1) == last)?;
            let Some(Ty::Array(of, 0)) =
                params.pop().filter(|_| meta.has_attribute(crate::metadata::token(8, row), attribute))
            else {
                return None;
            };
            let more = args.len().checked_sub(params.len())?;
            params.extend(std::iter::repeat_n(*of, more));
            cost += 200;
        } else if params.len() > args.len() {
            if !(args.len()..params.len()).all(|at| self.is_optional(method, at)) {
                return None;
            }
            optional = params.len() - args.len();
            params.truncate(args.len());
            cost += 100;
        }
        if params.len() != args.len() {
            return None;
        }
        let mut found = vec![None; shape.generics as usize];
        if !types.is_empty() {
            if types.len() != found.len() {
                return None;
            }
            found = types.iter().cloned().map(Some).collect();
        }
        for (param, arg) in params.iter().zip(args) {
            self.infer(param.unref(), &(*arg)?.ty, &mut found);
        }
        let types = found.into_iter().collect::<Option<Vec<Ty>>>()?;
        cost += !types.is_empty() as u32;
        for (param, arg) in params.iter().zip(args) {
            cost += self.distance((*arg)?, &param.with(&[], &types))?;
        }
        Some((cost, Choice { method: method.clone(), types, spread, optional }))
    }

    /// Finds out what type parameters stand for.
    fn infer(&self, param: &Ty, arg: &Ty, found: &mut [Option<Ty>]) {
        match param {
            Ty::MVar(at) => {
                if let Some(slot) = found.get_mut(*at as usize)
                    && slot.is_none()
                {
                    *slot = Some(arg.clone());
                }
            }
            Ty::Array(of, _) => {
                if let Ty::Array(arg, _) = arg {
                    self.infer(of, arg, found);
                }
            }
            Ty::Class { unit, token, args, .. } if param.is_open() => {
                let same = |ty: &&Ty| matches!(ty, Ty::Class { unit: u, token: t, .. } if (u, t) == (unit, token));
                let line = self.units.line(arg);
                let interfaces = if self.units.is_interface(param) { self.units.interfaces(arg) } else { Vec::new() };
                if let Some(ty) = line.iter().chain(&interfaces).find(same) {
                    args.iter().zip(ty.args()).for_each(|(param, arg)| self.infer(param, arg, found));
                }
            }
            _ => {}
        }
    }

    /// The arguments as the chosen method wants them.
    fn arrange(&mut self, choice: &Choice, args: &[Val]) -> Result<Vec<Val>> {
        let params: Vec<Ty> = choice.method.signature.params.iter().map(|ty| ty.with(&[], &choice.types)).collect();
        let mut ready = Vec::new();
        let plain = if choice.spread { params.len() - 1 } else { args.len() };
        for (arg, param) in args[..plain].iter().zip(&params) {
            ready.push(match param {
                Ty::Ref(of) if arg.ty == **of => arg.clone(),
                _ => self.convert(arg.clone(), param)?,
            });
        }
        if choice.spread
            && let Some(Ty::Array(of, _)) = params.last()
        {
            ready.push(self.array_of(of, args[plain..].to_vec())?);
        }
        for at in params.len() - choice.optional..params.len() {
            ready.push(self.given(&choice.method, &choice.types, at)?);
        }
        Ok(ready)
    }

    /// The row of a parameter, counted from 0.
    fn parameter(&self, method: &Method, at: usize) -> Option<u32> {
        let meta = self.units.meta(method.unit);
        meta.parameter_rows(method.token).find(|row| meta.cell(8, *row, 1) == at as u32 + 1)
    }

    fn is_optional(&self, method: &Method, at: usize) -> bool {
        let row = self.parameter(method, at);
        row.is_some_and(|row| self.units.meta(method.unit).cell(8, row, 0) & 0x10 != 0)
    }

    /// What a parameter is when it is left out.
    fn given(&mut self, method: &Method, types: &[Ty], at: usize) -> Result<Val> {
        let ty = method.signature.params[at].with(&[], types).unref().clone();
        let row = self.parameter(method, at);
        let given = row.and_then(|row| self.units.meta(method.unit).constant(crate::metadata::token(8, row)));
        let given = given.map(|(kind, value)| match kind {
            0x12 => Val::null(),
            _ => crate::values::constant(kind, value, Ty::Prim(kind)),
        });
        match given {
            Some(val) if !(val.is_null() && ty.is_value()) => self.convert_as(val, &ty, true),
            _ => self.default_of(&ty),
        }
    }

    /// Methods of a type by name, the nearest first.
    fn all_methods(&self, ty: &Ty, name: &str) -> Vec<Method> {
        let mut found: Vec<Method> = Vec::new();
        let mut from = self.units.line(ty);
        from.extend(self.units.interfaces(ty));
        for ty in from {
            for method in self.units.methods(&ty, name) {
                if !found.iter().any(|other| *other.signature == *method.signature) {
                    found.push(method);
                }
            }
        }
        found
    }

    /// Whether two values are equal as the program sees it.
    pub fn equal(&mut self, a: &Val, b: &Val) -> Result<bool> {
        match (&a.kind, &b.kind) {
            (Kind::Null, _) | (_, Kind::Null) => Ok(a.is_null() && b.is_null()),
            (Kind::Text(a, _), Kind::Text(b, _)) => Ok(a == b),
            (Kind::Bits(x), Kind::Bits(y)) => match (&a.ty, &b.ty) {
                (Ty::Prim(a), Ty::Prim(b)) if number::is_number(*a) && number::is_number(*b) => {
                    let kind = number::meet(*a, *b);
                    let (x, y) = (number::cast(*a, *x, kind), number::cast(*b, *y, kind));
                    Ok(number::binary("==", kind, x, y)?.1 != 0)
                }
                _ => Ok(a.ty == b.ty && x == y),
            },
            _ if self.same_object(a, b) => Ok(true),
            _ => Ok(self.call_with_name(a, "Equals", std::slice::from_ref(b))?.as_bool() == Some(true)),
        }
    }

    fn call_with_name(&mut self, this: &Val, name: &str, args: &[Val]) -> Result<Val> {
        let methods: Vec<Method> =
            self.all_methods(&this.ty, name).into_iter().filter(|m| !m.signature.is_static).collect();
        let wanted: Vec<Option<&Val>> = args.iter().map(Some).collect();
        let choice = self.choose(&methods, &wanted, &[]).with_context(|| format!("no fitting method {name}"))?;
        let mut args = self.arrange(&choice, args)?;
        args.insert(0, this.clone());
        self.call(&choice.method, &choice.types, &args)
    }

    /// Which of two values comes first.
    fn compare(&mut self, a: &Val, b: &Val) -> Result<std::cmp::Ordering> {
        use std::cmp::Ordering;
        Ok(match (&a.kind, &b.kind, &a.ty, &b.ty) {
            (Kind::Null, ..) | (_, Kind::Null, ..) => b.is_null().cmp(&a.is_null()),
            (Kind::Text(a, _), Kind::Text(b, _), ..) => {
                let fold = |text: &[u16]| String::from_utf16_lossy(text).to_lowercase();
                fold(a).cmp(&fold(b)).then_with(|| b.cmp(a))
            }
            (Kind::Bits(x), Kind::Bits(y), Ty::Prim(kind), Ty::Prim(other)) if kind == other => {
                match number::binary("<", *kind, *x, *y)?.1 != 0 {
                    true => Ordering::Less,
                    false if number::binary("==", *kind, *x, *y)?.1 != 0 => Ordering::Equal,
                    false => Ordering::Greater,
                }
            }
            _ => self.call_with_name(a, "CompareTo", std::slice::from_ref(b))?.as_int().unwrap_or(0).cmp(&0),
        })
    }
}

struct Choice {
    method: Method,
    types: Vec<Ty>,
    /// The last arguments go into an array.
    spread: bool,
    /// How many parameters get their default.
    optional: usize,
}

impl<'e> Eval<'e> {
    fn text(&self, node: Node) -> &'e str {
        &self.code[node.byte_range()]
    }

    fn val(&mut self, node: Node) -> Result<Val> {
        let op = self.op(node)?;
        self.only_val(op)
    }

    fn only_val(&self, op: Op) -> Result<Val> {
        match op {
            Op::Val(val) => Ok(val),
            Op::Type(ty) => bail!("{} is a type", self.engine.units.name(&ty)),
            Op::Space(name) => bail!("the name {name} does not exist here"),
            Op::Methods(group) if self.engine.all_methods(&group.ty, &group.name).is_empty() => {
                bail!("{} has no {}", self.engine.units.name(&group.ty), group.name)
            }
            Op::Methods(group) => bail!("{} is a method", group.name),
        }
    }

    fn truth(&mut self, node: Node) -> Result<bool> {
        self.val(node)?.as_bool().with_context(|| format!("{} is not a truth value", self.text(node)))
    }

    fn field<'t>(&self, node: Node<'t>, name: &str) -> Result<Node<'t>> {
        node.child_by_field_name(name).with_context(|| format!("cannot read {}", self.text(node)))
    }

    fn first<'t>(&self, node: Node<'t>) -> Result<Node<'t>> {
        named(node).into_iter().next().with_context(|| format!("cannot read {}", self.text(node)))
    }

    fn op(&mut self, node: Node) -> Result<Op> {
        let calling = std::mem::take(&mut self.calling);
        Ok(Op::Val(match node.kind() {
            "parenthesized_expression" | "ref_expression" => return self.op(self.first(node)?),
            "checked_expression" => {
                let checked = self.text(node).starts_with("checked");
                let before = std::mem::replace(&mut self.checked, checked);
                let result = self.op(self.first(node)?);
                self.checked = before;
                return result;
            }
            "identifier" | "generic_name" => return self.name(node),
            "predefined_type" | "array_type" | "nullable_type" | "pointer_type" | "tuple_type" => {
                return Ok(Op::Type(self.ty(node)?));
            }
            "alias_qualified_name" => {
                let name = self.text(self.field(node, "name")?);
                return self.in_space("", name, &[]);
            }
            "qualified_name" => {
                let left = self.op(self.field(node, "qualifier")?)?;
                return self.member(left, self.field(node, "name")?, calling);
            }
            "this" | "base" => self.scene.this.clone().context("there is no `this` here")?,
            "integer_literal" | "real_literal" => self.number(self.text(node))?,
            "boolean_literal" => Val::bool(self.text(node) == "true"),
            "null_literal" => Val::null(),
            "character_literal" => {
                let text = literals::literal(self.text(node))?;
                Val::bits(CHAR, text.encode_utf16().next().context("an empty character")? as u64)
            }
            "string_literal" | "verbatim_string_literal" | "raw_string_literal" => self.string(node)?,
            "interpolated_string_expression" => self.interpolated(node)?,
            "member_access_expression" => {
                let left = match node.child_by_field_name("expression") {
                    Some(left) => self.op(left)?,
                    // `this` and `base` have no name of their own.
                    None => Op::Val(self.scene.this.clone().context("there is no `this` here")?),
                };
                let left = match left {
                    Op::Val(val) if self.text(node).contains("->") => Op::Val(self.pointed(&val)?),
                    left => left,
                };
                return self.member(left, self.field(node, "name")?, calling);
            }
            "conditional_access_expression" => {
                let of = self.val(self.field(node, "condition")?)?;
                let of = match self.engine.units.nullable(&of.ty) {
                    Some(_) => self.engine.nullable_value(&of)?.unwrap_or(Val::null()),
                    None => of,
                };
                if of.is_null() {
                    return Ok(Op::Val(Val::null()));
                }
                let then = *named(node).last().context("nothing after `?`")?;
                self.receivers.push(of);
                let result = self.op(then);
                self.receivers.pop();
                return result;
            }
            "member_binding_expression" => {
                let of = self.receivers.last().cloned().context("nothing before `?`")?;
                return self.member(Op::Val(of), self.field(node, "name")?, calling);
            }
            "element_access_expression" => {
                let of = self.val(self.field(node, "expression")?)?;
                self.index(of, self.field(node, "subscript")?)?
            }
            "element_binding_expression" => {
                let of = self.receivers.last().cloned().context("nothing before `?`")?;
                self.index(of, node)?
            }
            "invocation_expression" => self.invoke(node)?,
            "cast_expression" => self.cast(node)?,
            "as_expression" => {
                let val = self.val(self.field(node, "left")?)?;
                let ty = self.ty(self.field(node, "right")?)?;
                match self.is(&val, &ty) {
                    true if ty.is_value() => self.engine.convert_as(val, &ty, true)?,
                    true => val,
                    false => self.engine.default_of(&ty)?,
                }
            }
            "is_expression" => {
                let val = self.val(self.field(node, "left")?)?;
                let right = self.field(node, "right")?;
                Val::bool(self.is_like(&val, right)?)
            }
            "is_pattern_expression" => {
                let val = self.val(self.field(node, "expression")?)?;
                Val::bool(self.matches(&val, self.field(node, "pattern")?)?)
            }
            "switch_expression" => self.switch(node, None)?,
            "prefix_unary_expression" => self.prefix(node)?,
            "postfix_unary_expression" => {
                let of = self.first(node)?;
                let old = self.val(of)?;
                if self.text(node).ends_with('!') {
                    return Ok(Op::Val(old));
                }
                let new = self.binary(&self.text(node)[self.text(node).len() - 1..], old.clone(), Val::int(1))?;
                let new = self.engine.convert_as(new, &old.ty, true)?;
                self.assign(of, new)?;
                old.loose()
            }
            "binary_expression" => {
                let (left, right) = (self.field(node, "left")?, self.field(node, "right")?);
                let op = self.operator(left, right);
                match op {
                    "&&" => Val::bool(self.truth(left)? && self.truth(right)?),
                    "||" => Val::bool(self.truth(left)? || self.truth(right)?),
                    "??" => {
                        let left = self.val(left)?;
                        match self.inner(&left) {
                            Some(val) => val,
                            None => self.val_as(right, &left.ty)?,
                        }
                    }
                    op if is_open(left) => {
                        let right = self.val(right)?;
                        let left = self.val_as(left, &right.ty)?;
                        self.binary(op, left, right)?
                    }
                    op => {
                        let left = self.val(left)?;
                        let right = self.val_as(right, &left.ty)?;
                        self.binary(op, left, right)?
                    }
                }
            }
            "conditional_expression" => {
                let which = self.branch(node)?;
                self.val(which)?
            }
            "assignment_expression" => {
                let (left, right) = (self.field(node, "left")?, self.field(node, "right")?);
                match self.operator(left, right).strip_suffix('=').unwrap_or_default() {
                    "" => self.assign_node(left, right)?,
                    "??" => {
                        let old = self.val(left)?;
                        match self.inner(&old) {
                            Some(_) => old,
                            None => self.assign_node(left, right)?,
                        }
                    }
                    op => {
                        let old = self.val(left)?;
                        let (ty, right) = (old.ty.clone(), self.val(right)?);
                        let val = self.binary(op, old, right)?;
                        let val = self.engine.convert_as(val, &ty, true)?;
                        self.assign(left, val)?
                    }
                }
            }
            "default_expression" => match node.child_by_field_name("type") {
                Some(ty) => {
                    let ty = self.ty(ty)?;
                    self.engine.default_of(&ty)?
                }
                None => Val::null(),
            },
            "typeof_expression" => {
                let of = self.field(node, "type")?;
                self.type_named(of)?
            }
            "sizeof_expression" => {
                let ty = self.ty(self.field(node, "type")?)?;
                Val::int(self.size(&ty)? as i32)
            }
            "tuple_expression" | "anonymous_object_creation_expression" => self.tuple(node)?,
            "object_creation_expression" => {
                let ty = self.ty(self.field(node, "type")?)?;
                self.create(&ty, node)?
            }
            "implicit_object_creation_expression" => bail!("it is not known here what type `new(…)` makes"),
            "array_creation_expression" | "implicit_array_creation_expression" => self.new_array(node)?,
            "stackalloc_expression" | "implicit_stackalloc_expression" => self.new_array(node)?,
            "collection_expression" => {
                let items = self.items_in(node, None)?;
                self.array_from(items)?
            }
            "range_expression" => self.range(node)?,
            "query_expression" => self.query_expression(node)?,
            "throw_expression" => {
                let thrown = self.val(self.first(node)?)?;
                self.throw(&thrown)?
            }
            "with_expression" => {
                let parts = named(node);
                let of = self.val(parts[0])?;
                let copy = match &of.kind {
                    Kind::Struct(_) => self.placed(of)?,
                    _ => self.engine.call_named(&of, "<Clone>$", &[])?,
                };
                for part in &parts[1..] {
                    let part = named(*part);
                    let target = self.member_target(&copy, self.text(part[0]))?;
                    let val = self.val_as(*part.last().context("no value")?, &self.wanted_by(&target)?)?;
                    self.put(target, val)?;
                }
                self.fresh(copy)?
            }
            "await_expression" => {
                let task = self.val(self.first(node)?)?;
                let done = self.engine.property_of(&task, "IsCompleted")?;
                ensure!(done.as_bool() == Some(true), "it has not finished yet");
                match self.engine.units.property(&task.ty, "Result") {
                    Some(result) => self.engine.get(Some(&task), &result)?,
                    None => Val::new(Ty::Prim(VOID), Kind::Void),
                }
            }
            "lambda_expression" | "anonymous_method_expression" => {
                bail!("a lambda cannot stand alone")
            }
            _ => bail!("the debugger cannot evaluate `{}`", self.text(node)),
        }))
    }

    /// The text between two nodes.
    fn operator(&self, left: Node, right: Node) -> &'e str {
        self.code[left.end_byte()..right.start_byte()].trim()
    }

    // Names

    fn name(&mut self, node: Node) -> Result<Op> {
        let (name, types) = self.split_name(node)?;
        if types.is_empty() {
            if let Some((_, val)) = self.vars.iter().rev().find(|(var, _)| var == name) {
                return Ok(Op::Val(val.clone()));
            }
            if let Some(var) = self.scene.var(name) {
                return var.val.clone().map(Op::Val).map_err(|error| anyhow!(error));
            }
            if name == "__exception" {
                return self.engine.thrown.clone().map(Op::Val).context("no exception was thrown");
            }
        }
        let scene = self.scene.clone();
        if let Some(this) = &scene.this
            && let Some(op) = self.member_of(&this.ty, Some(this), name, &types)?
        {
            return Ok(op);
        }
        let mut owner = scene.owner.clone();
        while let Some(ty) = owner {
            if let Some(op) = self.member_of(&ty, None, name, &types)? {
                return Ok(op);
            }
            owner = self.outer(&ty);
        }
        if let Some((_, ty)) = scene.types.iter().find(|(parameter, _)| parameter == name) {
            return Ok(Op::Type(ty.clone()));
        }
        if let Some(ty) = self.find_type(name, &types)? {
            return Ok(Op::Type(ty));
        }
        for import in &scene.imports {
            match import {
                Import::Type(token) => {
                    let ty = self.engine.units.resolve_token(scene.unit, *token);
                    if let Some(op) = self.member_of(&ty, None, name, &types)? {
                        return Ok(op);
                    }
                }
                Import::Alias(alias, space) if alias == name => {
                    return Ok(Op::Space(space.clone()));
                }
                _ => {}
            }
        }
        ensure!(self.is_space(name), "the name {name} does not exist here");
        Ok(Op::Space(name.into()))
    }

    fn split_name(&mut self, node: Node) -> Result<(&'e str, Vec<Ty>)> {
        if node.kind() != "generic_name" {
            return Ok((self.text(node).trim_start_matches('@'), Vec::new()));
        }
        let parts = named(node);
        let types = named(parts[1]).into_iter().map(|ty| self.ty(ty)).collect::<Result<Vec<_>>>()?;
        Ok((self.text(parts[0]), types))
    }

    fn outer(&self, ty: &Ty) -> Option<Ty> {
        let (unit, token) = self.engine.units.definition(ty)?;
        let meta = self.engine.units.meta(unit);
        let outer = meta.outer(token)?;
        let count = meta.generic_names(outer).len();
        Some(self.engine.units.named(unit, outer, ty.args().iter().take(count).cloned().collect()))
    }

    fn is_space(&self, name: &str) -> bool {
        let units = &self.engine.units;
        let start = format!("{name}.");
        (0..units.all.len()).any(|unit| {
            units.all[unit].loaded && units.meta(unit).all_types().keys().any(|name| name.starts_with(&start))
        })
    }

    /// The namespaces in which a name is looked up, the nearest first.
    fn spaces(&self) -> Vec<String> {
        let mut found = Vec::new();
        if let Some(owner) = &self.scene.owner {
            let full = self.engine.units.full_name(owner);
            let mut space = full.split('+').next().unwrap_or_default();
            while let Some((outer, _)) = space.rsplit_once('.') {
                found.push(outer.to_string());
                space = outer;
            }
        }
        found.push(String::new());
        found.extend(self.scene.imports.iter().filter_map(|import| match import {
            Import::Namespace(name) => Some(name.clone()),
            _ => None,
        }));
        found
    }

    fn find_type(&self, name: &str, types: &[Ty]) -> Result<Option<Ty>> {
        let units = &self.engine.units;
        for import in &self.scene.imports {
            if let Import::TypeAlias(alias, token) = import
                && alias == name
            {
                return Ok(Some(units.resolve_token(self.scene.unit, *token)));
            }
        }
        let name = with_arity(name, types);
        let mut spaces = self.spaces();
        if self.scene.imports.is_empty() {
            spaces.push("System".into());
        }
        Ok(spaces.iter().find_map(|space| units.find_ty(&join(space, &name), types.to_vec()).ok()))
    }

    fn in_space(&self, space: &str, name: &str, types: &[Ty]) -> Result<Op> {
        let full = join(space, name);
        if let Ok(ty) = self.engine.units.find_ty(&with_arity(&full, types), types.to_vec()) {
            return Ok(Op::Type(ty));
        }
        ensure!(self.is_space(&full), "{full} does not exist, or the program has not loaded it");
        Ok(Op::Space(full))
    }

    fn ty(&mut self, node: Node) -> Result<Ty> {
        Ok(match node.kind() {
            "predefined_type" if self.text(node) == "decimal" => {
                self.engine.units.find_ty("System.Decimal", Vec::new())?
            }
            "predefined_type" => keyword(self.text(node)).context("an unknown type")?,
            "array_type" => {
                // In `int[][,]` the first brackets are the outer array.
                let (mut of, mut ranks) = (node, Vec::new());
                while of.kind() == "array_type" {
                    let rank = self.field(of, "rank")?;
                    ranks.push(rank.children(&mut rank.walk()).filter(|part| part.kind() == ",").count() as u32);
                    of = self.field(of, "type")?;
                }
                let of = self.ty(of)?;
                let array = |of, commas| Ty::Array(Box::new(of), if commas == 0 { 0 } else { commas + 1 });
                ranks.into_iter().fold(of, array)
            }
            "pointer_type" => Ty::Pointer(Box::new(self.ty(self.first(node)?)?)),
            "nullable_type" => {
                let of = self.ty(self.first(node)?)?;
                match of.is_value() {
                    true => self.engine.units.find_ty("System.Nullable`1", vec![of])?,
                    false => of,
                }
            }
            "tuple_type" => {
                let (mut parts, mut names) = (Vec::new(), Vec::new());
                for part in named(node) {
                    parts.push(self.ty(self.field(part, "type")?)?);
                    names.push(part.child_by_field_name("name").map(|name| self.text(name).to_string()));
                }
                let ty = self.tuple_type(parts)?;
                self.names.push((ty.clone(), names));
                ty
            }
            _ => match self.op(node)? {
                Op::Type(ty) => ty,
                // A property may have the name of its type.
                _ => {
                    let (name, types) = self.split_name(node)?;
                    self.find_type(name, &types)?.with_context(|| format!("{name} is not a type"))?
                }
            },
        })
    }

    fn tuple_type(&self, mut parts: Vec<Ty>) -> Result<Ty> {
        if parts.len() > 7 {
            let rest = parts.split_off(7);
            parts.push(self.tuple_type(rest)?);
        }
        self.engine.units.find_ty(&format!("System.ValueTuple`{}", parts.len()), parts)
    }

    /// `typeof(T)`, also for `List<>`.
    fn type_named(&mut self, node: Node) -> Result<Val> {
        let text = self.text(node);
        let open = text.find('<').filter(|at| text[at + 1..].trim_end_matches('>').trim_matches([',', ' ']).is_empty());
        let Some(at) = open else {
            let ty = self.ty(node)?;
            return self.engine.type_object(&ty);
        };
        let types = vec![Ty::Prim(OBJECT); text.matches(',').count() + 1];
        let ty = self.find_type(&text[..at], &types)?.with_context(|| format!("{text} is not a type"))?;
        let ty = self.engine.type_object(&ty)?;
        self.engine.call_with_name(&ty, "GetGenericTypeDefinition", &[])
    }

    // Members

    fn member(&mut self, left: Op, node: Node, calling: bool) -> Result<Op> {
        let (name, types) = self.split_name(node)?;
        let (ty, this) = match left {
            Op::Space(space) => return self.in_space(&space, name, &types),
            Op::Type(ty) => (ty, None),
            Op::Val(val) => {
                ensure!(!val.is_null(), "System.NullReferenceException: there is no {name} of null");
                (val.ty.clone(), Some(val))
            }
            Op::Methods(group) => bail!("{} is a method", group.name),
        };
        // In `list.Count()` the property is not what is meant.
        let callable = |engine: &Engine, op: &Op| match op {
            Op::Val(val) => val.is_null() || !engine.all_methods(&val.ty, "Invoke").is_empty(),
            _ => true,
        };
        if let Some(op) = self.member_of(&ty, this.as_ref(), name, &types)?
            && (!calling || callable(self.engine, &op))
        {
            return Ok(op);
        }
        if let Some(this) = this.as_ref().filter(|_| !calling)
            && let Some(val) = self.extension_property(this, name)?
        {
            return Ok(Op::Val(val));
        }
        if this.is_some() {
            // It may be an extension, which is known only when it is called.
            return Ok(Op::Methods(Group { this, ty, name: name.into(), types }));
        }
        bail!("{} has no {name}", self.engine.units.name(&ty))
    }

    fn member_of(&mut self, ty: &Ty, this: Option<&Val>, name: &str, types: &[Ty]) -> Result<Option<Op>> {
        if types.is_empty() {
            if let Some(this) = this
                && let Some(val) = self.known_member(this, name)?
            {
                return Ok(Some(Op::Val(val)));
            }
            match self.data_member(ty, name) {
                Some(Data::Field(field)) => {
                    let val = match this {
                        Some(this) if !field.is_static() => self.engine.field_of(this, &field),
                        _ if field.is_static() => self.engine.static_field(&field),
                        _ => return Ok(None),
                    };
                    self.learn_from(field.unit, field.token, &field.ty);
                    return val.map(|val| Some(Op::Val(val)));
                }
                Some(Data::Property(property)) => {
                    let is_static = property.getter.as_ref().is_some_and(|getter| getter.signature.is_static);
                    if this.is_none() && !is_static {
                        return Ok(None);
                    }
                    let this = this.filter(|_| !is_static);
                    if let Some(getter) = &property.getter {
                        self.learn_from(property.unit, property.token, &getter.signature.returns);
                    }
                    return self.engine.get(this, &property).map(|val| Some(Op::Val(val)));
                }
                None => {}
            }
        }
        let units = &self.engine.units;
        if units.line(ty).iter().chain(&units.interfaces(ty)).any(|ty| !units.methods(ty, name).is_empty()) {
            let group = Group { this: this.cloned(), ty: ty.clone(), name: name.into(), types: types.to_vec() };
            return Ok(Some(Op::Methods(group)));
        }
        if this.is_none()
            && let Some(nested) = units.nested(ty, &with_arity(name, types))
        {
            return Ok(Some(Op::Type(match nested {
                Ty::Class { unit, token, value, mut args } => {
                    args.extend(types.iter().cloned());
                    Ty::Class { unit, token, value, args }
                }
                other => other,
            })));
        }
        if let Some(this) = this.filter(|_| types.is_empty()) {
            return Ok(self.tuple_part(this, name)?.map(Op::Val));
        }
        Ok(None)
    }

    /// Members that can be told without asking the program.
    fn known_member(&self, this: &Val, name: &str) -> Result<Option<Val>> {
        if let (Kind::Text(text, _), "Length") = (&this.kind, name) {
            return Ok(Some(Val::int(text.len() as i32)));
        }
        if let (Ty::Array(..), "Length") = (&this.ty, name) {
            return Ok(Some(Val::int(self.engine.array(this)?.0 as i32)));
        }
        if self.engine.units.nullable(&this.ty).is_some() {
            let inner = self.engine.nullable_value(this)?;
            return Ok(match name {
                "HasValue" => Some(Val::bool(inner.is_some())),
                "Value" => Some(inner.context("System.InvalidOperationException: Nullable object must have a value.")?),
                _ => None,
            });
        }
        Ok(None)
    }

    fn data_member(&self, ty: &Ty, name: &str) -> Option<Data> {
        let units = &self.engine.units;
        let mut from = units.line(ty);
        if units.is_interface(ty) {
            from.extend(units.interfaces(ty));
        }
        from.iter().find_map(|ty| {
            let field = units.fields(ty).into_iter().find(|field| field.name == name).map(Data::Field);
            field.or_else(|| units.properties(ty).into_iter().find(|p| p.name == name).map(Data::Property))
        })
    }

    /// What is at an index, given in `[…]`.
    fn index(&mut self, of: Val, subscript: Node) -> Result<Val> {
        ensure!(!of.is_null(), "System.NullReferenceException: there is nothing in null");
        let at = self.positions(&of, subscript)?;
        if at.len() == 1 && self.engine.units.full_name(&at[0].ty) == "System.Range" {
            return self.slice(of, &at[0]);
        }
        match (&of.kind, &of.ty) {
            (Kind::Text(text, _), _) => {
                let unit = at[0].as_int().and_then(|at| text.get(usize::try_from(at).ok()?));
                Ok(Val::bits(CHAR, *unit.context("System.IndexOutOfRangeException: outside the string")? as u64))
            }
            (_, Ty::Array(..)) => {
                let (_, sizes, lows) = self.engine.array(&of)?;
                ensure!(at.len() == sizes.len(), "the array has {} dimensions", sizes.len());
                let mut index = 0;
                for ((at, size), low) in at.iter().zip(&sizes).zip(&lows) {
                    let at = at.as_int().context("the index is not a number")? - *low as i64;
                    ensure!((0..*size as i64).contains(&at), "System.IndexOutOfRangeException: outside the array");
                    index = index * size + at as u32;
                }
                self.engine.element(&of, index)
            }
            (_, Ty::Pointer(_)) => {
                let by = at[0].as_int().context("the index is not a number")?;
                let moved = self.moved(&of, by)?;
                self.pointed(&moved)
            }
            _ => {
                let methods = self.engine.all_methods(&of.ty, "get_Item");
                let val = self.engine.call_with_name(&of, "get_Item", &at)?;
                if let Some(method) = methods.first() {
                    self.learn_from_result(method, &[]);
                }
                Ok(val)
            }
        }
    }

    fn count(&mut self, of: &Val) -> Result<i64> {
        if let Some(val) = self.known_member(of, "Length")? {
            return Ok(val.as_int().unwrap_or(0));
        }
        let count = self.engine.property_of(of, "Length").or_else(|_| self.engine.property_of(of, "Count"))?;
        count.as_int().context("its length is not known")
    }

    /// What is in the brackets, with indexes from the end counted from the
    /// start.
    fn positions(&mut self, of: &Val, subscript: Node) -> Result<Vec<Val>> {
        let args = self.arguments(subscript)?;
        let methods = self.engine.all_methods(&of.ty, "get_Item");
        let args = self.settle(&methods, args, &[])?;
        let mut found = self.plain(args)?;
        for at in &mut found {
            if self.engine.units.full_name(&at.ty) == "System.Index" {
                let count = self.count(of)?;
                *at = Val::int(self.index_in(at, count)? as i32);
            }
        }
        ensure!(!found.is_empty(), "no index");
        Ok(found)
    }

    /// Where a range begins and ends in a collection of a length.
    fn ends_in(&self, range: &Val, count: i64) -> Result<(i64, i64)> {
        ensure!(self.engine.units.full_name(&range.ty) == "System.Range", "not a range");
        let (from, to) = ("<Start>k__BackingField", "<End>k__BackingField");
        let (from, to) = (self.engine.named_field(range, from)?, self.engine.named_field(range, to)?);
        Ok((self.index_in(&from, count)?, self.index_in(&to, count)?))
    }

    fn slice(&mut self, of: Val, range: &Val) -> Result<Val> {
        let count = self.count(&of)?;
        let (from, to) = self.ends_in(range, count)?;
        ensure!(0 <= from && from <= to && to <= count, "System.ArgumentOutOfRangeException: outside the collection");
        if let Kind::Text(text, _) = &of.kind {
            return Ok(Val::text(&String::from_utf16_lossy(&text[from as usize..to as usize])));
        }
        let (ty, items) = self.engine.items_of(&of)?;
        self.engine.array_of(&ty, items[from as usize..to as usize].to_vec())
    }

    // Calls

    /// An argument, or an expression that is used as one.
    fn argument<'t>(&mut self, node: Node<'t>) -> Result<Argument<'t>> {
        let is_argument = node.kind() == "argument";
        let of = if is_argument { *named(node).last().context("an empty argument")? } else { node };
        let name = node.child_by_field_name("name").filter(|_| is_argument);
        let name = name.map(|name| self.text(name).to_string());
        let before = self.code[node.start_byte()..of.start_byte()].rsplit(':').next().unwrap_or_default().trim();
        let mut arg = Argument { name, by_ref: matches!(before, "ref" | "out"), ..Argument::default() };
        match of.kind() {
            "lambda_expression" | "anonymous_method_expression" => arg.code = Some(Code::Lambda(of)),
            "declaration_expression" => {
                arg.open = Some((of, Some(self.text(self.field(of, "name")?).to_string())));
            }
            "identifier" if before == "out" && self.text(of) == "_" => arg.open = Some((of, Some("_".into()))),
            _ if is_open(of) => arg.open = Some((of, None)),
            _ => match self.op(of)? {
                Op::Methods(group) if !self.engine.all_methods(&group.ty, &group.name).is_empty() => {
                    arg.code = Some(Code::Methods(Rc::new(group)));
                }
                op => {
                    let val = self.only_val(op)?;
                    if arg.by_ref {
                        ensure!(val.place.is_some(), "only variables of the program can be passed by reference");
                        ensure!(self.engine.may_change, "this would change the program");
                    }
                    arg.val = Some(val);
                }
            },
        }
        Ok(arg)
    }

    fn arguments<'t>(&mut self, node: Node<'t>) -> Result<Vec<Argument<'t>>> {
        named(node).into_iter().map(|arg| self.argument(arg)).collect()
    }

    fn plain(&self, args: Vec<Argument>) -> Result<Vec<Val>> {
        let args = args.into_iter().map(|arg| {
            if let Some(name) = arg.name {
                bail!("there is no parameter {name}");
            }
            ensure!(arg.code.is_none(), "a lambda cannot be passed to the program");
            arg.val.context("it is not known what an argument without a type is meant to be")
        });
        args.collect()
    }

    fn invoke(&mut self, node: Node) -> Result<Val> {
        let (function, args) = (self.field(node, "function")?, self.field(node, "arguments")?);
        if function.kind() == "is_pattern_expression" {
            // How `value is Point(1, 2)` is read when nothing follows.
            let val = self.val(self.field(function, "expression")?)?;
            let ty = self.ty(self.first(self.field(function, "pattern")?)?)?;
            return Ok(Val::bool(self.fits_call(&val, &ty, args)?));
        }
        if self.text(function) == "nameof" {
            let (mut depth, mut text) = (0, String::new());
            for c in self.text(args).trim_matches(['(', ')', ' ']).chars() {
                depth += (c == '<') as i32;
                if depth == 0 {
                    text.push(c);
                }
                depth -= (c == '>') as i32;
            }
            let name = text.rsplit('.').next().unwrap_or(&text);
            return Ok(Val::text(name.trim().trim_start_matches('@')));
        }
        self.calling = true;
        let mut group = match self.op(function)? {
            Op::Methods(group) => group,
            Op::Val(val) if val.is_null() => bail!("System.NullReferenceException: {} is null", self.text(function)),
            Op::Val(val) => Group { ty: val.ty.clone(), this: Some(val), name: "Invoke".into(), types: Vec::new() },
            _ => bail!("{} is not a method", self.text(function)),
        };
        if group.this.as_ref().is_some_and(|this| self.engine.units.nullable(&this.ty).is_some())
            && let Some(inner) = self.engine.nullable_value(group.this.as_ref().expect("checked"))?
            && !matches!(group.name.as_str(), "GetValueOrDefault")
        {
            group.ty = inner.ty.clone();
            group.this = Some(inner);
        }
        let args = self.arguments(args)?;
        let mut methods = self.engine.all_methods(&group.ty, &group.name);
        methods.retain(|method| method.signature.is_static || group.this.is_some());
        let settled = self.settle(&methods, args.clone(), &group.types);
        if let Ok(args) = &settled
            && let Some(choice) = self.fitting(&methods, args, &group.types)
        {
            return self.call_with(choice, group.this, args);
        }
        let Some(this) = &group.this else {
            settled.map(drop)?;
            return Err(self.no_fit(&group, &methods));
        };
        let extensions = self.extensions(&group.name);
        let mut all = vec![Argument { val: Some(this.clone()), ..Argument::default() }];
        all.extend(args.iter().cloned());
        if let Ok(all) = self.settle(&extensions, all, &group.types)
            && let Some(choice) = self.fitting(&extensions, &all, &group.types)
        {
            return self.call_with(choice, None, &all);
        }
        let has_code = args.iter().any(|arg| arg.code.is_some());
        match self.query(this, &group.name, &group.types, &args)? {
            Some(val) => Ok(val),
            None if has_code && !(methods.is_empty() && extensions.is_empty()) => {
                bail!("a lambda cannot be passed to the program")
            }
            None => {
                settled.map(drop)?;
                Err(self.no_fit(&group, &methods))
            }
        }
    }

    fn fitting(&self, methods: &[Method], args: &[Argument], types: &[Ty]) -> Option<Choice> {
        let vals: Vec<Option<&Val>> = args.iter().map(|arg| arg.val.as_ref()).collect();
        self.engine.choose(methods, &vals, types)
    }

    fn call_with(&mut self, choice: Choice, this: Option<Val>, args: &[Argument]) -> Result<Val> {
        let mut ready = self.engine.arrange(&choice, &self.plain(args.to_vec())?)?;
        if !choice.method.signature.is_static {
            ready.insert(0, this.context("no object to call it on")?);
        }
        let result = self.engine.call(&choice.method, &choice.types, &ready)?;
        self.learn_from_result(&choice.method, &choice.types);
        for arg in args {
            if let (Some((_, Some(name))), Some(val)) = (&arg.open, &arg.val) {
                let now = self.now(val)?;
                self.name_it(name, &now);
            }
        }
        if args.iter().any(|arg| arg.by_ref && arg.open.is_none()) {
            self.scene = Rc::new(self.engine.refresh(&self.scene));
        }
        Ok(result)
    }

    /// Learns what the parts of the tuples are called that a method gives.
    fn learn_from_result(&mut self, method: &Method, types: &[Ty]) {
        let meta = self.engine.units.meta(method.unit);
        let row = meta.parameter_rows(method.token).find(|row| meta.cell(8, *row, 1) == 0);
        if let Some(row) = row {
            let returns = method.signature.returns.with(&[], types);
            self.learn_from(method.unit, crate::metadata::token(8, row), &returns);
        }
    }

    fn no_fit(&self, group: &Group, methods: &[Method]) -> anyhow::Error {
        let ty = self.engine.units.name(&group.ty);
        match methods.is_empty() {
            true => anyhow!("{ty} has no {}", group.name),
            false => anyhow!("the arguments do not fit {ty}.{}", group.name),
        }
    }

    /// `extension(T of) { public int Name => … }`
    fn extension_property(&mut self, this: &Val, name: &str) -> Result<Option<Val>> {
        let mut getters = self.extensions(&format!("get_{name}"));
        getters.retain(|getter| getter.signature.params.len() == 1);
        let Some(choice) = self.engine.choose(&getters, &[Some(this)], &[]) else { return Ok(None) };
        let ready = self.engine.arrange(&choice, std::slice::from_ref(this))?;
        self.engine.call(&choice.method, &choice.types, &ready).map(Some)
    }

    /// Extension methods with a name that the code can see.
    fn extensions(&self, name: &str) -> Vec<Method> {
        const EXTENSION: &str = "System.Runtime.CompilerServices.ExtensionAttribute";
        let units = &self.engine.units;
        let spaces = self.spaces();
        let mut found = Vec::new();
        for unit in (0..units.all.len()).filter(|unit| units.all[*unit].loaded) {
            let meta = units.meta(unit);
            for (full, token) in meta.all_types() {
                let space = full.rsplit_once('.').map_or("", |(space, _)| space);
                if full.contains('+') || !spaces.iter().any(|known| known == space) {
                    continue;
                }
                let methods = meta.methods(*token).filter(|method| meta.method_name(*method) == name);
                // Only the class says so for the getters of properties.
                let marked = |method: &u32| {
                    meta.has_attribute(if name.starts_with("get_") { *token } else { *method }, EXTENSION)
                };
                for method in methods.filter(marked) {
                    found.push(units.method(&units.named(unit, *token, Vec::new()), unit, method));
                }
            }
        }
        found
    }

    // Changing things


    fn member_target(&mut self, of: &Val, name: &str) -> Result<Target> {
        match self.data_member(&of.ty, name) {
            Some(Data::Field(field)) => self.field_target(Some(of), &field),
            Some(Data::Property(property)) => {
                let setter = property.setter.with_context(|| format!("{name} cannot be set"))?;
                let args = if setter.signature.is_static { vec![] } else { vec![of.clone()] };
                Ok(Target::Setter(setter, args))
            }
            None => bail!("{} has no {name}", self.engine.units.name(&of.ty)),
        }
    }

    fn field_target(&mut self, of: Option<&Val>, field: &Field) -> Result<Target> {
        ensure!(!field.is_const(), "{} is a constant", field.name);
        let now = match of {
            Some(of) if !field.is_static() => self.engine.field_of(of, field)?,
            _ => self.engine.static_field(field)?,
        };
        let place = now.place.clone().context("a copy cannot be changed")?;
        Ok(Target::Place(place, now))
    }

    fn target(&mut self, node: Node) -> Result<Target> {
        match node.kind() {
            "parenthesized_expression" => return self.target(self.first(node)?),
            "identifier" => {
                let name = self.text(node);
                if let Some(at) = self.vars.iter().rposition(|(var, _)| var == name) {
                    return Ok(Target::Var(at));
                }
                if self.scene.var(name).is_none() {
                    let scene = self.scene.clone();
                    if let Some(this) = &scene.this
                        && self.data_member(&this.ty, name).is_some()
                    {
                        return self.member_target(this, name);
                    }
                    if let Some(owner) = &scene.owner {
                        return self.static_target(owner, name);
                    }
                }
            }
            "member_access_expression" => {
                let left = match node.child_by_field_name("expression") {
                    Some(left) => self.op(left)?,
                    None => Op::Val(self.scene.this.clone().context("there is no `this` here")?),
                };
                let name = self.text(self.field(node, "name")?);
                match left {
                    Op::Val(of) => return self.member_target(&of, name),
                    Op::Type(ty) => return self.static_target(&ty, name),
                    _ => {}
                }
            }
            "element_access_expression" => {
                let of = self.val(self.field(node, "expression")?)?;
                return self.item_target(&of, self.field(node, "subscript")?);
            }
            _ => {}
        }
        let now = self.val(node)?;
        let place = now.place.clone().with_context(|| format!("{} cannot be changed", self.text(node)))?;
        Ok(Target::Place(place, now))
    }

    /// Where `of[…] = …` puts a value.
    fn item_target(&mut self, of: &Val, subscript: Node) -> Result<Target> {
        ensure!(!of.is_null(), "System.NullReferenceException: there is nothing in null");
        if matches!(of.ty, Ty::Array(..) | Ty::Pointer(_)) {
            let now = self.index(of.clone(), subscript)?;
            return Ok(Target::Place(now.place.clone().context("this cannot be changed")?, now));
        }
        let mut args = vec![of.clone()];
        args.extend(self.positions(of, subscript)?);
        let setters = self.engine.all_methods(&of.ty, "set_Item").into_iter();
        let fits = |setter: &Method| {
            let params = setter.signature.params.iter();
            setter.signature.params.len() == args.len()
                && params.zip(&args[1..]).all(|(ty, arg)| self.engine.distance(arg, ty).is_some())
        };
        let setter = setters.filter(fits).next().context("this cannot be set")?;
        for (arg, ty) in args[1..].iter_mut().zip(&setter.signature.params) {
            *arg = self.engine.convert(arg.clone(), ty)?;
        }
        Ok(Target::Setter(setter, args))
    }

    fn static_target(&mut self, ty: &Ty, name: &str) -> Result<Target> {
        match self.data_member(ty, name) {
            Some(Data::Field(field)) if field.is_static() => self.field_target(None, &field),
            Some(Data::Property(Property { setter: Some(setter), .. })) if setter.signature.is_static => {
                Ok(Target::Setter(setter, Vec::new()))
            }
            _ => bail!("the name {name} does not exist here"),
        }
    }

    fn assign(&mut self, to: Node, val: Val) -> Result<Val> {
        let target = self.target(to)?;
        self.set(target, val)
    }

    /// Changes something that was there before.
    fn set(&mut self, target: Target, val: Val) -> Result<Val> {
        let is_own = matches!(target, Target::Var(_));
        ensure!(is_own || self.engine.may_change, "this would change the program");
        self.put(target, val)
    }

    fn put(&mut self, target: Target, val: Val) -> Result<Val> {
        match target {
            Target::Place(place, now) => {
                let ty = self.engine.type_at(&place, &now);
                let val = self.engine.convert(val, &ty)?;
                self.engine.store(&place, &val)?;
                self.scene = Rc::new(self.engine.refresh(&self.scene));
                self.engine.again(&place)
            }
            Target::Setter(setter, mut args) => {
                let ty = setter.signature.params.last().context("not a setter")?;
                let val = self.engine.convert(val, ty)?;
                args.push(val.clone());
                self.engine.call(&setter, &[], &args)?;
                Ok(val.loose())
            }
            Target::Var(at) => {
                let ty = self.vars[at].1.ty.clone();
                let val = if ty.is_value() { self.engine.convert(val, &ty)? } else { val };
                self.vars[at].1 = val.loose();
                Ok(self.vars[at].1.clone())
            }
        }
    }

    // Operators

    fn prefix(&mut self, node: Node) -> Result<Val> {
        let of = self.first(node)?;
        let op = self.code[node.start_byte()..of.start_byte()].trim();
        if let "++" | "--" = op {
            let old = self.val(of)?;
            let (ty, new) = (old.ty.clone(), self.binary(&op[1..], old, Val::int(1))?);
            let new = self.engine.convert_as(new, &ty, true)?;
            return self.assign(of, new);
        }
        if op == "^" {
            let back = self.val(of)?.as_int().context("the index is not a number")?;
            return self.from_end(back);
        }
        // The smallest number has no positive counterpart.
        if op == "-" && matches!(self.text(of), "2147483648") {
            return Ok(Val::int(i32::MIN));
        }
        let val = self.val(of)?;
        self.unary(op, val)
    }

    fn unary(&mut self, op: &str, val: Val) -> Result<Val> {
        if self.engine.units.nullable(&val.ty).is_some() {
            return match self.engine.nullable_value(&val)? {
                Some(val) => self.unary(op, val),
                None => Ok(Val::null()),
            };
        }
        let zero = Val::int(0);
        Ok(match (op, &val.ty, &val.kind) {
            ("!", Ty::Prim(BOOL), Kind::Bits(bits)) => Val::bool(*bits == 0),
            ("+", Ty::Prim(kind), _) if number::is_number(*kind) => self.binary("+", zero, val)?,
            ("-", Ty::Prim(kind), Kind::Bits(bits)) if number::is_float(*kind) => {
                Val::bits(*kind, bits ^ if *kind == R4 { 1 << 31 } else { 1 << 63 })
            }
            ("-", Ty::Prim(kind), _) if number::is_number(*kind) => self.binary("-", zero, val)?,
            ("~", ty, Kind::Bits(bits)) => {
                let kind = match ty {
                    Ty::Prim(kind) => number::meet(*kind, I4.min(*kind)),
                    ty => self.engine.units.underlying(ty).unwrap_or(I4),
                };
                let kind = if let Ty::Prim(CHAR..=U2) = ty { I4 } else { kind };
                Val::new(
                    if let Ty::Prim(_) = ty { Ty::Prim(kind) } else { ty.clone() },
                    Kind::Bits(number::cast(I8, !bits, kind)),
                )
            }
            _ => {
                let name = match op {
                    "-" => "op_UnaryNegation",
                    "+" => "op_UnaryPlus",
                    "!" => "op_LogicalNot",
                    "~" => "op_OnesComplement",
                    _ => bail!("the debugger does not know `{op}`"),
                };
                self.own_operator(name, vec![val])?.with_context(|| format!("`{op}` does not work with this"))?
            }
        })
    }

    fn own_operator(&mut self, name: &str, args: Vec<Val>) -> Result<Option<Val>> {
        let mut methods: Vec<Method> = Vec::new();
        for (at, arg) in args.iter().enumerate() {
            if at == 0 || arg.ty != args[0].ty {
                methods.extend(self.engine.all_methods(&arg.ty, name));
            }
        }
        methods.retain(|method| method.signature.is_static);
        let wanted: Vec<Option<&Val>> = args.iter().map(Some).collect();
        let Some(choice) = self.engine.choose(&methods, &wanted, &[]) else {
            return Ok(None);
        };
        let ready = self.engine.arrange(&choice, &args)?;
        self.engine.call(&choice.method, &[], &ready).map(Some)
    }

    fn binary(&mut self, op: &str, left: Val, right: Val) -> Result<Val> {
        let equality = matches!(op, "==" | "!=");
        // An operator on `T?` works on what is in it.
        let is_nullable = |val: &Val| self.engine.units.nullable(&val.ty).is_some();
        if is_nullable(&left) || is_nullable(&right) {
            let (a, b) = (self.engine.nullable_value(&left)?, self.engine.nullable_value(&right)?);
            return match (a, b) {
                (Some(a), Some(b)) => self.binary(op, a, b),
                (a, b) if equality => Ok(Val::bool((a.is_none() && b.is_none()) == (op == "=="))),
                _ if matches!(op, "<" | ">" | "<=" | ">=") => Ok(Val::bool(false)),
                _ => Ok(Val::null()),
            };
        }
        let units = &self.engine.units;
        if let (Kind::Bits(a), Kind::Bits(b)) = (&left.kind, &right.kind) {
            let (a, b) = (*a, *b);
            match (&left.ty, &right.ty) {
                (Ty::Prim(BOOL), Ty::Prim(BOOL)) => {
                    let value = match op {
                        "==" => a == b,
                        "!=" | "^" => a != b,
                        "&" => a & b != 0,
                        "|" => a | b != 0,
                        _ => bail!("`{op}` does not work with truth values"),
                    };
                    return Ok(Val::bool(value));
                }
                (Ty::Prim(x), Ty::Prim(y)) if number::is_number(*x) && number::is_number(*y) => {
                    if let "<<" | ">>" | ">>>" = op {
                        let kind = number::meet(*x, I4.max(CHAR).min(*x));
                        let kind = if *x < I4 { I4 } else { kind };
                        return Ok(Val::bits(kind, number::shift(op, kind, a, b)));
                    }
                    // A constant that fits does not make the other one wider.
                    let mut kind = number::meet(*x, *y);
                    if kind == I8 && (*x == I4 && *y == U4 && a as i64 >= 0 || *x == U4 && *y == I4 && b as i64 >= 0) {
                        kind = U4;
                    }
                    let (a, b) = (number::cast(*x, a, kind), number::cast(*y, b, kind));
                    ensure!(!self.checked || !number::overflows(op, kind, a, b), OVERFLOW);
                    let (kind, bits) = number::binary(op, kind, a, b)?;
                    return Ok(Val::bits(kind, bits));
                }
                (x, y) if units.is_enum(x) || units.is_enum(y) => {
                    let ty = if units.is_enum(x) { x.clone() } else { y.clone() };
                    ensure!(x == y || matches!((x, y), (Ty::Prim(_), _) | (_, Ty::Prim(_))), "two different enums");
                    let kind = units.underlying(&ty).unwrap_or(I4);
                    let (result, bits) = number::binary(op, kind, a, b)?;
                    return Ok(match (result, op) {
                        (BOOL, _) => Val::bool(bits != 0),
                        (_, "-") if x == y => Val::bits(kind, bits),
                        _ => Val::new(ty, Kind::Bits(bits)),
                    });
                }
                (Ty::Pointer(_), Ty::Prim(_)) if matches!(op, "+" | "-") => {
                    let by = right.as_int().context("a pointer moves by whole numbers")?;
                    return self.moved(&left, if op == "+" { by } else { -by });
                }
                (Ty::Pointer(of), Ty::Pointer(other)) if op == "-" && of == other => {
                    let size = self.size(of)?;
                    return Ok(Val::bits(I8, ((a.wrapping_sub(b) as i64) / size.max(1)) as u64));
                }
                (Ty::Pointer(_), _) | (_, Ty::Pointer(_)) if equality => {
                    return Ok(Val::bool((a == b) == (op == "==")));
                }
                _ => {}
            }
        }
        let is_text = |val: &Val| val.ty == Ty::Prim(STRING);
        if op == "+" && (is_text(&left) || is_text(&right)) {
            return Ok(Val::text(&(self.engine.text_of(&left)? + &self.engine.text_of(&right)?)));
        }
        if equality && (is_text(&left) && is_text(&right) || left.is_null() || right.is_null()) {
            return Ok(Val::bool(self.engine.equal(&left, &right)? == (op == "==")));
        }
        let name = match op {
            "+" => "op_Addition",
            "-" => "op_Subtraction",
            "*" => "op_Multiply",
            "/" => "op_Division",
            "%" => "op_Modulus",
            "&" => "op_BitwiseAnd",
            "|" => "op_BitwiseOr",
            "^" => "op_ExclusiveOr",
            "<<" => "op_LeftShift",
            ">>" => "op_RightShift",
            ">>>" => "op_UnsignedRightShift",
            "==" => "op_Equality",
            "!=" => "op_Inequality",
            "<" => "op_LessThan",
            "<=" => "op_LessThanOrEqual",
            ">" => "op_GreaterThan",
            ">=" => "op_GreaterThanOrEqual",
            _ => bail!("the debugger does not know `{op}`"),
        };
        if let Some(result) = self.own_operator(name, vec![left.clone(), right.clone()])? {
            return Ok(result);
        }
        if equality && !left.ty.is_value() && !right.ty.is_value() {
            return Ok(Val::bool(self.engine.same_object(&left, &right) == (op == "==")));
        }
        if equality && self.engine.units.full_name(&left.ty).starts_with("System.ValueTuple`") {
            return Ok(Val::bool(self.engine.equal(&left, &right)? == (op == "==")));
        }
        let (left, right) = (self.engine.units.name(&left.ty), self.engine.units.name(&right.ty));
        bail!("`{op}` does not work with {left} and {right}")
    }

    fn cast(&mut self, node: Node) -> Result<Val> {
        let (ty, value) = (self.field(node, "type")?, self.field(node, "value")?);
        let found = self.ty(ty);
        // `(a) + b` looks like a cast of `+b`.
        if found.is_err()
            && value.kind() == "prefix_unary_expression"
            && let Ok(left) = self.val(ty)
        {
            let right = self.first(value)?;
            let op = self.code[value.start_byte()..right.start_byte()].trim();
            let right = self.val(right)?;
            return self.binary(op, left, right);
        }
        let ty = found?;
        let val = self.val_as(value, &ty)?;
        if let (true, Ty::Prim(from), Kind::Bits(bits), Ty::Prim(to)) = (self.checked, &val.ty, &val.kind, &ty) {
            let numbers = number::is_number(*from) && number::is_number(*to);
            ensure!(!numbers || number::holds(*from, *bits, *to), OVERFLOW);
        }
        self.engine.convert_as(val, &ty, true)
    }
}

const OVERFLOW: &str = "System.OverflowException: Arithmetic operation resulted in an overflow.";

enum Data {
    Field(Field),
    Property(Property),
}

fn join(space: &str, name: &str) -> String {
    if space.is_empty() { name.into() } else { format!("{space}.{name}") }
}

fn with_arity(name: &str, types: &[Ty]) -> String {
    if types.is_empty() { name.into() } else { format!("{name}`{}", types.len()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_are_found_in_the_tree() {
        for code in ["a", "this", "a + b", "x => x", "a = 3", "$exception.Message", "x is int y && y > 3"] {
            let (text, tree) = parse(code).unwrap();
            let node = expression(&tree).unwrap();
            assert_eq!(&text[node.byte_range()], code.replace('$', "__"));
        }
        assert!(parse("a +").is_err());
        assert!(parse("a; b").is_err());
        assert!(parse(" ").is_err());
    }
}
