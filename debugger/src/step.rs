//! Stepping, also through `await`.

use anyhow::{Context as _, Result};

use crate::{
    com::{self, Interface as _},
    engine::{Engine, NEWEST, Spot},
    metadata::row_of,
    runs::Run,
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
    /// The method and offset it began at.
    start: Option<(u32, u32)>,
    /// The method goes over to new code there.
    moves: Option<u32>,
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
    /// The same, for a method without a state machine. At other offsets it
    /// was still at another `await`.
    Again(Run),
    /// A method that waited goes on, and the step ends there.
    Back(Run),
    /// A chain of methods without state machines got a task, because one of
    /// them waits. It is that of the step if this run has left the stack.
    Suspends(Run),
    /// The task of the method that was left is waited for no more.
    Completed,
    /// The step ends here if its thread comes by.
    Lands,
}

/// What a breakpoint was for.
pub enum Trapped {
    /// Not for the step.
    No,
    /// For the step, which goes on.
    On,
    /// The step is where it should be.
    Arrived,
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
        let start = self.frame(thread, 0).and_then(|frame| self.spot(&frame)).ok();
        let start = start.map(|spot| (spot.method, spot.offset));
        self.step = Some(Step { how, thread, stepper: None, traps: Vec::new(), start, moves: None });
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
        let own = self.runs_async(thread);
        if let Some(spot) = &spot {
            let unit = self.units.all[spot.unit].clone();
            let pdb = unit.symbols(spot).context("no symbols")?;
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
            range = pdb
                .point_at(spot.method, spot.offset)
                .map(|(point, next)| [point.offset, next.unwrap_or(unit.code(spot).len() as u32)]);
            if own {
                if how == How::Out || spot.point.as_ref() == last {
                    if self.await_callers(thread)? {
                        return Ok(());
                    }
                    how = How::Out;
                } else if let Some(range) = range {
                    self.await_rest(thread, spot, range)?;
                }
            }
        }
        let stepper = self.frame(thread, 0)?.stepper()?;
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

    /// Follows a method without a state machine through each `await` of a
    /// statement.
    fn await_rest(&mut self, thread: u32, spot: &Spot, range: [u32; 2]) -> Result<()> {
        let resumes = self.awaits_in(thread, range)?;
        if resumes.is_empty() {
            return Ok(());
        }
        let (run, callers) = self.run_and_callers(thread)?;
        for offset in resumes {
            self.trap(spot, offset, What::Again(run.clone()))?;
        }
        // An exception can get past the method.
        for caller in callers.iter().filter(|caller| self.is_mine(&caller.spot)).collect::<Vec<_>>() {
            for offset in &caller.resumes[1.min(caller.resumes.len())..] {
                self.trap(&caller.spot, *offset, What::Back(caller.run.clone()))?;
            }
        }
        self.expect_task(thread, run)
    }

    fn expect_task(&mut self, thread: u32, run: Run) -> Result<()> {
        if run.chain().is_some() {
            return Ok(());
        }
        self.focus = Some((thread, 0));
        match self.tell_of_tasks() {
            Ok(spot) => self.trap(&spot, 0, What::Suspends(run)),
            Err(error) => {
                log::warn!("a step may get lost: {error:#}");
                Ok(())
            }
        }
    }

    /// Follows a method without a state machine to what waits for it. Without
    /// that, it is stepped out of like any other method.
    fn await_callers(&mut self, thread: u32) -> Result<bool> {
        let (run, callers) = self.run_and_callers(thread)?;
        let mut found = false;
        for caller in callers.iter().filter(|caller| self.is_mine(&caller.spot)).collect::<Vec<_>>() {
            let skipped = if found { 1.min(caller.resumes.len()) } else { 0 };
            for offset in &caller.resumes[skipped..] {
                self.trap(&caller.spot, *offset, What::Back(caller.run.clone()))?;
            }
            found = true;
        }
        self.step.as_mut().context("no step")?.how = How::Out;
        if let (false, Some(task)) = (found, run.chain()) {
            return Ok(self.await_task(thread, &task.clone()));
        }
        self.expect_task(thread, run)?;
        Ok(found)
    }

    fn trap(&mut self, spot: &Spot, offset: u32, what: What) -> Result<()> {
        log::debug!("a trap at {:x} +{offset:x}", spot.method);
        let unit = &self.units.all[spot.unit];
        let step = self.step.as_ref().context("no step")?;
        let function = match unit.is_old(spot) {
            // Only the frame knows the code that it runs.
            true => self.frame(step.thread, 0)?.function()?,
            false => unit.com.function(spot.method)?,
        };
        let code = function.il_code()?;
        let at = code.breakpoint(offset)?;
        at.activate(1)?;
        self.step.as_mut().context("no step")?.traps.push(Trap { at, what });
        Ok(())
    }

