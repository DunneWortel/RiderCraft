//! What the parts of tuples are called. The program itself only knows
//! `Item1` and so on; the names are beside the types.

use anyhow::{Result, ensure};

use super::Eval;
use crate::{
    metadata::{Metadata, Reader, table::*, token},
    units::Ty,
    values::Val,
};

const NAMES: &str = "System.Runtime.CompilerServices.TupleElementNamesAttribute";

/// The names of a tuple's parts, for its type.
pub(super) type Names = (Ty, Vec<Option<String>>);

impl Eval<'_> {
    /// The part of a tuple with a name, or with a number after seven.
    pub(super) fn tuple_part(&mut self, val: &Val, name: &str) -> Result<Option<Val>> {
        let Some(items) = self.tuple_items(val) else { return Ok(None) };
        let number = name.strip_prefix("Item").and_then(|number| number.parse::<usize>().ok());
        if let Some(item) = number.and_then(|number| items.get(number.checked_sub(1)?)) {
            return Ok(Some(item.clone()));
        }
        self.names_of_locals();
        let mut places: Vec<usize> = Vec::new();
        for (_, names) in self.names.iter().filter(|(ty, _)| *ty == val.ty) {
            places.extend(names.iter().position(|known| known.as_deref() == Some(name)));
        }
        places.sort();
        places.dedup();
        ensure!(places.len() < 2, "{name} is the name of different parts of such tuples: use Item1 and so on");
        Ok(places.first().and_then(|at| items.get(*at)).cloned())
    }

    /// Learns the names from the symbols of the code and its parameters.
    fn names_of_locals(&mut self) {
        let scene = self.scene.clone();
        let Some(spot) = scene.spot.as_ref().filter(|_| !std::mem::replace(&mut self.knows_locals, true)) else {
            return;
        };
        let unit = &self.engine.units.all[spot.unit];
        let mut found = unit.symbols(spot).map(|pdb| pdb.tuple_names(spot.method, spot.offset)).unwrap_or_default();
        let meta = unit.meta();
        for row in meta.parameter_rows(spot.method) {
            found.extend(given(meta, token(PARAM, row)).map(|names| (meta.string(PARAM, row, 2).to_string(), names)));
        }
        for (var, names) in found {
            if let Some(Ok(val)) = scene.var(&var).map(|var| &var.val) {
                self.learn(&val.ty, names);
            }
        }
    }

    /// Learns the names in the type of a field, a property or a parameter.
    pub(super) fn learn_from(&mut self, unit: usize, of: u32, ty: &Ty) {
        if let Some(names) = given(self.engine.units.meta(unit), of) {
            self.learn(ty, names);
        }
    }

    pub(super) fn learn(&mut self, ty: &Ty, names: Vec<Option<String>>) {
        let is_tuple = |ty: &Ty| self.engine.units.full_name(ty).starts_with("System.ValueTuple`");
        let mut found = Vec::new();
        spread(ty, &mut names.into_iter(), &is_tuple, &mut found);
        self.names.extend(found);
    }
}

/// Gives each tuple in a type its names: first the outer one, then those
/// in it.
fn spread(ty: &Ty, names: &mut std::vec::IntoIter<Option<String>>, is_tuple: &impl Fn(&Ty) -> bool, to: &mut Vec<Names>) {
    if is_tuple(ty) {
        let own = names.take(length(ty)).collect();
        to.push((ty.clone(), own));
    }
    match ty {
        Ty::Array(of, _) | Ty::Ref(of) | Ty::Pointer(of) => spread(of, names, is_tuple, to),
        ty => ty.args().iter().for_each(|arg| spread(arg, names, is_tuple, to)),
    }
}

/// How many parts a tuple has, with those in its rest.
fn length(ty: &Ty) -> usize {
    match ty.args() {
        [first @ .., rest] if first.len() == 7 => 7 + length(rest),
        args => args.len(),
    }
}

/// The names an attribute gives.
fn given(meta: &Metadata, of: u32) -> Option<Vec<Option<String>>> {
    let all = meta.attributes(of);
    let (_, blob) = all.iter().find(|(kind, _)| kind == NAMES)?;
    let mut reader = Reader(blob.get(2..)?);
    let count = reader.u32();
    let mut name = || {
        if reader.0.first() == Some(&0xFF) {
            reader.u8();
            return None;
        }
        let length = reader.compressed() as usize;
        Some(String::from_utf8_lossy(reader.bytes(length)).into_owned())
    };
    Some((0..count).map(|_| name()).collect())
}

#[cfg(test)]
mod tests {
    use super::spread;
    use crate::units::Ty;

    #[test]
    fn names_go_to_the_outer_tuple_first() {
        let tuple = |args: Vec<Ty>| Ty::Class { unit: 0, token: 1, value: true, args };
        let inner = tuple(vec![Ty::Prim(8), Ty::Prim(8)]);
        let list = Ty::Class { unit: 0, token: 2, value: false, args: vec![tuple(vec![inner.clone(), Ty::Prim(8)])] };
        let names = ["x", "c", "a", "b"].map(|name| Some(name.to_string())).to_vec();
        let mut found = Vec::new();
        let is_tuple = |ty: &Ty| matches!(ty, Ty::Class { token: 1, .. });
        spread(&list, &mut names.clone().into_iter(), &is_tuple, &mut found);
        assert_eq!(found, [(list.args()[0].clone(), names[..2].to_vec()), (inner, names[2..].to_vec())]);
    }
}
