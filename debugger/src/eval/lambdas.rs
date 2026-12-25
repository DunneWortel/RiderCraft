//! Runs lambdas here, as the program cannot be given new code this way.

use std::rc::Rc;

use anyhow::{Context as _, Result, bail, ensure};
use tree_sitter::Node;

use super::{Argument, Eval, Group, Target, making::is_open, named};
use crate::{units::Ty, values::Val};

/// More rounds than this are surely a mistake.
const MOST_ROUNDS: usize = 100_000;

/// What can be called for each item of a collection.
#[derive(Clone)]
pub(super) enum Code<'t> {
    Lambda(Node<'t>),
    /// `Select(int.Parse)`
    Methods(Rc<Group>),
    /// A delegate of the program.
    Delegate(Val),
}

/// Where running a statement leads.
enum Then {
    Next,
    Leave,
    Again,
    Return(Option<Val>),
}

impl Eval<'_> {
    /// The first argument, if it can be called.
    pub(super) fn code<'t>(&self, arg: Option<&Argument<'t>>) -> Option<Code<'t>> {
        let arg = arg?;
        if arg.code.is_some() {
            return arg.code.clone();
        }
        let val = arg.val.as_ref().filter(|val| !val.is_null())?;
        let calls = !self.engine.all_methods(&val.ty, "Invoke").is_empty();
        calls.then(|| Code::Delegate(val.clone()))
    }

    pub(super) fn apply(&mut self, code: &Code, args: &[Val]) -> Result<Val> {
        match code {
            Code::Lambda(lambda) => self.apply_lambda(*lambda, args),
            Code::Methods(group) => self.call_group(group, args),
            Code::Delegate(val) => {
                let invoke = self.engine.all_methods(&val.ty, "Invoke");
                let count = invoke.first().map_or(args.len(), |invoke| invoke.signature.params.len());
                self.engine.call_with_name(val, "Invoke", &args[..count.min(args.len())])
            }
        }
    }

    fn call_group(&mut self, group: &Group, args: &[Val]) -> Result<Val> {
        let methods = self.engine.all_methods(&group.ty, &group.name);
        let wanted: Vec<Option<&Val>> = args.iter().map(Some).collect();
        let choice = self.engine.choose(&methods, &wanted, &group.types);
        let choice = choice.with_context(|| {
            format!("the arguments do not fit {}.{}", self.engine.units.name(&group.ty), group.name)
        })?;
        let mut ready = self.engine.arrange(&choice, args)?;
        if !choice.method.signature.is_static {
            ready.insert(0, group.this.clone().context("no object to call it on")?);
        }
        self.engine.call(&choice.method, &choice.types, &ready)
    }

    /// How many parameters a lambda has; others have one as far as is known.
    pub(super) fn takes(&self, code: &Code) -> usize {
        match code {
            Code::Lambda(lambda) => self.parameters(*lambda).len(),
            _ => 1,
        }
    }

    fn parameters(&self, lambda: Node) -> Vec<String> {
        match lambda.child_by_field_name("parameters") {
            Some(one) if one.kind() != "parameter_list" => vec![self.text(one).to_string()],
            Some(list) => {
                let list = named(list).into_iter();
                list.map(|one| self.text(one.child_by_field_name("name").unwrap_or(one)).to_string()).collect()
            }
            None => Vec::new(),
        }
    }

    fn apply_lambda(&mut self, lambda: Node, args: &[Val]) -> Result<Val> {
        let names = self.parameters(lambda);
        ensure!(names.len() <= args.len(), "the lambda has too many parameters");
        let before = self.vars.len();
        for (name, arg) in names.iter().zip(args) {
            self.name_it(name, arg);
        }
        let body = lambda.child_by_field_name("body").or(named(lambda).last().copied());
        let result = body.context("an empty lambda").and_then(|body| {
            if body.kind() != "block" {
                return self.val(body);
            }
            match self.run(body)? {
                Then::Return(Some(val)) => Ok(val),
                _ => Ok(Val::new(Ty::Prim(crate::units::prim::VOID), crate::values::Kind::Void)),
            }
        });
        self.vars.truncate(before);
        result
    }

    /// Runs the statements that lambdas mostly have.
    fn run(&mut self, node: Node) -> Result<Then> {
        match node.kind() {
            "block" => {
                let before = self.vars.len();
                let mut then = Ok(Then::Next);
                for statement in named(node) {
                    then = self.run(statement);
                    if !matches!(then, Ok(Then::Next)) {
                        break;
                    }
                }
                self.vars.truncate(before);
                return then;
            }
            "empty_statement" => {}
            "local_declaration_statement" => self.declare(self.first(node)?)?,
            "expression_statement" => drop(self.op(self.first(node)?)?),
            "return_statement" => {
                let val = named(node).first().map(|val| self.val(*val)).transpose()?;
                return Ok(Then::Return(val));
            }
            "break_statement" => return Ok(Then::Leave),
            "continue_statement" => return Ok(Then::Again),
            "throw_statement" => {
                let thrown = self.val(self.first(node)?)?;
                self.throw(&thrown)?;
            }
            "if_statement" => {
                if self.truth(self.field(node, "condition")?)? {
                    return self.run(self.field(node, "consequence")?);
                }
                if let Some(other) = node.child_by_field_name("alternative") {
                    return self.run(other);
                }
            }
            "foreach_statement" => {
                let items = self.val(self.field(node, "right")?)?;
                let name = self.text(self.field(node, "left")?);
                let body = self.field(node, "body")?;
                for item in self.engine.items_of(&items)?.1 {
                    let before = self.vars.len();
                    self.name_it(name, &item);
                    let then = self.run(body);
                    self.vars.truncate(before);
                    match then? {
                        Then::Leave => break,
                        Then::Return(val) => return Ok(Then::Return(val)),
                        _ => {}
                    }
                }
            }
            "while_statement" | "for_statement" => {
                let before = self.vars.len();
                let then = self.repeat(node);
                self.vars.truncate(before);
                return then;
            }
            _ => bail!("the debugger cannot run `{}`", self.text(node)),
        }
        Ok(Then::Next)
    }

    fn repeat(&mut self, node: Node) -> Result<Then> {
        let parts = |name: &str| -> Vec<Node> {
            let parts = node.children_by_field_name(name, &mut node.walk()).collect::<Vec<_>>();
            parts.into_iter().filter(|part| part.is_named()).collect()
        };
        for first in parts("initializer") {
            match first.kind() {
                "variable_declaration" => self.declare(first)?,
                _ => drop(self.op(first)?),
            }
        }
        let (condition, updates) = (node.child_by_field_name("condition"), parts("update"));
        let body = self.field(node, "body")?;
        for _ in 0..MOST_ROUNDS {
            if let Some(condition) = condition
                && !self.truth(condition)?
            {
                return Ok(Then::Next);
            }
            match self.run(body)? {
                Then::Leave => return Ok(Then::Next),
                Then::Return(val) => return Ok(Then::Return(val)),
                _ => {}
            }
            for update in &updates {
                self.op(*update)?;
            }
        }
        bail!("the loop does not end")
    }

    /// `int a = 1, b = 2`
    fn declare(&mut self, node: Node) -> Result<()> {
        let ty = self.field(node, "type")?;
        let ty = if ty.kind() == "implicit_type" { None } else { Some(self.ty(ty)?) };
        for one in named(node).into_iter().filter(|one| one.kind() == "variable_declarator") {
            let name = self.text(self.field(one, "name")?);
            let given = self.code[one.byte_range()].contains('=').then(|| named(one).pop()).flatten();
            let val = match (&ty, given) {
                (Some(ty), Some(given)) => {
                    let val = self.val_as(given, ty)?;
                    let val = self.engine.convert(val, ty)?;
                    // The variable has the type it was declared with.
                    if ty.is_value() || val.is_null() { Val { ty: ty.clone(), ..val } } else { val }
                }
                (None, Some(given)) => self.val(given)?,
                (Some(ty), None) => self.engine.default_of(ty)?,
                (None, None) => bail!("{name} has no value"),
            };
            self.vars.push((name.to_string(), val.loose()));
        }
        Ok(())
    }

    pub(super) fn throw(&mut self, thrown: &Val) -> Result<Val> {
        ensure!(!thrown.is_null(), "System.NullReferenceException: there is nothing to throw");
        let message = self.engine.property_of(thrown, "Message")?.as_text().unwrap_or_default();
        bail!("{}: {message}", self.engine.units.long_name(&thrown.ty))
    }

    // Assignments

    /// The type a new value has to have.
    pub(super) fn wanted_by(&self, target: &Target) -> Result<Ty> {
        Ok(match target {
            Target::Place(place, now) => self.engine.type_at(place, now),
            Target::Setter(setter, _) => setter.signature.params.last().context("not a setter")?.unref().clone(),
            Target::Var(at) => self.vars[*at].1.ty.clone(),
        })
    }

    pub(super) fn assign_node(&mut self, to: Node, node: Node) -> Result<Val> {
        if to.kind() == "tuple_expression" {
            return self.assign_parts(to, node);
        }
        if !is_open(node) {
            let val = self.val(node)?;
            return self.assign(to, val);
        }
        let target = self.target(to)?;
        let val = self.val_as(node, &self.wanted_by(&target)?)?;
        self.put(target, val)
    }

    /// `(a, b) = (b, a)`
    fn assign_parts(&mut self, to: Node, node: Node) -> Result<Val> {
        let val = self.val(node)?;
        let to: Vec<Node> = named(to).into_iter().filter_map(|part| named(part).pop()).collect();
        let parts = self.parts_of(&val, to.len())?.context("it has not that many parts")?;
        for (to, part) in to.into_iter().zip(parts) {
            if to.kind() == "declaration_expression" {
                let name = self.text(self.field(to, "name")?);
                self.name_it(name, &part);
            } else if self.text(to) != "_" {
                self.assign(to, part.loose())?;
            }
        }
        Ok(val)
    }
}