    /// The step came somewhere. Whether that is where it ends.
    pub fn stepped(&mut self, thread: u32, caught: bool) -> bool {
        let Some(step) = &mut self.step else {
            return false;
        };
        // The method waits. A breakpoint is where it goes on.
        let run = step.traps.iter().find_map(|trap| match &trap.what {
            What::Again(run) => Some(run.clone()),
            _ => None,
        });
        if !caught && run.is_some_and(|run| !self.is_on_stack(thread, &run)) {
            self.step.as_mut().expect("a step").cancel_stepper();
            return false;
        }
        let step = self.step.as_mut().expect("a step");
        step.thread = thread;
        let how = step.how;
        let Ok(spot) = self.frame(thread, 0).and_then(|frame| self.spot(&frame)) else {
            return true;
        };
        log::debug!("a step came to {}", {
            let m = self.units.meta(spot.unit);
            format!(
                "{}.{} +{:x} {:?}",
                m.type_name(m.owner_of_method(spot.method)),
                m.method_name(spot.method),
                spot.offset,
                spot.point
            )
        });
        let unit = &self.units.all[spot.unit];
        let point = unit.symbols(&spot).and_then(|pdb| pdb.point_at(spot.method, spot.offset));
        let there = match point {
            // Where a method goes on after an `await`, the rest of that
            // statement is still to be done.
            Some((point, _)) if point.is_hidden() => {
                let mut awaits = unit.symbols(&spot).into_iter().flat_map(|pdb| pdb.awaits(spot.method));
                how == How::Out && awaits.any(|wait| (point.offset..=spot.offset).contains(&wait.resumes))
            }
            Some(_) => true,
            None => false,
        };
        if there {
            return true;
        }
        if how == How::Out && self.is_mine(&spot) {
            // From here on it is the way to the next line.
            self.step.as_mut().expect("a step").how = How::Over;
        }
        if let Err(error) = self.plan().and_then(|()| self.expect_landing(&spot)) {
            log::warn!("stepping on: {error:#}");
            return true;
        }
        false
    }

    /// An async method starts in code without lines, and so does each part of
    /// it that goes on after an `await`.
    fn expect_landing(&mut self, spot: &Spot) -> Result<()> {
        let unit = self.units.all[spot.unit].clone();
        let Some(pdb) = unit.symbols(spot).filter(|_| self.mine.contains(&spot.unit)) else {
            return Ok(());
        };
        let first = |method| pdb.points(method).iter().find(|point| !point.is_hidden()).map(|point| point.offset);
        let meta = unit.meta();
        // Its first step is to make the object that keeps its state.
        let own = || meta.methods(meta.owner_of_method(spot.method)).find(|method| pdb.kickoff(*method).is_some());
        if let Some(code) = pdb.machine_code(spot.method).or_else(|| own().filter(|code| *code != spot.method)) {
            if let Some(offset) = first(code) {
                self.trap(
                    &Spot { unit: spot.unit, method: code, version: NEWEST, offset, point: None },
                    offset,
                    What::Lands,
                )?;
            }
        } else if first(spot.method).is_some_and(|offset| spot.offset < offset) {
            for wait in pdb.awaits(spot.method) {
                self.trap(spot, wait.resumes, What::Lands)?;
            }
        }
        Ok(())
    }

    /// The method of a step goes over to new code at an offset, and the
    /// stepper stays behind.
    pub fn step_moves(&mut self, thread: u32, spot: &Spot) {
        if let Some(step) = self.step.as_mut().filter(|step| step.thread == thread) {
            step.moves = Some(spot.offset).filter(|_| spot.point.is_some());
        }
    }

    /// The method runs its new code. Whether that is where a step ends.
    pub fn remapped(&mut self, thread: u32) -> bool {
        let Some(step) = self.step.as_mut().filter(|step| step.thread == thread) else {
            return false;
        };
        let (from, start, how) = (step.moves.take(), step.start, step.how);
        let Some(spot) = self.frame(thread, 0).and_then(|frame| self.spot(&frame)).ok() else {
            return false;
        };
        let began_here = from.is_some_and(|from| start == Some((spot.method, from)));
        if from.is_some() && !began_here && how != How::Out {
            return true;
        }
        report(self.plan());
        false
    }

