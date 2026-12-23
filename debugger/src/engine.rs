//! The state of a debugging session, and what happens when the program does
//! something.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    process::Child,
    sync::mpsc::{Receiver, Sender},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};

use crate::{
    Message,
    callback::Callback,
    com::{self, Interface as _},
    dap::{Node, Wire},
    pdb::{Pdb, Point},
    scene::FrameRef,
    shim::Shim,
    step::{Step, Trapped},
    units::{Ty, Unit, Units, same_path},
    values::Val,
};

/// When a breakpoint stops, by how often it was hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HitRule {
    Equal(u64),
    Less(u64),
    AtMost(u64),
    AtLeast(u64),
    More(u64),
    Multiple(u64),
}

impl HitRule {
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        let digits = text.find(|c: char| c.is_ascii_digit()).unwrap_or(text.len());
        let (sign, number) = text.split_at(digits);
        let number = number.trim().parse().with_context(|| format!("not a hit count: {text}"))?;
        Ok(match sign.trim() {
            "" | "=" | "==" => Self::Equal(number),
            "<" => Self::Less(number),
            "<=" => Self::AtMost(number),
            ">=" => Self::AtLeast(number),
            ">" => Self::More(number),
            "%" => Self::Multiple(number.max(1)),
            _ => bail!("not a hit count: {text}"),
        })
    }

    fn holds(self, hits: u64) -> bool {
        match self {
            Self::Equal(n) => hits == n,
            Self::Less(n) => hits < n,
            Self::AtMost(n) => hits <= n,
            Self::AtLeast(n) => hits >= n,
            Self::More(n) => hits > n,
            Self::Multiple(n) => hits.is_multiple_of(n),
        }
    }
}

/// The breakpoint that has to be hit before another one counts.
#[derive(Clone, Debug)]
pub struct After {
    pub path: PathBuf,
    pub line: u32,
    /// Whether it has to be hit again for each time.
    pub again: bool,
}

impl PartialEq for After {
    fn eq(&self, other: &Self) -> bool {
        self.line == other.line && self.again == other.again && same_path(&self.path, &other.path)
    }
}

/// A breakpoint somebody set.
pub struct Mark {
    pub id: i64,
    pub path: PathBuf,
    pub line: u32,
    pub condition: Option<String>,
    pub hit: Option<HitRule>,
    pub log: Option<String>,
    /// Whether it is gone once it was hit.
    pub once: bool,
    pub after: Option<After>,
    /// Whether the breakpoint it waits for was hit.
    pub armed: bool,
    pub hits: u64,
    /// Where it really is, if not on its line.
    pub at: Option<u32>,
    pub bound: Vec<(usize, com::FunctionBreakpoint)>,
}

/// Where a frame is in the code.
#[derive(Clone, Debug)]
pub struct Spot {
    pub unit: usize,
    pub method: u32,
    /// Which of the method's versions: it may still run old code.
    pub version: u32,
    pub offset: u32,
    pub point: Option<Point>,
}

/// The version of a method that runs when it is next called.
pub const NEWEST: u32 = u32::MAX;

pub struct Engine {
    pub wire: Wire,
    pub queue: Receiver<Message>,
    pub sender: Sender<Message>,
    /// Came at a bad time.
    pub later: VecDeque<Message>,
    /// Happened while the program was paused: each holds the program until it
    /// is dealt with.
    replay: VecDeque<Callback>,
    /// Happened on other threads while a method was run for the debugger.
    held: VecDeque<(u32, Callback)>,

    pub shim: Option<Shim>,
    pub child: Option<Child>,
    pub readers: Vec<JoinHandle<()>>,
    debugger: Option<com::CorDebug>,
    pub process: Option<com::Process>,
    /// The program asks for a debugger and stops itself when it has one,
    /// which nobody needs to see.
    pub greeting: bool,
    pub units: Units,
    /// The modules the user works on.
    pub mine: HashSet<usize>,

