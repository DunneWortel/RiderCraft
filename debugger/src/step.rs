//! Stepping, also through `await`.

use anyhow::{Context as _, Result};

use crate::{
    com::{self, Interface as _},
    engine::{Engine, Spot},
    metadata::row_of,
    units::{Ty, made},
    values::{Kind, Val},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum How {
    Into,
    Over,
    Out,
}

pub struct Step {
    pub how: How,
    thread: u32,
    stepper: Option<com::Stepper>,
    traps: Vec<Trap>,
}

/// A breakpoint that is there for a step.
struct Trap {
    at: com::FunctionBreakpoint,
    what: What,
}

enum What {
    /// An `await` starts to wait. The offset is where it goes on.
    Leaves(u32),
    /// The same run of the method goes on.
    Resumes(Val),
    /// The task of the method that was left is waited for no more.
    Completed,
}

impl Step {
    pub fn is(&self, stepper: &com::Stepper) -> bool {
        self.stepper.as_ref().is_some_and(|own| own.is(stepper))
    }

    fn cancel_stepper(&mut self) {
        if let Some(stepper) = self.stepper.take() {
            let _ = stepper.deactivate();
        }
    }

    fn cancel_traps(&mut self) {
        for trap in self.traps.drain(..) {
            let _ = trap.at.activate(0);
        }
    }
}

impl Engine {
    pub fn cancel_step(&mut self) {
        if let Some(mut step) = self.step.take() {
            step.cancel_stepper();
            step.cancel_traps();
        }
    }

    /// Prepares a step; the program still has to go on.
    pub fn start_step(&mut self, thread: u32, how: How) -> Result<()> {
        self.cancel_step();
        self.focus = Some((thread, 0));
        self.step = Some(Step { how, thread, stepper: None, traps: Vec::new() });
        self.plan().inspect_err(|_| self.cancel_step())
    }

    fn plan(&mut self) -> Result<()> {
        let step = self.step.as_mut().context("no step")?;
        step.cancel_stepper();
        step.cancel_traps();
        let (thread, mut how) = (step.thread, step.how);
        let frame = self.frame(thread, 0)?;
        let spot = self.spot(&frame).ok().filter(|spot| self.is_mine(spot));
        let mut range = None;
        if let Some(spot) = &spot {
            let unit = self.units.all[spot.unit].clone();
            let pdb = unit.pdb.as_ref().context("no symbols")?;
            let awaits = pdb.awaits(spot.method);
            let last = pdb.points(spot.method).iter().rfind(|point| !point.is_hidden());
            if pdb.kickoff(spot.method).is_some() && !awaits.is_empty() {
                // After its last line the method goes back to whatever
                // happened to wake it, which is of no interest.
                if how == How::Out || spot.point.as_ref() == last {
                    if self.await_completion(thread)? {
                        return Ok(());
                    }
                    how = How::Out;
                }
                for wait in awaits.iter().filter(|w| pdb.line_at(spot.method, w.leaves) == spot.point) {
                    self.trap(spot, wait.leaves, What::Leaves(wait.resumes))?;
                }
            }
            range = pdb.point_at(spot.method, spot.offset).map(|(point, next)| {
                [point.offset, next.unwrap_or(unit.code(spot.method).len() as u32)]
            });
        }
        let stepper = frame.stepper()?;
        stepper.set_intercept_mask(0)?;
        // This has to come first: a new stepper stops at unmapped code, which
        // does not go together with "just my code".
        stepper.set_unmapped_stop_mask(0)?;
        stepper.cast::<com::Stepper2>()?.set_jmc(1)?;
        match range {
            Some(range) if how != How::Out => stepper.step_range((how == How::Into) as i32, &range, 1)?,
            _ => stepper.step_out()?,
        }
        self.step.as_mut().context("no step")?.stepper = Some(stepper);
        Ok(())
    }

    fn trap(&mut self, spot: &Spot, offset: u32, what: What) -> Result<()> {
        let code = self.units.all[spot.unit].com.function(spot.method)?.il_code()?;
        let at = code.breakpoint(offset)?;
        at.activate(1)?;
        self.step.as_mut().context("no step")?.traps.push(Trap { at, what });
        Ok(())
    }

    /// The step came somewhere. Whether that is where it ends.
    pub fn stepped(&mut self, thread: u32) -> bool {
        let Some(step) = &mut self.step else { return false };
        step.thread = thread;
        let how = step.how;
        let Ok(spot) = self.frame(thread, 0).and_then(|frame| self.spot(&frame)) else { return true };
        let unit = &self.units.all[spot.unit];
        let point = unit.pdb.as_ref().and_then(|pdb| pdb.point_at(spot.method, spot.offset));
        let there = match point {
            Some((point, _)) => !point.is_hidden(),
            None => false,
        };
        if there {
            return true;
        }
        if how == How::Out && self.is_mine(&spot) {
            // From here on it is the way to the next line.
            self.step.as_mut().expect("a step").how = How::Over;
        }
        if let Err(error) = self.plan() {
            log::warn!("stepping on: {error:#}");
            return true;
        }
        false
    }

    /// Whether a breakpoint was one of the step's own. The program goes on
    /// after it.
    pub fn trapped(&mut self, thread: u32, breakpoint: &com::Breakpoint) -> bool {
        let Some(step) = &self.step else { return false };
        let Some(at) = step.traps.iter().position(|trap| trap.at.is(breakpoint)) else { return false };
        let own = step.thread;
        match &step.traps[at].what {
            What::Leaves(resumes) => {
                let resumes = *resumes;
                if thread != own {
                    return true;
                }
                report(self.follow_wait(thread, resumes));
            }
            What::Resumes(run) => {
                let same = self.run_of(thread, 0).is_ok_and(|now| self.same_object(&now, run));
                if !same {
                    return true;
                }
                self.step.as_mut().expect("a step").thread = thread;
                self.focus = Some((thread, 0));
                report(self.plan());
            }
            What::Completed => {
                let step = self.step.as_mut().expect("a step");
                step.thread = thread;
                step.how = How::Out;
                report(self.plan());
            }
        }
        true
    }

    /// The method leaves the thread. The step goes on where it comes back.
    fn follow_wait(&mut self, thread: u32, resumes: u32) -> Result<()> {
        let spot = self.spot(&self.frame(thread, 0)?)?;
        let run = self.run_of(thread, 0)?;
        let step = self.step.as_mut().context("no step")?;
        step.cancel_stepper();
        step.cancel_traps();
        self.trap(&spot, resumes, What::Resumes(run))
    }

    pub fn same_object(&self, a: &Val, b: &Val) -> bool {
        let address = self.address(a);
        address.is_some() && address == self.address(b)
    }

    /// An object that stands for one run of an async method: the state
    /// machine, or its task if that is a struct.
    fn run_of(&self, thread: u32, frame: usize) -> Result<Val> {
        let machine = self.read(&self.frame(thread, frame)?.cast::<com::IlFrame>()?.argument(0)?)?;
        match machine.kind {
            Kind::Object(_) => Ok(machine),
            _ => self.named_field(&self.named_field(&machine, "<>t__builder")?, "m_task"),
        }
    }

    /// Asks the task of an async method to tell when it is done and somebody
    /// has waited for it.
    fn await_completion(&mut self, thread: u32) -> Result<bool> {
        self.focus = Some((thread, 0));
        let ask = |engine: &mut Self| -> Result<()> {
            let machine = engine.at(crate::values::Place::Slot { thread, frame: 0, argument: true, index: 0 })?;
            let mut builder = engine.named_field(&machine, "<>t__builder")?;
            while let Ok(inner) = engine.named_field(&builder, "_builder").or(engine.named_field(&builder, "_methodBuilder")) {
                builder = inner;
            }
            engine.call_named(&builder, "SetNotificationForWaitCompletion", &[Val::bool(true)])?;
            let task = engine.units.find_ty("System.Threading.Tasks.Task", Vec::new())?;
            let methods = engine.units.methods(&task, "NotifyDebuggerOfWaitCompletion");
            let method = methods.first().context("no notification")?;
            let spot = Spot { unit: method.unit, method: method.token, offset: 0, point: None };
            engine.trap(&spot, 0, What::Completed)
        };
        match ask(self) {
            Ok(()) => Ok(true),
            Err(error) => {
                // `async void` has nobody waiting.
                log::debug!("no notice of the end: {error:#}");
                Ok(false)
            }
        }
    }

    /// Whether a type was made for a method that waits or yields.
    pub fn is_machine(&self, ty: &Ty) -> bool {
        let Ty::Class { unit, token, .. } = ty else { return false };
        let meta = self.units.meta(*unit);
        let name = meta.string(crate::metadata::table::TYPE_DEF, row_of(*token), 1);
        made::split(name).is_some_and(|(_, rest)| rest.starts_with("d__"))
    }
}

fn report(result: Result<()>) {
    if let Err(error) = result {
        log::warn!("stepping: {error:#}");
    }
}

impl Engine {
    /// The methods that wait for the innermost async method of a thread.
    pub fn waiting(&self, _: u32) -> Vec<crate::scene::FrameRef> {
        Vec::new()
    }
}
