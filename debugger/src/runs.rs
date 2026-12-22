//! Async methods without state machines, which .NET 11 has: the runtime takes
//! their frames off the stack when they wait, and puts them back later.

use anyhow::{Context as _, Result};

use crate::{
    com::{self, Interface as _},
    engine::{Engine, Spot},
    il,
    metadata::{row_of, table, table_of},
    values::Val,
};

const IS_ASYNC: u32 = 0x2000;
/// Longer chains are cut off.
const MOST: usize = 5000;

/// One run of a method.
#[derive(Clone)]
pub struct Run {
    /// Where its frame is on the stack now.
    at: Option<(u32, u64)>,
    /// The task that is done when the whole chain of methods is. There is none
    /// before the first of them waits.
    chain: Option<Val>,
    /// How many methods wait for this one.
    depth: usize,
}

/// A method that waits for the one that runs.
pub struct Caller {
    pub spot: Spot,
    pub run: Run,
    /// Where it goes on, normally and with exceptions.
    pub resumes: Vec<u32>,
}

impl Engine {
    fn is_async(&self, spot: &Spot) -> bool {
        self.units.meta(spot.unit).cell(table::METHOD, row_of(spot.method), 1) & IS_ASYNC != 0
    }

    /// Whether a frame can leave the stack and come back. The method that
    /// makes a task of one looks the same, but has no lines.
    fn can_wait(&self, frame: &com::Frame) -> Option<Spot> {
        let spot = self.spot(frame).ok().filter(|spot| self.is_async(spot))?;
        let (_, mapping) = frame.cast::<com::IlFrame>().ok()?.ip().ok()?;
        (mapping & com::MAPPING_NONE == 0).then_some(spot)
    }

    pub fn runs_async(&self, thread: u32) -> bool {
        self.frame(thread, 0).is_ok_and(|frame| self.can_wait(&frame).is_some())
    }

    /// The run of a thread's innermost method, and those that wait for it.
    pub fn run_and_callers(&mut self, thread: u32) -> Result<(Run, Vec<Caller>)> {
        self.focus = Some((thread, 0));
        let frames = self.frames_of(thread);
        let mut callers = Vec::new();
        let mut waiting = 0;
        let mut chain = None;
        for frame in &frames[1.min(frames.len())..] {
            if let Some(spot) = self.can_wait(frame) {
                callers.push((spot, Some(frame.clone())));
                continue;
            }
            let runs = self.spot(frame).is_ok_and(|spot| {
                let meta = self.units.meta(spot.unit);
                meta.method_name(spot.method).ends_with("DispatchContinuations")
            });
            if runs {
                let info = self.dispatched(thread)?;
                chain = Some(self.named_field(&info, "CurrentTask")?);
                let mut next = self.named_field(&info, "NextContinuation")?;
                while !next.is_null() && waiting < MOST {
                    waiting += 1;
                    next = self.named_field(&next, "Next")?;
                }
                self.waiting(thread);
                let suspended = self.suspended.borrow().get(&thread).cloned().unwrap_or_default();
                let spots = suspended.into_iter().take(waiting);
                callers.extend(spots.filter_map(|frame| Some((self.spot(&frame).ok()?, Some(frame)))));
            }
            break;
        }
        let on_stack = callers.len().min(frames.len() - 1);
        // Frames that wait are no longer anywhere on the stack.
        let physical = frames[1..].iter().take_while(|frame| self.can_wait(frame).is_some()).count();
        let depth = physical + waiting;
        let place = |frame: &com::Frame| frame.range().ok().map(|(_, end)| (thread, end));
        let run = Run { at: frames.first().and_then(place), chain: chain.clone(), depth };
        debug_assert!(physical <= on_stack);
        let callers = callers.into_iter().enumerate().filter_map(|(index, (spot, frame))| {
            let frame = frame?;
            let at = if index < physical { place(&frame) } else { None };
            let run = Run { at, chain: chain.clone(), depth: depth.checked_sub(index + 1)? };
            let wait = self.waits(&spot).into_iter().find(|(start, _)| *start >= spot.offset);
            let resumes = wait.map_or(Vec::new(), |(_, end)| self.resumes(&frame, &spot, end));
            Some(Caller { spot, run, resumes })
        });
        Ok((run, callers.collect()))
    }

    /// Whether the thread is in a certain run of a method now.
    pub fn is_run(&mut self, thread: u32, run: &Run) -> bool {
        let Ok((now, _)) = self.run_and_callers(thread) else {
            return false;
        };
        match (&run.chain, &now.chain) {
            (Some(chain), Some(now_in)) => self.same_object(chain, now_in) && run.depth == now.depth,
            (None, None) => run.at.is_some() && run.at == now.at,
            _ => false,
        }
    }

