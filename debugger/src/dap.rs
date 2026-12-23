//! The Debug Adapter Protocol: requests in, answers and events out.

use std::{
    io::{BufRead, BufReader, Write as _},
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    thread,
};

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};

use crate::{
    Message, SHIM,
    com::{self, Interface as _},
    engine::{After, Engine, HitRule, Mark, Spot, places},
    metadata::{row_of, table::TYPE_DEF},
    pty,
    scene::{FrameRef, Scene},
    shim::{Launch, Program, Shim},
    show::{Entry, What},
    step::How,
    units::{Ty, made},
    values::Val,
};

/// Something whose parts can be asked for.
pub struct Node {
    source: Source,
    /// Its parts, once they were asked for.
    entries: Option<Rc<Vec<Entry>>>,
}

#[derive(Clone)]
enum Source {
    Frame(u32, FrameRef),
    Inside(Val, String),
    Raw(Val, String),
    Statics(Ty),
}

/// Writes messages.
#[derive(Default)]
pub struct Wire {
    sent: i64,
}

impl Wire {
    fn send(&mut self, mut message: Value) {
        self.sent += 1;
        message["seq"] = self.sent.into();
        let body = message.to_string();
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "Content-Length: {}\r\n\r\n{body}", body.len()).and_then(|()| out.flush());
    }

    pub fn event(&mut self, event: &str, body: Value) {
        self.send(json!({ "type": "event", "event": event, "body": body }));
    }

    fn answer(&mut self, to: &Value, result: Result<Value>) {
        let mut message = json!({
            "type": "response",
            "request_seq": to["seq"],
            "command": to["command"],
            "success": result.is_ok(),
        });
        match result {
            Ok(body) => message["body"] = body,
            Err(error) => message["message"] = format!("{error:#}").into(),
        }
        self.send(message);
    }
}

fn read(input: &mut impl BufRead) -> Option<Value> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

pub fn serve() {
    let (sender, queue) = mpsc::channel();
    let requests = sender.clone();
    thread::spawn(move || {
        let mut input = BufReader::new(std::io::stdin());
        while let Some(request) = read(&mut input) {
            if requests.send(Message::Request(request)).is_err() {
                return;
            }
        }
        let _ = requests.send(Message::Closed);
    });
    Engine::new(queue, sender).serve();
}

fn text(value: &Value) -> Option<String> {
    value.as_str().filter(|text| !text.trim().is_empty()).map(str::to_string)
}

/// When a thread began, to compare with others.
#[cfg(windows)]
fn born(thread: u32) -> u64 {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME},
        System::Threading::{GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION},
    };
    let mut times = [FILETIME::default(); 4];
    let [born, ended, kernel, user] = &mut times;
    let known = unsafe {
        let handle = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread);
        let known = !handle.is_null() && GetThreadTimes(handle, born, ended, kernel, user) != 0;
        if !handle.is_null() {
            CloseHandle(handle);
        }
        known
    };
    if known { (born.dwHighDateTime as u64) << 32 | born.dwLowDateTime as u64 } else { u64::MAX }
}

/// Threads are numbered in order, from the process's own number.
#[cfg(not(windows))]
fn born(thread: u32) -> u64 {
    thread.into()
}

fn size(value: &Value) -> Option<pty::Size> {
    let read = |name| value[name].as_u64().map(|count| count.min(1000) as u16);
    Some(pty::Size { columns: read("columns")?, rows: read("rows")? })
}

fn thread_of(ask: &Value) -> u32 {
    ask["threadId"].as_u64().unwrap_or(0) as u32
}

impl Engine {
    /// Answers a request. False when it was the last.
    pub fn request(&mut self, request: &Value) -> bool {
        let command = request["command"].as_str().unwrap_or_default();
        let ask = &request["arguments"];
        log::debug!("{command} {ask}");
        // These go on by themselves, so the answer has to come first.
        if let "continue" | "next" | "stepIn" | "stepOut" = command {
            let ready = self.prepare_to_go(command, thread_of(ask));
            let going = ready.is_ok();
            self.wire.answer(request, ready.map(|()| json!({ "allThreadsContinued": true })));
            if going {
                self.resume();
            }
            return true;
        }
        if command == "pause" {
            self.wire.answer(request, Ok(json!({})));
            if let Err(error) = self.pause(thread_of(ask)) {
                self.output("console", &format!("Pausing failed: {error:#}\n"));
            }
            return true;
        }
        if command == "disconnect" || command == "terminate" {
            if ask["terminateDebuggee"] == false && self.child.take().is_some() {
                log::debug!("the program goes on alone");
            }
            if ask["terminateDebuggee"] == true {
                self.end();
            }
            self.finish();
            self.wire.answer(request, Ok(json!({})));
            return command == "terminate";
        }
        let result = self.answer(command, ask);
        let done = result.is_ok();
        self.wire.answer(request, result);
        match command {
            "launch" | "attach" if done => self.wire.event("initialized", json!({})),
            "goto" if done => self.stop(thread_of(ask), "goto", "", None),
            _ => {}
        }
        true
    }

