//! The common queries over collections, whose lambdas are run here.

use std::cmp::Ordering;

use anyhow::{Context as _, Result, bail, ensure};
use tree_sitter::Node;

use super::{Argument, Eval, lambdas::Code, named};
use crate::{
    units::{Ty, prim::*},
    values::{Kind, Val},
};

const KNOWN: &[&str] = &[
    "Aggregate", "All", "Any", "Append", "Average", "Cast", "Chunk", "Concat", "Contains", "ConvertAll", "Count",
    "DefaultIfEmpty", "Distinct", "DistinctBy", "ElementAt", "ElementAtOrDefault", "Except", "ExceptBy", "Exists",
    "Find", "FindAll", "FindIndex", "FindLast", "First", "FirstOrDefault", "ForEach", "GroupBy", "GroupJoin",
    "Index", "Intersect", "IntersectBy", "Join", "Last", "LastOrDefault", "LongCount", "Max", "MaxBy", "Min",
    "MinBy", "OfType", "Order", "OrderBy", "OrderByDescending", "OrderDescending", "Prepend", "RemoveAll", "Reverse",
    "Select", "SelectMany", "SequenceEqual", "Single", "SingleOrDefault", "Skip", "SkipLast", "SkipWhile", "Sum",
    "Take", "TakeLast", "TakeWhile", "ThenBy", "ThenByDescending", "ToArray", "ToDictionary", "ToHashSet", "ToList",
    "TrueForAll", "Union", "UnionBy", "Where", "Zip",
];

const EMPTY: &str = "System.InvalidOperationException: Sequence contains no matching element";

/// An item with what it is sorted by, and whether that goes down.
type Keyed = (Vec<(Val, bool)>, Val);

/// What was sorted last, so that `ThenBy` can go on with it.
pub(super) struct Sorted {
    result: Val,
    items: Vec<Keyed>,
}

/// The names a query has given, for one item.
type Row = Vec<(String, Val)>;