    /// Whether the frame of a run is still on the thread's stack.
    pub fn is_on_stack(&self, thread: u32, run: &Run) -> bool {
        let mut frames = self.frames_of(thread).into_iter();
        run.at.is_some_and(|at| frames.any(|frame| frame.range().is_ok_and(|(_, end)| (thread, end) == at)))
    }

    /// Where a method goes on when what it waits for since an offset is done,
    /// or has failed.
    fn resumes(&self, frame: &com::Frame, spot: &Spot, from: u32) -> Vec<u32> {
        let unit = &self.units.all[spot.unit];
        let clauses = il::clauses(unit.image().whole_body(unit.meta(), spot.method).0);
        let handlers =
            clauses.iter().filter(|clause| clause.covers.contains(&(from - 1))).map(|clause| clause.handler.start);
        let normal = frame_code(frame).ok().and_then(|code| {
            let known = code.mapping().ok()?.into_iter().map(|[il, ..]| il).filter(|il| *il < 0xFFFF_FF00);
            known.filter(|il| *il >= from).min()
        });
        normal.into_iter().chain(handlers).collect()
    }

    /// The calls of a method that wait: where they start and end.
    fn waits(&self, spot: &Spot) -> Vec<(u32, u32)> {
        let unit = &self.units.all[spot.unit];
        let meta = unit.meta();
        let code = unit.code(spot.method);
        let waits = |call: &il::Instruction| {
            let mut to = call.token(code).filter(|_| call.code == 0x28)?;
            if table_of(to) == table::METHOD_SPEC {
                to = meta.coded(table::METHOD_SPEC, row_of(to), 0);
            }
            if table_of(to) != table::MEMBER_REF {
                return None;
            }
            let of = meta.coded(table::MEMBER_REF, row_of(to), 0);
            let waits = meta.string(table::MEMBER_REF, row_of(to), 1).contains("Await")
                && table_of(of) == table::TYPE_REF
                && meta.string(table::TYPE_REF, row_of(of), 1) == "AsyncHelpers";
            waits.then_some((call.offset, call.end()))
        };
        il::instructions(code).iter().filter_map(waits).collect()
    }

    /// Where the thread's method goes on after each `await` in a part of it.
    pub fn awaits_in(&self, thread: u32, part: [u32; 2]) -> Result<Vec<u32>> {
        let frame = self.frame(thread, 0)?;
        let spot = self.spot(&frame)?;
        let waits = self.waits(&spot).into_iter().filter(|(start, _)| (part[0]..part[1]).contains(start));
        let mut found: Vec<_> = waits.flat_map(|(_, end)| self.resumes(&frame, &spot, end)).collect();
        found.sort();
        found.dedup();
        Ok(found)
    }

    /// Asks the runtime to tell of the task it makes when a chain of methods
    /// first waits. Says where it does so.
    pub fn tell_of_tasks(&mut self) -> Result<Spot> {
        self.evaluate_here("System.Threading.Tasks.Task.s_asyncDebuggingEnabled = true")?;
        let flags = "System.Runtime.CompilerServices.AsyncInstrumentation.s_activeFlags";
        self.evaluate_here(&format!(
            "{flags} = {flags} | (System.Runtime.CompilerServices.AsyncInstrumentation.Flags)0x80000000u"
        ))?;
        let core = self.units.core().context("no core library")?;
        let meta = self.units.meta(core);
        let of = meta.find_type("System.Runtime.CompilerServices.AsyncHelpers+RuntimeAsyncTask`1");
        let mut methods = meta.methods(of.context("no such tasks")?);
        let method = methods.find(|method| meta.method_name(*method) == "NotifyDebuggerOfRuntimeAsyncState");
        Ok(Spot { unit: core, method: method.context("no notification")?, offset: 0, point: None })
    }
}

impl Run {
    /// The chain has a task now.
    pub fn joins(&mut self, chain: &Val) {
        self.chain.get_or_insert_with(|| chain.clone());
    }

    pub fn chain(&self) -> Option<&Val> {
        self.chain.as_ref()
    }
}

fn frame_code(frame: &com::Frame) -> com::Result<com::Code> {
    // A frame that waits has no machine code of its own.
    frame.cast::<com::NativeFrame>().and_then(|frame| frame.code()).or_else(|_| frame.function()?.native_code())
}