    fn answer(&mut self, command: &str, ask: &Value) -> Result<Value> {
        match command {
            "initialize" => Ok(json!({
                "supportsConfigurationDoneRequest": true,
                "supportsConditionalBreakpoints": true,
                "supportsHitConditionalBreakpoints": true,
                "supportsLogPoints": true,
                "supportsEvaluateForHovers": true,
                "supportsSetVariable": true,
                "supportsSetExpression": true,
                "supportsGotoTargetsRequest": true,
                "supportsExceptionInfoRequest": true,
                "supportsModulesRequest": true,
                "supportsReadMemoryRequest": true,
                "supportsWriteMemoryRequest": true,
                "supportsTerminateRequest": true,
                "supportTerminateDebuggee": true,
                "exceptionBreakpointFilters": [
                    { "filter": "all", "label": "All exceptions", "default": false },
                    { "filter": "user-unhandled", "label": "Exceptions the user's code does not catch", "default": true },
                ],
            })),
            "launch" => self.launch(ask),
            "attach" => {
                let id = ask["processId"].as_u64().context("no process")? as u32;
                let mut shim = self.load_shim(ask)?;
                ensure!(shim.has_runtime(id)?, "process {id} does not run .NET");
                self.greeting = ask["greets"] == true;
                shim.wait(id, &self.sender)?;
                self.shim = Some(shim);
                Ok(json!({}))
            }
            "configurationDone" => {
                if let Some(child) = &self.child {
                    child.resume()?;
                }
                Ok(json!({}))
            }
            // Not in the protocol: what is typed for the program, and the
            // size of what it is shown in.
            "type" => {
                if let (Some(Program::Terminal(pty)), Some(text)) = (&self.child, ask["text"].as_str()) {
                    pty.write(text.as_bytes());
                }
                Ok(json!({}))
            }
            "resize" => {
                if let (Some(Program::Terminal(pty)), Some(size)) = (&self.child, size(ask)) {
                    pty.resize(size);
                }
                Ok(json!({}))
            }
            "setBreakpoints" => self.set_breakpoints(ask),
            "setExceptionBreakpoints" => {
                let filters = ask["filters"].as_array().into_iter().flatten();
                self.filters = filters.filter_map(text).collect();
                Ok(json!({ "breakpoints": [] }))
            }
            "threads" => self.threads(),
            "stackTrace" => self.stack(ask),
            "scopes" => {
                let (thread, frame) = self.shown_frame(&ask["frameId"])?;
                let node = self.node(Source::Frame(thread, frame));
                Ok(json!({ "scopes": [{ "name": "Locals", "variablesReference": node, "expensive": false }] }))
            }
            "variables" => self.variables(ask),
            "evaluate" => {
                let code = ask["expression"].as_str().context("no expression")?;
                let scene = self.scene_for(ask)?;
                // Looking at something must not change it.
                self.may_change = !matches!(ask["context"].as_str(), Some("watch" | "hover"));
                let val = self.evaluate_in(&scene, code);
                self.may_change = true;
                let entry = Entry { name: code.into(), val: Ok(val?), path: code.into(), what: What::Value };
                let place = entry.val.as_ref().ok().and_then(|val| self.memory_of(val));
                let mut shown = self.describe(&entry);
                shown["result"] = shown["value"].take();
                shown["memoryReference"] = place.map(|address| format!("0x{address:X}")).into();
                Ok(shown)
            }
            "setVariable" => {
                let node = ask["variablesReference"].as_i64().unwrap_or(0);
                let name = ask["name"].as_str().context("no name")?;
                let entries = self.entries(node)?;
                let entry = entries.iter().find(|entry| entry.name == name).context("no such variable")?.clone();
                let place = entry.val.as_ref().ok().and_then(|val| val.place.clone());
                let code = ask["value"].as_str().context("no value")?;
                let thread = self.focus.context("the program is running")?.0;
                let scene = self.scene(thread, &self.frame_in_focus())?;
                let scene = Rc::new(scene);
                match (place, &entry.val) {
                    (Some(place), Ok(old)) => {
                        let ty = self.type_at(&place, old);
                        let val = self.evaluate_in(&scene, code)?;
                        let val = self.convert(val, &ty)?;
                        self.store(&place, &val)?;
                    }
                    _ => {
                        // A property, or an item behind an indexer.
                        ensure!(!entry.path.is_empty(), "this value cannot be changed");
                        self.evaluate_in(&scene, &format!("{} = {code}", entry.path))?;
                    }
                }
                self.changed();
                let entries = self.entries(node)?;
                let entry = entries.iter().find(|entry| entry.name == name).cloned().context("it is gone")?;
                Ok(self.describe(&entry))
            }
            "setExpression" => {
                let scene = self.scene_for(ask)?;
                let (left, right) = (ask["expression"].as_str(), ask["value"].as_str());
                let code = format!("{} = {}", left.context("no expression")?, right.context("no value")?);
                let val = self.evaluate_in(&scene, &code)?;
                self.changed();
                let entry = Entry { name: String::new(), val: Ok(val), path: String::new(), what: What::Value };
                Ok(self.describe(&entry))
            }
            "exceptionInfo" => self.exception(thread_of(ask)),
            "gotoTargets" => {
                let line = ask["line"].as_u64().context("no line")? as u32;
                let path = ask["source"]["path"].as_str().context("no file")?;
                let thread = self.focus.context("the program is running")?.0;
                let spot = self.spot(&self.frame(thread, 0)?)?;
                let unit = &self.units.all[spot.unit];
                let (now, here) = (unit.pdb.as_deref().context("no symbols")?, unit.symbols(&spot));
                let found = places(now, Path::new(path), line).into_iter().filter(|(method, _)| *method == spot.method);
                // The thread may still be in code from before an edit.
                let found = found.flat_map(|(method, point)| {
                    let before = here.into_iter().flat_map(move |pdb| pdb.points(method));
                    let spot = &spot;
                    before.filter_map(move |old| {
                        let moved = unit.moved(&Spot { offset: old.offset, ..spot.clone() });
                        (moved == Some(point.offset)).then_some(crate::pdb::Point { offset: old.offset, ..point })
                    })
                });
                let frame = self.frame(thread, 0)?.cast::<com::IlFrame>()?;
                let found: Vec<Value> = found
                    .filter(|point| frame.can_set_ip(point.offset).is_ok())
                    .map(|p| json!({ "id": p.offset, "label": format!("Line {}", p.line), "line": p.line }))
                    .collect();
                ensure!(!found.is_empty(), "the program cannot jump there from here");
                Ok(json!({ "targets": found }))
            }
            "goto" => {
                let offset = ask["targetId"].as_u64().context("no target")? as u32;
                self.frame(thread_of(ask), 0)?.cast::<com::IlFrame>()?.set_ip(offset)?;
                self.forget_frames();
                self.shown_frames.clear();
                self.nodes.clear();
                Ok(json!({}))
            }
            "hotReload" => {
                let paths = ask["assemblies"].as_array().context("no assemblies")?;
                let paths: Vec<PathBuf> = paths.iter().filter_map(|path| path.as_str()).map(PathBuf::from).collect();
                self.while_still(|engine| engine.hot_reload(&paths))
            }
            "tasks" => {
                ensure!(self.stopped, "the program is running");
                Ok(json!({ "tasks": self.tasks()? }))
            }
            "heapClasses" => self.heap_classes(),
            "heapObjects" => {
                let entries = self.heap_objects(ask)?;
                Ok(json!({ "variables": entries.iter().map(|entry| self.describe(entry)).collect::<Vec<_>>() }))
            }
            "readMemory" => self.read_memory(ask),
            "writeMemory" => self.write_memory(ask),
            "modules" => {
                let loaded = (0..self.units.all.len()).filter(|at| self.units.all[*at].loaded);
                Ok(json!({ "modules": loaded.map(|at| self.module_details(at)).collect::<Vec<_>>() }))
            }
            "loadSymbols" => {
                let at = ask["moduleId"].as_u64().context("no module")? as usize;
                let file = text(&ask["path"]).map(PathBuf::from);
                self.while_still(|engine| engine.load_symbols(at, file.as_deref()))?;
                Ok(self.module_details(at))
            }
            _ => bail!("the debugger does not know `{command}`"),
        }
    }

