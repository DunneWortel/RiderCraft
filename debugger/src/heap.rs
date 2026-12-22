//! What is on the program's heap, by class.

use std::collections::HashMap;

use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};

use crate::{
    com::{self, Interface as _},
    engine::Engine,
    show::{Entry, What},
    units::Ty,
};

/// How many objects are asked for at once.
const BATCH: usize = 4096;

impl Engine {
    /// Goes over all objects until `each` says that it is enough.
    pub fn walk_heap(&self, mut each: impl FnMut(&com::Process5, &com::HeapObject) -> bool) -> Result<()> {
        ensure!(self.stopped, "the program is running");
        let process = self.process.as_ref().context("the program is not running")?.cast::<com::Process5>()?;
        ensure!(process.heap_info()?.valid != 0, "the program is in the middle of a garbage collection");
        let heap = process.heap()?;
        let mut objects = vec![com::HeapObject::default(); BATCH];
        while let Ok(count @ 1..) = heap.next(objects.len() as u32, objects.as_mut_ptr()) {
            if !objects[..count as usize].iter().all(|object| each(&process, object)) {
                break;
            }
        }
        Ok(())
    }

    /// How many objects there are of each class, and their size together.
    pub fn heap_classes(&self) -> Result<Value> {
        let mut found: HashMap<com::TypeId, (u64, u64)> = HashMap::new();
        self.walk_heap(|_, object| {
            let (count, bytes) = found.entry(object.ty).or_default();
            (*count, *bytes) = (*count + 1, *bytes + object.size);
            true
        })?;
        let process = self.process.as_ref().context("the program is not running")?.cast::<com::Process5>()?;
        let class = |(id, (count, bytes)): (com::TypeId, (u64, u64))| {
            // Free space has no type.
            let ty = process.type_of(id).ok().and_then(|ty| self.units.from_com(&ty).ok())?;
            let name = match ty {
                Ty::Prim(_) | Ty::Class { .. } | Ty::Array(..) | Ty::Missing(_) => self.units.long_name(&ty),
                _ => return None,
            };
            Some(json!({ "id": id.to_string(), "name": name, "count": count, "bytes": bytes }))
        };
        Ok(json!({ "classes": found.into_iter().filter_map(class).collect::<Vec<_>>() }))
    }

    /// Some objects of a class, named by their addresses.
    pub fn heap_objects(&self, ask: &Value) -> Result<Vec<Entry>> {
        let class = ask["class"].as_str().context("no class")?;
        let start = ask["start"].as_u64().unwrap_or(0);
        let end = start.saturating_add(ask["count"].as_u64().unwrap_or(100));
        let mut wanted: Option<com::TypeId> = None;
        let (mut at, mut found) = (0, Vec::new());
        self.walk_heap(|process, object| {
            match wanted {
                Some(id) if id != object.ty => return true,
                None if object.ty.to_string() != class => return true,
                _ => wanted = Some(object.ty),
            }
            if at >= start && at < end {
                // Holding on to it now: showing one may run code that moves the others.
                let val = process.object(object.address).map_err(Into::into).and_then(|value| self.read(&value));
                let name = format!("@0x{:X}", object.address);
                let val = val.map_err(|error| format!("{error:#}"));
                found.push(Entry { name, val, path: String::new(), what: What::Value });
            }
            at += 1;
            at < end
        })?;
        Ok(found)
    }
}
