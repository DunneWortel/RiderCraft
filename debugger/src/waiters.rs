//! Who waits for an async method: the part of the stack that is not on the
//! thread.

use anyhow::{Context as _, Result};

use crate::{
    com::{self, Interface as _},
    engine::{Engine, Spot},
    scene::FrameRef,
    units::Ty,
    values::Val,
};

/// More than anybody wants to read. The chain could also be a circle.
const MOST: usize = 200;

impl Engine {
    /// The methods that wait for the innermost async method of a thread that
    /// has somebody waiting.
    pub fn waiting(&self, thread: u32) -> Vec<FrameRef> {
        for frame in self.frames_of(thread) {
            let found = self.task_of(&frame).map(|task| self.waiters_of(task)).unwrap_or_default();
            if !found.is_empty() {
                return found;
            }
        }
        Vec::new()
    }

    /// The task of the async method that a frame runs.
    fn task_of(&self, frame: &com::Frame) -> Result<Val> {
        let spot = self.spot(frame)?;
        let unit = &self.units.all[spot.unit];
        unit.pdb.as_ref().and_then(|pdb| pdb.kickoff(spot.method)).context("not an async method")?;
        let machine = self.read(&frame.cast::<com::IlFrame>()?.argument(0)?)?;
        self.named_field(&self.builder_of(&machine)?, "m_task")
    }

    fn waiters_of(&self, task: Val) -> Vec<FrameRef> {
        let mut found = Vec::new();
        let mut now = task;
        for _ in 0..MOST {
            let next = if let Ok(next) = self.named_field(&now, "m_continuationObject") {
                next
            } else if let Some(next) = ["m_action", "_target", "_continuation", "m_task"]
                .iter()
                .find_map(|name| self.named_field(&now, name).ok().filter(|val| !val.is_null()))
            {
                next
            } else if let Ok(next) = self.named_field(&now, "_items").and_then(|items| self.element(&items, 0)) {
                // Several wait; the first stands for them.
                next
            } else {
                break;
            };
            if next.is_null() {
                break;
            }
            if let Ok(machine) = self.named_field(&next, "StateMachine")
                && let Some(spot) = self.waits_at(&machine)
            {
                found.push(FrameRef::Waiting { machine, spot });
            }
            now = next;
        }
        found
    }

    /// Where a state machine goes on.
    fn waits_at(&self, machine: &Val) -> Option<Spot> {
        let Ty::Class { unit, token, .. } = &machine.ty else {
            return None;
        };
        let pdb = self.units.all[*unit].pdb.as_ref()?;
        let method = self.units.meta(*unit).methods(*token).find(|method| pdb.kickoff(*method).is_some())?;
        let state = self.named_field(machine, "<>1__state").ok()?.as_bits()? as i32;
        let offset = usize::try_from(state).ok().and_then(|state| Some(pdb.awaits(method).get(state)?.leaves));
        let offset = offset.unwrap_or(0);
        Some(Spot { unit: *unit, method, offset, point: pdb.line_at(method, offset) })
    }
}