    /// Whether a breakpoint was one of the step's own. The program goes on
    /// after it.
    pub fn trapped(&mut self, thread: u32, breakpoint: &com::Breakpoint) -> Trapped {
        let Some(step) = &self.step else {
            return Trapped::No;
        };
        let Some(at) = step.traps.iter().position(|trap| trap.at.is(breakpoint)) else {
            return Trapped::No;
        };
        let own = step.thread;
        match &step.traps[at].what {
            What::Lands if thread == own => return Trapped::Arrived,
            What::Lands => {}
            What::Leaves(resumes) => {
                let resumes = *resumes;
                if thread != own {
                    return Trapped::On;
                }
                report(self.follow_wait(thread, resumes));
            }
            What::Resumes(run) => {
                let same = self.run_of(thread, 0).is_ok_and(|now| self.same_object(&now, run));
                if !same {
                    return Trapped::On;
                }
                self.step.as_mut().expect("a step").thread = thread;
                self.focus = Some((thread, 0));
                report(self.plan());
            }
            What::Again(run) => {
                let run = run.clone();
                if !self.is_run(thread, &run) {
                    return Trapped::On;
                }
                self.step.as_mut().expect("a step").thread = thread;
                if self.starts_line(thread) {
                    return Trapped::Arrived;
                }
                report(self.plan());
            }
            What::Back(run) => {
                let run = run.clone();
                if self.is_run(thread, &run) {
                    return Trapped::Arrived;
                }
            }
            What::Suspends(run) => {
                if thread == own && !self.is_on_stack(thread, run) {
                    report(self.suspended(thread));
                }
            }
            What::Completed => {
                let step = self.step.as_mut().expect("a step");
                step.thread = thread;
                step.how = How::Out;
                report(self.plan());
            }
        }
        Trapped::On
    }

    fn starts_line(&self, thread: u32) -> bool {
        let Ok(spot) = self.frame(thread, 0).and_then(|frame| self.spot(&frame)) else {
            return false;
        };
        let pdb = self.units.all[spot.unit].symbols(&spot);
        let point = pdb.and_then(|pdb| pdb.point_at(spot.method, spot.offset));
        point.is_some_and(|(point, _)| !point.is_hidden() && point.offset == spot.offset)
    }

    /// The method of the step has left the stack, and this is the first that
    /// is known of the task that stands for it.
    fn suspended(&mut self, thread: u32) -> Result<()> {
        let task = self.read(&self.frame(thread, 0)?.cast::<com::IlFrame>()?.argument(0)?)?;
        let step = self.step.as_mut().context("no step")?;
        step.cancel_stepper();
        let mut left = false;
        step.traps.retain_mut(|trap| {
            match &mut trap.what {
                What::Again(run) | What::Back(run) => {
                    run.joins(&task);
                    left = true;
                }
                What::Suspends(_) => {
                    let _ = trap.at.activate(0);
                    return false;
                }
                _ => {}
            }
            true
        });
        if !left {
            self.await_task(thread, &task);
        }
        Ok(())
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

    pub fn builder_of(&self, machine: &Val) -> Result<Val> {
        let mut builder = self.named_field(machine, "<>t__builder")?;
        while let Ok(inner) = self.named_field(&builder, "_builder").or(self.named_field(&builder, "_methodBuilder")) {
            builder = inner;
        }
        Ok(builder)
    }

    /// Asks the task of an async method to tell when it is done and somebody
    /// has waited for it.
    fn await_completion(&mut self, thread: u32) -> Result<bool> {
        self.focus = Some((thread, 0));
        let ask = |engine: &mut Self| -> Result<()> {
            let machine = engine.at(crate::values::Place::Slot { thread, frame: 0, argument: true, index: 0 })?;
            let builder = engine.builder_of(&machine)?;
            engine.expect_completion(&builder)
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

    /// The same, for the task of methods without state machines.
    fn await_task(&mut self, thread: u32, task: &Val) -> bool {
        self.focus = Some((thread, 0));
        let asked = self.expect_completion(task);
        if let Err(error) = &asked {
            log::debug!("no notice of the end: {error:#}");
        }
        asked.is_ok()
    }

    /// `of` is a task, or what makes one.
    fn expect_completion(&mut self, of: &Val) -> Result<()> {
        self.call_named(of, "SetNotificationForWaitCompletion", &[Val::bool(true)])?;
        let task = self.units.find_ty("System.Threading.Tasks.Task", Vec::new())?;
        let methods = self.units.methods(&task, "NotifyDebuggerOfWaitCompletion");
        let method = methods.first().context("no notification")?;
        let spot = Spot { unit: method.unit, method: method.token, version: NEWEST, offset: 0, point: None };
        self.trap(&spot, 0, What::Completed)
    }

    /// Whether a type was made for a method that waits or yields.
    pub fn is_machine(&self, ty: &Ty) -> bool {
        let Ty::Class { unit, token, .. } = ty else {
            return false;
        };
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
