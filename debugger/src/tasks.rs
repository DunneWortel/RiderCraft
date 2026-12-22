//! All tasks of the program that have not ended, found by walking its heap.

use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use crate::{
    com::{self, Interface as _},
    engine::{Engine, NEWEST, Spot},
    units::{Field, Ty},
    values::{Place, Val},
};

/// More than anybody wants to read.
const MOST: usize = 5000;

/// The states a task keeps in its flags.
mod state {
    pub const STARTED: u64 = 0x1_0000;
    pub const INVOKED: u64 = 0x2_0000;
    pub const WAITS_FOR_CHILDREN: u64 = 0x80_0000;
    /// Failed, cancelled or done.
    pub const OVER: u64 = 0x20_0000 | 0x40_0000 | 0x100_0000;
    /// Something else says when it is done.
    pub const PROMISE: u64 = 0x200_0000;
}

/// How far to look for who goes on after a task. It could be a circle.
const FAR: usize = 1000;

/// A thread state that says the thread waits, sleeps or joins another.
const WAITS: u32 = 0x20;

impl Engine {
    pub fn tasks(&mut self) -> Result<Vec<Value>> {
        let focus = self.focus;
        let running = self.running_tasks();
        self.focus = focus;
        let found = self.heap_tasks()?;
        Ok(found.iter().map(|(address, task)| self.describe_task(task, running.get(address).copied())).collect())
    }

    fn heap_tasks(&self) -> Result<Vec<(u64, Val)>> {
        let Ok(task) = self.units.find_ty("System.Threading.Tasks.Task", Vec::new()) else {
            return Ok(Vec::new());
        };
        let flags = self.units.field(&task, "m_stateFlags").context("no m_stateFlags")?;
        let class = self.units.all[flags.unit].com.class(self.units.definition(&task).context("no task")?.1)?;
        let is_task = |process: &com::Process5, id| {
            let ty = process.type_of(id).ok().and_then(|ty| self.units.from_com(&ty).ok());
            ty.is_some_and(|ty| self.units.is_a(&ty, &task))
        };
        let is_over = |object: &com::Value| -> Result<bool> {
            let value = object.cast::<com::ObjectValue>()?.field(&class, flags.token)?;
            let mut bytes = [0; 8];
            value.cast::<com::GenericValue>()?.get(bytes.as_mut_ptr())?;
            Ok(u64::from_le_bytes(bytes) & state::OVER != 0)
        };
        let mut types: HashMap<com::TypeId, bool> = HashMap::new();
        let mut found = Vec::new();
        self.walk_heap(|process, object| {
            if *types.entry(object.ty).or_insert_with(|| is_task(process, object.ty))
                && let Ok(value) = process.object(object.address)
                && !is_over(&value).unwrap_or(true)
            {
                match self.read(&value) {
                    Ok(task) => found.push((object.address, task)),
                    Err(error) => log::debug!("a task: {error:#}"),
                }
            }
            found.len() < MOST
        })?;
        Ok(found)
    }

    /// Which threads run which tasks.
    fn running_tasks(&mut self) -> HashMap<u64, u32> {
        let mut found = HashMap::new();
        let threads = self.process.as_ref().and_then(|process| process.threads().ok());
        let threads = threads.map(|threads| threads.all::<com::Thread>()).unwrap_or_default();
        let task = self.units.find_ty("System.Threading.Tasks.Task", Vec::new());
        let current = task.ok().and_then(|task| self.units.field(&task, "t_currentTask"));
        for id in threads.iter().filter_map(|thread| thread.id().ok()) {
            let frames = self.frames_of(id);
            if frames.is_empty() {
                continue;
            }
            self.focus = Some((id, 0));
            let mut tasks: Vec<Val> = frames.iter().filter_map(|frame| self.task_of(frame).ok()).collect();
            tasks.extend(current.clone().and_then(|field: Field| self.at(Place::Static(field)).ok()));
            tasks.extend(self.dispatched(id).and_then(|run| self.named_field(&run, "CurrentTask")).ok());
            for address in tasks.iter().filter_map(|task| self.address(task)) {
                found.entry(address).or_insert(id);
            }
        }
        found
    }

