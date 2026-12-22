//! Runs C# expressions: the operators here, the program's own methods in the
//! program.

use std::rc::Rc;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use tree_sitter::{Node, Parser};

use crate::{
    engine::Engine,
    metadata::{Reader, Sig, row_of, table::TYPE_DEF},
    number,
    pdb::Import,
    scene::{FrameRef, Scene},
    show::decimal_parts,
    units::{Field, Method, Property, Ty, keyword, made, prim::*},
    values::{Kind, Place, Val},
};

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
}

struct Argument<'t> {
    name: Option<String>,
    val: Option<Val>,
    lambda: Option<Node<'t>>,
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
    node.child(node.child_count().checked_sub(1)? as u32)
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
            let mut reader = Reader(unit.image().locals(meta, spot.method));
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
            let mut rows = meta.parameter_rows(method.token);
            let missing = args.len() as u32 + 1..=params.len() as u32;
            for at in missing {
                rows.clone().find(|row| meta.cell(8, *row, 1) == at && meta.cell(8, *row, 0) & 0x10 != 0)?;
            }
            rows.next();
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
            let ty = params[at].unref();
            let meta = self.units.meta(choice.method.unit);
            let mut rows = meta.parameter_rows(choice.method.token);
            let row = rows.find(|row| meta.cell(8, *row, 1) == at as u32 + 1);
            let given = row.and_then(|row| meta.constant(crate::metadata::token(8, row)));
            let given = given.map(|(kind, value)| match kind {
                0x12 => Val::null(),
                _ => crate::values::constant(kind, value, Ty::Prim(kind)),
            });
            let ty = ty.clone();
            ready.push(match given {
                Some(val) => self.convert_as(val, &ty, true)?,
                None => self.default_of(&ty)?,
            });
        }
        Ok(ready)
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
        match self.op(node)? {
            Op::Val(val) => Ok(val),
            Op::Type(ty) => bail!("{} is a type", self.engine.units.name(&ty)),
            Op::Space(name) => bail!("the name {name} does not exist here"),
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
            "parenthesized_expression" | "checked_expression" => return self.op(self.first(node)?),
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
                let text = self.string(node)?;
                Val::bits(CHAR, text.encode_utf16().next().context("an empty character")? as u64)
            }
            "string_literal" | "verbatim_string_literal" | "raw_string_literal" => Val::text(&self.string(node)?),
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
                if self.is(&val, &ty) { val } else { Val::new(ty, Kind::Null) }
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
            "switch_expression" => {
                let mut parts = named(node).into_iter();
                let of = parts.next().context("nothing to switch on")?;
                let of = self.val(of)?;
                for arm in parts {
                    let arm = named(arm);
                    let (Some(pattern), Some(result)) = (arm.first(), arm.last()) else {
                        continue;
                    };
                    let when = arm.iter().find(|part| part.kind() == "when_clause");
                    if self.matches(&of, *pattern)?
                        && when.map(|when| self.truth(self.first(*when)?)).transpose()? != Some(false)
                    {
                        return Ok(Op::Val(self.val(*result)?));
                    }
                }
                bail!("no arm of the switch fits");
            }
            "prefix_unary_expression" => self.prefix(node)?,
            "postfix_unary_expression" => {
                let of = self.first(node)?;
                let old = self.val(of)?;
                if self.text(node).ends_with('!') {
                    return Ok(Op::Val(old));
                }
                let new = self.binary(&self.text(node)[self.text(node).len() - 1..], old.clone(), Val::int(1))?;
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
                        match self.engine.nullable_value(&left) {
                            Ok(Some(val)) => val,
                            Ok(None) => self.val(right)?,
                            Err(_) => left,
                        }
                    }
                    op => {
                        let (left, right) = (self.val(left)?, self.val(right)?);
                        self.binary(op, left, right)?
                    }
                }
            }
            "conditional_expression" => {
                let which = if self.truth(self.field(node, "condition")?)? { "consequence" } else { "alternative" };
                self.val(self.field(node, which)?)?
            }
            "assignment_expression" => {
                let (left, right) = (self.field(node, "left")?, self.field(node, "right")?);
                match self.operator(left, right).strip_suffix('=').unwrap_or_default() {
                    "" => {
                        let val = self.val(right)?;
                        self.assign(left, val)?
                    }
                    "??" => {
                        let old = self.val(left)?;
                        match self.engine.nullable_value(&old) {
                            Ok(None) => {
                                let val = self.val(right)?;
                                self.assign(left, val)?
                            }
                            _ => old,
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
                let ty = self.ty(self.field(node, "type")?)?;
                self.engine.type_object(&ty)?
            }
            "sizeof_expression" => match self.ty(self.field(node, "type")?)? {
                Ty::Prim(kind) if kind != STRING && kind != OBJECT => Val::int(crate::units::size_of(kind) as i32),
                ty => bail!("the size of {} is not known", self.engine.units.name(&ty)),
            },
            "tuple_expression" => {
                let vals = named(node).into_iter().map(|part| {
                    let parts = named(part);
                    self.val(*parts.last().context("an empty part")?)
                });
                let vals = vals.collect::<Result<Vec<Val>>>()?;
                ensure!(vals.len() < 8, "the tuple is too long");
                let types = vals.iter().map(|val| val.ty.clone()).collect();
                let ty = self.engine.units.find_ty(&format!("System.ValueTuple`{}", vals.len()), types)?;
                self.engine.structure(&ty, vals)
            }
            "object_creation_expression" => {
                let ty = self.ty(self.field(node, "type")?)?;
                let args = node.child_by_field_name("arguments").map(|args| self.arguments(args)).transpose()?;
                let args = self.plain(args.unwrap_or_default())?;
                let made = self.engine.construct_with(&ty, &args)?;
                match node.child_by_field_name("initializer") {
                    Some(initializer) => self.initialize(made, initializer)?,
                    None => made,
                }
            }
            "array_creation_expression" => self.new_array(node)?,
            "implicit_array_creation_expression" => {
                let of = *named(node).last().context("no items")?;
                self.array(None, named(of))?
            }
            "collection_expression" => {
                let mut items = Vec::new();
                for element in named(node) {
                    let inner = self.first(element)?;
                    ensure!(inner.kind() == "expression_element", "`..` is not supported here");
                    items.push(self.first(inner)?);
                }
                self.array(None, items)?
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
                    let val = self.val(*part.last().context("no value")?)?;
                    self.set_member(&copy, self.text(part[0]), val)?;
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

    // Literals

    fn number(&mut self, text: &str) -> Result<Val> {
        if let Some(digits) = text.strip_suffix(['m', 'M']) {
            let (low, high, scale) = decimal_parts(digits).with_context(|| format!("not a number: {text}"))?;
            let ty = self.engine.units.find_ty("System.Decimal", Vec::new())?;
            let vals = vec![Val::int((scale << 16) as i32), Val::bits(U4, high as u64), Val::bits(U8, low)];
            return Ok(self.engine.structure(&ty, vals));
        }
        let (kind, bits) = number::literal(text)?;
        Ok(Val::bits(kind, bits))
    }

    fn string(&self, node: Node) -> Result<String> {
        let text = self.text(node);
        if node.kind() == "verbatim_string_literal" {
            let inner = text.strip_prefix("@\"").and_then(|text| text.strip_suffix('"')).context("not a string")?;
            return Ok(inner.replace("\"\"", "\""));
        }
        if node.kind() == "raw_string_literal" {
            let quotes = text.len() - text.trim_start_matches('"').len();
            return Ok(text[quotes..text.len() - quotes].to_string());
        }
        let inner = text.get(1..text.len() - 1).context("not a string")?;
        ensure!(!text.ends_with("u8"), "strings of bytes are not supported");
        Ok(unescape(inner))
    }

    fn interpolated(&mut self, node: Node) -> Result<Val> {
        let mut out = String::new();
        let verbatim = self.text(node).split('"').next().is_some_and(|start| start.contains('@'));
        for part in named(node) {
            match part.kind() {
                "interpolation" => {
                    let inner = named(part);
                    let of = inner.iter().find(|n| !n.kind().starts_with("interpolation_"));
                    let val = self.val(*of.context("an empty hole")?)?;
                    let clause = |kind: &str| inner.iter().find(|n| n.kind() == kind);
                    let text = match clause("interpolation_format_clause") {
                        Some(format) if !val.is_null() => {
                            let format = Val::text(self.text(*format).trim_start_matches(':'));
                            let text = self.engine.call_with_name(&val, "ToString", &[format])?;
                            text.as_text().unwrap_or_default()
                        }
                        _ => self.engine.text_of(&val)?,
                    };
                    let width = match clause("interpolation_alignment_clause") {
                        Some(clause) => self.val(self.first(*clause)?)?.as_int().unwrap_or(0),
                        None => 0,
                    };
                    let size = width.unsigned_abs() as usize;
                    out += &if width < 0 { format!("{text:<size$}") } else { format!("{text:>size$}") };
                }
                "string_content" => {
                    let text = self.text(part).replace("{{", "{").replace("}}", "}");
                    out += &if verbatim { text.replace("\"\"", "\"") } else { text };
                }
                "escape_sequence" => out += &unescape(self.text(part)),
                _ => {}
            }
        }
        Ok(Val::text(&out))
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
                let of = self.ty(self.field(node, "type")?)?;
                let rank = self.text(self.field(node, "rank")?);
                let commas = rank.matches(',').count() as u32;
                Ty::Array(Box::new(of), if commas == 0 { 0 } else { commas + 1 })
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
                let parts = named(node).into_iter().map(|part| self.ty(named(part)[0])).collect::<Result<Vec<_>>>()?;
                self.engine.units.find_ty(&format!("System.ValueTuple`{}", parts.len()), parts)?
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
                    return val.map(|val| Some(Op::Val(val)));
                }
                Some(Data::Property(property)) => {
                    let is_static = property.getter.as_ref().is_some_and(|getter| getter.signature.is_static);
                    if this.is_none() && !is_static {
                        return Ok(None);
                    }
                    let this = this.filter(|_| !is_static);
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

    fn index(&mut self, of: Val, subscript: Node) -> Result<Val> {
        ensure!(!of.is_null(), "System.NullReferenceException: there is nothing in null");
        let args = named(subscript);
        if let Some(only) = args.first().and_then(|arg| named(*arg).last().copied()) {
            if only.kind() == "range_expression" {
                return self.slice(of, only);
            }
        }
        let at = args.iter().map(|arg| self.position(&of, *named(*arg).last().context("no index")?));
        let at = at.collect::<Result<Vec<Val>>>()?;
        match (&of.kind, &of.ty) {
            (Kind::Text(text, _), _) => {
                let unit = at[0].as_int().and_then(|at| text.get(at as usize));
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
            (_, Ty::Pointer(_)) => bail!("pointers have no index here"),
            _ => self.engine.call_with_name(&of, "get_Item", &at),
        }
    }

    fn count(&mut self, of: &Val) -> Result<i64> {
        if let Some(val) = self.known_member(of, "Length")? {
            return Ok(val.as_int().unwrap_or(0));
        }
        let count = self.engine.property_of(of, "Length").or_else(|_| self.engine.property_of(of, "Count"))?;
        count.as_int().context("its length is not known")
    }

    /// An index, which may count from the end.
    fn position(&mut self, of: &Val, node: Node) -> Result<Val> {
        if node.kind() == "prefix_unary_expression" && self.text(node).starts_with('^') {
            let back = self.val(self.first(node)?)?.as_int().context("the index is not a number")?;
            return Ok(Val::int((self.count(of)? - back) as i32));
        }
        self.val(node)
    }

    fn slice(&mut self, of: Val, range: Node) -> Result<Val> {
        let text = self.text(range);
        let ends = named(range);
        let count = self.count(&of)?;
        let mut end = |node: Option<Node>, default: i64| match node {
            Some(node) => self.position(&of, node)?.as_int().context("the index is not a number"),
            None => Ok(default),
        };
        let (from, to) = match ends.as_slice() {
            [a, b] => (end(Some(*a), 0)?, end(Some(*b), 0)?),
            [a] if text.starts_with("..") => (0, end(Some(*a), 0)?),
            [a] => (end(Some(*a), 0)?, count),
            _ => (0, count),
        };
        ensure!(0 <= from && from <= to && to <= count, "System.ArgumentOutOfRangeException: outside the collection");
        if let Kind::Text(text, _) = &of.kind {
            return Ok(Val::text(&String::from_utf16_lossy(&text[from as usize..to as usize])));
        }
        let (ty, items) = self.engine.items_of(&of)?;
        self.engine.array_of(&ty, items[from as usize..to as usize].to_vec())
    }

    fn pointed(&mut self, pointer: &Val) -> Result<Val> {
        ensure!(matches!(pointer.ty, Ty::Pointer(_)), "not a pointer");
        self.engine.at(Place::Target(pointer.clone()))
    }

    // Calls

    fn arguments<'t>(&mut self, node: Node<'t>) -> Result<Vec<Argument<'t>>> {
        let mut found = Vec::new();
        for arg in named(node) {
            let of = *named(arg).last().context("an empty argument")?;
            let name = arg.child_by_field_name("name").map(|name| self.text(name).to_string());
            found.push(match of.kind() {
                "lambda_expression" | "anonymous_method_expression" => Argument { name, val: None, lambda: Some(of) },
                _ => Argument { name, val: Some(self.val(of)?), lambda: None },
            });
        }
        Ok(found)
    }

    fn plain(&self, args: Vec<Argument>) -> Result<Vec<Val>> {
        let args = args.into_iter().map(|arg| {
            ensure!(arg.name.is_none(), "named arguments are not supported here");
            arg.val.context("a lambda cannot be passed to the program")
        });
        args.collect()
    }

    fn invoke(&mut self, node: Node) -> Result<Val> {
        let (function, args) = (self.field(node, "function")?, self.field(node, "arguments")?);
        if self.text(function) == "nameof" {
            let text = self.text(args).trim_matches(['(', ')', ' ']);
            return Ok(Val::text(text.rsplit('.').next().unwrap_or(text)));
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
        let mut args = self.arguments(args)?;
        let methods = self.engine.all_methods(&group.ty, &group.name);
        let methods: Vec<Method> =
            methods.into_iter().filter(|m| m.signature.is_static || group.this.is_some()).collect();
        order_by_name(&self.engine.units, &methods, &mut args);
        let vals: Vec<Option<&Val>> = args.iter().map(|arg| arg.val.as_ref()).collect();
        if let Some(choice) = self.engine.choose(&methods, &vals, &group.types) {
            let mut ready = self.engine.arrange(&choice, &self.plain(args)?)?;
            if !choice.method.signature.is_static {
                ready.insert(0, group.this.context("no object to call it on")?);
            }
            return self.engine.call(&choice.method, &choice.types, &ready);
        }
        let Some(this) = &group.this else {
            return Err(self.no_fit(&group, &methods));
        };
        let has_lambda = args.iter().any(|arg| arg.lambda.is_some());
        if !has_lambda {
            let extensions = self.extensions(&group.name);
            let mut all = vec![Some(this)];
            all.extend(args.iter().map(|arg| arg.val.as_ref()));
            if let Some(choice) = self.engine.choose(&extensions, &all, &group.types) {
                let all: Vec<Val> = all.into_iter().flatten().cloned().collect();
                let ready = self.engine.arrange(&choice, &all)?;
                return self.engine.call(&choice.method, &choice.types, &ready);
            }
        }
        match self.query(this, &group.name, &group.types, &args)? {
            Some(val) => Ok(val),
            None if has_lambda && !methods.is_empty() => {
                bail!("a lambda cannot be passed to the program")
            }
            None => Err(self.no_fit(&group, &methods)),
        }
    }

    fn no_fit(&self, group: &Group, methods: &[Method]) -> anyhow::Error {
        let ty = self.engine.units.name(&group.ty);
        match methods.is_empty() {
            true => anyhow!("{ty} has no {}", group.name),
            false => anyhow!("the arguments do not fit {ty}.{}", group.name),
        }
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
                for method in methods.filter(|method| meta.has_attribute(*method, EXTENSION)) {
                    found.push(units.method(&units.named(unit, *token, Vec::new()), unit, method));
                }
            }
        }
        found
    }

    // Lambdas and queries

    fn apply(&mut self, lambda: Node, args: &[Val]) -> Result<Val> {
        let names = match lambda.child_by_field_name("parameters") {
            Some(one) if one.kind() != "parameter_list" => vec![self.text(one).to_string()],
            Some(list) => {
                let list = named(list).into_iter();
                list.map(|one| self.text(one.child_by_field_name("name").unwrap_or(one)).to_string()).collect()
            }
            None => Vec::new(),
        };
        ensure!(names.len() <= args.len(), "the lambda has too many parameters");
        let before = self.vars.len();
        self.vars.extend(names.into_iter().zip(args.iter().cloned()));
        let body = lambda.child_by_field_name("body").or(named(lambda).last().copied());
        let result = body.context("an empty lambda").and_then(|body| {
            if body.kind() != "block" {
                return self.val(body);
            }
            match named(body).as_slice() {
                [only] if only.kind() == "return_statement" => self.val(self.first(*only)?),
                _ => bail!("only a lambda with a single `return` can be evaluated"),
            }
        });
        self.vars.truncate(before);
        result
    }

    fn test(&mut self, args: &[Argument], item: &Val) -> Result<bool> {
        match args.first().and_then(|arg| arg.lambda) {
            Some(lambda) => {
                let result = self.apply(lambda, std::slice::from_ref(item))?;
                result.as_bool().context("the lambda gives no truth value")
            }
            None => Ok(true),
        }
    }

    fn mapped(&mut self, args: &[Argument], item: &Val) -> Result<Val> {
        match args.first().and_then(|arg| arg.lambda) {
            Some(lambda) => self.apply(lambda, std::slice::from_ref(item)),
            None => Ok(item.clone()),
        }
    }

    /// The common queries over collections, whose lambdas are run here.
    fn query(&mut self, this: &Val, name: &str, types: &[Ty], args: &[Argument]) -> Result<Option<Val>> {
        const KNOWN: [&str; 48] = [
            "Where",
            "FindAll",
            "Select",
            "SelectMany",
            "Any",
            "Exists",
            "All",
            "TrueForAll",
            "Count",
            "LongCount",
            "First",
            "FirstOrDefault",
            "Find",
            "Last",
            "LastOrDefault",
            "FindLast",
            "Single",
            "SingleOrDefault",
            "FindIndex",
            "ElementAt",
            "ElementAtOrDefault",
            "Skip",
            "Take",
            "SkipWhile",
            "TakeWhile",
            "SkipLast",
            "TakeLast",
            "OrderBy",
            "OrderByDescending",
            "Order",
            "OrderDescending",
            "Reverse",
            "Distinct",
            "DistinctBy",
            "Min",
            "Max",
            "MinBy",
            "MaxBy",
            "Sum",
            "Average",
            "Contains",
            "Concat",
            "Append",
            "Prepend",
            "ToArray",
            "ToList",
            "Aggregate",
            "Cast",
        ];
        if !KNOWN.contains(&name) && name != "OfType" {
            return Ok(None);
        }
        if self.engine.item_type(&this.ty).is_none() && this.as_text().is_none() && types.is_empty() {
            return Ok(None);
        }
        let (of, mut items) = self.engine.items_of(this)?;
        let number = args.first().and_then(|arg| arg.val.as_ref()?.as_int());
        let whole = |number: Option<i64>| number.map(|n| n.max(0) as usize).context("a number is needed");
        let empty = "System.InvalidOperationException: Sequence contains no matching element";
        let keep = |eval: &mut Self, items: Vec<Val>| -> Result<Vec<Val>> {
            let mut kept = Vec::new();
            for item in items {
                if eval.test(args, &item)? {
                    kept.push(item);
                }
            }
            Ok(kept)
        };
        let result = match name {
            "Where" | "FindAll" => keep(self, items)?,
            "Select" => {
                let lambda = args.first().and_then(|arg| arg.lambda).context("a lambda is needed")?;
                let mut found = Vec::new();
                for (at, item) in items.into_iter().enumerate() {
                    found.push(self.apply(lambda, &[item, Val::int(at as i32)])?);
                }
                return self.array_from(found).map(Some);
            }
            "SelectMany" => {
                let mut found = Vec::new();
                for item in items {
                    let inner = self.mapped(args, &item)?;
                    found.extend(self.engine.items_of(&inner)?.1);
                }
                return self.array_from(found).map(Some);
            }
            "Any" | "Exists" => {
                for item in &items {
                    if self.test(args, item)? {
                        return Ok(Some(Val::bool(true)));
                    }
                }
                return Ok(Some(Val::bool(false)));
            }
            "All" | "TrueForAll" => {
                for item in &items {
                    if !self.test(args, item)? {
                        return Ok(Some(Val::bool(false)));
                    }
                }
                return Ok(Some(Val::bool(true)));
            }
            "Count" => return Ok(Some(Val::int(keep(self, items)?.len() as i32))),
            "LongCount" => return Ok(Some(Val::bits(I8, keep(self, items)?.len() as u64))),
            "FindIndex" => {
                for (at, item) in items.iter().enumerate() {
                    if self.test(args, item)? {
                        return Ok(Some(Val::int(at as i32)));
                    }
                }
                return Ok(Some(Val::int(-1)));
            }
            "First" | "FirstOrDefault" | "Find" | "Last" | "LastOrDefault" | "FindLast" => {
                if name.contains("Last") {
                    items.reverse();
                }
                for item in items {
                    if self.test(args, &item)? {
                        return Ok(Some(item));
                    }
                }
                ensure!(name != "First" && name != "Last", empty);
                return self.engine.default_of(&of).map(Some);
            }
            "Single" | "SingleOrDefault" => {
                let mut kept = keep(self, items)?;
                ensure!(kept.len() < 2, "System.InvalidOperationException: Sequence contains more than one element");
                return match kept.pop() {
                    Some(only) => Ok(Some(only)),
                    None if name == "Single" => bail!(empty),
                    None => self.engine.default_of(&of).map(Some),
                };
            }
            "ElementAt" | "ElementAtOrDefault" => {
                let at = whole(number)?;
                return match items.into_iter().nth(at) {
                    Some(item) => Ok(Some(item)),
                    None if name == "ElementAt" => {
                        bail!("System.ArgumentOutOfRangeException: outside the collection")
                    }
                    None => self.engine.default_of(&of).map(Some),
                };
            }
            "Skip" => items.split_off(whole(number)?.min(items.len())),
            "Take" => {
                items.truncate(whole(number)?);
                items
            }
            "SkipLast" => {
                items.truncate(items.len().saturating_sub(whole(number)?));
                items
            }
            "TakeLast" => items.split_off(items.len().saturating_sub(whole(number)?)),
            "SkipWhile" | "TakeWhile" => {
                let mut end = 0;
                while end < items.len() && self.test(args, &items[end])? {
                    end += 1;
                }
                let rest = items.split_off(end);
                if name == "SkipWhile" { rest } else { items }
            }
            "OrderBy" | "OrderByDescending" | "Order" | "OrderDescending" | "Min" | "Max" | "MinBy" | "MaxBy" => {
                let mut keyed = Vec::new();
                for item in items {
                    keyed.push((self.mapped(args, &item)?, item));
                }
                let mut failed = None;
                keyed.sort_by(|(a, _), (b, _)| {
                    let order = self.engine.compare(a, b);
                    let order = order.unwrap_or_else(|error| {
                        failed.get_or_insert(error);
                        std::cmp::Ordering::Equal
                    });
                    if name.ends_with("Descending") { order.reverse() } else { order }
                });
                if let Some(error) = failed {
                    return Err(error);
                }
                match name {
                    "Min" | "Max" => {
                        keyed.retain(|(key, _)| !key.is_null());
                        let found = if name == "Min" { keyed.first() } else { keyed.last() };
                        return Ok(Some(found.context(empty)?.0.clone()));
                    }
                    "MinBy" => return Ok(Some(keyed.into_iter().next().context(empty)?.1)),
                    "MaxBy" => return Ok(Some(keyed.pop().context(empty)?.1)),
                    _ => keyed.into_iter().map(|(_, item)| item).collect(),
                }
            }
            "Reverse" => {
                items.reverse();
                items
            }
            "Distinct" | "DistinctBy" => {
                let (mut keys, mut found): (Vec<Val>, Vec<Val>) = Default::default();
                'items: for item in items {
                    let key = self.mapped(args, &item)?;
                    for known in &keys {
                        if self.engine.equal(known, &key)? {
                            continue 'items;
                        }
                    }
                    keys.push(key);
                    found.push(item);
                }
                found
            }
            "Sum" | "Average" => {
                let count = items.len();
                let mut sum: Option<Val> = None;
                for item in items {
                    let item = self.mapped(args, &item)?;
                    sum = Some(match sum {
                        Some(sum) => self.binary("+", sum, item)?,
                        None => item,
                    });
                }
                if name == "Sum" {
                    return Ok(Some(sum.unwrap_or(Val::int(0))));
                }
                let mut sum = sum.context(empty)?;
                if let Ty::Prim(kind) = sum.ty
                    && kind != R4
                {
                    sum = self.engine.convert_as(sum, &Ty::Prim(R8), true)?;
                }
                return self.binary("/", sum, Val::int(count as i32)).map(Some);
            }
            "Contains" => {
                let wanted = args.first().and_then(|arg| arg.val.clone()).context("a value is needed")?;
                for item in &items {
                    if self.engine.equal(item, &wanted)? {
                        return Ok(Some(Val::bool(true)));
                    }
                }
                return Ok(Some(Val::bool(false)));
            }
            "Concat" | "Append" | "Prepend" => {
                let more = args.first().and_then(|arg| arg.val.clone()).context("a value is needed")?;
                match name {
                    "Concat" => items.extend(self.engine.items_of(&more)?.1),
                    "Append" => items.push(more),
                    _ => items.insert(0, more),
                }
                items
            }
            "Aggregate" => {
                let lambda = args.iter().find_map(|arg| arg.lambda).context("a lambda is needed")?;
                let mut items = items.into_iter();
                let seed = args[0].val.clone();
                let mut result = seed.or_else(|| items.next()).context(empty)?;
                for item in items {
                    result = self.apply(lambda, &[result, item])?;
                }
                return Ok(Some(result));
            }
            "OfType" => {
                let ty = types.first().context("a type is needed")?;
                let items = items.into_iter().filter(|item| self.is(item, ty)).collect();
                return self.engine.array_of(ty, items).map(Some);
            }
            "Cast" => {
                return self.engine.array_of(types.first().context("a type is needed")?, items).map(Some);
            }
            _ => items,
        };
        let array = self.engine.array_of(&of, result)?;
        if name == "ToList" || name == "FindAll" {
            let ty = self.engine.units.find_ty("System.Collections.Generic.List`1", vec![of])?;
            return self.engine.construct_with(&ty, &[array]).map(Some);
        }
        Ok(Some(array))
    }

    // Making things

    fn array_from(&mut self, items: Vec<Val>) -> Result<Val> {
        let ty = self.common(&items);
        self.engine.array_of(&ty, items)
    }

    /// A type all values fit.
    fn common(&self, items: &[Val]) -> Ty {
        let fits = |ty: &&Ty| items.iter().all(|item| self.engine.distance(item, ty).is_some_and(|d| d != 15));
        let own: Vec<Ty> = items.iter().filter(|item| !item.is_null()).map(|item| item.ty.clone()).collect();
        if let Some(ty) = own.iter().find(fits) {
            return ty.clone();
        }
        let bases = own.first().map(|ty| self.engine.units.line(ty)).unwrap_or_default();
        bases.iter().find(fits).cloned().unwrap_or(Ty::Prim(OBJECT))
    }

    fn array(&mut self, of: Option<Ty>, items: Vec<Node>) -> Result<Val> {
        let items = items.into_iter().map(|item| self.val(item)).collect::<Result<Vec<_>>>()?;
        match of {
            Some(of) => self.engine.array_of(&of, items),
            None => self.array_from(items),
        }
    }

    fn new_array(&mut self, node: Node) -> Result<Val> {
        let ty = self.field(node, "type")?;
        let Ty::Array(of, 0) = self.ty(ty)? else { bail!("only simple arrays can be made here") };
        let parts = named(node);
        if let Some(items) = parts.iter().find(|part| part.kind() == "initializer_expression") {
            return self.array(Some(*of), named(*items));
        }
        let size = self.first(self.field(ty, "rank")?)?;
        let size = self.val(size)?.as_int().filter(|size| (0..=i32::MAX as i64).contains(size));
        self.engine.new_array(&of, size.context("not a length")? as u32)
    }

    fn initialize(&mut self, made: Val, initializer: Node) -> Result<Val> {
        let made = if let Kind::Struct(_) = made.kind { self.placed(made)? } else { made };
        for part in named(initializer) {
            match part.kind() {
                "assignment_expression" => {
                    let val = self.val(self.field(part, "right")?)?;
                    self.set_member(&made, self.text(self.field(part, "left")?), val)?;
                }
                "initializer_expression" => {
                    let vals = named(part).into_iter().map(|val| self.val(val)).collect::<Result<Vec<_>>>()?;
                    self.engine.call_with_name(&made, "Add", &vals)?;
                }
                _ => {
                    let val = self.val(part)?;
                    self.engine.call_with_name(&made, "Add", &[val])?;
                }
            }
        }
        self.fresh(made)
    }

    /// A struct at a place of its own, where it can be changed.
    fn placed(&mut self, val: Val) -> Result<Val> {
        let array = self.engine.array_of(&val.ty.clone(), vec![val.loose()])?;
        self.engine.element(&array, 0)
    }

    /// The value as it is after changes.
    fn fresh(&self, val: Val) -> Result<Val> {
        match (&val.kind, &val.place) {
            (Kind::Struct(_), Some(place)) => self.engine.again(place),
            _ => Ok(val),
        }
    }

    // Changing things

    fn set_member(&mut self, of: &Val, name: &str, val: Val) -> Result<()> {
        let target = self.member_target(of, name)?;
        self.put(target, val).map(drop)
    }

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
                if self.vars.iter().all(|(var, _)| var != name) && self.scene.var(name).is_none() {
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
                if !matches!(of.ty, Ty::Array(..)) {
                    let mut args = vec![of.clone()];
                    for arg in named(self.field(node, "subscript")?) {
                        args.push(self.position(&of, *named(arg).last().context("no index")?)?);
                    }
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
                    return Ok(Target::Setter(setter, args));
                }
            }
            _ => {}
        }
        let now = self.val(node)?;
        let place = now.place.clone().with_context(|| format!("{} cannot be changed", self.text(node)))?;
        Ok(Target::Place(place, now))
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
        ensure!(self.engine.may_change, "this would change the program");
        let target = self.target(to)?;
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
        let (ty, val) = (found?, self.val(value)?);
        self.engine.convert_as(val, &ty, true)
    }

    // Patterns

    fn is(&self, val: &Val, ty: &Ty) -> bool {
        let units = &self.engine.units;
        let ty = &units.nullable(ty).unwrap_or(ty.clone());
        match self.engine.nullable_value(val) {
            Ok(None) => false,
            Ok(Some(val)) => units.is_a(&val.ty, ty),
            Err(_) => units.is_a(&val.ty, ty),
        }
    }

    /// `is` with a type or a constant.
    fn is_like(&mut self, val: &Val, node: Node) -> Result<bool> {
        match self.op(node)? {
            Op::Type(ty) => Ok(self.is(val, &ty)),
            Op::Val(wanted) => {
                let inner = self.engine.nullable_value(val)?.unwrap_or(Val::null());
                self.engine.equal(&inner, &wanted)
            }
            _ => bail!("{} is neither a type nor a constant", self.text(node)),
        }
    }

    fn matches(&mut self, val: &Val, node: Node) -> Result<bool> {
        let parts = named(node);
        Ok(match node.kind() {
            "discard" => true,
            "parenthesized_pattern" => self.matches(val, self.first(node)?)?,
            "negated_pattern" => !self.matches(val, self.first(node)?)?,
            "and_pattern" => {
                self.matches(val, self.field(node, "left")?)? && self.matches(val, self.field(node, "right")?)?
            }
            "or_pattern" => {
                self.matches(val, self.field(node, "left")?)? || self.matches(val, self.field(node, "right")?)?
            }
            "constant_pattern" => self.is_like(val, self.first(node)?)?,
            "type_pattern" => {
                let ty = self.ty(self.first(node)?)?;
                self.is(val, &ty)
            }
            "relational_pattern" => {
                let of = self.first(node)?;
                let op = self.code[node.start_byte()..of.start_byte()].trim();
                let right = self.val(of)?;
                !val.is_null() && self.binary(op, val.clone(), right)?.as_bool() == Some(true)
            }
            "var_pattern" => {
                self.vars.push((self.text(*parts.last().context("no name")?).into(), val.clone()));
                true
            }
            "declaration_pattern" => {
                let (ty, name) = (self.field(node, "type")?, self.field(node, "name")?);
                let fits = ty.kind() == "implicit_type" || {
                    let ty = self.ty(ty)?;
                    self.is(val, &ty)
                };
                if fits && name.kind() == "identifier" {
                    let inner = self.engine.nullable_value(val).ok().flatten().unwrap_or(val.clone());
                    self.vars.push((self.text(name).into(), inner));
                }
                fits
            }
            "recursive_pattern" => {
                if val.is_null() {
                    return Ok(false);
                }
                if let Some(ty) = node.child_by_field_name("type") {
                    let ty = self.ty(ty)?;
                    if !self.is(val, &ty) {
                        return Ok(false);
                    }
                }
                let clauses = parts.iter().find(|part| part.kind() == "property_pattern_clause");
                for sub in clauses.map(|clauses| named(*clauses)).unwrap_or_default() {
                    let sub = named(sub);
                    let (path, pattern) = (sub[0], *sub.last().context("an empty pattern")?);
                    let mut of = val.clone();
                    for name in self.text(path).split('.') {
                        let member = self.member_of(&of.ty.clone(), Some(&of), name.trim(), &[])?;
                        let Some(Op::Val(inner)) = member else { bail!("there is no {name}") };
                        of = inner;
                    }
                    if !self.matches(&of, pattern)? {
                        return Ok(false);
                    }
                }
                ensure!(
                    !parts.iter().any(|part| part.kind() == "positional_pattern_clause"),
                    "such patterns are not supported"
                );
                if let Some(name) = node.child_by_field_name("name") {
                    self.vars.push((self.text(name).into(), val.clone()));
                }
                true
            }
            _ => bail!("the pattern `{}` is not supported", self.text(node)),
        })
    }
}