    pub stopped: bool,
    /// Whether the program has ended.
    pub ended: bool,
    /// The next callback of this thread is about where it already stopped.
    skip: Option<u32>,
    pub step: Option<Step>,
    pub marks: Vec<Mark>,
    next_id: i64,
    pub filters: Vec<String>,

    /// The thread and frame that expressions are about.
    pub focus: Option<(u32, usize)>,
    /// Whether an expression may run code of the program.
    pub may_run: bool,
    /// Types whose static constructor has certainly run.
    pub set_up: Vec<Ty>,
    /// Whether an expression may change the program.
    pub may_change: bool,
    /// The exception the program stopped at.
    pub thrown: Option<Val>,
    /// The last exception of a method that was run for the debugger.
    pub failure: Option<Val>,
    /// The frames of threads, for as long as the program stands still.
    pub frames: RefCell<HashMap<u32, Vec<com::Frame>>>,
    /// Frames of methods that wait, which are on no thread.
    pub suspended: RefCell<HashMap<u32, Vec<com::Frame>>>,
    pub shown_frames: Vec<(u32, FrameRef)>,
    pub nodes: Vec<Node>,
    /// How many values deep a text for a value is being made.
    pub depth: usize,
}

impl Engine {
    pub fn new(queue: Receiver<Message>, sender: Sender<Message>) -> Self {
        Self {
            wire: Wire::default(),
            queue,
            sender,
            later: VecDeque::new(),
            replay: VecDeque::new(),
            held: VecDeque::new(),
            shim: None,
            child: None,
            readers: Vec::new(),
            debugger: None,
            process: None,
            greeting: false,
            units: Units::default(),
            mine: HashSet::new(),
            stopped: false,
            ended: false,
            skip: None,
            step: None,
            marks: Vec::new(),
            next_id: 1,
            filters: Vec::new(),
            focus: None,
            may_run: true,
            set_up: Vec::new(),
            may_change: true,
            thrown: None,
            failure: None,
            frames: RefCell::default(),
            suspended: RefCell::default(),
            shown_frames: Vec::new(),
            nodes: Vec::new(),
            depth: 0,
        }
    }

    pub fn serve(mut self) {
        while let Some(message) = self.next() {
            match message {
                Message::Request(request) => {
                    if !self.request(&request) {
                        break;
                    }
                }
                Message::Closed => break,
                Message::Attached(attached) => self.attached(attached),
                Message::Callback(callback) => self.happened(callback),
                Message::Output(name, text) => self.output(name, &text),
            }
        }
        self.finish();
    }

    fn next(&mut self) -> Option<Message> {
        if !self.stopped
            && self.process.is_some()
            && let Some(callback) = self.replay.pop_front()
        {
            return Some(Message::Callback(callback));
        }
        if let Some(message) = self.later.pop_front() {
            return Some(message);
        }
        loop {
            // Until there is a runtime nothing else tells when it is over.
            if self.process.is_some() || self.child.is_none() || self.ended {
                return self.queue.recv().ok();
            }
            if let Ok(message) = self.queue.recv_timeout(Duration::from_millis(100)) {
                return Some(message);
            }
            if self.child.as_mut().is_some_and(|child| child.try_wait().is_ok_and(|code| code.is_some())) {
                self.exited();
            }
        }
    }

    fn attached(&mut self, attached: com::Result<(com::CorDebug, com::Process)>) {
        match attached {
            Ok((debugger, process)) => {
                if let Err(error) = process.enable_log_messages(1) {
                    log::warn!("messages of the program: {error}");
                }
                self.debugger = Some(debugger);
                self.process = Some(process);
            }
            Err(error) => {
                self.output("console", &format!("The program cannot be debugged: {error}\n"));
                match &mut self.child {
                    Some(child) => _ = child.kill(),
                    None => {
                        self.ended = true;
                        self.wire.event("terminated", json!({}));
                    }
                }
            }
        }
    }

    fn happened(&mut self, callback: Callback) {
        if self.process.is_none() && !self.ended || self.stopped {
            self.replay.push_back(callback);
        } else {
            self.callback(callback);
        }
    }

    pub fn output(&mut self, category: &str, text: &str) {
        self.wire.event("output", json!({ "category": category, "output": text }));
    }

