//! All tasks of the program that have not ended, found by walking its heap.

use std::collections::HashMap;

use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};

use crate::{
    com::{self, Interface as _},
    engine::{Engine, NEWEST, Spot},
    units::Field,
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
        let process = self.process.as_ref().context("the program is not running")?.cast::<com::Process5>()?;
        ensure!(process.heap_info()?.valid != 0, "the program is in the middle of a garbage collection");
        let Ok(task) = self.units.find_ty("System.Threading.Tasks.Task", Vec::new()) else {
            return Ok(Vec::new());
        };
        let flags = self.units.field(&task, "m_stateFlags").context("no m_stateFlags")?;
        let class = self.units.all[flags.unit].com.class(self.units.definition(&task).context("no task")?.1)?;
        let is_task = |id| {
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
        let heap = process.heap()?;
        let mut objects = vec![com::HeapObject::default(); 4096];
        while found.len() < MOST
            && let Ok(count @ 1..) = heap.next(objects.len() as u32, objects.as_mut_ptr())
        {
            for object in &objects[..count as usize] {
                if !*types.entry(object.ty).or_insert_with(|| is_task(object.ty)) {
                    continue;
                }
                let Ok(value) = process.object(object.address) else { continue };
                if is_over(&value).unwrap_or(true) {
                    continue;
                }
                match self.read(&value) {
                    Ok(task) => found.push((object.address, task)),
                    Err(error) => log::debug!("a task: {error:#}"),
                }
            }
        }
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
        let (spot, waits) = match self.goes_on_at(task) {
            Some(spot) => (Some(spot), true),
            None => (self.does(task), false),
        };
        let blocked = || {
            let thread = self.process.as_ref()?.thread(thread?).ok()?;
            Some(thread.user_state().ok()? & WAITS != 0)
        };
        let status = match thread {
            Some(_) if blocked() == Some(true) => "Blocked",
            Some(_) => "Running",
            None if waits => "Awaiting",
            None if flags & state::WAITS_FOR_CHILDREN != 0 => "Waiting for children",
            None if flags & state::PROMISE != 0 => "Promised",
            None if flags & state::INVOKED != 0 => "Running",
            None if flags & state::STARTED != 0 => "Scheduled",
            None => "Created",
        };
        let mut shown = json!({
            "id": number("m_taskId").filter(|id| *id != 0),
            "address": self.address(task).map(|address| format!("0x{address:X}")),
            "status": status,
            "threadId": thread,
            "type": self.units.name(&task.ty),
        });
        // One that runs is where its thread is.
        let now = thread.and_then(|thread| {
            let mut spots = self.frames_of(thread).into_iter().filter_map(|frame| self.spot(&frame).ok());
            spots.find(|spot| self.is_mine(spot))
        });
        if let Some(spot) = &spot {
            shown["name"] = self.frame_name(spot).into();
        }
        if let Some(spot) = now.or(spot)
            && let Some((path, point)) = self.units.all[spot.unit].shown(&spot)
        {
            shown["source"] = json!({ "path": path });
            shown["line"] = point.line.into();
        }
        shown
    }

    /// Where an async method goes on after what it waits for.
    fn goes_on_at(&self, task: &Val) -> Option<Spot> {
        if let Ok(machine) = self.named_field(task, "StateMachine") {
            return self.waits_at(&machine);
        }
        if !self.units.full_name(&task.ty).contains("RuntimeAsyncTask") {
            return None;
        }
        let continuation = self.named_field(task, "m_stateObject").ok()?;
        let process = self.process.as_ref()?.cast::<com::Process12>().ok()?;
        let walk = process.async_stack(self.address(&continuation)?).ok()?;
        loop {
            let frame = walk.frame().ok()?;
            if frame.cast::<com::IlFrame>().is_ok() {
                return self.spot(&frame).ok();
            }
            walk.next().ok()?;
        }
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
