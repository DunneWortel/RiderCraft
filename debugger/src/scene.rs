//! What can be seen from a frame: its variables under the names they have in
//! the code, wherever the compiler put them.

use anyhow::{Context as _, Result};

use crate::{
    com::{self, Interface as _},
    engine::{Engine, Spot},
    metadata::{Reader, Sig, row_of, table::TYPE_DEF},
    pdb::Import,
    units::{Ty, made, prim, size_of},
    values::{Kind, Place, Val, constant},
};

/// A frame of the stack, or a method that waits for what is on the stack.
#[derive(Clone)]
pub enum FrameRef {
    Running(usize),
    Waiting { machine: Val, spot: Spot },
}

pub struct Var {
    pub name: String,
    pub val: Result<Val, String>,
}

#[derive(Default)]
pub struct Scene {
    pub this: Option<Val>,
    pub vars: Vec<Var>,
    /// The type the code belongs to.
    pub owner: Option<Ty>,
    /// The types that `T` and such stand for.
    pub types: Vec<(String, Ty)>,
    pub imports: Vec<Import>,
    pub unit: usize,
    /// Where the code is, if it is about code.
    pub spot: Option<Spot>,
}

impl Engine {
    pub fn scene(&self, thread: u32, frame: &FrameRef) -> Result<Scene> {
        match frame {
            FrameRef::Running(index) => self.running_scene(thread, *index),
            FrameRef::Waiting { machine, spot } => {
                let mut scene = self.empty_scene(spot, machine.ty.args().to_vec());
                self.captured(machine, Some(spot), &mut scene);
                Ok(scene)
            }
        }
    }

    /// The scene again, after something in it was changed.
    pub fn refresh(&self, scene: &Scene) -> Scene {
        let again = |val: &Val| val.place.as_ref().and_then(|place| self.again(place).ok()).unwrap_or(val.clone());
        let vars = scene
            .vars
            .iter()
            .map(|var| Var { name: var.name.clone(), val: var.val.as_ref().map(again).map_err(Clone::clone) });
        Scene {
            this: scene.this.as_ref().map(again),
            vars: vars.collect(),
            owner: scene.owner.clone(),
            types: scene.types.clone(),
            imports: scene.imports.clone(),
            unit: scene.unit,
            spot: scene.spot.clone(),
        }
    }

    /// What can be used about a value from the outside.
    pub fn scene_of(&self, val: &Val) -> Scene {
        let unit = self.units.definition(&val.ty).map_or(0, |(unit, _)| unit);
        Scene { this: Some(val.clone()), owner: Some(val.ty.clone()), unit, ..Scene::default() }
    }

    fn empty_scene(&self, spot: &Spot, args: Vec<Ty>) -> Scene {
        let unit = &self.units.all[spot.unit];
        let meta = unit.meta();
        let mut class = meta.owner_of_method(spot.method);
        let mut names = meta.generic_names(class);
        names.extend(meta.generic_names(spot.method));
        let types: Vec<(String, Ty)> = names.into_iter().map(str::to_string).zip(args.iter().cloned()).collect();
        while made::is_made(meta.string(TYPE_DEF, row_of(class), 1))
            && let Some(outer) = meta.outer(class)
        {
            class = outer;
        }
        let count = meta.generic_names(class).len();
        let owner = self.units.named(spot.unit, class, args.into_iter().take(count).collect());
        // The code of an async method knows no `using`, but the method it was
        // made from does.
        let imports = unit.symbols(spot).map(|pdb| {
            let own = pdb.imports(spot.method);
            match (own.is_empty(), pdb.kickoff(spot.method)) {
                (true, Some(method)) => pdb.imports(method),
                _ => own,
            }
        });
        let imports = imports.unwrap_or_default();
        Scene { owner: Some(owner), types, imports, unit: spot.unit, spot: Some(spot.clone()), ..Scene::default() }
    }

