//! What comes after `is` and in the arms of a `switch`.

use anyhow::{Context as _, Result, bail};
use tree_sitter::Node;

use super::{Eval, Op, named};
use crate::{
    units::Ty,
    values::{Kind, Val},
};

impl Eval<'_> {
    pub(super) fn is(&self, val: &Val, ty: &Ty) -> bool {
        let units = &self.engine.units;
        let ty = &units.nullable(ty).unwrap_or(ty.clone());
        match self.inner(val) {
            Some(val) => units.is_a(&val.ty, ty),
            None => false,
        }
    }

    /// What is in a `T?`; other values as they are. Nothing for null.
    pub(super) fn inner(&self, val: &Val) -> Option<Val> {
        match self.engine.units.nullable(&val.ty) {
            Some(_) => self.engine.nullable_value(val).ok().flatten(),
            None => Some(val.clone()).filter(|val| !val.is_null()),
        }
    }

    pub(super) fn name_it(&mut self, name: &str, val: &Val) {
        if name != "_" {
            self.vars.push((name.into(), val.clone().loose()));
        }
    }

    /// `is` with a type or a constant.
    pub(super) fn is_like(&mut self, val: &Val, node: Node) -> Result<bool> {
        let op = match node.kind() {
            "invocation_expression" => {
                let ty = self.ty(self.field(node, "function")?)?;
                return self.fits_call(val, &ty, self.field(node, "arguments")?);
            }
            // `value is Point(1, 2) && …` is read as if the rest were part
            // of the pattern.
            "binary_expression" if matches!(self.text(self.field(node, "operator")?), "&&" | "||") => {
                let stop = self.text(self.field(node, "operator")?) == "||";
                let fits = self.is_like(val, self.field(node, "left")?)?;
                return if fits == stop { Ok(stop) } else { self.truth(self.field(node, "right")?) };
            }
            "default_expression" => Op::Val(self.val_as(node, &val.ty.clone())?),
            _ => self.op(node)?,
        };
        match op {
            Op::Type(ty) => Ok(self.is(val, &ty)),
            Op::Val(wanted) => {
                let inner = self.inner(val).unwrap_or(Val::null());
                self.engine.equal(&inner, &wanted)
            }
            _ => bail!("{} is neither a type nor a constant", self.text(node)),
        }
    }

    pub(super) fn matches(&mut self, val: &Val, node: Node) -> Result<bool> {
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
                let fits = self.inner(val).and_then(|val| self.binary(op, val, right).ok());
                fits.and_then(|fits| fits.as_bool()) == Some(true)
            }
            "var_pattern" => self.designate(val, *named(node).last().context("no name")?)?,
            "declaration_pattern" => {
                let (ty, name) = (self.field(node, "type")?, *named(node).last().context("no name")?);
                if ty.kind() == "implicit_type" {
                    return self.designate(val, name);
                }
                let ty = self.ty(ty)?;
                self.is(val, &ty) && self.designate(&self.inner(val).unwrap_or(val.clone()), name)?
            }
            "recursive_pattern" => self.fits_parts(val, node)?,
            "list_pattern" => self.fits_items(val, node)?,
            _ => bail!("the pattern `{}` is not supported", self.text(node)),
        })
    }

    /// Gives a value its name, or its parts theirs.
    fn designate(&mut self, val: &Val, node: Node) -> Result<bool> {
        match node.kind() {
            "discard" => {}
            "parenthesized_variable_designation" => {
                let names = named(node);
                let Some(parts) = self.parts_of(val, names.len())? else { return Ok(false) };
                for (part, name) in parts.iter().zip(names) {
                    self.designate(part, name)?;
                }
            }
            _ => self.name_it(self.text(node), val),
        }
        Ok(true)
    }

    /// `Point(var x, _) { Z: > 3 } name`, any part of which may be missing.
    fn fits_parts(&mut self, val: &Val, node: Node) -> Result<bool> {
        let Some(val) = self.inner(val) else { return Ok(false) };
        let mut names = false;
        for part in named(node) {
            let fits = match part.kind() {
                "positional_pattern_clause" => {
                    names = true;
                    self.fits_positions(&val, part)?
                }
                "property_pattern_clause" => {
                    names = true;
                    self.fits_members(&val, part)?
                }
                // The name comes after the clauses, the type before them.
                _ if names => self.designate(&val, part)?,
                _ => {
                    let ty = self.ty(part)?;
                    self.is(&val, &ty)
                }
            };
            if !fits {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn fits_positions(&mut self, val: &Val, clause: Node) -> Result<bool> {
        let subs = named(clause);
        let Some(parts) = self.parts_of(val, subs.len())? else { return Ok(false) };
        for (part, sub) in parts.iter().zip(subs) {
            if !self.matches(part, *named(sub).last().context("an empty pattern")?)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `Point(var x, _)`, which reads like a call.
    pub(super) fn fits_call(&mut self, val: &Val, ty: &Ty, args: Node) -> Result<bool> {
        let Some(val) = self.inner(val).filter(|val| self.is(val, ty)) else { return Ok(false) };
        let subs = named(args);
        let Some(parts) = self.parts_of(&val, subs.len())? else { return Ok(false) };
        for (part, sub) in parts.iter().zip(subs) {
            let sub = *named(sub).last().context("an empty pattern")?;
            let fits = match sub.kind() {
                "declaration_expression" => {
                    let (ty, name) = (self.field(sub, "type")?, self.field(sub, "name")?);
                    let ty = if ty.kind() == "implicit_type" { None } else { Some(self.ty(ty)?) };
                    ty.is_none_or(|ty| self.is(part, &ty)) && self.designate(part, name)?
                }

                _ => self.text(sub) == "_" || self.is_like(part, sub)?,
            };
            if !fits {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn fits_members(&mut self, val: &Val, clause: Node) -> Result<bool> {
        for sub in named(clause) {
            let sub = named(sub);
            let [path, pattern] = sub[..] else { bail!("a pattern without a name") };
            let mut of = val.clone();
            for name in self.text(path).split('.') {
                let Some(inner) = self.inner(&of) else { return Ok(false) };
                let member = self.member_of(&inner.ty.clone(), Some(&inner), name.trim(), &[])?;
                let Some(Op::Val(next)) = member else {
                    bail!("{} has no {name}", self.engine.units.name(&inner.ty))
                };
                of = next;
            }
            if !self.matches(&of, pattern)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `[1, .., var last]`
    fn fits_items(&mut self, val: &Val, node: Node) -> Result<bool> {
        let Some(val) = self.inner(val) else { return Ok(false) };
        let all: Vec<Node> = node.children(&mut node.walk()).collect();
        let end = all.iter().rposition(|part| part.kind() == "]").context("an open pattern")?;
        let parts: Vec<Node> = all[1..end].iter().copied().filter(|part| part.kind() != ",").collect();
        let gap = parts.iter().position(|part| part.kind() == "..");
        let wanted = parts.len() - gap.is_some() as usize;
        let items = self.engine.items_of(&val)?.1;
        if items.len() < wanted || gap.is_none() && items.len() > wanted {
            return Ok(false);
        }
        let skipped = items.len() - wanted;
        for (at, part) in parts.iter().enumerate() {
            let at = match gap {
                Some(gap) if at == gap => continue,
                Some(gap) if at > gap => at - 1 + skipped,
                _ => at,
            };
            if !self.matches(&items[at], *part)? {
                return Ok(false);
            }
        }
        match all.get(end + 1) {
            Some(name) => self.designate(&val, *name),
            None => Ok(true),
        }
    }

    /// The parts of a tuple, or what `Deconstruct` gives. Nothing if there
    /// are not that many.
    pub(super) fn parts_of(&mut self, val: &Val, count: usize) -> Result<Option<Vec<Val>>> {
        if let Some(items) = self.tuple_items(val) {
            return Ok(Some(items).filter(|items| items.len() == count));
        }
        let name = "Deconstruct";
        let mut methods = self.engine.all_methods(&val.ty, name);
        methods.retain(|method| !method.signature.is_static && method.signature.params.len() == count);
        let own = methods.pop();
        let method = match own {
            Some(method) => method,
            None => {
                let fits = |method: &&crate::units::Method| {
                    let params = &method.signature.params;
                    method.signature.generics == 0
                        && params.len() == count + 1
                        && self.engine.distance(val, &params[0]).is_some()
                };
                let found = self.extensions(name);
                let Some(method) = found.iter().find(fits) else { return Ok(None) };
                method.clone()
            }
        };
        let mut args = vec![val.clone()];
        let params = &method.signature.params;
        for param in &params[params.len() - count..] {
            args.push(self.blank_place(param.unref())?);
        }
        self.engine.call(&method, &[], &args)?;
        args[1..].iter().map(|arg| self.now(arg)).collect::<Result<_>>().map(Some)
    }

    /// The items of a tuple. More than seven are in tuples in each other.
    pub(super) fn tuple_items(&self, val: &Val) -> Option<Vec<Val>> {
        let is_tuple = self.engine.units.full_name(&val.ty).starts_with("System.ValueTuple");
        let Kind::Struct(fields) = &val.kind else { return None };
        if !is_tuple {
            return None;
        }
        let mut items = Vec::new();
        for (field, _) in fields.iter() {
            let item = self.engine.field_of(val, field).ok()?;
            match field.name == "Rest" {
                true => items.extend(self.tuple_items(&item)?),
                false => items.push(item),
            }
        }
        Some(items)
    }

    pub(super) fn switch(&mut self, node: Node, wanted: Option<&Ty>) -> Result<Val> {
        let mut parts = named(node).into_iter();
        let of = self.val(parts.next().context("nothing to switch on")?)?;
        for arm in parts {
            let arm = named(arm);
            let (Some(pattern), Some(result)) = (arm.first(), arm.last()) else {
                continue;
            };
            let when = arm.iter().find(|part| part.kind() == "when_clause");
            if self.matches(&of, *pattern)?
                && when.map(|when| self.truth(self.first(*when)?)).transpose()? != Some(false)
            {
                return match wanted {
                    Some(ty) => self.val_as(*result, ty),
                    None => self.val(*result),
                };
            }
        }
        bail!("no arm of the switch fits")
    }
}

