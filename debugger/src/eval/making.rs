//! Makes new values: objects, arrays, collections and tuples. What some of
//! them are depends on where they go.

use anyhow::{Context as _, Result, bail, ensure};
use tree_sitter::Node;

use super::{Argument, Eval, Op, named};
use crate::{
    units::{Method, Ty, prim::*, size_of},
    values::{Kind, Val},
};

const INTERFACES: [&str; 5] =
    ["IEnumerable`1", "ICollection`1", "IList`1", "IReadOnlyCollection`1", "IReadOnlyList`1"];

/// Whether an expression has no type of its own.
pub(super) fn is_open(node: Node) -> bool {
    match node.kind() {
        "collection_expression" | "implicit_object_creation_expression" => true,
        "default_expression" => node.named_child_count() == 0,
        "parenthesized_expression" => named(node).first().is_some_and(|inner| is_open(*inner)),
        "conditional_expression" => ["consequence", "alternative"]
            .iter()
            .any(|part| node.child_by_field_name(part).is_some_and(is_open)),
        "switch_expression" => {
            named(node)[1..].iter().any(|arm| named(*arm).last().is_some_and(|result| is_open(*result)))
        }
        _ => false,
    }
}

impl Eval<'_> {
    /// A value that goes where one of this type is wanted.
    pub(super) fn val_as(&mut self, node: Node, ty: &Ty) -> Result<Val> {
        let ty = ty.unref();
        if !is_open(node) {
            return self.val(node);
        }
        let inner = self.engine.units.nullable(ty);
        match node.kind() {
            "parenthesized_expression" => self.val_as(self.first(node)?, ty),
            "conditional_expression" => {
                let which = self.branch(node)?;
                self.val_as(which, ty)
            }
            "switch_expression" => self.switch(node, Some(ty)),
            "default_expression" => self.engine.default_of(ty),
            "collection_expression" => self.collection(node, &inner.unwrap_or(ty.clone())),
            _ => self.create(&inner.unwrap_or(ty.clone()), node),
        }
    }

    /// The part of `a ? b : c` that counts.
    pub(super) fn branch<'t>(&mut self, node: Node<'t>) -> Result<Node<'t>> {
        let which = if self.truth(self.field(node, "condition")?)? { "consequence" } else { "alternative" };
        self.field(node, which)
    }

    // Objects

    /// `new T(…) { … }`, whose type may be left out.
    pub(super) fn create(&mut self, ty: &Ty, node: Node) -> Result<Val> {
        let part = |kind: &str| named(node).into_iter().find(|part| part.kind() == kind);
        let args = part("argument_list").map(|args| self.arguments(args)).transpose()?.unwrap_or_default();
        ensure!(!self.engine.units.is_interface(ty), "{} cannot be made", self.engine.units.name(ty));
        let methods = self.engine.units.methods(ty, ".ctor");
        let args = self.settle(&methods, args, &[])?;
        let made = self.engine.construct_with(ty, &self.plain(args)?)?;
        match part("initializer_expression") {
            Some(initializer) => self.initialize(made, initializer),
            None => Ok(made),
        }
    }

    pub(super) fn initialize(&mut self, made: Val, initializer: Node) -> Result<Val> {
        let made = if let Kind::Struct(_) = made.kind { self.placed(made)? } else { made };
        for part in named(initializer) {
            match part.kind() {
                "assignment_expression" => self.initialize_part(&made, part)?,
                "initializer_expression" => self.add(&made, named(part))?,
                _ => self.add(&made, vec![part])?,
            }
        }
        self.fresh(made)
    }

    /// `Name = …` or `[key] = …` in an initializer.
    fn initialize_part(&mut self, of: &Val, part: Node) -> Result<()> {
        let (left, right) = (self.field(part, "left")?, self.field(part, "right")?);
        if right.kind() == "initializer_expression" {
            let inner = match left.kind() {
                "element_binding_expression" => self.index(of.clone(), left)?,
                _ => {
                    let name = self.text(left);
                    let member = self.member_of(&of.ty.clone(), Some(of), name, &[])?;
                    let Some(Op::Val(inner)) = member else { bail!("there is no {name}") };
                    inner
                }
            };
            ensure!(!inner.is_null(), "System.NullReferenceException: {} is null", self.text(left));
            for part in named(right) {
                match part.kind() {
                    "assignment_expression" => self.initialize_part(&inner, part)?,
                    "initializer_expression" => self.add(&inner, named(part))?,
                    _ => self.add(&inner, vec![part])?,
                }
            }
            return Ok(());
        }
        let target = match left.kind() {
            "element_binding_expression" => self.item_target(of, left)?,
            _ => self.member_target(of, self.text(left))?,
        };
        let val = self.val_as(right, &self.wanted_by(&target)?)?;
        self.put(target, val).map(drop)
    }

    fn add(&mut self, to: &Val, parts: Vec<Node>) -> Result<()> {
        let mut args = Vec::new();
        for part in parts {
            args.push(self.argument(part)?);
        }
        let mut methods = self.engine.all_methods(&to.ty, "Add");
        methods.retain(|method| !method.signature.is_static);
        let args = self.settle(&methods, args, &[])?;
        let args = self.plain(args)?;
        self.engine.call_with_name(to, "Add", &args).map(drop)
    }

    /// A struct at a place of its own, where it can be changed.
    pub(super) fn placed(&mut self, val: Val) -> Result<Val> {
        let array = self.engine.array_of(&val.ty.clone(), vec![val.loose()])?;
        self.engine.element(&array, 0)
    }

    /// A place for what a method gives through `out`.
    pub(super) fn blank_place(&mut self, ty: &Ty) -> Result<Val> {
        let array = self.engine.new_array(ty, 1)?;
        let mut val = self.engine.element(&array, 0)?;
        val.ty = ty.clone();
        Ok(val)
    }

    /// What is in a value's place now.
    pub(super) fn now(&self, val: &Val) -> Result<Val> {
        let mut now = self.engine.again(val.place.as_ref().context("it has no place")?)?;
        if now.is_null() {
            now.ty = val.ty.clone();
        }
        Ok(now.loose())
    }

    /// The value as it is after changes.
    pub(super) fn fresh(&self, val: Val) -> Result<Val> {
        match (&val.kind, &val.place) {
            (Kind::Struct(_), Some(place)) => self.engine.again(place),
            _ => Ok(val),
        }
    }

    // Collections

    pub(super) fn array_from(&mut self, items: Vec<Val>) -> Result<Val> {
        let ty = self.common(&items);
        self.engine.array_of(&ty, items)
    }

    /// A type all values fit.
    pub(super) fn common(&self, items: &[Val]) -> Ty {
        let fits = |ty: &&Ty| items.iter().all(|item| self.engine.distance(item, ty).is_some_and(|d| d != 15));
        let own: Vec<Ty> = items.iter().filter(|item| !item.is_null()).map(|item| item.ty.clone()).collect();
        if let Some(ty) = own.iter().find(fits) {
            return ty.clone();
        }
        let bases = own.first().map(|ty| self.engine.units.line(ty)).unwrap_or_default();
        bases.iter().find(fits).cloned().unwrap_or(Ty::Prim(OBJECT))
    }

    fn vals_as(&mut self, nodes: Vec<Node>, ty: &Ty) -> Result<Vec<Val>> {
        nodes.into_iter().map(|node| self.val_as(node, ty)).collect()
    }

    /// The items of `[a, ..b]`, for a collection of a type if that is known.
    pub(super) fn items_in(&mut self, node: Node, of: Option<&Ty>) -> Result<Vec<Val>> {
        let mut items = Vec::new();
        for element in named(node) {
            let part = self.first(element)?;
            let inner = self.first(part)?;
            match (part.kind(), of) {
                ("spread_element", _) => {
                    let spread = self.val(inner)?;
                    items.extend(self.engine.items_of(&spread)?.1);
                }
                (_, Some(of)) => items.push(self.val_as(inner, of)?),
                _ => items.push(self.val(inner)?),
            }
        }
        Ok(items)
    }

    /// `[a, ..b]` as a collection of some type.
    fn collection(&mut self, node: Node, ty: &Ty) -> Result<Val> {
        let name = self.engine.units.full_name(ty);
        let no = format!("`[…]` cannot be a {}", self.engine.units.name(ty));
        let of = self.engine.item_type(ty).with_context(|| no.clone())?;
        let items = self.items_in(node, Some(&of))?;
        let array = self.engine.array_of(&of, items.clone())?;
        if let Ty::Array(_, 0) = ty {
            return Ok(array);
        }
        if self.engine.units.is_interface(ty) {
            let short = name.strip_prefix("System.Collections.Generic.").unwrap_or_default();
            ensure!(INTERFACES.contains(&short), no);
            let ty = self.engine.units.find_ty("System.Collections.Generic.List`1", vec![of])?;
            return self.engine.construct_with(&ty, &[array]);
        }
        if self.engine.units.attributes(ty).iter().any(|(kind, _)| kind.ends_with(".CollectionBuilderAttribute")) {
            let maker = self.engine.units.find_ty(name.split('`').next().unwrap_or_default(), Vec::new())?;
            let makers = self.engine.units.methods(&maker, "Create");
            let choice = self.engine.choose(&makers, &[Some(&array)], &[]).context(no)?;
            return self.engine.call(&choice.method, &choice.types, &[array]);
        }
        if let Ok(made) = self.engine.construct_with(ty, &[array]) {
            return Ok(made);
        }
        let made = self.engine.construct_with(ty, &[])?;
        for item in items {
            self.engine.call_with_name(&made, "Add", &[item])?;
        }
        Ok(made)
    }

    /// `new int[2, 3]`, `new[,] { … }` and also `stackalloc`.
    pub(super) fn new_array(&mut self, node: Node) -> Result<Val> {
        let parts = named(node);
        let items = parts.iter().find(|part| part.kind() == "initializer_expression").copied();
        let Some(ty) = node.child_by_field_name("type") else {
            let items = items.context("no items")?;
            let start = &self.code[node.start_byte()..items.start_byte()];
            return self.filled(None, start.matches(',').count() as u32 + 1, items);
        };
        let Ty::Array(of, rank) = self.ty(ty)? else { bail!("not an array") };
        if let Some(items) = items {
            return self.filled(Some(*of), rank.max(1), items);
        }
        // In `new int[2][]` the sizes are those of the first brackets.
        let mut first = ty;
        while let Some(inner) = first.child_by_field_name("type").filter(|inner| inner.kind() == "array_type") {
            first = inner;
        }
        let mut sizes = Vec::new();
        for size in named(self.field(first, "rank")?) {
            let size = self.val(size)?.as_int().filter(|size| (0..=i32::MAX as i64).contains(size));
            sizes.push(size.context("not a length")? as u32);
        }
        ensure!(!sizes.is_empty(), "an array needs a length");
        self.sized(&of, &sizes)
    }

    fn sized(&mut self, of: &Ty, sizes: &[u32]) -> Result<Val> {
        if let [size] = sizes {
            return self.engine.new_array(of, *size);
        }
        let array = self.engine.units.find_ty("System.Array", Vec::new())?;
        let wanted = Ty::Array(Box::new(Ty::Prim(I4)), 0);
        let methods = self.engine.units.methods(&array, "CreateInstance");
        let method = methods.into_iter().find(|method| method.signature.params[1..] == [wanted.clone()]);
        let kind = self.engine.type_object(of)?;
        let sizes = sizes.iter().map(|size| Val::int(*size as i32)).collect();
        let sizes = self.engine.array_of(&Ty::Prim(I4), sizes)?;
        self.engine.call(&method.context("no way to make an array")?, &[], &[kind, sizes])
    }

    fn filled(&mut self, of: Option<Ty>, rank: u32, items: Node) -> Result<Val> {
        let (mut nodes, mut sizes) = (named(items), Vec::new());
        for _ in 1..rank {
            sizes.push(nodes.len() as u32);
            let inner: Vec<Vec<Node>> = nodes.into_iter().map(named).collect();
            ensure!(inner.windows(2).all(|two| two[0].len() == two[1].len()), "the rows are not equally long");
            nodes = inner.into_iter().flatten().collect();
        }
        let rows: u32 = sizes.iter().product();
        sizes.push(nodes.len() as u32 / rows.max(1));
        let vals = match &of {
            Some(of) => self.vals_as(nodes, of)?,
            None => nodes.into_iter().map(|node| self.val(node)).collect::<Result<Vec<_>>>()?,
        };
        let of = of.unwrap_or_else(|| self.common(&vals));
        if rank == 1 {
            return self.engine.array_of(&of, vals);
        }
        let array = self.sized(&of, &sizes)?;
        for (at, val) in vals.into_iter().enumerate() {
            let val = self.engine.convert(val, &of)?;
            if !val.is_null() {
                let place = crate::values::Place::Element { of: array.clone(), index: at as u32 };
                self.engine.store(&place, &val)?;
            }
        }
        Ok(array)
    }

    // Tuples

    /// `(1, b: 2)`, and `new { … }` too, as the names are all that differs.
    pub(super) fn tuple(&mut self, node: Node) -> Result<Val> {
        let (mut vals, mut names) = (Vec::new(), Vec::new());
        if node.kind() == "tuple_expression" {
            for part in named(node) {
                let of = *named(part).last().context("an empty part")?;
                let name = part.child_by_field_name("name").map(|name| self.text(name).to_string());
                names.push(name.or_else(|| self.own_name(of)));
                vals.push(self.val(of)?);
            }
        } else {
            let mut parts = named(node).into_iter().peekable();
            while let Some(part) = parts.next() {
                let text = &self.code[part.end_byte()..];
                let is_name = text.trim_start().starts_with('=') && !text.trim_start().starts_with("==");
                let of = if is_name { parts.next().context("no value")? } else { part };
                names.push(if is_name { Some(self.text(part).to_string()) } else { self.own_name(of) });
                vals.push(self.val(of)?);
            }
        }
        ensure!(!vals.is_empty(), "there is nothing in it");
        let val = self.tuple_of(vals)?;
        self.names.push((val.ty.clone(), names));
        Ok(val)
    }

    pub(super) fn tuple_of(&mut self, mut vals: Vec<Val>) -> Result<Val> {
        if vals.len() > 7 {
            let rest = vals.split_off(7);
            vals.push(self.tuple_of(rest)?);
        }
        // `null` alone is an object.
        let types = vals.iter().map(|val| val.ty.clone()).collect();
        let ty = self.engine.units.find_ty(&format!("System.ValueTuple`{}", vals.len()), types)?;
        Ok(self.engine.structure(&ty, vals))
    }

    /// The name a part of a tuple gets from what it is.
    fn own_name(&self, node: Node) -> Option<String> {
        let name = match node.kind() {
            "identifier" => node,
            "member_access_expression" | "member_binding_expression" => node.child_by_field_name("name")?,
            "conditional_access_expression" => return self.own_name(*named(node).last()?),
            _ => return None,
        };
        Some(self.text(name).to_string())
    }

    // Indexes and ranges

    pub(super) fn from_end(&mut self, back: i64) -> Result<Val> {
        let ty = self.engine.units.find_ty("System.Index", Vec::new())?;
        Ok(self.engine.structure(&ty, vec![Val::int(!(back as i32))]))
    }

    pub(super) fn range(&mut self, node: Node) -> Result<Val> {
        let start = self.text(node).starts_with("..");
        let ends = named(node);
        let (from, to) = match ends.as_slice() {
            [a, b] => (Some(*a), Some(*b)),
            [a] if start => (None, Some(*a)),
            [a] => (Some(*a), None),
            _ => (None, None),
        };
        let from = from.map(|node| self.val(node)).transpose()?.unwrap_or(Val::int(0));
        let to = to.map(|node| self.val(node)).transpose()?;
        let to = to.map_or_else(|| self.from_end(0), Ok)?;
        let from = self.as_index(from)?;
        let to = self.as_index(to)?;
        let ty = self.engine.units.find_ty("System.Range", Vec::new())?;
        Ok(self.engine.structure(&ty, vec![from, to]))
    }

    fn as_index(&mut self, val: Val) -> Result<Val> {
        if self.engine.units.full_name(&val.ty) == "System.Index" {
            return Ok(val);
        }
        let ty = self.engine.units.find_ty("System.Index", Vec::new())?;
        let at = val.as_int().context("the index is not a number")?;
        Ok(self.engine.structure(&ty, vec![Val::int(at as i32)]))
    }

    /// Where an index is in a collection of a length.
    pub(super) fn index_in(&self, val: &Val, count: i64) -> Result<i64> {
        if let Some(at) = val.as_int() {
            return Ok(at);
        }
        ensure!(self.engine.units.full_name(&val.ty) == "System.Index", "the index is not a number");
        let at = self.engine.named_field(val, "_value")?.as_int().context("the index is not a number")?;
        Ok(if at < 0 { count + at + 1 } else { at })
    }

    // Sizes and pointers

    pub(super) fn size(&mut self, ty: &Ty) -> Result<i64> {
        if let Some(kind) = match ty {
            Ty::Prim(kind) if *kind != STRING && *kind != OBJECT => Some(*kind),
            Ty::Pointer(_) => Some(UINTPTR),
            ty => self.engine.units.underlying(ty).filter(|_| self.engine.units.is_enum(ty)),
        } {
            return Ok(size_of(kind) as i64);
        }
        ensure!(ty.is_value(), "the size of {} is not known", self.engine.units.name(ty));
        let method = self.unsafe_method("SizeOf", 0)?;
        self.engine.call(&method, std::slice::from_ref(ty), &[])?.as_int().context("no size")
    }

    fn unsafe_method(&self, name: &str, params: usize) -> Result<Method> {
        let ty = self.engine.units.find_ty("System.Runtime.CompilerServices.Unsafe", Vec::new())?;
        let found = self.engine.units.methods(&ty, name);
        let fits = |method: &Method| {
            method.signature.params.len() == params
                && method.signature.params.iter().all(|param| matches!(param, Ty::Pointer(_)))
        };
        found.into_iter().find(fits).with_context(|| format!("no {name}"))
    }

    /// The value a pointer points to.
    pub(super) fn pointed(&mut self, pointer: &Val) -> Result<Val> {
        let Ty::Pointer(of) = &pointer.ty else { bail!("not a pointer") };
        if pointer.place.is_some() {
            return self.engine.at(crate::values::Place::Target(pointer.clone()));
        }
        ensure!(pointer.as_bits() != Some(0), "System.NullReferenceException: the pointer is null");
        let method = self.unsafe_method("Read", 1)?;
        self.engine.call(&method, std::slice::from_ref(of), std::slice::from_ref(pointer))
    }

    pub(super) fn moved(&mut self, pointer: &Val, by: i64) -> Result<Val> {
        let Ty::Pointer(of) = &pointer.ty else { bail!("not a pointer") };
        let by = by.wrapping_mul(self.size(of)?);
        let bits = pointer.as_bits().context("not a pointer")?.wrapping_add(by as u64);
        Ok(Val::new(pointer.ty.clone(), Kind::Bits(bits)))
    }

    // Arguments

    /// Finds out what the arguments are that have no type of their own, and
    /// puts them all in the order of the parameters.
    pub(super) fn settle<'t>(
        &mut self,
        methods: &[Method],
        args: Vec<Argument<'t>>,
        types: &[Ty],
    ) -> Result<Vec<Argument<'t>>> {
        let mut args = self.in_order(methods, args)?;
        if args.iter().all(|arg| arg.open.is_none()) {
            return Ok(args);
        }
        for method in methods.iter().filter(|method| method.signature.params.len() >= args.len()) {
            let params = &method.signature.params;
            let mut found: Vec<Option<Ty>> = vec![None; method.signature.generics as usize];
            if types.len() == found.len() {
                found = types.iter().cloned().map(Some).collect();
            }
            let known = |arg: &&Argument| arg.val.is_some();
            for (arg, param) in args.iter().zip(params).filter(|(arg, _)| known(arg)) {
                self.engine.infer(param.unref(), &arg.val.as_ref().expect("known").ty, &mut found);
            }
            let found: Vec<Ty> = found.into_iter().map(|ty| ty.unwrap_or(Ty::Prim(OBJECT))).collect();
            let params: Vec<Ty> = params.iter().map(|param| param.with(&[], &found)).collect();
            let fits = |arg: &Argument, param: &Ty| match (&arg.val, &arg.open) {
                (Some(val), _) => self.engine.distance(val, param).is_some(),
                (_, Some((_, given))) => given.is_none() == !matches!(param, Ty::Ref(_)),
                _ => false,
            };
            if !args.iter().zip(&params).all(|(arg, param)| fits(arg, param)) {
                continue;
            }
            let mut vals = Vec::new();
            for (arg, param) in args.iter().zip(&params) {
                let Some((node, given)) = &arg.open else {
                    vals.push(Ok(None));
                    continue;
                };
                vals.push(match given {
                    Some(_) => self.blank_place(param.unref()).map(Some),
                    None => self.val_as(*node, param).map(Some),
                });
            }
            if vals.iter().all(Result::is_ok) {
                for (arg, val) in args.iter_mut().zip(vals) {
                    arg.val = val?.or(arg.val.take());
                }
                return Ok(args);
            }
        }
        // Collections can still be arrays.
        for arg in args.iter_mut().filter(|arg| arg.val.is_none()) {
            if let Some((node, None)) = arg.open
                && node.kind() == "collection_expression"
            {
                arg.val = Some(self.val(node)?);
            }
        }
        Ok(args)
    }

    /// Puts named arguments where they belong, if a method has such names,
    /// and defaults where there is none in between.
    fn in_order<'t>(&mut self, methods: &[Method], args: Vec<Argument<'t>>) -> Result<Vec<Argument<'t>>> {
        if args.iter().all(|arg| arg.name.is_none()) {
            return Ok(args);
        }
        for method in methods {
            let names = self.engine.units.meta(method.unit).parameter_names(method.token);
            let places = places(&args, |wanted| names.iter().find(|(_, name)| **name == wanted).map(|(at, _)| *at));
            let Some(places) = places else { continue };
            let last = places.iter().copied().max().unwrap_or(0);
            let mut ready: Vec<Option<Argument>> = (0..last).map(|_| None).collect();
            let gaps = (1..=last).filter(|at| !places.contains(at)).collect::<Vec<_>>();
            if !gaps.iter().all(|at| self.engine.is_optional(method, *at as usize - 1)) {
                continue;
            }
            for at in gaps {
                let val = self.engine.given(method, &[], at as usize - 1)?;
                ready[at as usize - 1] = Some(Argument { val: Some(val), ..Argument::default() });
            }
            for (arg, at) in args.into_iter().zip(places) {
                ready[at as usize - 1] = Some(Argument { name: None, ..arg });
            }
            return Ok(ready.into_iter().flatten().collect());
        }
        bail!("there is no parameter with such a name")
    }
}

/// Which parameters arguments are for, from 1, if they are all for others.
fn places(args: &[Argument], find: impl Fn(&str) -> Option<u32>) -> Option<Vec<u32>> {
    let mut found = Vec::new();
    for (at, arg) in args.iter().enumerate() {
        let place = match &arg.name {
            Some(name) => find(name)?,
            None => at as u32 + 1,
        };
        if found.contains(&place) {
            return None;
        }
        found.push(place);
    }
    Some(found)
}