enum Data {
    Field(Field),
    Property(Property),
}

/// Puts named arguments where they belong, if a method has such names.
fn order_by_name(units: &crate::units::Units, methods: &[Method], args: &mut [Argument]) {
    if args.iter().all(|arg| arg.name.is_none()) {
        return;
    }
    for method in methods.iter().filter(|method| method.signature.params.len() == args.len()) {
        let names = units.meta(method.unit).parameter_names(method.token);
        let place = |arg: &Argument| {
            let wanted = arg.name.as_deref()?;
            names.iter().find(|(_, name)| **name == wanted).map(|(at, _)| *at)
        };
        if args.iter().all(|arg| arg.name.is_none() || place(arg).is_some()) {
            // Those without a name are where they belong already.
            let mut keyed: Vec<u32> =
                args.iter().enumerate().map(|(at, arg)| place(arg).unwrap_or(at as u32 + 1)).collect();
            for at in 0..args.len() {
                while keyed[at] as usize != at + 1 {
                    let to = keyed[at] as usize - 1;
                    if keyed[to] == keyed[at] {
                        return;
                    }
                    keyed.swap(at, to);
                    args.swap(at, to);
                }
            }
            args.iter_mut().for_each(|arg| arg.name = None);
            return;
        }
    }
}

fn join(space: &str, name: &str) -> String {
    if space.is_empty() { name.into() } else { format!("{space}.{name}") }
}