    fn describe_task(&self, task: &Val, thread: Option<u32>) -> Value {
        let number = |name| self.named_field(task, name).ok().and_then(|val| val.as_bits());
        let flags = number("m_stateFlags").unwrap_or(0);
        let waits = self.goes_on_at(task);
        let does = self.does(task);
        let running = thread.map(|thread| self.runs_at(task, does.as_ref(), thread)).unwrap_or_default();
        let blocked = || {
            let thread = self.process.as_ref()?.thread(thread?).ok()?;
            Some(thread.user_state().ok()? & WAITS != 0)
        };
        let status = match thread {
            Some(_) if blocked() == Some(true) => "Blocked",
            Some(_) => "Running",
            None if !waits.is_empty() => "Awaiting",
            None if flags & state::WAITS_FOR_CHILDREN != 0 => "Waiting for children",
            None if flags & state::PROMISE != 0 => "Promised",
            None if flags & state::INVOKED != 0 => "Running",
            None if flags & state::STARTED != 0 => "Scheduled",
            None => "Created",
        };
        let hex = |address| format!("0x{address:X}");
        let parent = self.parent_of(task);
        let mut next = self.next_of(task);
        // It is not over before its children are.
        next.extend(parent.filter(|parent| !next.contains(parent)));
        let mut shown = json!({
            "id": number("m_taskId").filter(|id| *id != 0),
            "address": self.address(task).map(hex),
            "status": status,
            "threadId": thread,
            "type": self.units.name(&task.ty),
            "parent": parent.map(hex),
            "next": next.into_iter().map(hex).collect::<Vec<_>>(),
        });
        let spot = waits.first().cloned().or_else(|| does.clone());
        // One that runs is where its thread is.
        let now = running.iter().find(|spot| self.is_mine(spot)).cloned();
        let frames = [running, waits, does.into_iter().collect()].into_iter().find(|spots| !spots.is_empty());
        shown["frames"] = match frames {
            Some(spots) => spots.iter().map(|spot| self.show_spot(spot)).collect(),
            None => json!([{ "name": self.promise(task) }]),
        };
        shown["name"] = match &spot {
            Some(spot) => self.frame_name(spot),
            None => self.promise(task),
        }
        .into();
        if let Some(spot) = now.or(spot)
            && let Some((path, point)) = self.units.all[spot.unit].shown(&spot)
        {
            shown["source"] = json!({ "path": path });
            shown["line"] = point.line.into();
        }
        shown
    }

    fn show_spot(&self, spot: &Spot) -> Value {
        let mut shown = json!({ "name": self.frame_name(spot) });
        if let Some((path, point)) = self.units.all[spot.unit].shown(spot) {
            shown["source"] = json!({ "path": path });
            shown["line"] = point.line.into();
        }
        shown
    }

    /// What a task is called that runs no method of its own.
    fn promise(&self, task: &Val) -> String {
        let full = self.units.full_name(&task.ty);
        let name = full.rsplit(['.', '+', '/']).next().unwrap_or_default();
        let name = name.split('`').next().unwrap_or_default();
        match name {
            "Task" => "TaskCompletionSource.Task".into(),
            "ValueTaskSourceAsTask" => "ValueTask.AsTask()".into(),
            "CancellationPromise" => "Task.WaitAsync()".into(),
            "UnwrapPromise" => "Task.Run()".into(),
            "CompleteOnInvokePromise" => "Task.WhenAny()".into(),
            _ if name.contains("WhenAny") => "Task.WhenAny()".into(),
            _ if name.contains("WhenAll") => "Task.WhenAll()".into(),
            _ if name.starts_with("DelayPromise") => "Task.Delay()".into(),
            _ => self.units.name(&task.ty),
        }
    }

    /// The task that a task was attached to.
    fn parent_of(&self, task: &Val) -> Option<u64> {
        let more = self.named_field(task, "m_contingentProperties").ok().filter(|more| !more.is_null());
        let parent = more.and_then(|more| self.named_field(&more, "m_parent").ok());
        let parent = parent.or_else(|| self.named_field(task, "m_parent").ok())?;
        self.address(&parent).filter(|_| !parent.is_null())
    }

