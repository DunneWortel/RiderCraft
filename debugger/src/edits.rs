//! Hot reload: gives the running program code that was compiled just now.

use std::path::PathBuf;

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};

use crate::{
    com::{self, Interface as _},
    engine::Engine,
    metadata::{Image, table::ASSEMBLY},
    pdb::Pdb,
    reload::{Program, USUAL, allowed, compare},
    values::Val,
};

impl Engine {
    /// Either everything is changed, or nothing.
    pub fn hot_reload(&mut self, paths: &[PathBuf]) -> Result<Value> {
        ensure!(self.process.is_some() && !self.ended, "the program does not run");
        let core = self.units.core().context("the program has not started yet")?;
        let core = &self.units.all[core];
        let allowed = allowed(core.meta(), &core.image()).unwrap_or(USUAL.into());
        log::debug!("the runtime can change: {allowed}");
        let mut updates = Vec::new();
        for path in paths {
            let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
            let image = Image::parse(&data, false)?;
            let meta = image.metadata()?;
            let name = meta.string(ASSEMBLY, 1, 7);
            let is_it = |at: &usize| self.units.all[*at].loaded && self.units.all[*at].name == name;
            // What is not loaded yet comes from its file when it is needed.
            for at in (0..self.units.all.len()).filter(is_it) {
                let unit = &self.units.all[at];
                let before = unit.pdb.as_ref().with_context(|| format!("{name} has no symbols"))?;
                let (pdb, _) = Pdb::find(path, &image.symbols()).context("the new code has no symbols")?;
                let program = Program {
                    meta: unit.meta(),
                    image: unit.image(),
                    pdb: before,
                    bodies: &unit.bodies,
                    slots: &unit.slots,
                    edits: unit.edits,
                    last: unit.last,
                    allowed: &allowed,
                };
                updates.push((at, compare(&program, image.clone(), pdb).with_context(|| name.to_string())?));
            }
        }
        let (mut changed, mut added) = (0, 0);
        for (at, update) in updates {
            let unit = self.units.all[at].clone();
            (changed, added) = (changed + update.changed, added + update.added);
            if update.whole.is_some() {
                // The runtime changes its copy of the metadata, and crashes if
                // nothing has made it read that yet.
                unit.com.metadata(&com::MetaDataImport::ID)?;
                let module = unit.com.cast::<com::Module2>()?;
                let (metadata, code) = (&update.metadata, &update.code);
                if let Err(error) =
                    module.apply_changes(metadata.len() as u32, metadata.as_ptr(), code.len() as u32, code.as_ptr())
                {
                    bail!("the runtime did not take the changes of {}, which needs a restart: {error}", unit.name);
                }
            }
            self.units.change(at, unit.changed(update));
            if let Ok(module) = unit.com.cast::<com::Module2>() {
                let _ = module.set_jmc(1, 0, std::ptr::null());
                self.exempt(at);
            }
            self.bind_again(at);
        }
        self.look_again();
        if changed + added > 0 && self.stopped && self.focus.is_some() {
            // Not all runtimes can, and it is no harm if they do not.
            let _ = self.forget_members();
        }
        Ok(json!({ "changed": changed, "added": added }))
    }

    /// Has the program look again at what types and members say, which it
    /// remembers once it asked.
    fn forget_members(&mut self) -> Result<()> {
        let of = self.units.find_ty("System.Reflection.Metadata.RuntimeTypeMetadataUpdateHandler", Vec::new())?;
        let method = self.units.methods(&of, "ClearCache").into_iter().next().context("no such method")?;
        self.call(&method, &[], &[Val::null()])?;
        Ok(())
    }

    /// Lets a method that runs old code go on in the new, if the statement
    /// it comes to is still there.
    pub fn remap(&mut self, thread: &com::Thread, offset: u32) -> Result<()> {
        let id = thread.id()?;
        let frame = self.frame(id, 0)?;
        let mut spot = self.spot(&frame)?;
        spot.offset = offset;
        let unit = &self.units.all[spot.unit];
        spot.point = unit.symbols(&spot).and_then(|pdb| pdb.line_at(spot.method, offset));
        let to = unit.moved(&spot).context("the statement is gone")?;
        log::debug!("{:x} +{offset:x} goes on at +{to:x}", spot.method);
        frame.cast::<com::IlFrame2>()?.remap_function(to)?;
        self.step_moves(id, &spot);
        Ok(())
    }
}