    // Starting

    fn load_shim(&self, ask: &Value) -> Result<Shim> {
        let path = text(&ask["dbgshim"]).map(PathBuf::from).or(std::env::var_os(SHIM).map(PathBuf::from));
        Shim::load(&path.with_context(|| format!("{SHIM} does not say where dbgshim is"))?)
    }

    fn launch(&mut self, ask: &Value) -> Result<Value> {
        let program = PathBuf::from(text(&ask["program"]).context("no program")?);
        let mut args: Vec<String> =
            ask["args"].as_array().into_iter().flatten().filter_map(|arg| arg.as_str()).map(Into::into).collect();
        let is_dll = program.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("dll"));
        if program.components().count() > 1 {
            ensure!(program.is_file(), "{} does not exist", program.display());
        }
        if is_dll {
            args.insert(0, program.to_string_lossy().into_owned());
        }
        let env = ask["env"].as_object().into_iter().flatten();
        let launch = Launch {
            program: if is_dll { "dotnet".into() } else { program },
            args,
            dir: text(&ask["cwd"]).map(Into::into),
            env: env.map(|(name, value)| (name.clone(), value.as_str().map(Into::into))).collect(),
            terminal: size(&ask["terminal"]),
        };
        let mut shim = self.load_shim(ask)?;
        let (child, readers) = shim.launch(&launch, &self.sender)?;
        self.readers = readers;
        self.child = Some(child);
        self.shim = Some(shim);
        Ok(json!({}))
    }

    fn prepare_to_go(&mut self, command: &str, thread: u32) -> Result<()> {
        ensure!(self.stopped, "the program is running");
        let how = match command {
            "next" => How::Over,
            "stepIn" => How::Into,
            "stepOut" => How::Out,
            _ => return Ok(()),
        };
        self.start_step(thread, how)
    }

    fn set_breakpoints(&mut self, ask: &Value) -> Result<Value> {
        let path = PathBuf::from(ask["source"]["path"].as_str().context("no file")?);
        let mut wanted = Vec::new();
        for breakpoint in ask["breakpoints"].as_array().into_iter().flatten() {
            wanted.push(Mark {
                id: 0,
                path: path.clone(),
                line: breakpoint["line"].as_u64().context("no line")? as u32,
                condition: text(&breakpoint["condition"]),
                hit: text(&breakpoint["hitCondition"]).map(|rule| HitRule::parse(&rule)).transpose()?,
                log: text(&breakpoint["logMessage"]),
                once: breakpoint["once"] == true,
                after: text(&breakpoint["after"]["path"]).map(|path| After {
                    path: path.into(),
                    line: breakpoint["after"]["line"].as_u64().unwrap_or(0) as u32,
                    again: breakpoint["after"]["again"] == true,
                }),
                armed: false,
                hits: 0,
                at: None,
                bound: Vec::new(),
            });
        }
        let ids = self.set_marks(&path, wanted);
        let found = ids.iter().filter_map(|id| self.marks.iter().find(|mark| mark.id == *id));
        Ok(json!({ "breakpoints": found.map(Mark::describe).collect::<Vec<_>>() }))
    }

    // Looking around

    fn threads(&mut self) -> Result<Value> {
        let threads = self.while_still(|engine| -> Result<Vec<Value>> {
            let Some(process) = &engine.process else {
                return Ok(Vec::new());
            };
            let threads = process.threads()?.all::<com::Thread>();
            let ids: Vec<u32> = threads.iter().filter_map(|thread| thread.id().ok()).collect();
            // `Main` runs on the first thread that the process had.
            let main = ids.into_iter().min_by_key(|id| born(*id));
            let mut found = Vec::new();
            for thread in threads {
                let id = thread.id()?;
                let object = thread.object().ok().and_then(|object| engine.read(&object).ok());
                let field = |name| engine.named_field(object.as_ref()?, name).ok();
                let main = || (main == Some(id)).then(|| "Main Thread".into());
                let name = field("_name").and_then(|name| name.as_text()).or_else(main);
                found.push(json!({ "id": id, "name": name.unwrap_or_else(|| format!("Thread {id}")) }));
            }
            Ok(found)
        });
        Ok(json!({ "threads": threads? }))
    }

    fn stack(&mut self, ask: &Value) -> Result<Value> {
        ensure!(self.stopped, "the program is running");
        let thread = thread_of(ask);
        let number = |name: &str| ask[name].as_u64().map(|number| number as usize);
        let mut all: Vec<FrameRef> = (0..self.frames_of(thread).len()).map(FrameRef::Running).collect();
        if ask["waiting"] != false {
            all.extend(self.waiting(thread));
        }
        let total = all.len();
        let some = all.into_iter().skip(number("startFrame").unwrap_or(0));
        let levels = number("levels").filter(|levels| *levels > 0).unwrap_or(usize::MAX);
        let mut found = Vec::new();
        for frame in some.take(levels) {
            let spot = match &frame {
                FrameRef::Running(index) => self.spot(&self.frame(thread, *index)?).ok(),
                FrameRef::Waiting { spot, .. } => Some(spot.clone()),
            };
            self.shown_frames.push((thread, frame));
            let mut shown = json!({ "id": self.shown_frames.len(), "name": "?", "line": 0, "column": 0 });
            if let Some(spot) = spot {
                shown["name"] = self.frame_name(&spot).into();
                shown["moduleId"] = spot.unit.into();
                if let Some((path, point)) = self.units.all[spot.unit].shown(&spot) {
                    let name = path.to_string_lossy();
                    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
                    shown["source"] = json!({ "name": name, "path": path });
                    shown["line"] = point.line.into();
                    shown["column"] = point.column.into();
                    shown["endLine"] = point.end_line.into();
                    shown["endColumn"] = point.end_column.into();
                }
                if !self.is_mine(&spot) {
                    shown["presentationHint"] = "subtle".into();
                }
            }
            found.push(shown);
        }
        Ok(json!({ "stackFrames": found, "totalFrames": total }))
    }

    pub fn frame_name(&self, spot: &Spot) -> String {
        let meta = self.units.meta(spot.unit);
        let class = meta.owner_of_method(spot.method);
        let raw = meta.type_name(class);
        let (outer, name) = made::method(&raw, meta.method_name(spot.method));
        let mut owner = class;
        if outer.is_some() {
            while made::is_made(meta.string(TYPE_DEF, row_of(owner), 1))
                && let Some(outer) = meta.outer(owner)
            {
                owner = outer;
            }
        }
        format!("{}.{name}()", self.units.declared_name(spot.unit, owner))
    }

    /// A thread's frame by the number it was shown with.
    fn shown_frame(&self, id: &Value) -> Result<(u32, FrameRef)> {
        let id = id.as_u64().unwrap_or(0) as usize;
        self.shown_frames.get(id.wrapping_sub(1)).cloned().context("the frame is gone")
    }

    fn frame_in_focus(&self) -> FrameRef {
        FrameRef::Running(self.focus.map_or(0, |(_, frame)| frame))
    }

    fn scene_for(&mut self, ask: &Value) -> Result<Rc<Scene>> {
        ensure!(self.stopped, "the program is running");
        let (thread, frame) = match ask["frameId"].is_null() {
            true => (self.focus.context("the program is running")?.0, FrameRef::Running(0)),
            false => self.shown_frame(&ask["frameId"])?,
        };
        self.look_at(thread, &frame);
        Ok(Rc::new(self.scene(thread, &frame)?))
    }

    fn look_at(&mut self, thread: u32, frame: &FrameRef) {
        let index = if let FrameRef::Running(index) = frame { *index } else { 0 };
        self.focus = Some((thread, index));
    }

    /// Values that were shown may be different now.
    pub fn changed(&mut self) {
        self.nodes.iter_mut().for_each(|node| node.entries = None);
    }

    fn node(&mut self, source: Source) -> usize {
        self.nodes.push(Node { source, entries: None });
        self.nodes.len()
    }

    fn entries(&mut self, node: i64) -> Result<Rc<Vec<Entry>>> {
        let at = (node - 1) as usize;
        let node = self.nodes.get(at).context("the value is gone")?;
        if let Some(entries) = &node.entries {
            return Ok(entries.clone());
        }
        let found = match node.source.clone() {
            Source::Frame(thread, frame) => {
                self.look_at(thread, &frame);
                let scene = self.scene(thread, &frame)?;
                let mut found = Vec::new();
                if thread == self.focus.map_or(0, |focus| focus.0)
                    && let Some(thrown) = &self.thrown
                {
                    let name = "$exception".to_string();
                    found.push(Entry { path: name.clone(), name, val: Ok(thrown.clone()), what: What::Value });
                }
                if let Some(this) = scene.this {
                    found.push(Entry { name: "this".into(), val: Ok(this), path: "this".into(), what: What::Value });
                }
                found.extend(scene.vars.into_iter().map(|var| {
                    let path = var.name.clone();
                    Entry { name: var.name, val: var.val, path, what: What::Value }
                }));
                found
            }
            Source::Inside(val, path) => self.inside(&val, &path),
            Source::Raw(val, path) => self.members(&val, &path),
            Source::Statics(ty) => self.statics(&ty),
        };
        let found = Rc::new(found);
        if let Some(node) = self.nodes.get_mut(at) {
            node.entries = Some(found.clone());
        }
        Ok(found)
    }

    fn variables(&mut self, ask: &Value) -> Result<Value> {
        ensure!(self.stopped, "the program is running");
        let entries = self.entries(ask["variablesReference"].as_i64().unwrap_or(0))?;
        let start = ask["start"].as_u64().unwrap_or(0) as usize;
        let count = ask["count"].as_u64().filter(|count| *count > 0).unwrap_or(u64::MAX) as usize;
        let shown: Vec<Value> = entries.iter().skip(start).take(count).map(|entry| self.describe(entry)).collect();
        Ok(json!({ "variables": shown }))
    }

    fn describe(&mut self, entry: &Entry) -> Value {
        let mut shown = json!({ "name": entry.name, "variablesReference": 0, "evaluateName": entry.path });
        let val = match &entry.val {
            Ok(val) => val,
            Err(error) => {
                shown["value"] = format!("<{error}>").into();
                shown["type"] = "".into();
                shown["presentationHint"] = json!({ "attributes": ["failedEvaluation"] });
                return shown;
            }
        };
        match &entry.what {
            What::Value => {
                shown["value"] = self.show(val).into();
                shown["type"] = self.type_text(val).into();
                if self.has_children(val) {
                    shown["variablesReference"] = self.node(Source::Inside(val.clone(), entry.path.clone())).into();
                }
            }
            What::Raw => {
                shown["value"] = "".into();
                shown["type"] = "".into();
                shown["variablesReference"] = self.node(Source::Raw(val.clone(), entry.path.clone())).into();
            }
            What::Statics(ty) => {
                shown["value"] = "".into();
                shown["type"] = "".into();
                shown["variablesReference"] = self.node(Source::Statics(ty.clone())).into();
            }
        }
        shown
    }

    fn exception(&mut self, thread: u32) -> Result<Value> {
        self.focus = Some((thread, 0));
        let thrown = match &self.thrown {
            Some(thrown) => thrown.clone(),
            None => {
                let thread = self.thread()?;
                self.read(&thread.exception()?)?
            }
        };
        let details = self.exception_details(&thrown, 0);
        Ok(json!({
            "exceptionId": details["fullTypeName"],
            "description": details["message"],
            "breakMode": "always",
            "details": details,
        }))
    }

    fn exception_details(&mut self, thrown: &Val, depth: usize) -> Value {
        let mut get = |name: &str, field: &str| {
            let val = self.property_of(thrown, name).or_else(|_| self.named_field(thrown, field));
            val.ok().and_then(|val| val.as_text())
        };
        let message = get("Message", "_message");
        let stack = get("StackTrace", "_stackTraceString");
        let name = self.units.name(&thrown.ty);
        let short = name.rsplit('.').next().unwrap_or_default().to_string();
        let mut details = json!({ "message": message, "typeName": short, "fullTypeName": name, "stackTrace": stack });
        if depth < 5
            && let Ok(inner) = self.named_field(thrown, "_innerException")
            && !inner.is_null()
        {
            details["innerException"] = json!([self.exception_details(&inner, depth + 1)]);
        }
        details
    }
}