    /// What the program tells debuggers only.
    fn logged(&mut self, category: &str, text: &str) {
        match category {
            "" => self.output("debug", text),
            _ => self.output("debug", &format!("{category}: {text}")),
        }
    }

    fn tell_thread(&mut self, what: &str, thread: &com::Thread) {
        if let Ok(id) = thread.id() {
            self.output("debug", &format!("{what} thread {id}\n"));
        }
    }

    /// Where a module came from, and whether its symbols were there.
    fn tell_module(&mut self, at: usize) {
        let unit = &self.units.all[at];
        let (path, domain) = (unit.path.display(), unit.app_domain().unwrap_or_default());
        let symbols = match &unit.pdb_path {
            Some(pdb) if unit.pdb.is_some() => format!("were loaded from '{}'", pdb.display()),
            _ if unit.pdb.is_some() => "were loaded".into(),
            _ => "were not found".into(),
        };
        let text =
            format!("Loaded module '{path}' in application domain {domain}\nSymbols for module '{path}' {symbols}\n");
        self.output("debug", &text);
    }

    /// Lets the program go on, once for each time it was stopped.
    pub fn go_on(&self) -> com::Result<()> {
        self.forget_frames();
        match &self.process {
            Some(process) => process.go_on(0),
            None => Ok(()),
        }
    }

    fn go(&self) {
        if let Err(error) = self.go_on() {
            log::warn!("going on: {error}");
        }
    }

    // Stopping and going on

    pub fn stop(&mut self, thread: u32, reason: &str, text: &str, mark: Option<i64>) {
        self.cancel_step();
        self.stopped = true;
        self.focus = Some((thread, 0));
        let process = self.process.as_ref();
        let queued = process.and_then(|p| p.has_queued_callbacks(Some(&p.thread(thread).ok()?)).ok());
        self.skip = queued.filter(|queued| *queued != 0).map(|_| thread);
        let mut body = json!({ "reason": reason, "threadId": thread, "allThreadsStopped": true });
        if !text.is_empty() {
            body["text"] = text.into();
        }
        if let Some(mark) = mark {
            body["hitBreakpointIds"] = json!([mark]);
        }
        self.wire.event("stopped", body);
    }

    /// Forgets everything that was only true while the program stood still.
    pub fn resume(&mut self) {
        self.shown_frames.clear();
        self.nodes.clear();
        self.thrown = None;
        self.failure = None;
        self.focus = None;
        self.stopped = false;
        match self.held.pop_front() {
            Some((_, callback)) => {
                self.free_threads();
                self.callback(callback);
            }
            None => self.go(),
        }
    }

