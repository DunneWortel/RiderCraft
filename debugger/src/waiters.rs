//! Who waits for an async method: the part of the stack that is not on the
//! thread.

use anyhow::{Context as _, Result, ensure};

use crate::{
    com::{self, Interface as _},
    engine::{Engine, NEWEST, Spot},
    scene::FrameRef,
    units::Ty,
    values::{Place, Val},
};

/// More than anybody wants to read. The chain could also be a circle.
const MOST: usize = 200;

impl Engine {
    /// The methods that wait for the innermost async method of a thread that
    /// has somebody waiting.
    pub fn waiting(&self, thread: u32) -> Vec<FrameRef> {
        self.suspended.borrow_mut().insert(thread, Vec::new());
        if let Ok(run) = self.dispatched(thread) {
            let mut found = Vec::new();
            if let Ok(next) = self.named_field(&run, "NextContinuation") {
                self.suspend(thread, &next, &mut found);
            }
            if let Ok(task) = self.named_field(&run, "CurrentTask") {
                self.waiters_of(thread, task, &mut found);
            }
            return found;
        }
        for frame in self.frames_of(thread) {
            let mut found = Vec::new();
            if let Ok(task) = self.task_of(&frame) {
                self.waiters_of(thread, task, &mut found);
            }
            if !found.is_empty() {
                return found;
            }
        }
        Vec::new()
    }

    /// What the runtime notes about the async methods it runs on a thread, if
    /// they have no state machines.
    pub fn dispatched(&self, thread: u32) -> Result<Val> {
        ensure!(self.focus.is_some_and(|(focus, _)| focus == thread), "another thread is looked at");
        let ty = self.units.find_ty("System.Runtime.CompilerServices.AsyncDispatcherInfo", Vec::new())?;
        let field = self.units.field(&ty, "t_current").context("not known")?;
        self.at(Place::Target(self.at(Place::Static(field))?))
    }

    /// Adds the frames of the methods that wait in a continuation.
    fn suspend(&self, thread: u32, continuation: &Val, found: &mut Vec<FrameRef>) {
        let walk = || {
            let process = self.process.as_ref()?.cast::<com::Process12>().ok()?;
            process.async_stack(self.address(continuation)?).ok()
        };
        let Some(walk) = walk() else { return };
        let running = self.frames_of(thread).len();
        let mut suspended = self.suspended.borrow_mut();
        let frames = suspended.entry(thread).or_default();
        for _ in 0..MOST {
            let Ok(frame) = walk.frame() else { break };
            if frame.cast::<com::IlFrame>().is_ok() {
                found.push(FrameRef::Running(running + frames.len()));
                frames.push(frame);
            }
            if walk.next().is_err() {
                break;
            }
        }
    }

    /// The task of the async method that a frame runs.
    pub fn task_of(&self, frame: &com::Frame) -> Result<Val> {
        let spot = self.spot(frame)?;
        let unit = &self.units.all[spot.unit];
        unit.symbols(&spot).and_then(|pdb| pdb.kickoff(spot.method)).context("not an async method")?;
        let machine = self.read(&frame.cast::<com::IlFrame>()?.argument(0)?)?;
        self.named_field(&self.builder_of(&machine)?, "m_task")
    }

    fn waiters_of(&self, thread: u32, task: Val, found: &mut Vec<FrameRef>) {
        let mut now = task;
        for _ in 0..MOST {
            let next = if let Ok(next) = self.named_field(&now, "m_continuationObject") {
                next
            } else if let Some(next) = ["RuntimeAsyncTask", "m_action", "_target", "_continuation", "m_task"]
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
            // The task of methods without state machines has them in a list.
            if self.units.full_name(&next.ty).ends_with("RuntimeAsyncTask`1")
                && let Ok(continuation) = self.named_field(&next, "m_stateObject")
            {
                self.suspend(thread, &continuation, found);
            }
            now = next;
        }
    }

    /// Where a state machine goes on.
    pub fn waits_at(&self, machine: &Val) -> Option<Spot> {
        let Ty::Class { unit, token, .. } = &machine.ty else {
            return None;
        };
        let pdb = self.units.all[*unit].pdb.as_ref()?;
        let method = self.units.meta(*unit).methods(*token).find(|method| pdb.kickoff(*method).is_some())?;
        let state = self.named_field(machine, "<>1__state").ok()?.as_bits()? as i32;
        let offset = usize::try_from(state).ok().and_then(|state| Some(pdb.awaits(method).get(state)?.leaves));
        let offset = offset.unwrap_or(0);
        Some(Spot { unit: *unit, method, version: NEWEST, offset, point: pdb.line_at(method, offset) })
    }
}