fn with_arity(name: &str, types: &[Ty]) -> String {
    if types.is_empty() { name.into() } else { format!("{name}`{}", types.len()) }
}

fn unescape(text: &str) -> String {
    let mut out: Vec<u16> = Vec::new();
    let mut rest = text.chars().peekable();
    let mut push = |c: char| out.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    while let Some(c) = rest.next() {
        if c != '\\' {
            push(c);
            continue;
        }
        let kind = rest.next().unwrap_or('\\');
        let most = match kind {
            'u' | 'x' => 4,
            'U' => 8,
            _ => 0,
        };
        let mut code = String::new();
        while code.len() < most && rest.peek().is_some_and(char::is_ascii_hexdigit) {
            code.extend(rest.next());
        }
        push(match kind {
            'u' | 'x' | 'U' => {
                char::from_u32(u32::from_str_radix(&code, 16).unwrap_or(0)).unwrap_or(char::REPLACEMENT_CHARACTER)
            }
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '0' => '\0',
            'a' => '\x07',
            'b' => '\x08',
            'f' => '\x0C',
            'v' => '\x0B',
            'e' => '\x1B',
            c => c,
        });
    }
    String::from_utf16_lossy(&out)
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

    #[test]
    fn escapes_are_read() {
        assert_eq!(unescape(r#"a\n\u0041\x41\"\\"#), "a\nAA\"\\");
    }
}