    pub fn pause(&mut self, wanted: u32) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        let process = self.process.clone().context("the program is not running")?;
        process.stop(0)?;
        self.forget_frames();
        let ids: Vec<u32> = process.threads()?.all::<com::Thread>().iter().filter_map(|t| t.id().ok()).collect();
        let mine = |id: &&u32| self.frames_of(**id).iter().any(|f| self.spot(f).is_ok_and(|s| self.is_mine(&s)));
        let thread = ids.iter().find(|id| **id == wanted).filter(mine).or(ids.iter().find(mine)).or(ids.first());
        let thread = *thread.context("the program has no threads")?;
        self.stop(thread, "pause", "", None);
        Ok(())
    }

    /// Does something for which the program has to stand still.
    pub fn while_still<T>(&mut self, what: impl FnOnce(&mut Self) -> T) -> T {
        let process = self.process.clone().filter(|_| !self.stopped);
        if let Some(process) = &process
            && process.stop(0).is_err()
        {
            return what(self);
        }
        let result = what(self);
        if process.is_some() {
            self.go();
        }
        result
    }

    /// All threads run again, but for those whose news has to wait.
    pub fn free_threads(&self) {
        let Some(process) = &self.process else { return };
        let _ = process.set_all_threads_debug_state(0, None);
        for (thread, _) in &self.held {
            if let Ok(thread) = process.thread(*thread) {
                let _ = thread.set_debug_state(1);
            }
        }
    }

    // What the runtime tells

    /// While a method runs for the debugger.
    pub fn while_running(&mut self, callback: Callback) -> Result<()> {
        let thread = match &callback {
            Callback::Breakpoint { thread, .. } | Callback::Step { thread, .. } | Callback::Break { thread } => {
                thread.id().ok()
            }
            Callback::Exception { thread, kind: 4, .. } => thread.id().ok(),
            Callback::ModuleLoaded(_) | Callback::ModuleUnloaded(_) => {
                self.callback(callback);
                return Ok(());
            }
            Callback::Logged { category, text } => {
                self.logged(&category, &text);
                None
            }
            Callback::ThreadStarted(thread) => {
                self.tell_thread("Started", thread);
                None
            }
            Callback::ThreadEnded(thread) => {
                self.tell_thread("Ended", thread);
                None
            }
            Callback::Exited => {
                self.callback(callback);
                bail!("the program has ended");
            }
            _ => None,
        };
        let own = self.focus.map(|(thread, _)| thread);
        if let Some(id) = thread {
            if Some(id) == own {
                self.skip = None;
            } else {
                self.held.push_back((id, callback));
                if let Some(thread) = self.process.as_ref().and_then(|process| process.thread(id).ok()) {
                    let _ = thread.set_debug_state(1);
                }
            }
        }
        Ok(self.go_on()?)
    }

    fn callback(&mut self, callback: Callback) {
        self.forget_frames();
        match callback {
            Callback::ModuleLoaded(module) => {
                self.module_loaded(module);
                self.go();
            }
            Callback::ModuleUnloaded(module) => {
                if let Some(at) = self.units.of_module(&module) {
                    self.module_unloaded(at);
                }
                self.go();
            }
            Callback::Breakpoint { thread, breakpoint } => {
                let Ok(id) = thread.id() else {
                    return self.go();
                };
                let skipped = self.skip.take() == Some(id);
                match self.trapped(id, &breakpoint) {
                    Trapped::Arrived => self.stop(id, "step", "", None),
                    Trapped::No if !skipped && self.hit(id, &breakpoint) => {}
                    _ => self.go(),
                }
            }
            Callback::Step { thread, stepper, caught } => {
                let ours = self.step.as_ref().is_some_and(|step| step.is(&stepper));
                match thread.id() {
                    Ok(id) if ours => {
                        if self.stepped(id, caught) {
                            self.stop(id, "step", "", None);
                        } else {
                            self.go();
                        }
                    }
                    _ => self.go(),
                }
            }
            Callback::Break { .. } if std::mem::take(&mut self.greeting) => self.go(),
            Callback::Break { thread } => match thread.id() {
                Ok(id) => self.stop(id, "breakpoint", "", None),
                Err(_) => self.go(),
            },
            Callback::Exception { thread, kind, frame, .. } => {
                let Ok(id) = thread.id() else {
                    return self.go();
                };
                if self.cares(id, kind, frame.as_ref()) {
                    self.focus = Some((id, 0));
                    self.thrown = thread.exception().ok().and_then(|value| self.read(&value).ok());
                    let text = self.thrown.as_ref().map(|thrown| self.units.name(&thrown.ty)).unwrap_or_default();
                    self.stop(id, "exception", &text, None);
                } else {
                    self.go();
                }
            }
            Callback::ThreadStarted(thread) => {
                self.tell_thread("Started", &thread);
                self.go();
            }
            Callback::ThreadEnded(thread) => {
                self.tell_thread("Ended", &thread);
                if let Ok(id) = thread.id() {
                    self.held.retain(|(held, _)| *held != id);
                }
                self.go();
            }
            Callback::Logged { category, text } => {
                self.logged(&category, &text);
                self.go();
            }
            Callback::Exited => {
                self.go();
                self.exited();
            }
            Callback::Failed(code) => {
                self.output("console", &format!("The debugger lost the program: {}\n", com::Failed(code)));
                self.exited();
            }
            Callback::Remap { thread, offset } => {
                if let Err(error) = self.remap(&thread, offset) {
                    log::debug!("goes on in old code: {error:#}");
                }
                self.go();
            }
            Callback::Remapped(thread) => match thread.id() {
                Ok(id) if self.remapped(id) => self.stop(id, "step", "", None),
                _ => self.go(),
            },
            Callback::Evaluated { .. } | Callback::Other => self.go(),
        }
    }

    fn cares(&self, thread: u32, kind: u32, catcher: Option<&com::Frame>) -> bool {
        let wanted = |filter: &str| self.filters.iter().any(|f| f == filter);
        let is_mine = |frame: &com::Frame| self.spot(frame).is_ok_and(|spot| self.is_mine(&spot));
        let frames = self.frames_of(thread);
        let thrown_here = frames.first().is_some_and(is_mine);
        match kind {
            // The first news is about the throw, the second about its way
            // into the user's code.
            1 => wanted("all") && thrown_here,
            2 => wanted("all") && !thrown_here,
            3 => {
                let caught = catcher.is_some_and(is_mine);
                wanted("user-unhandled") && !caught && {
                    // Only if it passes through the user's code on its way.
                    let end = catcher.and_then(|frame| frame.range().ok()).map(|(start, _)| start);
                    let before = |f: &&com::Frame| f.range().ok().map(|(start, _)| start) != end;
                    frames.iter().take_while(before).any(is_mine)
                }
            }
            4 => true,
            _ => false,
        }
    }

    fn exited(&mut self) {
        if self.ended {
            return;
        }
        self.ended = true;
        self.stopped = false;
        self.step = None;
        self.process = None;
        self.nodes.clear();
        self.thrown = None;
        self.failure = None;
        let code = match self.child.as_mut().map(|child| child.wait()) {
            Some(Ok(status)) => exit_code(status),
            _ => 0,
        };
        // What the program wrote last is still on its way. Something it
        // started may keep the pipes open, though.
        let end = Instant::now() + Duration::from_secs(1);
        loop {
            let done = self.readers.iter().all(|reader| reader.is_finished()) || Instant::now() > end;
            while let Ok(message) = self.queue.recv_timeout(Duration::from_millis(if done { 0 } else { 5 })) {
                match message {
                    Message::Output(name, text) => self.output(name, &text),
                    Message::Callback(_) => {}
                    message => self.later.push_back(message),
                }
            }
            if done {
                break;
            }
        }
        self.wire.event("exited", json!({ "exitCode": code }));
        self.wire.event("terminated", json!({}));
    }

    /// Ends a program that was running before.
    pub fn end(&mut self) {
        let Some(process) = self.process.clone().filter(|_| !self.ended && self.child.is_none()) else {
            return;
        };
        self.cancel_step();
        if !self.stopped {
            let _ = process.stop(0);
        }
        match process.terminate(1) {
            // It is only over when the runtime says so.
            Ok(()) => {
                self.nodes.clear();
                self.thrown = None;
                self.go();
                self.ended = true;
            }
            Err(error) => log::warn!("ending the program: {error}"),
        }
    }

    /// Ends the program, or leaves one alone that was running before.
    pub fn finish(&mut self) {
        self.cancel_step();
        if self.ended {
            return;
        }
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        if let Some(process) = self.process.take() {
            self.nodes.clear();
            self.thrown = None;
            if !self.stopped {
                let _ = process.stop(0);
            }
            for mark in &self.marks {
                mark.bound.iter().for_each(|(_, breakpoint)| _ = breakpoint.activate(0));
            }
            if let Err(error) = process.detach() {
                log::warn!("letting the program go: {error}");
            }
        }
    }

    // Modules

    fn module_loaded(&mut self, module: com::Module) {
        let Some(process) = self.process.clone() else {
            return;
        };
        let unit = match Unit::load(module.clone(), &process) {
            Ok(unit) => unit,
            Err(error) => return log::debug!("a module: {error:#}"),
        };
        if unit.is_here()
            && let Ok(module) = module.cast::<com::Module2>()
            && module.set_jit_flags(7).is_err()
        {
            // Code that cannot be changed can at least be looked at.
            let _ = module.set_jit_flags(3);
        }
        let at = self.units.add(unit);
        self.adopt(at);
        for mark in 0..self.marks.len() {
            if self.bind(mark, at) {
                self.tell_mark(mark);
            }
        }
        self.wire.event("module", json!({ "reason": "new", "module": self.module(at) }));
        self.tell_module(at);
    }

    /// Takes a module for the user's if its sources are here.
    fn adopt(&mut self, at: usize) {
        if !self.units.all[at].is_here() {
            return;
        }
        if let Ok(module) = self.units.all[at].com.cast::<com::Module2>() {
            let _ = module.set_jmc(1, 0, std::ptr::null());
        }
        self.mine.insert(at);
        self.exempt(at);
    }

    fn module(&self, at: usize) -> Value {
        let unit = &self.units.all[at];
        json!({
            "id": at,
            "name": unit.path.file_name().unwrap_or_default().to_string_lossy(),
            "path": unit.path,
            "isUserCode": self.mine.contains(&at),
            "symbolStatus": if unit.pdb.is_some() { "Symbols loaded" } else { "No symbols" },
            "symbolFilePath": unit.pdb_path,
        })
    }

    /// A module, with what takes some time to find out.
    pub fn module_details(&self, at: usize) -> Value {
        let mut shown = self.module(at);
        let unit = &self.units.all[at];
        let symbols = unit.image().symbols();
        shown["assembly"] = unit.name.clone().into();
        shown["version"] = unit.version().into();
        shown["loadOrder"] = (at + 1).into();
        shown["appDomain"] = unit.app_domain().unwrap_or_default().into();
        // How to ask a server for the symbols.
        if let Some(key) = symbols.key() {
            let name = symbols.path.rsplit(['/', '\\']).next();
            shown["symbolServer"] = json!({ "name": name, "key": key, "checksum": symbols.checksum() });
        }
        shown
    }

    /// Reads a module's symbols, from a file or from where they should be.
    pub fn load_symbols(&mut self, at: usize, file: Option<&Path>) -> Result<()> {
        let unit = self.units.all.get(at).filter(|unit| unit.loaded).context("the module is gone")?;
        let unit = unit.with_symbols(file)?;
        self.units.change(at, unit);
        self.adopt(at);
        self.bind_again(at);
        self.look_again();
        Ok(())
    }

    /// Frames and values may look different now.
    pub fn look_again(&mut self) {
        self.forget_frames();
        self.shown_frames.clear();
        self.nodes.clear();
        if self.stopped {
            self.wire.event("invalidated", json!({ "areas": ["all"] }));
        }
    }

    /// Methods that ask to be stepped through are not the user's code.
    pub fn exempt(&self, at: usize) {
        let unit = &self.units.all[at];
        let meta = unit.meta();
        let asks = |of: u32| {
            ["StepThrough", "NonUserCode", "Hidden"]
                .iter()
                .any(|name| meta.has_attribute(of, &format!("System.Diagnostics.Debugger{name}Attribute")))
        };
        for of in meta.all_types().values() {
            let whole = asks(*of);
            for method in meta.methods(*of).filter(|method| whole || asks(*method)) {
                let function = unit.com.function(method).and_then(|function| function.cast::<com::Function2>());
                if let Ok(function) = function {
                    let _ = function.set_jmc(0);
                }
            }
        }
    }

    fn module_unloaded(&mut self, at: usize) {
        self.mine.remove(&at);
        self.units.unload(at);
        for mark in 0..self.marks.len() {
            let before = self.marks[mark].bound.len();
            self.marks[mark].bound.retain(|(unit, _)| *unit != at);
            if before > 0 && self.marks[mark].bound.is_empty() {
                self.tell_mark(mark);
            }
        }
    }

    // Breakpoints

    pub fn set_marks(&mut self, path: &Path, mut wanted: Vec<Mark>) -> Vec<i64> {
        let old = self.marks.extract_if(.., |mark| same_path(&mark.path, path)).collect::<Vec<_>>();
        self.while_still(|engine| {
            for mark in &old {
                mark.bound.iter().for_each(|(_, breakpoint)| _ = breakpoint.activate(0));
            }
            let mut ids = Vec::new();
            for mut mark in wanted.drain(..) {
                // One that stays the same goes on counting.
                let same = old.iter().find(|old| old.is_like(&mark));
                mark.hits = same.map_or(0, |old| old.hits);
                mark.armed = same.is_some_and(|old| old.armed);
                mark.id = match same {
                    Some(old) => old.id,
                    None => {
                        engine.next_id += 1;
                        engine.next_id - 1
                    }
                };
                ids.push(mark.id);
                engine.marks.push(mark);
                for unit in 0..engine.units.all.len() {
                    engine.bind(engine.marks.len() - 1, unit);
                }
            }
            ids
        })
    }

    fn bind(&mut self, mark: usize, at: usize) -> bool {
        let unit = &self.units.all[at];
        let Some(pdb) = unit.pdb.as_ref().filter(|_| unit.loaded) else {
            return false;
        };
        let mark = &mut self.marks[mark];
        let mut found = false;
        for (method, point) in places(pdb, &mark.path, mark.line) {
            let code = unit.com.function(method).and_then(|function| function.il_code());
            match code.and_then(|code| code.breakpoint(point.offset)) {
                Ok(breakpoint) => {
                    let _ = breakpoint.activate(1);
                    mark.bound.push((at, breakpoint));
                    mark.at = Some(point.line);
                    found = true;
                }
                Err(error) => log::warn!("a breakpoint on line {}: {error}", mark.line),
            }
        }
        found
    }

    /// Binds all breakpoints of a module again, whose code has changed.
    pub fn bind_again(&mut self, at: usize) {
        for mark in 0..self.marks.len() {
            let old = self.marks[mark].bound.extract_if(.., |(unit, _)| *unit == at).collect::<Vec<_>>();
            old.iter().for_each(|(_, breakpoint)| _ = breakpoint.activate(0));
            if self.bind(mark, at) || !old.is_empty() {
                self.tell_mark(mark);
            }
        }
    }

    fn tell_mark(&mut self, mark: usize) {
        let breakpoint = self.marks[mark].describe();
        self.wire.event("breakpoint", json!({ "reason": "changed", "breakpoint": breakpoint }));
    }

    /// Whether a breakpoint stops the program.
    fn hit(&mut self, thread: u32, breakpoint: &com::Breakpoint) -> bool {
        let is = |mark: &Mark| mark.bound.iter().any(|(_, bound)| bound.is(breakpoint));
        let Some(at) = self.marks.iter().position(is) else {
            return false;
        };
        if self.marks[at].after.is_some() && !self.marks[at].armed {
            return false;
        }
        self.focus = Some((thread, 0));
        if let Some(condition) = self.marks[at].condition.clone() {
            match self.holds(&condition) {
                Ok(true) => {}
                Ok(false) => return false,
                Err(error) => {
                    let line = self.marks[at].line;
                    let text = format!("The condition of the breakpoint on line {line} failed: {error:#}");
                    self.output("console", &format!("{text}\n"));
                    self.stop(thread, "breakpoint", &text, Some(self.marks[at].id));
                    return true;
                }
            }
        }
        if self.ended {
            return true;
        }
        let mark = &mut self.marks[at];
        mark.hits += 1;
        if mark.hit.is_some_and(|rule| !rule.holds(mark.hits)) {
            return false;
        }
        let (id, log) = (mark.id, mark.log.clone());
        self.counted(at);
        if let Some(message) = log {
            let text = self.fill(&message);
            self.output("stdout", &format!("{text}\n"));
            return false;
        }
        self.stop(thread, "breakpoint", "", Some(id));
        true
    }

    /// What a hit means for the breakpoint itself and for those that wait for
    /// it.
    fn counted(&mut self, at: usize) {
        let (path, line) = (self.marks[at].path.clone(), self.marks[at].line);
        if self.marks[at].after.as_ref().is_some_and(|after| after.again) {
            self.marks[at].armed = false;
        }
        for mark in &mut self.marks {
            mark.armed |= mark.after.as_ref().is_some_and(|after| after.line == line && same_path(&after.path, &path));
        }
        if self.marks[at].once {
            let mark = self.marks.remove(at);
            mark.bound.iter().for_each(|(_, breakpoint)| _ = breakpoint.activate(0));
            self.wire.event("breakpoint", json!({ "reason": "removed", "breakpoint": mark.describe() }));
        }
    }

    // Frames

    /// The thread's frames that run .NET code, innermost first.
    pub fn frames_of(&self, thread: u32) -> Vec<com::Frame> {
        if let Some(frames) = self.frames.borrow().get(&thread) {
            return frames.clone();
        }
        let walk = || {
            let chains = self.process.as_ref()?.thread(thread).ok()?.chains().ok()?.all::<com::Chain>();
            let managed = chains.iter().filter(|chain| chain.is_managed().is_ok_and(|managed| managed != 0));
            let frames = managed.filter_map(|chain| chain.frames().ok()).flat_map(|frames| frames.all::<com::Frame>());
            let frames = frames.filter(|frame| frame.cast::<com::IlFrame>().is_ok());
            // The part of the runtime that throws is not what threw.
            Some(frames.skip_while(|frame| self.throws(frame)).collect::<Vec<_>>())
        };
        let frames = walk().unwrap_or_default();
        self.frames.borrow_mut().insert(thread, frames.clone());
        frames
    }

    pub fn forget_frames(&self) {
        self.frames.borrow_mut().clear();
        self.suspended.borrow_mut().clear();
    }

    fn throws(&self, frame: &com::Frame) -> bool {
        let Ok(spot) = self.spot(frame) else {
            return false;
        };
        let meta = self.units.meta(spot.unit);
        meta.type_name(meta.owner_of_method(spot.method)) == "System.Runtime.EH"
    }

    pub fn frame(&self, thread: u32, index: usize) -> Result<com::Frame> {
        let frames = self.frames_of(thread);
        if let Some(frame) = frames.get(index) {
            return Ok(frame.clone());
        }
        if !self.suspended.borrow().contains_key(&thread) {
            self.waiting(thread);
        }
        let suspended = self.suspended.borrow();
        let frame = suspended.get(&thread).and_then(|waiting| waiting.get(index - frames.len()));
        frame.cloned().context("the thread runs no .NET code")
    }

    pub fn spot(&self, frame: &com::Frame) -> Result<Spot> {
        let function = frame.function()?;
        let unit = self.units.of_module(&function.module()?).context("in code made at run time")?;
        let method = function.token()?;
        let (offset, _) = frame.cast::<com::IlFrame>()?.ip()?;
        let version = function.cast::<com::Function2>().and_then(|function| function.version());
        let mut spot = Spot { unit, method, version: version.unwrap_or(NEWEST), offset, point: None };
        spot.point = self.units.all[unit].symbols(&spot).and_then(|pdb| pdb.line_at(method, offset));
        Ok(spot)
    }

    pub fn is_mine(&self, spot: &Spot) -> bool {
        self.mine.contains(&spot.unit) && spot.point.is_some()
    }
}

impl Mark {
    /// Whether both ask for the same.
    fn is_like(&self, other: &Self) -> bool {
        self.line == other.line
            && self.condition == other.condition
            && self.hit == other.hit
            && self.log == other.log
            && self.once == other.once
            && self.after == other.after
    }

    pub fn describe(&self) -> serde_json::Value {
        json!({ "id": self.id, "verified": !self.bound.is_empty(), "line": self.at.unwrap_or(self.line) })
    }
}

/// Where a line of a file is in an assembly.
pub fn places(pdb: &Pdb, path: &Path, line: u32) -> Vec<(u32, Point)> {
    let documents = pdb.documents.iter().zip(1u32..).filter(|(document, _)| same_path(document, path));
    documents.flat_map(|(_, document)| pdb.places(document, line)).collect()
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(-1)
}