    /// The tasks that go on when a task is over.
    fn next_of(&self, task: &Val) -> Vec<u64> {
        let (mut found, mut seen) = (Vec::new(), HashSet::new());
        let Ok(class) = self.units.find_ty("System.Threading.Tasks.Task", Vec::new()) else { return found };
        let mut left: Vec<Val> = self.named_field(task, "m_continuationObject").into_iter().collect();
        while let Some(now) = left.pop().filter(|_| seen.len() < FAR) {
            let Some(address) = self.address(&now).filter(|_| !now.is_null()) else { continue };
            if !seen.insert(address) {
                continue;
            }
            if self.units.is_a(&now.ty, &class) {
                found.push(address);
                continue;
            }
            if let Ok(items) = self.named_field(&now, "_items") {
                let count = self.named_field(&now, "_size").ok().and_then(|size| size.as_bits()).unwrap_or(0);
                left.extend((0..count.min(FAR as u64) as u32).filter_map(|i| self.element(&items, i).ok()));
                continue;
            }
            let on = ["RuntimeAsyncTask", "m_action", "_target", "_continuation", "m_task"].iter();
            left.extend(on.filter_map(|name| self.named_field(&now, name).ok()).find(|val| !val.is_null()));
        }
        found
    }

    /// The frames of a thread from the innermost to where the task began.
    fn runs_at(&self, task: &Val, does: Option<&Spot>, thread: u32) -> Vec<Spot> {
        let frames = self.frames_of(thread);
        let spots: Vec<_> = frames.iter().map(|frame| self.spot(frame).ok()).collect();
        let address = self.address(task);
        let is_first = |at: usize| match (&spots[at], does) {
            (None, _) => false,
            (Some(spot), Some(does)) => (spot.unit, spot.method) == (does.unit, does.method),
            _ => self.task_of(&frames[at]).ok().and_then(|task| self.address(&task)) == address,
        };
        let is_mine = |spot: &Option<Spot>| spot.as_ref().is_some_and(|spot| self.is_mine(spot));
        let first = (0..frames.len()).find(|at| is_first(*at)).or_else(|| spots.iter().rposition(is_mine));
        spots.into_iter().take(first.map_or(usize::MAX, |at| at + 1)).flatten().collect()
    }

    /// Where the async methods of a task go on after what they wait for,
    /// innermost first.
    fn goes_on_at(&self, task: &Val) -> Vec<Spot> {
        if let Ok(machine) = self.named_field(task, "StateMachine") {
            return self.waits_at(&machine).or_else(|| self.somewhere_in(&machine)).into_iter().collect();
        }
        if !self.units.full_name(&task.ty).contains("RuntimeAsyncTask") {
            return Vec::new();
        }
        let walk = || {
            let continuation = self.named_field(task, "m_stateObject").ok()?;
            let process = self.process.as_ref()?.cast::<com::Process12>().ok()?;
            process.async_stack(self.address(&continuation)?).ok()
        };
        let Some(walk) = walk() else { return Vec::new() };
        let mut found = Vec::new();
        while found.len() < FAR
            && let Ok(frame) = walk.frame()
        {
            if frame.cast::<com::IlFrame>().is_ok() {
                found.extend(self.spot(&frame));
            }
            if walk.next().is_err() {
                break;
            }
        }
        found
    }

    /// The method of a state machine without symbols.
    fn somewhere_in(&self, machine: &Val) -> Option<Spot> {
        let Ty::Class { unit, token, .. } = &machine.ty else { return None };
        let meta = self.units.meta(*unit);
        let method = meta.methods(*token).find(|method| meta.method_name(*method).ends_with("MoveNext"))?;
        Some(Spot { unit: *unit, method, version: NEWEST, offset: 0, point: None })
    }

    /// The method that a task was made to run.
    fn does(&self, task: &Val) -> Option<Spot> {
        let action = self.named_field(task, "m_action").ok().filter(|action| !action.is_null())?;
        let delegate = action.handle()?.0.dereference().ok()?.cast::<com::DelegateValue>().ok()?;
        let function = delegate.function().ok()?;
        let unit = self.units.of_module(&function.module().ok()?)?;
        let method = function.token().ok()?;
        let point = self.units.all[unit].pdb.as_ref().and_then(|pdb| pdb.line_at(method, 0));
        Some(Spot { unit, method, version: NEWEST, offset: 0, point })
    }
}