    fn running_scene(&self, thread: u32, index: usize) -> Result<Scene> {
        let frame = self.frame(thread, index)?;
        let spot = self.spot(&frame)?;
        let args = frame.cast::<com::IlFrame2>()?.type_parameters().map(|list| list.all::<com::Type>());
        let args = args.unwrap_or_default().iter().map(|ty| self.units.from_com(ty)).collect::<com::Result<_>>()?;
        let mut scene = self.empty_scene(&spot, args);
        let unit = &self.units.all[spot.unit];
        let meta = unit.meta();
        let slot = |argument, slot| self.at(Place::Slot { thread, frame: index, argument, index: slot });
        let first = !meta.is_static(spot.method) as u32;
        if first == 1 {
            let this = slot(true, 0).context("reading `this`")?;
            let class = meta.owner_of_method(spot.method);
            match made::split(meta.string(TYPE_DEF, row_of(class), 1)) {
                Some(_) => self.captured(&this, Some(&spot), &mut scene),
                None => {
                    self.primary(&this, &mut scene);
                    scene.this = Some(this);
                }
            }
        }
        let names = meta.parameter_names(spot.method);
        for at in 0..meta.method_signature(spot.method).params.len() as u32 {
            // Parameters count from 1; 0 is what the method returns.
            let Some(name) = names.get(&(at + 1)).filter(|name| !made::is_made(name)) else {
                continue;
            };
            let val = slot(true, at + first).map_err(|error| format!("{error:#}"));
            scene.vars.push(Var { name: name.to_string(), val });
        }
        let Some(pdb) = unit.symbols(&spot) else {
            return Ok(scene);
        };
        let mut locals = pdb.locals(spot.method, spot.offset);
        locals.sort_by_key(|local| local.slot);
        for local in locals {
            let val = slot(false, local.slot);
            if made::is_closure(&local.name) {
                if let Ok(val) = val
                    && !val.is_null()
                {
                    self.captured(&val, None, &mut scene);
                }
            } else if !made::is_made(&local.name) {
                scene.add(&local.name, val);
            }
        }
        for found in pdb.constants(spot.method, spot.offset) {
            let mut reader = Reader(&found.value);
            let ty = match &found.kind {
                // An enum's type comes after the value.
                Sig::Prim(kind) if *kind != prim::STRING => {
                    reader.bytes(size_of(*kind));
                    match reader.is_empty() {
                        true => Ty::Prim(*kind),
                        false => self.units.resolve_token(spot.unit, reader.type_token()),
                    }
                }
                kind => self.units.resolve(spot.unit, kind),
            };
            if let Sig::Prim(kind) = found.kind {
                let null = kind == prim::STRING && found.value == [0xFF];
                let val = if null { Val::new(ty, Kind::Null) } else { constant(kind, &found.value, ty) };
                scene.add(&found.name, Ok(val));
            }
        }
        Ok(scene)
    }

    /// The parameters of a primary constructor that the object keeps.
    fn primary(&self, this: &Val, scene: &mut Scene) {
        for field in self.units.fields(&this.ty).into_iter().filter(|field| !field.is_static()) {
            if let Some(name) = made::parameter(&field.name)
                && scene.var(name).is_none()
            {
                scene.add(name, self.field_of(this, &field));
            }
        }
    }

    /// Takes the variables out of an object the compiler keeps them in.
    fn captured(&self, holder: &Val, spot: Option<&Spot>, scene: &mut Scene) {
        let pdb = spot.and_then(|spot| Some((spot, self.units.all[spot.unit].symbols(spot)?)));
        let scopes = pdb.map(|(spot, pdb)| pdb.hoisted(spot.method)).unwrap_or_default();
        for field in self.units.fields(&holder.ty).into_iter().filter(|field| !field.is_static()) {
            let val = || self.field_of(holder, &field);
            if field.name == "<>4__this" {
                match val() {
                    Ok(this) if made_for(self, &this) => self.captured(&this, None, scene),
                    Ok(this) => {
                        self.primary(&this, scene);
                        scene.this = Some(this);
                    }
                    Err(_) => {}
                }
            } else if made::is_closure(&field.name) {
                if let Ok(inner) = val()
                    && !inner.is_null()
                {
                    self.captured(&inner, None, scene);
                }
            } else if let Some((name, number)) = made::hoisted(&field.name) {
                let scope = number.checked_sub(1).and_then(|at| scopes.get(at as usize));
                let offset = spot.map_or(0, |spot| spot.offset);
                if scope.is_none_or(|(start, end)| (*start..*end).contains(&offset)) {
                    scene.add(name, val());
                }
            } else if !made::is_made(&field.name) {
                scene.add(&field.name, val());
            }
        }
    }
}

fn made_for(engine: &Engine, val: &Val) -> bool {
    engine
        .units
        .definition(&val.ty)
        .is_some_and(|(unit, token)| made::is_made(engine.units.meta(unit).string(TYPE_DEF, row_of(token), 1)))
}

impl Scene {
    fn add(&mut self, name: &str, val: Result<Val>) {
        // The innermost of two with the same name is the one that counts.
        self.vars.retain(|var| var.name != name);
        self.vars.push(Var { name: name.to_string(), val: val.map_err(|error| format!("{error:#}")) });
    }

    pub fn var(&self, name: &str) -> Option<&Var> {
        self.vars.iter().find(|var| var.name == name)
    }
}