impl Eval<'_> {
    /// Runs a lambda that may also want to know where the item is.
    fn each(&mut self, code: &Code, item: &Val, at: usize) -> Result<Val> {
        let both = [item.clone(), Val::int(at as i32)];
        match code {
            Code::Methods(_) => {
                self.apply(code, &both[..1]).or_else(|error| self.apply(code, &both).map_err(|_| error))
            }
            _ => self.apply(code, &both),
        }
    }

    fn test(&mut self, code: Option<&Code>, item: &Val, at: usize) -> Result<bool> {
        match code {
            Some(code) => self.each(code, item, at)?.as_bool().context("the lambda gives no truth value"),
            None => Ok(true),
        }
    }

    fn mapped(&mut self, code: Option<&Code>, item: &Val) -> Result<Val> {
        match code {
            Some(code) => self.apply(code, std::slice::from_ref(item)),
            None => Ok(item.clone()),
        }
    }

    fn kept(&mut self, code: Option<&Code>, items: Vec<Val>) -> Result<Vec<Val>> {
        let mut kept = Vec::new();
        for (at, item) in items.into_iter().enumerate() {
            if self.test(code, &item, at)? {
                kept.push(item);
            }
        }
        Ok(kept)
    }

    fn has(&mut self, items: &[Val], wanted: &Val) -> Result<bool> {
        for item in items {
            if self.engine.equal(item, wanted)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn query(
        &mut self,
        this: &Val,
        name: &str,
        types: &[Ty],
        args: &[Argument],
    ) -> Result<Option<Val>> {
        let is_collection = self.engine.item_type(&this.ty).is_some() || this.as_text().is_some();
        if !KNOWN.contains(&name) || !is_collection && types.is_empty() {
            return Ok(None);
        }
        let (of, mut items) = self.engine.items_of(this)?;
        let codes: Vec<Option<Code>> = args.iter().map(|arg| self.code(Some(arg))).collect();
        let code = codes.first().and_then(Option::as_ref);
        let last = codes.last().and_then(Option::as_ref);
        let given = args.first().and_then(|arg| arg.val.clone());
        let value = || given.clone().context("a value is needed");
        let count = |given: Option<&Val>| {
            given.and_then(Val::as_int).map(|n| n.max(0) as usize).context("a number is needed")
        };
        let result = match name {
            "Where" | "FindAll" => self.kept(code, items)?,
            "Select" | "ConvertAll" => {
                let code = code.context("a lambda is needed")?;
                let mut found = Vec::new();
                for (at, item) in items.iter().enumerate() {
                    found.push(self.each(code, item, at)?);
                }
                if name == "ConvertAll" {
                    let of = self.common(&found);
                    return self.list_of(of, found).map(Some);
                }
                return self.array_from(found).map(Some);
            }
            "ForEach" => {
                for item in &items {
                    self.mapped(code, item)?;
                }
                return Ok(Some(Val::new(Ty::Prim(VOID), Kind::Void)));
            }
            "RemoveAll" => {
                ensure!(self.engine.may_change, "this would change the program");
                let mut gone = 0;
                for (at, item) in items.iter().enumerate().rev() {
                    if self.test(code, item, at)? {
                        self.engine.call_with_name(this, "RemoveAt", &[Val::int(at as i32)])?;
                        gone += 1;
                    }
                }
                return Ok(Some(Val::int(gone)));
            }
            "SelectMany" => {
                let result = codes.get(1).and_then(Option::as_ref);
                let mut found = Vec::new();
                for (at, item) in items.iter().enumerate() {
                    let inner = self.each(code.context("a lambda is needed")?, item, at)?;
                    for part in self.engine.items_of(&inner)?.1 {
                        found.push(match result {
                            Some(result) => self.apply(result, &[item.clone(), part])?,
                            None => part,
                        });
                    }
                }
                return self.array_from(found).map(Some);
            }
            "Any" | "Exists" | "All" | "TrueForAll" => {
                let wanted = matches!(name, "Any" | "Exists");
                for (at, item) in items.iter().enumerate() {
                    if self.test(code, item, at)? == wanted {
                        return Ok(Some(Val::bool(wanted)));
                    }
                }
                return Ok(Some(Val::bool(!wanted)));
            }
            "Count" => return Ok(Some(Val::int(self.kept(code, items)?.len() as i32))),
            "LongCount" => return Ok(Some(Val::bits(I8, self.kept(code, items)?.len() as u64))),
            "FindIndex" => {
                for (at, item) in items.iter().enumerate() {
                    if self.test(code, item, at)? {
                        return Ok(Some(Val::int(at as i32)));
                    }
                }
                return Ok(Some(Val::int(-1)));
            }
            "First" | "FirstOrDefault" | "Find" | "Last" | "LastOrDefault" | "FindLast" => {
                if name.contains("Last") {
                    items.reverse();
                }
                for (at, item) in items.iter().enumerate() {
                    if self.test(code, item, at)? {
                        return Ok(Some(item.clone()));
                    }
                }
                ensure!(name != "First" && name != "Last", EMPTY);
                return self.or_default(args, code, &of).map(Some);
            }
            "Single" | "SingleOrDefault" => {
                let mut kept = self.kept(code, items)?;
                ensure!(kept.len() < 2, "System.InvalidOperationException: Sequence contains more than one element");
                return match kept.pop() {
                    Some(only) => Ok(Some(only)),
                    None if name == "Single" => bail!(EMPTY),
                    None => self.or_default(args, code, &of).map(Some),
                };
            }
            "ElementAt" | "ElementAtOrDefault" => {
                let at = self.index_in(&value()?, items.len() as i64)?;
                return match usize::try_from(at).ok().and_then(|at| items.into_iter().nth(at)) {
                    Some(item) => Ok(Some(item)),
                    None if name == "ElementAt" => {
                        bail!("System.ArgumentOutOfRangeException: outside the collection")
                    }
                    None => self.engine.default_of(&of).map(Some),
                };
            }
            "DefaultIfEmpty" => {
                if items.is_empty() {
                    items.push(match given {
                        Some(given) => given,
                        None => self.engine.default_of(&of)?,
                    });
                }
                items
            }
            "Skip" => items.split_off(count(given.as_ref())?.min(items.len())),
            "Take" => match &given {
                Some(range) if range.as_int().is_none() => {
                    let count = items.len() as i64;
                    let (from, to) = self.ends_in(range, count)?;
                    let (from, to) = (from.clamp(0, count), to.clamp(0, count));
                    items[from as usize..to.max(from) as usize].to_vec()
                }
                given => {
                    items.truncate(count(given.as_ref())?);
                    items
                }
            },
            "SkipLast" => {
                items.truncate(items.len().saturating_sub(count(given.as_ref())?));
                items
            }
            "TakeLast" => items.split_off(items.len().saturating_sub(count(given.as_ref())?)),
            "SkipWhile" | "TakeWhile" => {
                let mut end = 0;
                while end < items.len() && self.test(code, &items[end], end)? {
                    end += 1;
                }
                let rest = items.split_off(end);
                if name == "SkipWhile" { rest } else { items }
            }
            "OrderBy" | "OrderByDescending" | "Order" | "OrderDescending" => {
                let down = name.ends_with("Descending");
                let mut keyed = Vec::new();
                for item in items {
                    keyed.push((vec![(self.mapped(code, &item)?, down)], item));
                }
                return self.sorted(&of, keyed).map(Some);
            }
            "ThenBy" | "ThenByDescending" => {
                let before = self.sorted.take().filter(|sorted| self.engine.same_object(&sorted.result, this));
                let mut keyed = before.context("ThenBy has to come right after OrderBy")?.items;
                for (keys, item) in &mut keyed {
                    keys.push((self.mapped(code, item)?, name.ends_with("Descending")));
                }
                return self.sorted(&of, keyed).map(Some);
            }
            "Min" | "Max" | "MinBy" | "MaxBy" => {
                let mut best: Option<(Val, Val)> = None;
                for item in items {
                    let key = self.mapped(code, &item)?;
                    if key.is_null() || self.inner(&key).is_none() {
                        continue;
                    }
                    let wanted = if name.starts_with("Min") { Ordering::Less } else { Ordering::Greater };
                    let better = match &best {
                        Some((known, _)) => self.order(&key, known)? == wanted,
                        None => true,
                    };
                    if better {
                        best = Some((key, item));
                    }
                }
                let (key, item) = best.context(EMPTY)?;
                return Ok(Some(if name.ends_with("By") { item } else { key }));
            }
            "Reverse" => {
                items.reverse();
                items
            }
            "Distinct" | "DistinctBy" => self.distinct(items, code, Vec::new(), false)?,
            "Union" | "UnionBy" => {
                items.extend(self.engine.items_of(&value()?)?.1);
                let code = last.filter(|_| name == "UnionBy");
                self.distinct(items, code, Vec::new(), false)?
            }
            "Except" | "ExceptBy" | "Intersect" | "IntersectBy" => {
                let others = self.engine.items_of(&value()?)?.1;
                let code = last.filter(|_| name.ends_with("By"));
                self.distinct(items, code, others, name.starts_with("Intersect"))?
            }
            "Sum" | "Average" => return self.sum(items, code, name == "Average").map(Some),
            "Contains" => {
                let wanted = value()?;
                return Ok(Some(Val::bool(self.has(&items, &wanted)?)));
            }
            "SequenceEqual" => {
                let others = self.engine.items_of(&value()?)?.1;
                let mut same = others.len() == items.len();
                for (a, b) in items.iter().zip(&others) {
                    same = same && self.engine.equal(a, b)?;
                }
                return Ok(Some(Val::bool(same)));
            }
            "Concat" => {
                items.extend(self.engine.items_of(&value()?)?.1);
                items
            }
            "Append" => {
                items.push(value()?);
                items
            }
            "Prepend" => {
                items.insert(0, value()?);
                items
            }
            "Aggregate" => {
                let mut codes = codes.iter().flatten();
                let step = codes.next().context("a lambda is needed")?;
                let mut items = items.into_iter();
                let mut result = given.or_else(|| items.next()).context(EMPTY)?;
                for item in items {
                    result = self.apply(step, &[result, item])?;
                }
                return self.mapped(codes.next(), &result).map(Some);
            }
            "Zip" => {
                let others = self.engine.items_of(&value()?)?.1;
                let code = codes.get(1).and_then(Option::as_ref);
                let mut found = Vec::new();
                for (a, b) in items.into_iter().zip(others) {
                    found.push(match code {
                        Some(code) => self.apply(code, &[a, b])?,
                        None => self.pair(a, b, ["First", "Second"])?,
                    });
                }
                return self.array_from(found).map(Some);
            }
            "Index" => {
                let mut found = Vec::new();
                for (at, item) in items.into_iter().enumerate() {
                    found.push(self.pair(Val::int(at as i32), item, ["Index", "Item"])?);
                }
                return self.array_from(found).map(Some);
            }
            "Chunk" => {
                let size = count(given.as_ref())?.max(1);
                let chunks = items.chunks(size).map(|chunk| self.engine.array_of(&of, chunk.to_vec()));
                let chunks = chunks.collect::<Result<Vec<_>>>()?;
                return self.engine.array_of(&Ty::Array(Box::new(of), 0), chunks).map(Some);
            }
            "GroupBy" => {
                let mut rest = codes[1..].iter().flatten().peekable();
                let element = rest.next_if(|code| self.takes(code) != 2);
                let mut keyed = Vec::new();
                for item in items {
                    keyed.push((self.mapped(code, &item)?, self.mapped(element, &item)?));
                }
                let groups = grouped(self, keyed)?;
                let Some(result) = rest.next() else { return self.groupings(groups).map(Some) };
                let mut found = Vec::new();
                for (key, items) in groups {
                    let items = self.array_from(items)?;
                    found.push(self.apply(result, &[key, items])?);
                }
                return self.array_from(found).map(Some);
            }
            "Join" | "GroupJoin" => {
                let [_, Some(ours), Some(theirs), Some(result)] = &codes[..] else {
                    bail!("{name} needs a collection and three lambdas")
                };
                let (inner_of, others) = self.engine.items_of(&value()?)?;
                let mut keyed = Vec::new();
                for other in others {
                    keyed.push((self.mapped(Some(theirs), &other)?, other));
                }
                let mut found = Vec::new();
                for item in items {
                    let key = self.mapped(Some(ours), &item)?;
                    let fitting = self.with_key(&keyed, &key)?;
                    if name == "GroupJoin" {
                        let fitting = self.engine.array_of(&inner_of, fitting)?;
                        found.push(self.apply(result, &[item, fitting])?);
                        continue;
                    }
                    for other in fitting {
                        found.push(self.apply(result, &[item.clone(), other])?);
                    }
                }
                return self.array_from(found).map(Some);
            }
            "ToDictionary" => {
                let (mut keys, mut vals) = (Vec::new(), Vec::new());
                for item in &items {
                    keys.push(self.mapped(code, item)?);
                    vals.push(self.mapped(codes.get(1).and_then(Option::as_ref), item)?);
                }
                let known = !items.is_empty();
                let value = if codes.len() > 1 || !known { self.common(&vals) } else { of };
                let types = vec![self.common(&keys), value];
                let ty = self.engine.units.find_ty("System.Collections.Generic.Dictionary`2", types)?;
                let made = self.engine.construct_with(&ty, &[])?;
                for (key, val) in keys.into_iter().zip(vals) {
                    self.engine.call_with_name(&made, "Add", &[key, val])?;
                }
                return Ok(Some(made));
            }
            "ToHashSet" => {
                let array = self.engine.array_of(&of, items)?;
                let ty = self.engine.units.find_ty("System.Collections.Generic.HashSet`1", vec![of])?;
                return self.engine.construct_with(&ty, &[array]).map(Some);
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
        if name == "ToList" || name == "FindAll" {
            return self.list_of(of, result).map(Some);
        }
        self.engine.array_of(&of, result).map(Some)
    }

    fn list_of(&mut self, of: Ty, items: Vec<Val>) -> Result<Val> {
        let array = self.engine.array_of(&of, items)?;
        let ty = self.engine.units.find_ty("System.Collections.Generic.List`1", vec![of])?;
        self.engine.construct_with(&ty, &[array])
    }

    /// What `FirstOrDefault` and the like give when there is nothing.
    fn or_default(&mut self, args: &[Argument], code: Option<&Code>, of: &Ty) -> Result<Val> {
        match args.get(code.is_some() as usize).and_then(|arg| arg.val.clone()) {
            Some(given) => self.engine.convert(given, of),
            None => self.engine.default_of(of),
        }
    }

    fn pair(&mut self, a: Val, b: Val, names: [&str; 2]) -> Result<Val> {
        let pair = self.tuple_of(vec![a.loose(), b.loose()])?;
        self.names.push((pair.ty.clone(), names.map(|name| Some(name.to_string())).to_vec()));
        Ok(pair)
    }

    /// The items whose keys were not there before, and are among others or
    /// are not.
    fn distinct(&mut self, items: Vec<Val>, code: Option<&Code>, others: Vec<Val>, among: bool) -> Result<Vec<Val>> {
        let (mut keys, mut found): (Vec<Val>, Vec<Val>) = Default::default();
        for item in items {
            let key = self.mapped(code, &item)?;
            if self.has(&others, &key)? == among && !self.has(&keys, &key)? {
                keys.push(key);
                found.push(item);
            }
        }
        Ok(found)
    }

    fn sum(&mut self, items: Vec<Val>, code: Option<&Code>, average: bool) -> Result<Val> {
        let (mut sum, mut count): (Option<Val>, i32) = (None, 0);
        for item in items {
            let item = self.mapped(code, &item)?;
            // Null does not count.
            let Some(item) = self.inner(&item) else { continue };
            count += 1;
            sum = Some(match sum {
                Some(sum) => self.binary("+", sum, item)?,
                None => item,
            });
        }
        if !average {
            return Ok(sum.unwrap_or(Val::int(0)));
        }
        let mut sum = sum.context(EMPTY)?;
        if let Ty::Prim(kind) = sum.ty
            && kind != R4
        {
            sum = self.engine.convert_as(sum, &Ty::Prim(R8), true)?;
        }
        self.binary("/", sum, Val::int(count))
    }

    // Order

    /// Which of two values comes first. Nothing comes before everything.
    fn order(&mut self, a: &Val, b: &Val) -> Result<Ordering> {
        match (self.inner(a), self.inner(b)) {
            (Some(mut a), Some(mut b)) => {
                for val in [&mut a, &mut b] {
                    if let Some(kind) = self.engine.units.underlying(&val.ty)
                        && self.engine.units.is_enum(&val.ty)
                    {
                        val.ty = Ty::Prim(kind);
                    }
                }
                self.engine.compare(&a, &b)
            }
            (a, b) => Ok(a.is_some().cmp(&b.is_some())),
        }
    }

    fn sorted(&mut self, of: &Ty, mut items: Vec<Keyed>) -> Result<Val> {
        let mut failed = None;
        items.sort_by(|(a, _), (b, _)| {
            for ((a, down), (b, _)) in a.iter().zip(b) {
                let order = self.order(a, b).unwrap_or_else(|error| {
                    failed.get_or_insert(error);
                    Ordering::Equal
                });
                if order != Ordering::Equal {
                    return if *down { order.reverse() } else { order };
                }
            }
            Ordering::Equal
        });
        if let Some(error) = failed {
            return Err(error);
        }
        let result = self.engine.array_of(of, items.iter().map(|(_, item)| item.clone()).collect())?;
        self.sorted = Some(Sorted { result: result.clone(), items });
        Ok(result)
    }

    // Groups

    fn with_key(&mut self, keyed: &[(Val, Val)], wanted: &Val) -> Result<Vec<Val>> {
        let mut found = Vec::new();
        for (key, val) in keyed {
            if self.engine.equal(key, wanted)? {
                found.push(val.clone());
            }
        }
        Ok(found)
    }

    /// Groups as the program has them, with a `Key`.
    fn groupings(&mut self, groups: Vec<(Val, Vec<Val>)>) -> Result<Val> {
        let keys: Vec<Val> = groups.iter().map(|(key, _)| key.clone()).collect();
        let all: Vec<Val> = groups.iter().flat_map(|(_, items)| items.clone()).collect();
        let types = vec![self.common(&keys), self.common(&all)];
        let ty = self.engine.units.find_ty("System.Linq.Grouping`2", types);
        let ty = ty.context("groups need System.Linq, which the program has not loaded")?;
        let mut made = Vec::new();
        for (key, items) in groups {
            let group = self.engine.construct_with(&ty, &[key, Val::int(0)])?;
            for item in items {
                self.engine.call_with_name(&group, "Add", &[item])?;
            }
            made.push(group);
        }
        self.engine.array_of(&ty, made)
    }

    // `from … select …`

    pub(super) fn query_expression(&mut self, node: Node) -> Result<Val> {
        let mut rows: Vec<Row> = vec![Vec::new()];
        let mut clauses = named(node).into_iter().peekable();
        while let Some(clause) = clauses.next() {
            let parts = named(clause);
            let last = *parts.last().with_context(|| format!("cannot read {}", self.text(clause)))?;
            match clause.kind() {
                "from_clause" => {
                    let name = self.text(self.field(clause, "name")?).to_string();
                    let ty = clause.child_by_field_name("type").map(|ty| self.ty(ty)).transpose()?;
                    let mut more = Vec::new();
                    for row in rows {
                        let items = self.in_row(&row, last)?;
                        for item in self.engine.items_of(&items)?.1 {
                            let item = match &ty {
                                Some(ty) => self.engine.convert_as(item, ty, true)?,
                                None => item,
                            };
                            more.push([row.clone(), vec![(name.clone(), item.loose())]].concat());
                        }
                    }
                    rows = more;
                }
                "let_clause" => {
                    for row in &mut rows {
                        let val = self.in_row(row, last)?;
                        row.push((self.text(parts[0]).into(), val.loose()));
                    }
                }
                "where_clause" => {
                    let mut kept = Vec::new();
                    for row in rows {
                        let fits = self.in_row(&row, last)?.as_bool();
                        if fits.with_context(|| format!("{} is not a truth value", self.text(last)))? {
                            kept.push(row);
                        }
                    }
                    rows = kept;
                }
                "join_clause" => rows = self.join(rows, &parts)?,
                "order_by_clause" => rows = self.order_rows(rows, &parts)?,
                "select_clause" | "group_clause" => {
                    let mut found = Vec::new();
                    for row in &rows {
                        let val = self.in_row(row, parts[0])?;
                        found.push((if parts.len() > 1 { self.in_row(row, last)? } else { Val::null() }, val));
                    }
                    let result = if clause.kind() == "group_clause" {
                        let groups = grouped(self, found)?;
                        self.groupings(groups)?
                    } else {
                        self.array_from(found.into_iter().map(|(_, val)| val).collect())?
                    };
                    let Some(into) = clauses.next() else { return Ok(result) };
                    let name = self.text(into);
                    let items = self.engine.items_of(&result)?.1;
                    rows = items.into_iter().map(|item| vec![(name.to_string(), item.loose())]).collect();
                }
                _ => bail!("the debugger cannot evaluate `{}`", self.text(clause)),
            }
        }
        bail!("the query gives nothing")
    }

    fn in_row(&mut self, row: &Row, node: Node) -> Result<Val> {
        let before = self.vars.len();
        self.vars.extend(row.iter().cloned());
        let result = self.val(node);
        self.vars.truncate(before);
        result
    }

    /// `join name in items on ours equals theirs into all`
    fn join(&mut self, rows: Vec<Row>, parts: &[Node]) -> Result<Vec<Row>> {
        let into = parts.last().filter(|part| part.kind() == "join_into_clause").copied();
        let parts = &parts[..parts.len() - into.is_some() as usize];
        let [.., name, items, ours, theirs] = parts else { bail!("the join is not complete") };
        let name = self.text(*name).to_string();
        let items = self.val(*items)?;
        let (of, items) = self.engine.items_of(&items)?;
        let mut keyed = Vec::new();
        for item in items {
            keyed.push((self.in_row(&vec![(name.clone(), item.clone().loose())], *theirs)?, item.loose()));
        }
        let mut found = Vec::new();
        for row in rows {
            let key = self.in_row(&row, *ours)?;
            let fitting = self.with_key(&keyed, &key)?;
            if let Some(into) = into {
                let all = self.engine.array_of(&of, fitting)?;
                found.push([row, vec![(self.text(self.first(into)?).into(), all)]].concat());
                continue;
            }
            found.extend(fitting.into_iter().map(|item| [row.clone(), vec![(name.clone(), item)]].concat()));
        }
        Ok(found)
    }

    fn order_rows(&mut self, rows: Vec<Row>, parts: &[Node]) -> Result<Vec<Row>> {
        let mut keyed = Vec::new();
        for (at, row) in rows.iter().enumerate() {
            let mut keys = Vec::new();
            for part in parts {
                let down = part.next_sibling().is_some_and(|next| next.kind() == "descending");
                keys.push((self.in_row(row, *part)?, down));
            }
            keyed.push((keys, Val::int(at as i32)));
        }
        self.sorted(&Ty::Prim(I4), keyed)?;
        let sorted = self.sorted.take().context("no order")?.items;
        Ok(sorted.iter().filter_map(|(_, at)| rows.get(at.as_int()? as usize).cloned()).collect())
    }
}

/// Puts what has the same key together.
fn grouped(eval: &mut Eval, keyed: Vec<(Val, Val)>) -> Result<Vec<(Val, Vec<Val>)>> {
    let mut groups: Vec<(Val, Vec<Val>)> = Vec::new();
    'items: for (key, val) in keyed {
        for (known, items) in &mut groups {
            if eval.engine.equal(known, &key)? {
                items.push(val);
                continue 'items;
            }
        }
        groups.push((key, vec![val]));
    }
    Ok(groups)
}
