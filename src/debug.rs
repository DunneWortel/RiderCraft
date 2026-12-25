//! Talks to the debugger, which is this program in a process of its own, over
//! the Debug Adapter Protocol. Finds or downloads Microsoft's library that it
//! needs to get at a program's runtime. C++ has a debugger of its own, which
//! speaks the same protocol: `lldb`.

use std::{
    collections::HashMap,
    io::{BufRead as _, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc,
    },
    thread,
    time::SystemTime,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use futures::channel::{
    mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    oneshot,
};
use lsp_types::Position;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use debugger::pty::Size;

use crate::{
    configuration::{Configuration, Profile},
    dotnet, lldb, lsp,
    symbols::Symbols,
    unreal,
};

/// The argument that makes this program a debugger.
pub const SERVE: &str = "--debugger";
/// The version of the package `Microsoft.Diagnostics.DbgShim`.
const VERSION: &str = "10.0.750501";
const PACKAGES: &str = "https://api.nuget.org/v3-flatcontainer";
/// How many children of a value are shown.
pub const MAX_CHILDREN: i64 = 200;

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Time to send breakpoints, then `begin`.
    Ready,
    /// The thread is 0 if it is none of the program's own.
    Stopped { thread: i64, reason: String, text: String },
    Output(String),
    /// What it wrote to its terminal.
    Terminal(String),
    /// What it told only the debugger.
    Log(String),
    /// A breakpoint was bound to code, or lost it.
    Breakpoint { id: i64, verified: bool },
    /// A breakpoint that was to stop once has done so.
    Removed(i64),
    /// The program ended.
    Exited(i64),
    /// It loaded or unloaded code.
    Modules,
    /// The program changed where it stands: its frames are to be asked again.
    Changed,
    /// The program runs, or is held. Only for C++.
    Started,
    /// It could not be started, or taken hold of. Only for C++.
    Failed(String),
    /// The debugger itself is gone.
    Ended,
}

/// What a breakpoint does besides stopping there each time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rule {
    pub condition: Option<String>,
    /// Which times it counts: `5`, `>= 5`, `% 5`.
    pub hits: Option<String>,
    /// What to print instead of stopping, with expressions in braces.
    pub log: Option<String>,
    pub off: bool,
    /// Whether it goes away once it was hit.
    pub once: bool,
    pub after: Option<After>,
}

/// The breakpoint that has to be hit before another one counts.
#[derive(Clone, Debug, PartialEq)]
pub struct After {
    pub path: PathBuf,
    /// 0-based.
    pub row: usize,
    /// Whether that is needed again after each hit.
    pub again: bool,
}

/// What to run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub dir: PathBuf,
    pub env: Vec<(String, String)>,
    /// What it was built for: `net10.0`.
    pub framework: String,
    /// Whether it is C++.
    pub native: bool,
}

/// What to debug.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Program(Launch),
    /// One that runs already. If it `greets`, it waits for a debugger and
    /// then breaks, which nobody asked for.
    Process { id: u32, greets: bool, native: bool },
}

impl Target {
    /// Whether it is C++, which has a debugger of its own.
    pub fn native(&self) -> bool {
        match self {
            Self::Program(launch) => launch.native,
            Self::Process { native, .. } => *native,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Module {
    pub id: i64,
    /// Its name without the file's ending.
    pub assembly: String,
    pub path: PathBuf,
    /// Where its symbols are from, if they are loaded.
    pub symbols: Option<PathBuf>,
    pub version: String,
    /// 1 for the one that was loaded first.
    pub order: i64,
    /// The application domain.
    pub domain: String,
    /// How to find its symbols elsewhere.
    pub server: Option<Symbols>,
}

/// A class with objects on the heap.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Class {
    pub id: String,
    pub name: String,
    pub count: u64,
    /// The size of all its objects.
    pub bytes: u64,
}

/// A `Task` of the program.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Job {
    pub address: String,
    pub status: String,
    /// The thread that it is on, or 0.
    pub thread: i64,
    pub name: String,
    pub path: Option<PathBuf>,
    /// The address of the task that waits for this one as its child.
    pub parent: Option<String>,
    /// The addresses of the tasks that go on after it.
    pub next: Vec<String>,
    /// Innermost first. They have no ids.
    pub frames: Vec<Frame>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub id: i64,
    pub name: String,
    pub path: Option<PathBuf>,
    /// 0-based.
    pub row: usize,
    /// The statement that runs, if the debugger says where it ends.
    pub statement: Option<(Position, Position)>,
}

impl Frame {
    fn read(frame: &Value) -> Self {
        // Libraries can name the files they were built from, which are not here.
        let own = frame["presentationHint"] != "subtle";
        let path = frame["source"]["path"].as_str().filter(|path| !path.is_empty()).map(PathBuf::from);
        Self {
            id: number(&frame["id"]),
            name: string(&frame["name"]),
            path: path.filter(|path| own || path.is_file()),
            row: (number(&frame["line"]) - 1).max(0) as usize,
            statement: {
                let at = |line, column| {
                    let from_zero = |name: &str| u32::try_from(frame[name].as_i64()? - 1).ok();
                    Some(Position::new(from_zero(line)?, from_zero(column)?))
                };
                at("line", "column").zip(at("endLine", "endColumn")).filter(|(start, end)| start < end)
            },
        }
    }

    /// Such as `Program.cs:12`.
    pub fn place(&self) -> Option<String> {
        let name = self.path.as_ref()?.file_name().unwrap_or_default().to_string_lossy();
        Some(format!("{name}:{}", self.row + 1))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Variable {
    pub name: String,
    pub value: String,
    pub kind: String,
    /// Code that yields the value.
    pub expression: String,
    /// Where its children are, or 0.
    pub children: i64,
    /// The value it is part of, and its name there: how to set it.
    pub owner: i64,
    pub slot: String,
}

impl Variable {
    /// Whether there is something in it.
    pub fn holds(&self) -> bool {
        self.children != 0
    }

    /// The type without its namespaces: `List<Person>`.
    pub fn short_kind(&self) -> String {
        let mut short = String::new();
        let mut word = 0;
        for c in self.kind.chars() {
            match c {
                '.' => short.truncate(word),
                _ => {
                    short.push(c);
                    if !c.is_alphanumeric() && c != '_' {
                        word = short.len();
                    }
                }
            }
        }
        short
    }
}

fn terminal(size: Size) -> Value {
    json!({ "columns": size.columns, "rows": size.rows })
}

type Reply = oneshot::Sender<Result<Value>>;

/// A debugger with a program. Both end when the last clone is dropped, and
/// when this process ends however it ends, because the input closes.
#[derive(Clone)]
pub struct Client(Arc<Inner>);

struct Inner {
    out: mpsc::Sender<Value>,
    /// `None` once the debugger is gone.
    waiting: Mutex<Option<HashMap<i64, Reply>>>,
    next: AtomicI64,
    child: Option<Arc<Mutex<Child>>>,
    ended: Arc<AtomicBool>,
    /// Whether it is the one for C++.
    native: bool,
    /// The number of the request that starts the program. The answer when that
    /// fails does not name it.
    starts: AtomicI64,
    /// Whether it was asked to pause.
    pauses: AtomicBool,
}

/// Sends messages until nobody has any more.
fn send(messages: mpsc::Receiver<Value>, mut to: impl Write) {
    for message in messages {
        let body = message.to_string();
        let sent = write!(to, "Content-Length: {}\r\n\r\n{body}", body.len()).and_then(|()| to.flush());
        if sent.is_err() {
            break;
        }
    }
}

impl Client {
    /// `debugger` is what `installed` or `install` found, here or in `lldb`.
    pub fn start(debugger: &Path, target: &Target) -> Result<(Self, UnboundedReceiver<Event>)> {
        match target.native() {
            true => Self::start_native(debugger),
            false => Self::start_managed(debugger, target),
        }
    }

    fn start_managed(shim: &Path, target: &Target) -> Result<(Self, UnboundedReceiver<Event>)> {
        let mut command = Command::new(debugger()?);
        command.arg(SERVE).env(debugger::SHIM, shim);
        // The program inherits these.
        if let Target::Program(launch) = target {
            command.envs(launch.env.iter().map(|(name, value)| (name, value)));
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        command.stderr(if cfg!(debug_assertions) { Stdio::inherit() } else { Stdio::null() });
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        let mut child = dotnet::hidden(&mut command).spawn().context("starting the debugger")?;
        let input = child.stdin.take().context("no stdin")?;
        let output = child.stdout.take().context("no stdout")?;
        let (out, messages) = mpsc::channel();
        thread::spawn(move || send(messages, input));
        let (events, received) = unbounded();
        Ok((Self::follow(child, false, out, output, events, || ()), received))
    }

    /// The protocol goes over a connection, because the program writes to
    /// the debugger's output.
    fn start_native(adapter: &Path) -> Result<(Self, UnboundedReceiver<Event>)> {
        let listener = TcpListener::bind("127.0.0.1:0").context("listening for the debugger")?;
        let mut command = Command::new(adapter);
        command.args(["--connect", &listener.local_addr()?.port().to_string()]);
        command.stdin(Stdio::null()).stdout(Stdio::piped());
        command.stderr(if cfg!(debug_assertions) { Stdio::inherit() } else { Stdio::null() });
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        let mut child = dotnet::hidden(&mut command).spawn().context("starting the C++ debugger")?;
        let stream = connected(&listener, &mut child).inspect_err(|_| dotnet::end(&mut child))?;
        let output = child.stdout.take().context("no stdout")?;
        let (events, received) = unbounded();
        let (written, all) = mpsc::channel::<()>();
        thread::spawn({
            let events = events.clone();
            move || {
                let (mut output, mut line) = (BufReader::new(output), Vec::new());
                while output.read_until(b'\n', &mut line).is_ok_and(|size| size > 0) {
                    let text = String::from_utf8_lossy(&line);
                    // A terminal goes down and back.
                    let text = text.strip_suffix('\n').map_or(text.to_string(), |text| format!("{}\r\n", text.trim_end_matches('\r')));
                    let _ = events.unbounded_send(Event::Terminal(text));
                    line.clear();
                }
                drop(written);
            }
        });
        let (out, messages) = mpsc::channel();
        let (to, from) = (stream.try_clone()?, stream.try_clone()?);
        thread::spawn(move || {
            send(messages, &to);
            // Without the connection the debugger ends.
            let _ = to.shutdown(Shutdown::Both);
        });
        let close = move || {
            let _ = stream.shutdown(Shutdown::Both);
            // What the program started may hold on to the output for longer.
            let _ = all.recv_timeout(Duration::from_secs(1));
        };
        Ok((Self::follow(child, true, out, from, events, close), received))
    }

    /// Reads what the debugger says until it is over. `close` comes before
    /// that is told.
    fn follow(
        child: Child,
        native: bool,
        out: mpsc::Sender<Value>,
        from: impl Read + Send + 'static,
        events: UnboundedSender<Event>,
        close: impl FnOnce() + Send + 'static,
    ) -> Self {
        let child = Arc::new(Mutex::new(child));
        let ended = Arc::new(AtomicBool::new(false));
        let client = Self(Arc::new(Inner {
            out,
            waiting: Mutex::new(Some(HashMap::new())),
            next: AtomicI64::new(1),
            child: Some(child.clone()),
            ended: ended.clone(),
            native,
            starts: AtomicI64::new(0),
            pauses: AtomicBool::new(false),
        }));
        let inner = Arc::downgrade(&client.0);
        thread::spawn(move || {
            let mut reader = BufReader::new(from);
            while let Ok(Some(message)) = lsp::read_message(&mut reader) {
                // The one for C++ then waits for us to go.
                let over = native && message["event"] == "terminated";
                receive(message, &inner, &events);
                if over {
                    break;
                }
            }
            close();
            ended.store(true, Ordering::Relaxed);
            if let Some(inner) = inner.upgrade() {
                inner.waiting.lock().unwrap().take();
            }
            let _ = events.unbounded_send(Event::Ended);
            let _ = child.lock().unwrap().wait();
        });
        client
    }

    /// Starts a program or takes hold of it; it waits for `begin`. For C++
    /// `Event::Failed` says later that this did not work.
    pub async fn launch(&self, target: &Target) -> Result<()> {
        self.request(
            "initialize",
            json!({
                "clientID": "ridercraft",
                "adapterID": "coreclr",
                "linesStartAt1": true,
                "columnsStartAt1": true,
                "pathFormat": "path",
                "supportsVariableType": true,
                "supportsMemoryReferences": true,
            }),
        )
        .await?;
        if self.0.native {
            let mut ask = json!({ "sourceLanguages": ["cpp"], "initCommands": [lldb::show_values()?] });
            let how = match target {
                Target::Program(launch) => {
                    ask["program"] = json!(launch.program);
                    ask["args"] = json!(launch.args);
                    ask["cwd"] = json!(launch.dir);
                    ask["env"] = launch.env.iter().map(|(name, value)| (name.clone(), json!(value))).collect();
                    // Its output is the debugger's.
                    ask["terminal"] = "console".into();
                    "launch"
                }
                Target::Process { id, .. } => {
                    ask["pid"] = json!(id);
                    "attach"
                }
            };
            // The answer comes only after `begin`.
            drop(self.request(how, ask));
            return Ok(());
        }
        match target {
            Target::Program(launch) => {
                let ask = json!({
                    "program": launch.program,
                    "args": launch.args,
                    "cwd": launch.dir,
                    "justMyCode": true,
                    "stopAtEntry": false,
                    "terminal": terminal(Size::default()),
                });
                self.request("launch", ask).await?;
            }
            Target::Process { id, greets, .. } => {
                let ask = json!({ "processId": id, "greets": greets, "justMyCode": true });
                self.request("attach", ask).await?;
            }
        }
        Ok(())
    }

    /// Replaces a file's breakpoints: 0-based rows and what they do.
    /// Answers with each one's id and whether it is bound to code yet.
    pub fn set_breakpoints(
        &self,
        path: &Path,
        marks: &[(usize, Rule)],
    ) -> impl Future<Output = Result<Vec<(i64, bool)>>> + use<> {
        let native = self.0.native;
        let marks: Vec<Value> = marks
            .iter()
            .map(|(row, rule)| {
                let mut mark = json!({ "line": row + 1 });
                let parts =
                    [("condition", &rule.condition), ("hitCondition", &rule.hits), ("logMessage", &rule.log)];
                for (name, text) in parts {
                    if let Some(text) = text {
                        mark[name] = match name {
                            "condition" if native => plain_cpp(text).into(),
                            "hitCondition" if native => count_cpp(text).into(),
                            _ => text.as_str().into(),
                        };
                    }
                }
                if rule.once {
                    mark["once"] = true.into();
                }
                if let Some(After { path, row, again }) = &rule.after {
                    mark["after"] = json!({ "path": path, "line": row + 1, "again": again });
                }
                mark
            })
            .collect();
        let answer =
            self.request("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": marks }));
        async move {
            let answer = answer.await?;
            let set = answer["breakpoints"].as_array().context("no breakpoints")?;
            Ok(set.iter().map(|b| (number(&b["id"]), b["verified"] == true)).collect())
        }
    }

    /// Gives the program's terminal what is typed there.
    pub fn type_text(&self, text: &str) {
        self.tell_terminal("type", json!({ "text": text }));
    }

    pub fn resize(&self, size: Size) {
        self.tell_terminal("resize", terminal(size));
    }

    /// C++ programs have no terminal here, only output.
    fn tell_terminal(&self, what: &str, arguments: Value) {
        if !self.0.native {
            drop(self.request(what, arguments));
        }
    }

    /// Lets the program run once its breakpoints are sent.
    pub fn begin(&self, all_exceptions: bool) {
        self.stop_at_exceptions(all_exceptions);
        drop(self.request("configurationDone", json!({})));
    }

    /// Exceptions that the program catches are its own business, unless `all` count.
    pub fn stop_at_exceptions(&self, all: bool) {
        let filters: &[&str] = match (self.0.native, all) {
            (false, true) => &["all", "user-unhandled"],
            (false, false) => &["user-unhandled"],
            // It stops at crashes in any case.
            (true, true) => &["cpp_throw"],
            (true, false) => &[],
        };
        drop(self.request("setExceptionBreakpoints", json!({ "filters": filters })));
    }

    /// Makes a stopped thread go on from another line of the same method.
    pub async fn jump(&self, thread: i64, path: &Path, row: usize) -> Result<()> {
        let place = json!({ "source": { "path": path }, "line": row + 1 });
        let found = self.request("gotoTargets", place).await?;
        let id = number(&found["targets"][0]["id"]);
        self.request("goto", json!({ "threadId": thread, "targetId": id })).await?;
        Ok(())
    }

    /// Gives the running program new code. Answers with how many members
    /// changed and how many are new.
    pub async fn hot_reload(&self, assemblies: &[PathBuf]) -> Result<(i64, i64)> {
        let answer = self.request("hotReload", json!({ "assemblies": assemblies })).await?;
        Ok((number(&answer["changed"]), number(&answer["added"])))
    }

    /// `continue`, `next`, `stepIn`, `stepOut` or `pause`.
    pub fn go(&self, how: &str, thread: i64) -> impl Future<Output = Result<Value>> + use<> {
        self.0.pauses.store(how == "pause", Ordering::Relaxed);
        self.request(how, json!({ "threadId": thread }))
    }

    pub async fn threads(&self) -> Result<Vec<(i64, String)>> {
        let answer = self.request("threads", json!({})).await?;
        let threads = answer["threads"].as_array().into_iter().flatten();
        let mut threads: Vec<_> = threads.map(|t| (number(&t["id"]), string(&t["name"]))).collect();
        if self.0.native {
            // `12: tid=4711 "RenderThread 1"`, in no order.
            threads.sort_by_key(|(_, name)| name.split(':').next().and_then(|at| at.parse().ok()).unwrap_or(i64::MAX));
            for (id, name) in &mut threads {
                let given = name.split_once('"').map(|(_, name)| name.trim_end_matches('"')).filter(|name| !name.is_empty());
                *name = given.map_or_else(|| format!("Thread {id}"), Into::into);
            }
        }
        Ok(threads)
    }

    /// Where a thread stands, innermost first. With `waiting`, also the async
    /// methods that wait for it.
    pub async fn frames(&self, thread: i64, waiting: bool) -> Result<Vec<Frame>> {
        let ask = json!({ "threadId": thread, "startFrame": 0, "levels": 200, "waiting": waiting });
        let answer = self.request("stackTrace", ask).await?;
        let frames = answer["stackFrames"].as_array().context("no frames")?;
        let mut frames: Vec<Frame> = frames.iter().map(Frame::read).collect();
        if self.0.native {
            // Libraries name files of where they were built.
            frames.iter_mut().for_each(|frame| frame.path = frame.path.take().filter(|path| path.is_file()));
        }
        Ok(frames)
    }

    pub async fn modules(&self) -> Result<Vec<Module>> {
        let answer = self.request("modules", json!({})).await?;
        let modules = answer["modules"].as_array().context("no modules")?;
        if self.0.native {
            let module = |(at, module): (usize, &Value)| {
                let path = PathBuf::from(string(&module["path"]));
                // Without lines there are only the names that others may use.
                let known = module["symbolStatus"] == "Source debug info";
                Module {
                    // Where it is in memory.
                    id: u64::from_str_radix(&string(&module["id"]), 16).unwrap_or(0) as i64,
                    assembly: path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                    symbols: known.then(|| string(&module["symbolFilePath"]).into()),
                    path,
                    version: string(&module["version"]),
                    order: at as i64 + 1,
                    ..Module::default()
                }
            };
            return Ok(modules.iter().enumerate().map(module).collect());
        }
        let module = |module: &Value| Module {
            id: number(&module["id"]),
            assembly: string(&module["assembly"]),
            path: string(&module["path"]).into(),
            symbols: module["symbolFilePath"].as_str().map(Into::into),
            version: string(&module["version"]),
            order: number(&module["loadOrder"]),
            domain: string(&module["appDomain"]),
            server: module["symbolServer"].as_object().map(|server| Symbols {
                name: string(&server["name"]),
                key: string(&server["key"]),
                checksum: server["checksum"].as_str().map(Into::into),
            }),
        };
        Ok(modules.iter().map(module).collect())
    }

    /// Loads a module's symbols from a file, or else from where they are
    /// expected.
    pub async fn load_symbols(&self, module: i64, path: Option<&Path>) -> Result<()> {
        ensure!(!self.0.native, "symbols of C++ are read from the file beside the library, as it loads");
        let mut ask = json!({ "moduleId": module });
        if let Some(path) = path {
            ask["path"] = json!(path);
        }
        self.request("loadSymbols", ask).await.map(|_| ())
    }

    pub async fn tasks(&self) -> Result<Vec<Job>> {
        let answer = self.request("tasks", json!({})).await?;
        let job = |task: &Value| Job {
            address: string(&task["address"]),
            status: string(&task["status"]),
            thread: number(&task["threadId"]),
            name: string(&task["name"]),
            path: task["source"]["path"].as_str().filter(|path| !path.is_empty()).map(Into::into),
            parent: task["parent"].as_str().map(Into::into),
            next: task["next"].as_array().into_iter().flatten().map(string).collect(),
            frames: task["frames"].as_array().into_iter().flatten().map(Frame::read).collect(),
        };
        Ok(answer["tasks"].as_array().context("no tasks")?.iter().map(job).collect())
    }

    /// The classes that have objects.
    pub async fn classes(&self) -> Result<Vec<Class>> {
        let answer = self.request("heapClasses", json!({})).await?;
        let class = |class: &Value| Class {
            id: string(&class["id"]),
            name: string(&class["name"]),
            count: class["count"].as_u64().unwrap_or(0),
            bytes: class["bytes"].as_u64().unwrap_or(0),
        };
        Ok(answer["classes"].as_array().context("no classes")?.iter().map(class).collect())
    }

    /// Some of a class's objects.
    pub async fn objects(&self, class: &str, start: u64, count: u64) -> Result<Vec<Variable>> {
        let answer = self.request("heapObjects", json!({ "class": class, "start": start, "count": count })).await?;
        variables_in(&answer, 0)
    }

    /// Where an expression's value is: an object, or what a pointer points at.
    pub async fn address(&self, frame: i64, expression: &str) -> Result<u64> {
        let answer = self.ask_value(frame, expression).await?;
        let place = answer["memoryReference"].as_str().context("this value has no place in memory")?;
        hex(place).context("no address")
    }

    /// Reads memory. Ends where nothing can be read any more.
    pub async fn read(&self, address: u64, count: usize) -> Result<Vec<u8>> {
        let ask = json!({ "memoryReference": format!("{address:#x}"), "offset": 0, "count": count });
        let answer = self.request("readMemory", ask).await?;
        debugger::decode(answer["data"].as_str().unwrap_or_default()).context("not base64")
    }

    pub async fn write(&self, address: u64, bytes: &[u8]) -> Result<()> {
        let data = debugger::encode(bytes);
        let ask = json!({ "memoryReference": format!("{address:#x}"), "offset": 0, "data": data });
        self.request("writeMemory", ask).await?;
        Ok(())
    }

    /// What the thread's exception is, and what it says.
    pub async fn exception(&self, thread: i64) -> Result<String> {
        let answer = self.request("exceptionInfo", json!({ "threadId": thread })).await?;
        let details = &answer["details"];
        let kind = details["fullTypeName"].as_str().or(answer["exceptionId"].as_str()).unwrap_or("Exception");
        let message = details["message"].as_str().or(answer["description"].as_str()).unwrap_or_default();
        Ok(format!("{kind}: {message}"))
    }

    pub async fn locals(&self, frame: i64) -> Result<Vec<Variable>> {
        let scopes = self.request("scopes", json!({ "frameId": frame })).await?;
        let mut found = Vec::new();
        // After the locals C++ has globals and the processor's registers.
        let most = if self.0.native { 1 } else { usize::MAX };
        for scope in scopes["scopes"].as_array().into_iter().flatten().take(most) {
            found.extend(self.variables(number(&scope["variablesReference"]), 0, MAX_CHILDREN).await?);
        }
        Ok(found)
    }

    pub async fn evaluate(&self, frame: i64, expression: &str) -> Result<Variable> {
        let answer = self.ask_value(frame, expression).await?;
        Ok(Variable {
            name: expression.into(),
            value: string(&answer["result"]),
            kind: string(&answer["type"]),
            expression: expression.into(),
            children: number(&answer["variablesReference"]),
            ..Variable::default()
        })
    }

    async fn ask_value(&self, frame: i64, expression: &str) -> Result<Value> {
        let ask = |expression: &str| {
            self.request("evaluate", json!({ "expression": expression, "frameId": frame, "context": "watch" }))
        };
        if !self.0.native {
            return ask(expression).await;
        }
        let simple = plain_cpp(expression);
        match ask(&simple).await {
            // The compiler knows all of C++, but takes longer.
            Err(error) if simple == expression && error.to_string().starts_with("Syntax error") => {
                ask(&format!("{COMPILED}{expression}")).await
            }
            answer => answer,
        }
    }

    /// What is inside a value.
    pub async fn children(&self, of: &Variable) -> Result<Vec<Variable>> {
        self.variables(of.children, 0, MAX_CHILDREN).await
    }

    pub async fn set(&self, variable: &Variable, value: &str) -> Result<()> {
        ensure!(variable.owner != 0, "this value cannot be set");
        let ask = json!({ "variablesReference": variable.owner, "name": variable.slot, "value": value });
        self.request("setVariable", ask).await?;
        Ok(())
    }

    async fn variables(&self, owner: i64, start: i64, count: i64) -> Result<Vec<Variable>> {
        if owner == 0 {
            return Ok(Vec::new());
        }
        let ask = json!({ "variablesReference": owner, "start": start, "count": count });
        let answer = self.request("variables", ask).await?;
        variables_in(&answer, owner)
    }

    /// Ends the debugger, and the program too or lets go of it.
    pub fn stop(&self, end: bool) {
        drop(self.request("disconnect", json!({ "terminateDebuggee": end })));
        let Some(child) = self.0.child.clone() else { return };
        let ended = self.0.ended.clone();
        // Letting go of a program with a thousand libraries takes a while.
        let patience = if end { 30 } else { 300 };
        thread::spawn(move || {
            for _ in 0..patience {
                thread::sleep(Duration::from_millis(100));
                if ended.load(Ordering::Relaxed) {
                    return;
                }
            }
            dotnet::end(&mut child.lock().unwrap());
        });
    }

    /// Sends right away; the answer comes through the returned future.
    fn request(&self, command: &str, arguments: Value) -> impl Future<Output = Result<Value>> + use<> {
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        if matches!(command, "launch" | "attach") {
            self.0.starts.store(id, Ordering::Relaxed);
        }
        let (reply, answer) = oneshot::channel();
        if let Some(waiting) = self.0.waiting.lock().unwrap().as_mut() {
            waiting.insert(id, reply);
        }
        let message = json!({ "seq": id, "type": "request", "command": command, "arguments": arguments });
        let _ = self.0.out.send(message);
        async move { answer.await.map_err(|_| anyhow!("the debugger is not running"))? }
    }
}

/// For tests that take the debugger's place.
#[cfg(test)]
impl Client {
    pub fn fake() -> (Self, mpsc::Receiver<Value>) {
        Self::fake_for(false)
    }

    pub fn fake_for(native: bool) -> (Self, mpsc::Receiver<Value>) {
        let (out, sent) = mpsc::channel();
        let inner = Inner {
            out,
            waiting: Mutex::new(Some(HashMap::new())),
            next: AtomicI64::new(1),
            child: None,
            ended: Arc::default(),
            native,
            starts: AtomicI64::new(0),
            pauses: AtomicBool::new(false),
        };
        (Self(Arc::new(inner)), sent)
    }

    pub fn answer(&self, to: &Value, body: Value) {
        let answer = json!({ "type": "response", "request_seq": to["seq"], "success": true, "body": body });
        receive(answer, &Arc::downgrade(&self.0), &unbounded().0);
    }
}

fn receive(mut message: Value, inner: &Weak<Inner>, events: &UnboundedSender<Event>) {
    let body = message["body"].take();
    if message["type"] == "response" {
        let id = number(&message["request_seq"]);
        let Some(inner) = inner.upgrade() else { return };
        let reply = inner.waiting.lock().unwrap().as_mut().and_then(|waiting| waiting.remove(&id));
        if let Some(reply) = reply {
            let unheard = reply.send(match message["success"] == true {
                true => Ok(body),
                false => Err(anyhow!("{}", plain(message["message"].as_str().unwrap_or("unknown error")))),
            });
            if let Err(answer) = unheard
                && inner.native
                && id == inner.starts.load(Ordering::Relaxed)
            {
                let _ = events.unbounded_send(answer.map_or_else(|error| Event::Failed(error.to_string()), |_| Event::Started));
            }
        }
        return;
    }
    let event = match message["event"].as_str().unwrap_or_default() {
        "initialized" => Event::Ready,
        "stopped" => {
            let thread = number(&body["threadId"]);
            let text = string(if body["text"].is_string() { &body["text"] } else { &body["description"] });
            let stop = Event::Stopped { thread, reason: string(&body["reason"]), text: text.clone() };
            if let Some(inner) = inner.upgrade().filter(|inner| inner.native && text.contains("0x80000003")) {
                let events = events.clone();
                // The answers come to this thread.
                thread::spawn(move || {
                    if let Some(stop) = broken_into(&Client(inner), thread, stop) {
                        let _ = events.unbounded_send(stop);
                    }
                });
                return;
            }
            stop
        }
        "output" => match body["category"].as_str() {
            // The debugger's own are what breakpoints print.
            Some("stdout" | "stderr" | "console") => Event::Output(string(&body["output"])),
            Some("terminal") => Event::Terminal(string(&body["output"])),
            Some("debug") => Event::Log(string(&body["output"])),
            _ => return log::debug!("debugger: {}", string(&body["output"]).trim_end()),
        },
        "breakpoint" if body["reason"] == "removed" => Event::Removed(number(&body["breakpoint"]["id"])),
        "breakpoint" => Event::Breakpoint {
            id: number(&body["breakpoint"]["id"]),
            verified: body["breakpoint"]["verified"] == true,
        },
        "invalidated" => Event::Changed,
        "module" => Event::Modules,
        "exited" => Event::Exited(number(&body["exitCode"])),
        _ => return,
    };
    let _ = events.unbounded_send(event);
}

/// Windows makes a thread that hits a breakpoint when a debugger takes hold of
/// a program and when it pauses one. Else the program has one in its code.
fn broken_into(client: &Client, thread: i64, stop: Event) -> Option<Event> {
    let frames = futures::executor::block_on(client.frames(thread, true)).unwrap_or_default();
    if !frames.iter().any(|frame| frame.name == "DbgUiRemoteBreakin") {
        return Some(stop);
    }
    if client.0.pauses.swap(false, Ordering::Relaxed) {
        return Some(Event::Stopped { thread: 0, reason: "pause".into(), text: String::new() });
    }
    drop(client.go("continue", thread));
    None
}

/// An error in one line, without the compiler's place in the expression.
fn plain(error: &str) -> String {
    // The one for C++ first says what it tried.
    let tried = |line: &&str| line.contains("Ran expression as '");
    let mut lines = error.lines().map(str::trim).filter(|line| !line.is_empty()).skip_while(tried);
    let line = lines.next().unwrap_or("unknown error");
    let line = line.strip_prefix("error: ").unwrap_or(line);
    // `<user expression 0>:1:1: use of undeclared identifier 'x'`
    let line = line.strip_prefix("<user expression").and_then(|rest| rest.split_once(": ")).map_or(line, |(_, said)| said);
    match line.strip_suffix(':').and(lines.next()) {
        Some(what) => format!("{line} {what}"),
        None => line.into(),
    }
}

/// What makes the debugger for C++ compile an expression. Else it reads names,
/// members, indexes and arithmetic by itself.
const COMPILED: &str = "/nat ";

/// An expression as the debugger for C++ understands it.
fn plain_cpp(text: &str) -> String {
    let beyond = ["&&", "||", "nullptr", "::"].iter().any(|word| text.contains(word)) || text.replace("!=", "").contains('!');
    if beyond && !text.starts_with('/') { format!("{COMPILED}{text}") } else { text.into() }
}

/// A hit count as it understands it, which is never without what to do with it.
fn count_cpp(text: &str) -> String {
    let text: String = text.split_whitespace().collect();
    if text.starts_with(|c: char| c.is_ascii_digit()) { format!("={text}") } else { text }
}

/// Waits for the debugger to connect.
fn connected(listener: &TcpListener, child: &mut Child) -> Result<TcpStream> {
    listener.set_nonblocking(true)?;
    // The first time a virus scanner may look at it.
    for _ in 0..600 {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false)?;
                stream.set_nodelay(true)?;
                return Ok(stream);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error).context("listening for the debugger"),
        }
        if let Some(status) = child.try_wait()? {
            bail!("the C++ debugger ended at once: {status}");
        }
        thread::sleep(Duration::from_millis(50));
    }
    bail!("the C++ debugger does not answer")
}

/// Reads `0x1f`.
pub fn hex(text: &str) -> Option<u64> {
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))?;
    u64::from_str_radix(&digits.replace('_', ""), 16).ok()
}

fn number(value: &Value) -> i64 {
    value.as_i64().unwrap_or(0)
}

fn variables_in(answer: &Value, owner: i64) -> Result<Vec<Variable>> {
    let variable = |variable: &Value| Variable {
        name: string(&variable["name"]),
        value: string(&variable["value"]),
        kind: string(&variable["type"]),
        expression: string(&variable["evaluateName"]),
        children: number(&variable["variablesReference"]),
        owner,
        slot: string(&variable["name"]),
    };
    Ok(answer["variables"].as_array().context("no variables")?.iter().map(variable).collect())
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

// What to run

/// Asks MSBuild what `dotnet run` would start. The project has to be built.
pub fn target(configuration: &Configuration) -> Result<Launch> {
    let project = &*configuration.project;
    let profile = configuration.profile()?;
    if unreal::is_project(project) {
        let program = unreal::program(project)?;
        let opened = [program.to_string_lossy().into_owned(), project.to_string_lossy().into_owned()];
        let launch = unreal_target(opened, configuration, profile.unwrap_or_default());
        ensure!(launch.dir.is_dir(), "the working directory {} does not exist", launch.dir.display());
        ensure!(program.is_file(), "{} does not exist", launch.program);
        return Ok(launch);
    }
    let mut found = properties(project, configuration.framework.as_deref())?;
    if found["TargetFramework"] == "" {
        let several = string(&found["TargetFrameworks"]);
        let first = several.split(';').map(str::trim).find(|name| !name.is_empty());
        if let Some(first) = first {
            found = properties(project, Some(first))?;
        }
    }
    let launch = read_target(&found, configuration, profile.unwrap_or_default())?;
    ensure!(
        launch.program == "dotnet" || Path::new(&launch.program).is_file(),
        "{} does not exist",
        launch.program
    );
    ensure!(launch.dir.is_dir(), "the working directory {} does not exist", launch.dir.display());
    Ok(launch)
}

fn properties(project: &Path, framework: Option<&str>) -> Result<Value> {
    let names =
        "RunCommand,RunArguments,RunWorkingDirectory,TargetPath,TargetFramework,TargetFrameworks";
    let mut command = Command::new("dotnet");
    command
        .arg("msbuild")
        .arg(project)
        .arg(format!("-getProperty:{names}"))
        .args(framework.map(|name| format!("-p:TargetFramework={name}")))
        .env("DOTNET_CLI_UI_LANGUAGE", "en")
        .env("DOTNET_NOLOGO", "1")
        .stdin(Stdio::null());
    let done = dotnet::hidden(&mut command).output().context("starting dotnet")?;
    let text = String::from_utf8_lossy(&done.stdout);
    ensure!(done.status.success(), "{}", text.trim().lines().next().unwrap_or("msbuild failed"));
    let mut found: Value = serde_json::from_str(&text).context("reading what msbuild says")?;
    Ok(found["Properties"].take())
}

fn read_target(found: &Value, configuration: &Configuration, profile: Profile) -> Result<Launch> {
    let project = &*configuration.project;
    let (command, path) = (string(&found["RunCommand"]), string(&found["TargetPath"]));
    let mut args = split(&string(&found["RunArguments"]));
    let shared = Path::new(&command).file_stem().is_none_or(|name| name == "dotnet");
    let program = if shared {
        ensure!(!path.is_empty(), "the project does not say what it builds");
        // `exec App.dll`, then the project's own arguments.
        let own = args.iter().position(|arg| *arg == path).map_or(0, |at| at + 1);
        args.drain(..own);
        args.insert(0, path);
        "dotnet".to_string()
    } else {
        command
    };
    let framework = string(&found["TargetFramework"]);
    let mut launch = Launch { program, args, dir: project.parent().unwrap_or(project).into(), framework, ..Launch::default() };
    let dir = string(&found["RunWorkingDirectory"]);
    if !dir.is_empty() {
        launch.dir = launch.dir.join(dir);
    }
    adjust(&mut launch, configuration, profile);
    Ok(launch)
}

/// The editor with a project. What it logs is shown as that of any program.
fn unreal_target([program, project]: [String; 2], configuration: &Configuration, profile: Profile) -> Launch {
    let dir = Path::new(&project).parent().unwrap_or(Path::new(".")).to_path_buf();
    let args = vec![project, "-stdout".into(), "-FullStdOutLogOutput".into()];
    let mut launch = Launch { program, args, dir, native: true, ..Launch::default() };
    adjust(&mut launch, configuration, profile);
    launch
}

/// Adds what the configuration and the profile say.
fn adjust(launch: &mut Launch, configuration: &Configuration, profile: Profile) {
    let project = &*configuration.project;
    let given = |own: &str, profile: String| if own.trim().is_empty() { profile } else { own.trim().to_string() };
    let dir = given(&configuration.dir, profile.dir);
    if !dir.is_empty() {
        launch.dir = project.parent().unwrap_or(project).join(dir);
    }
    launch.args.extend(split(&given(&configuration.args, profile.args)));
    launch.env = profile.env;
    launch.env.retain(|(name, _)| !configuration.env.iter().any(|(own, _)| own == name));
    launch.env.extend(configuration.env.iter().cloned());
}

/// Splits a command line: spaces part arguments, quotes hold them together.
pub fn split(line: &str) -> Vec<String> {
    let (mut args, mut arg, mut quoted) = (Vec::new(), None::<String>, false);
    let mut rest = line.chars().peekable();
    while let Some(c) = rest.next() {
        match c {
            '\\' if rest.peek() == Some(&'"') => {
                rest.next();
                arg.get_or_insert_default().push('"');
            }
            '"' => {
                quoted = !quoted;
                arg.get_or_insert_default();
            }
            c if c.is_whitespace() && !quoted => args.extend(arg.take()),
            c => arg.get_or_insert_default().push(c),
        }
    }
    args.extend(arg);
    args
}

// Changing a running program

/// The projects with C# that was saved since then, each after those it uses.
pub fn edited(projects: &[PathBuf], since: SystemTime) -> Vec<PathBuf> {
    fn visit(dir: &Path, since: SystemTime, homes: &[&Path]) -> bool {
        std::fs::read_dir(dir).into_iter().flatten().flatten().any(|entry| {
            let (path, name) = (entry.path(), entry.file_name());
            let Ok(kind) = entry.file_type() else { return false };
            if kind.is_dir() {
                let skip = ["bin", "obj", "node_modules"].iter().any(|skip| name == *skip);
                return !skip && !homes.contains(&&*path) && visit(&path, since, homes);
            }
            let code = path.extension().is_some_and(|kind| ["cs", "razor", "cshtml"].iter().any(|k| kind == *k));
            code && entry.metadata().and_then(|data| data.modified()).is_ok_and(|time| time >= since)
        })
    }
    fn order(project: &PathBuf, projects: &[PathBuf], done: &mut Vec<PathBuf>) {
        if done.contains(project) {
            return;
        }
        // In its place already, should projects use each other in a circle.
        done.push(project.clone());
        let text = std::fs::read_to_string(project).unwrap_or_default();
        let uses = |other: &&PathBuf| {
            let name = other.file_name().unwrap_or_default().to_string_lossy();
            let mut includes = text.split("<ProjectReference").skip(1).filter_map(|rest| rest.split('>').next());
            *other != project && includes.any(|include| include.contains(&*name))
        };
        for used in projects.iter().filter(uses) {
            if !done.contains(used) {
                let at = done.iter().position(|one| one == project).unwrap_or(0);
                let after = done.split_off(at);
                order(used, projects, done);
                done.extend(after);
            }
        }
    }
    let homes: Vec<&Path> = projects.iter().filter_map(|project| project.parent()).collect();
    let mut ordered = Vec::new();
    projects.iter().for_each(|project| order(project, projects, &mut ordered));
    ordered.retain(|project| project.parent().is_some_and(|dir| visit(dir, since, &homes)));
    ordered
}

/// Compiles a project into a folder of its own, because the running program
/// holds on to its files. `fresh` is what was compiled so before.
/// Fails with what the compiler printed.
pub fn compile(project: &Path, framework: &str, fresh: &[PathBuf], into: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(into)?;
    // What a project uses is taken from where the last build left it, which
    // is not as new as `fresh`.
    let mut swap = String::from("<Project><Target Name=\"RiderCraftFresh\" BeforeTargets=\"CoreCompile\"><ItemGroup>");
    for file in fresh {
        let name = file.file_stem().unwrap_or_default().to_string_lossy().replace('&', "&amp;");
        let file = file.to_string_lossy().replace('&', "&amp;");
        swap += &format!(
            "<ReferencePathWithRefAssemblies Remove=\"@(ReferencePathWithRefAssemblies)\" \
             Condition=\"'%(Filename)' == '{name}'\" /><ReferencePathWithRefAssemblies Include=\"{file}\" />"
        );
    }
    swap += "</ItemGroup></Target></Project>";
    let targets = into.join("fresh.targets");
    std::fs::write(&targets, swap)?;

    let mut command = Command::new("dotnet");
    command
        .arg("msbuild")
        .arg(project)
        .args(["-t:Compile", "-v:q", "-nologo", "-p:Configuration=Debug", "-p:BuildProjectReferences=false"])
        .arg("-p:CompileUsingReferenceAssemblies=false")
        .arg(format!("-p:IntermediateOutputPath={}/", into.to_string_lossy().replace('\\', "/")))
        .arg(format!("-p:CustomAfterMicrosoftCommonTargets={}", targets.display()))
        .env("DOTNET_CLI_UI_LANGUAGE", "en")
        .stdin(Stdio::null());
    if !std::fs::read_to_string(project).is_ok_and(|text| text.contains("<TargetFramework>")) {
        let found = properties(project, None)?;
        if found["TargetFramework"] == "" {
            let several = string(&found["TargetFrameworks"]);
            command.args(nearest(&several, framework).map(|name| format!("-p:TargetFramework={name}")));
        }
    }
    let done = dotnet::hidden(&mut command).output().context("starting dotnet")?;
    ensure!(done.status.success(), "{}", String::from_utf8_lossy(&done.stdout));
    let files = std::fs::read_dir(into)?.flatten().map(|entry| entry.path());
    // The program that starts a .NET program is there too.
    let mut files = files.filter(|path| {
        path.extension().is_some_and(|kind| kind == "dll" || kind == "exe")
            && path.file_name().is_some_and(|name| name != "apphost.exe")
    });
    files.next().context("the compiler made nothing")
}

/// The one of a library's frameworks that a program for `wanted` uses.
fn nearest<'a>(several: &'a str, wanted: &str) -> Option<&'a str> {
    let version = |name: &str| name.strip_prefix("net")?.split('-').next()?.parse::<f32>().ok().filter(|v| *v < 100.);
    let all = || several.split(';').map(str::trim).filter(|name| !name.is_empty());
    let fits = all().filter(|name| version(name) <= version(wanted) && version(name).is_some());
    let best = fits.max_by(|a, b| version(a).partial_cmp(&version(b)).unwrap_or(std::cmp::Ordering::Equal));
    all().find(|name| *name == wanted).or(best).or_else(|| all().next())
}

// The debugger's files

/// The program that debugs.
fn debugger() -> Result<PathBuf> {
    // A test's own executable is no debugger, but its workspace has one.
    if cfg!(test) {
        let name = format!("ridercraft-debugger{}", std::env::consts::EXE_SUFFIX);
        return Ok(Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug").join(name));
    }
    std::env::current_exe().context("finding this program")
}

/// Where the library is that finds a program's runtime, if this version of it
/// is there.
pub fn installed() -> Option<PathBuf> {
    if let Some(shim) = std::env::var_os(debugger::SHIM) {
        return Some(shim.into());
    }
    Some(place()?).filter(|shim| shim.is_file())
}

fn place() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("RiderCraft").join("dbgshim").join(VERSION).join(library()))
}

fn library() -> &'static str {
    match std::env::consts::OS {
        "windows" => "dbgshim.dll",
        "macos" => "libdbgshim.dylib",
        _ => "libdbgshim.so",
    }
}

/// The package for this system, and its SHA-256.
fn package() -> Result<(&'static str, &'static str)> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => ("win-x64", "7441fb0c0a14ea705cdc208a4db19a5e238e736699228691712cb90cc4dbf069"),
        ("windows", "aarch64") => ("win-arm64", "94b3d0a997bb0c0ddeb870901a7068a67e2d0974941a81ff7a726d62d031108b"),
        ("linux", "x86_64") if cfg!(target_env = "musl") => {
            ("linux-musl-x64", "987545daa10e1f22b29edf20a65ac248d10f1228e4d28a437ec8088916524ce6")
        }
        ("linux", "x86_64") => ("linux-x64", "788a66a8404dfc649abc2ef8765e7285e11bad963cab1dd0c662c5127c39bb5b"),
        ("linux", "aarch64") => ("linux-arm64", "659c9720619d0b14368cb17b13dd994236cbae2d57d3c29b6bb3bba3becf891b"),
        ("macos", "x86_64") => ("osx-x64", "6020d952571c8343618a0225f43e106f79199591ba25d7f1ff972152cc193e70"),
        ("macos", "aarch64") => ("osx-arm64", "296ee95409af7ee336b3ca2dc8f0d83820a127e59ed576c110ca03a65bfb0ad5"),
        (os, arch) => bail!("there is no debugger for {os} on {arch}"),
    })
}

/// Downloads the library from NuGet. A few MB.
pub fn install() -> Result<PathBuf> {
    let (system, hash) = package()?;
    let place = place().context("no folder for application data")?;
    let home = place.parent().context("no folder")?;
    std::fs::create_dir_all(home)?;
    let name = format!("microsoft.diagnostics.dbgshim.{system}");
    // Another one may be doing the same.
    let archive = home.join(format!("{name}.{}", std::process::id()));
    let done = download(&format!("{PACKAGES}/{name}/{VERSION}/{name}.{VERSION}.nupkg"), hash, &archive);
    let _ = std::fs::remove_file(&archive);
    let library = member(&done?, &format!("runtimes/{system}/native/{}", library()))?;
    // Written beside its place and then moved there, so it is whole or absent.
    std::fs::write(&archive, library)?;
    std::fs::rename(&archive, &place).context("moving the debugger's library into place")?;
    Ok(place)
}

pub fn download(url: &str, hash: &str, to: &Path) -> Result<Vec<u8>> {
    let from = ["-fsSL", "--proto", "=https", "--retry", "2", "--connect-timeout", "20", "-o"];
    run(tool("curl").args(from).arg(to).arg(url))?;
    let data = std::fs::read(to)?;
    let found: String = Sha256::digest(&data).iter().map(|byte| format!("{byte:02x}")).collect();
    ensure!(found == hash, "the download is not the expected file");
    Ok(data)
}

/// A file in a zip file.
fn member(zip: &[u8], name: &str) -> Result<Vec<u8>> {
    let number = |at: usize, size: usize| {
        let bytes = zip.get(at..at + size).context("the zip file is cut off")?;
        anyhow::Ok(bytes.iter().rev().fold(0, |number, byte| number << 8 | *byte as usize))
    };
    let end = zip.windows(4).rposition(|bytes| bytes == b"PK\x05\x06").context("not a zip file")?;
    let mut at = number(end + 16, 4)?;
    for _ in 0..number(end + 10, 2)? {
        let length = number(at + 28, 2)?;
        if zip.get(at + 46..at + 46 + length) == Some(name.as_bytes()) {
            let (how, packed, size, header) =
                (number(at + 10, 2)?, number(at + 20, 4)?, number(at + 24, 4)?, number(at + 42, 4)?);
            let start = header + 30 + number(header + 26, 2)? + number(header + 28, 2)?;
            let data = zip.get(start..start + packed).context("the zip file is cut off")?;
            let data = match how {
                0 => data.to_vec(),
                8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, size)
                    .map_err(|error| anyhow!("unpacking {name}: {error}"))?,
                _ => bail!("{name} is packed in an unknown way"),
            };
            ensure!(data.len() == size, "{name} is not whole");
            return Ok(data);
        }
        at += 46 + length + number(at + 30, 2)? + number(at + 32, 2)?;
    }
    bail!("the download holds no {name}")
}

/// The system's own.
pub(crate) fn tool(name: &str) -> Command {
    match std::env::var_os("SystemRoot") {
        Some(root) if cfg!(windows) => {
            Command::new(Path::new(&root).join("System32").join(format!("{name}.exe")))
        }
        _ => Command::new(name),
    }
}

pub(crate) fn run(command: &mut Command) -> Result<()> {
    let name = Path::new(command.get_program()).file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let done = dotnet::hidden(command.stdin(Stdio::null())).output().with_context(|| format!("starting {name}"))?;
    let error = String::from_utf8_lossy(&done.stderr);
    ensure!(done.status.success(), "{name}: {}", error.trim().lines().next().unwrap_or("failed"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use futures::{StreamExt as _, executor::block_on};

    use super::*;

    #[test]
    fn types_lose_their_namespaces() {
        let short = |kind: &str| Variable { kind: kind.into(), ..Default::default() }.short_kind();
        assert_eq!(short("System.Collections.Generic.Dictionary<string, App.Person[]>"), "Dictionary<string, Person[]>");
        assert_eq!(short("int"), "int");
        assert_eq!(short("App.Outer_1+Inner?"), "Outer_1+Inner?");
    }

    #[test]
    fn command_lines_split_at_spaces_outside_quotes() {
        assert_eq!(split(r#"exec "C:\a b\App.dll"  --name "x y" "" "#), ["exec", r"C:\a b\App.dll", "--name", "x y", ""]);
        assert_eq!(split(r#"--json {\"a\":1}"#), ["--json", r#"{"a":1}"#]);
        assert!(split("  ").is_empty());
    }

    #[test]
    fn the_target_comes_from_msbuild_the_profile_and_the_configuration() {
        let variables = |all: &[(&str, &str)]| -> Vec<(String, String)> {
            all.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect()
        };
        let profile = Profile {
            name: "http".into(),
            args: "--urls \"a b\"".into(),
            env: variables(&[("ASPNETCORE_URLS", "http://localhost:5000"), ("LEVEL", "1")]),
            ..Profile::default()
        };
        let project = Path::new("Shop").join("Shop.csproj");
        let mut plain = Configuration { project, ..Configuration::default() };
        let found = json!({ "RunCommand": "dotnet", "RunArguments": "exec \"/o p/Shop.dll\" -v", "TargetPath": "/o p/Shop.dll" });
        let launch = read_target(&found, &plain, profile.clone()).unwrap();
        assert_eq!(launch.program, "dotnet");
        assert_eq!(launch.args, ["/o p/Shop.dll", "-v", "--urls", "a b"]);
        assert_eq!(launch.dir, Path::new("Shop"));
        assert_eq!(launch.env, profile.env);

        let found = json!({ "RunCommand": "/out/Shop.exe", "TargetPath": "/out/Shop.dll" });
        let launch = read_target(&found, &plain, Profile::default()).unwrap();
        assert_eq!((launch.program.as_str(), launch.args.len(), launch.env.len()), ("/out/Shop.exe", 0, 0));
        assert!(read_target(&json!({}), &plain, Profile::default()).is_err());

        plain.args = "one \"two three\"".into();
        plain.dir = "data".into();
        plain.env = variables(&[("LEVEL", "2")]);
        let launch = read_target(&found, &plain, profile).unwrap();
        assert_eq!(launch.args, ["one", "two three"]);
        assert_eq!(launch.dir, Path::new("Shop").join("data"));
        assert_eq!(launch.env, variables(&[("ASPNETCORE_URLS", "http://localhost:5000"), ("LEVEL", "2")]));
    }

    /// Builds and debugs a small program. Needs the .NET SDK, and the network
    /// when the debugger is not installed.
    #[test]
    #[ignore]
    fn a_program_stops_shows_its_values_and_goes_on() {
        let dir = std::env::temp_dir().join(format!("ridercraft debüg {}", std::process::id()));
        std::fs::create_dir_all(dir.join("Properties")).unwrap();
        let project = dir.join("App.csproj");
        std::fs::write(
            &project,
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType>\
             <TargetFramework>net11.0</TargetFramework></PropertyGroup></Project>",
        )
        .unwrap();
        std::fs::write(
            dir.join("Properties").join("launchSettings.json"),
            r#"{"profiles":{"App":{"commandName":"Project","commandLineArgs":"one \"two wörds\"","environmentVariables":{"GREETING":"hallö"}}}}"#,
        )
        .unwrap();
        let program = dir.join("Program.cs");
        std::fs::write(
            &program,
            r#"using System;
using System.Collections.Generic;
var names = new List<string> { "ann", "bob" };
var ages = new Dictionary<string, int> { ["ann"] = 3, ["bob"] = 4 };
ages.Remove("ann");
Console.WriteLine(Environment.GetEnvironmentVariable("GREETING") + args.Length + args[1]);
var sum = 0;
for (var i = 0; i < 5; i++)
{
    sum += i;
}
Console.WriteLine($"sum {sum}");
throw new InvalidOperationException("done for");
"#,
        )
        .unwrap();
        let built = Command::new("dotnet").arg("build").arg(&project).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stdout));
        let mut cargo = Command::new(env!("CARGO"));
        cargo.args(["build", "-q", "-p", "ridercraft-debugger"]).current_dir(env!("CARGO_MANIFEST_DIR"));
        assert!(cargo.status().unwrap().success());

        let shim = installed().map_or_else(install, Ok).unwrap();
        let launch = Target::Program(target(&Configuration { project, profile: Some("App".into()), ..Default::default() }).unwrap());
        let (client, mut events) = Client::start(&shim, &launch).unwrap();
        let mut output = String::new();
        block_on(async {
            let mut next = async |output: &mut String| loop {
                match events.next().await.expect("an event") {
                    Event::Output(text) | Event::Terminal(text) => output.push_str(&text),
                    Event::Breakpoint { .. } | Event::Modules | Event::Log(_) => {}
                    event => return event,
                }
            };
            client.launch(&launch).await.unwrap();
            assert_eq!(next(&mut output).await, Event::Ready);
            let set = client.set_breakpoints(&program, &[(9, Rule { condition: Some("i == 3".into()), ..Default::default() })]).await.unwrap();
            assert_eq!(set.len(), 1);
            client.begin(false);

            let event = next(&mut output).await;
            let Event::Stopped { thread, reason, text } = event else { panic!("no stop but {event:?}: {output}") };
            assert_eq!(reason, "breakpoint", "{text}");
            let frames = client.frames(thread, true).await.unwrap();
            assert_eq!((frames[0].row, frames[0].path.as_deref()), (9, Some(&*program)));
            let locals = client.locals(frames[0].id).await.unwrap();
            let local = |name: &str| locals.iter().find(|v| v.name == name).unwrap();
            assert_eq!((local("i").value.as_str(), local("sum").value.as_str()), ("3", "3"));
            assert_eq!((local("names").value.as_str(), local("ages").value.as_str()), ("Count = 2", "Count = 1"));
            let items = client.children(local("names")).await.unwrap();
            let items: Vec<_> = items.iter().take(2).map(|v| (v.name.as_str(), v.value.as_str())).collect();
            assert_eq!(items, [("[0]", "\"ann\""), ("[1]", "\"bob\"")]);
            let ages = client.children(local("ages")).await.unwrap();
            assert_eq!((ages.len(), ages[1].name.as_str()), (2, "Raw View"));
            assert_eq!((ages[0].name.as_str(), ages[0].value.as_str()), ("[\"bob\"]", "4"));
            assert_eq!(client.evaluate(frames[0].id, &ages[0].expression).await.unwrap().value, "4");
            assert_eq!(client.evaluate(frames[0].id, "sum * 2").await.unwrap().value, "6");
            let error = client.evaluate(frames[0].id, "nothing").await.unwrap_err().to_string();
            assert!(error.contains("nothing") && !error.contains('\n'), "{error}");

            // What the panel's other views ask for.
            let modules = client.modules().await.unwrap();
            assert!(modules.iter().any(|module| module.symbols.is_some() && module.version == "1.0.0.0"), "{modules:?}");
            let library = modules.iter().find(|module| module.assembly == "System.Runtime").unwrap();
            let server = library.server.as_ref().expect("what its symbols are called");
            assert_eq!((&*server.name, server.key.len()), ("System.Runtime.pdb", 40));
            assert!(library.version.ends_with(".0.0.0") && library.order > 1, "{library:?}");
            let missing = client.load_symbols(library.id, None).await.unwrap_err().to_string();
            assert!(missing.contains("No symbols"), "{missing}");
            client.tasks().await.unwrap();
            assert!(!client.frames(thread, false).await.unwrap().is_empty());
            let address = client.address(frames[0].id, "names").await.unwrap();
            let bytes = client.read(address, 64).await.unwrap();
            assert_eq!(bytes.len(), 64);
            client.write(address, &bytes).await.unwrap();
            assert_eq!(client.read(address, 64).await.unwrap(), bytes);

            client.set(local("sum"), "100").await.unwrap();
            // One that waits for another, which goes away once hit.
            let after = After { path: program.clone(), row: 11, again: false };
            let rules = [
                (9, Rule { after: Some(after), ..Default::default() }),
                (11, Rule { once: true, ..Default::default() }),
            ];
            let set = client.set_breakpoints(&program, &rules).await.unwrap();
            client.go("continue", thread).await.unwrap();
            assert_eq!(next(&mut output).await, Event::Removed(set[1].0));
            let Event::Stopped { thread, .. } = next(&mut output).await else { panic!("no stop") };
            assert_eq!(client.frames(thread, true).await.unwrap()[0].row, 11);
            client.set_breakpoints(&program, &[]).await.unwrap();
            client.go("next", thread).await.unwrap();
            assert!(matches!(next(&mut output).await, Event::Stopped { reason, .. } if reason == "step"));
            client.go("continue", thread).await.unwrap();
            let Event::Stopped { thread, reason, .. } = next(&mut output).await else { panic!("no stop") };
            assert_eq!(reason, "exception");
            assert_eq!(client.exception(thread).await.unwrap(), "System.InvalidOperationException: done for");
            client.stop(true);
            while next(&mut output).await != Event::Ended {}
        });
        assert!(output.contains("hallö2two wörds"), "{output}");
        assert!(output.contains("sum 107"), "{output}");
        drop(client);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_debugger_for_cpp_is_asked_in_its_own_way() {
        let (client, sent) = Client::fake_for(true);
        let next = || sent.try_recv().unwrap();
        let rule = |condition: &str, hits: &str| Rule { condition: Some(condition.into()), hits: Some(hits.into()), ..Default::default() };
        drop(client.set_breakpoints(Path::new("a.cpp"), &[(1, rule("I != 3", "5")), (2, rule("!bOn && I == 1", ">= 5"))]));
        let marks = next()["arguments"]["breakpoints"].take();
        assert_eq!((&marks[0]["condition"], &marks[0]["hitCondition"]), (&json!("I != 3"), &json!("=5")));
        assert_eq!((&marks[1]["condition"], &marks[1]["hitCondition"]), (&json!("/nat !bOn && I == 1"), &json!(">=5")));
        // There is no terminal to tell.
        client.type_text("x");
        client.begin(false);
        assert_eq!(next()["arguments"]["filters"], json!([]));
        assert_eq!(next()["command"], "configurationDone");

        let (threads, ()) = block_on(async {
            futures::join!(client.threads(), async {
                let threads = json!([{ "id": 9, "name": "12: tid=9 \"\"" }, { "id": 7, "name": "1: tid=7 \"GameThread\"" }]);
                client.answer(&next(), json!({ "threads": threads }));
            })
        });
        assert_eq!(threads.unwrap(), [(7, "GameThread".into()), (9, "Thread 9".into())]);
        let (modules, ()) = block_on(async {
            futures::join!(client.modules(), async {
                let own = json!({ "id": "7FF7D0EE0000", "name": "Game.dll", "path": "/b/Game.dll", "symbolFilePath": "/b/Game.dll", "symbolStatus": "Source debug info" });
                let other = json!({ "id": "10", "name": "x.dll", "path": "/b/x.dll", "symbolFilePath": "/b/x.dll", "symbolStatus": "Public symbols only" });
                client.answer(&next(), json!({ "modules": [own, other] }));
            })
        });
        let modules = modules.unwrap();
        assert_eq!((modules[0].id, &*modules[0].assembly, modules[0].symbols.is_some()), (0x7ff7d0ee0000, "Game", true));
        assert_eq!((modules[1].order, &modules[1].symbols), (2, &None));

        let error = "Ran expression as 'ISO C++'.\nerror: <user expression 0>:1:1: use of undeclared identifier 'x'\n    1 | x";
        assert_eq!(plain(error), "use of undeclared identifier 'x'");
        let error = "Falling back to default language. Ran expression as 'Objective C++'.\nerror: Couldn't look up symbols:\n  int Twice(int)\nHint: it";
        assert_eq!(plain(error), "Couldn't look up symbols: int Twice(int)");

        // Nobody waits for the answer to this one.
        block_on(async {
            let target = Target::Process { id: 5, greets: false, native: true };
            let (done, ()) = futures::join!(client.launch(&target), async { client.answer(&next(), json!({})) });
            done.unwrap();
        });
        let ask = next();
        assert_eq!((&ask["command"], &ask["arguments"]["pid"]), (&json!("attach"), &json!(5)));
        let (events, mut heard) = unbounded();
        let refused = json!({ "type": "response", "command": "", "request_seq": ask["seq"], "success": false, "message": "error: no" });
        receive(refused, &Arc::downgrade(&client.0), &events);
        assert_eq!(heard.try_recv().unwrap(), Event::Failed("no".into()));

        // Windows breaks into a program to pause it, and when it is taken hold of.
        for (pauses, name, reason) in [(true, "DbgUiRemoteBreakin", "pause"), (false, "DbgUiRemoteBreakin", ""), (false, "Check", "exception")] {
            if pauses {
                drop(client.go("pause", 7));
                next();
            }
            let body = json!({ "threadId": 9, "reason": "exception", "description": "Exception 0x80000003 encountered" });
            receive(json!({ "type": "event", "event": "stopped", "body": body }), &Arc::downgrade(&client.0), &events);
            let wait = || sent.recv_timeout(Duration::from_secs(5)).unwrap();
            client.answer(&wait(), json!({ "stackFrames": [{ "id": 1, "name": name }] }));
            if reason.is_empty() {
                assert_eq!(wait()["command"], "continue");
                continue;
            }
            let Some(Event::Stopped { reason: found, .. }) = block_on(heard.next()) else { panic!() };
            assert_eq!(found, reason);
        }
    }

    /// Debugs a small program in Rust, which is as native as C++ and whose
    /// compiler is here. Needs the network when the debugger is not installed.
    #[test]
    #[ignore]
    fn a_native_program_stops_shows_its_values_and_goes_on() {
        let dir = std::env::temp_dir().join(format!("ridercraft natïve {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("work.rs");
        std::fs::write(
            &file,
            r#"fn main() {
    println!("{}", std::env::var("GREETING").unwrap() + &std::env::args().nth(1).unwrap());
    let mut sum = 0;
    for i in 0..10 {
        sum += i;
        std::hint::black_box(&mut sum);
    }
    println!("sum {sum}");
    println!("skipped");
    println!("end");
    if std::env::args().count() > 2 {
        loop {
            sum += 1;
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    let nowhere = std::hint::black_box(8 as *mut i32);
    unsafe { nowhere.write_volatile(sum) };
}
"#,
        )
        .unwrap();
        let program = dir.join(format!("work{}", std::env::consts::EXE_SUFFIX));
        let built = Command::new("rustc").args(["-g", "-o"]).arg(&program).arg(&file).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));

        let adapter = lldb::installed().map_or_else(lldb::install, Ok).unwrap();
        let launch = Launch {
            program: program.to_string_lossy().into(),
            args: vec!["two wörds".into()],
            dir: dir.clone(),
            env: vec![("GREETING".into(), "hallö".into())],
            native: true,
            ..Default::default()
        };
        async fn next(events: &mut UnboundedReceiver<Event>, output: &mut String) -> Event {
            loop {
                match events.next().await.expect("an event") {
                    Event::Output(text) | Event::Terminal(text) => output.push_str(&text),
                    Event::Breakpoint { .. } | Event::Modules | Event::Log(_) | Event::Changed | Event::Started => {}
                    event => return event,
                }
            }
        }
        async fn stop(events: &mut UnboundedReceiver<Event>, output: &mut String) -> (i64, String, String) {
            match next(events, output).await {
                Event::Stopped { thread, reason, text } => (thread, reason, text),
                event => panic!("no stop but {event:?}: {output}"),
            }
        }

        let target = Target::Program(launch.clone());
        let (client, mut events) = Client::start(&adapter, &target).unwrap();
        let mut output = String::new();
        block_on(async {
            client.launch(&target).await.unwrap();
            assert_eq!(next(&mut events, &mut output).await, Event::Ready);
            let rules = [
                (4, Rule { hits: Some("3".into()), ..Default::default() }),
                (5, Rule { condition: Some("i == 6".into()), ..Default::default() }),
                (7, Rule { log: Some("at {sum}".into()), ..Default::default() }),
                (8, Rule::default()),
            ];
            assert_eq!(client.set_breakpoints(&file, &rules).await.unwrap().len(), 4);
            client.begin(false);

            let (thread, reason, _) = stop(&mut events, &mut output).await;
            assert_eq!(reason, "breakpoint");
            let frames = client.frames(thread, true).await.unwrap();
            assert_eq!((frames[0].row, frames[0].path.as_deref()), (4, Some(&*file)));
            let locals = client.locals(frames[0].id).await.unwrap();
            let local = |name: &str| locals.iter().find(|v| v.name == name).unwrap();
            assert_eq!((local("i").value.as_str(), local("sum").value.as_str()), ("2", "1"));
            assert_eq!(client.evaluate(frames[0].id, "sum + 1").await.unwrap().value, "2");
            // Not tried: LLDB crashes at unknown names in Rust. In C++ it says so.
            let address = client.address(frames[0].id, "sum").await.unwrap();
            assert_eq!(client.read(address, 4).await.unwrap(), [1, 0, 0, 0]);
            client.write(address, &[2, 0, 0, 0]).await.unwrap();
            assert_eq!(client.evaluate(frames[0].id, "sum").await.unwrap().value, "2");
            client.set(local("sum"), "101").await.unwrap();
            let modules = client.modules().await.unwrap();
            assert!(modules.iter().any(|module| module.assembly == "work" && module.symbols.is_some()), "{modules:?}");
            assert!(client.threads().await.unwrap().iter().any(|(id, _)| *id == thread));

            client.go("continue", thread).await.unwrap();
            let (thread, ..) = stop(&mut events, &mut output).await;
            let frame = client.frames(thread, true).await.unwrap()[0].id;
            assert_eq!(client.evaluate(frame, "i").await.unwrap().value, "6");
            client.go("next", thread).await.unwrap();
            assert_eq!(stop(&mut events, &mut output).await.1, "step");
            client.go("continue", thread).await.unwrap();
            let (thread, ..) = stop(&mut events, &mut output).await;
            assert_eq!(client.frames(thread, true).await.unwrap()[0].row, 8);
            client.jump(thread, &file, 9).await.unwrap();
            stop(&mut events, &mut output).await;
            assert_eq!(client.frames(thread, true).await.unwrap()[0].row, 9);
            client.go("continue", thread).await.unwrap();
            let (thread, reason, text) = stop(&mut events, &mut output).await;
            assert_eq!(reason, "exception");
            let said = client.exception(thread).await.unwrap_or(text);
            assert!(said.contains("0x8") || said.contains("ccess"), "{said}");
            client.stop(true);
            while next(&mut events, &mut output).await != Event::Ended {}
        });
        for text in ["hallötwo wörds", "at 145", "sum 145", "end"] {
            assert!(output.contains(text), "{text}: {output}");
        }
        assert!(!output.contains("skipped"), "{output}");

        // One that runs already, and goes on afterwards.
        let mut running = Command::new(&program).args(["x", "y"]).env("GREETING", "").spawn().unwrap();
        thread::sleep(Duration::from_millis(500));
        let target = Target::Process { id: running.id(), greets: false, native: true };
        let (client, mut events) = Client::start(&adapter, &target).unwrap();
        block_on(async {
            client.launch(&target).await.unwrap();
            assert_eq!(next(&mut events, &mut output).await, Event::Ready);
            client.set_breakpoints(&file, &[(12, Rule::default())]).await.unwrap();
            client.begin(false);
            let (thread, ..) = stop(&mut events, &mut output).await;
            assert_eq!(client.frames(thread, true).await.unwrap()[0].row, 12);
            client.set_breakpoints(&file, &[]).await.unwrap();
            client.go("continue", thread).await.unwrap();
            let threads = client.threads().await.unwrap();
            client.go("pause", threads[0].0).await.unwrap();
            assert_eq!(stop(&mut events, &mut output).await.1, "pause");
            client.stop(false);
            while next(&mut events, &mut output).await != Event::Ended {}
        });
        thread::sleep(Duration::from_millis(500));
        assert!(running.try_wait().unwrap().is_none(), "it ended with the debugger");
        running.kill().unwrap();
        running.wait().unwrap();

        // One that is not there.
        let target = Target::Program(Launch { program: dir.join("none").to_string_lossy().into(), ..launch });
        let (client, mut events) = Client::start(&adapter, &target).unwrap();
        block_on(async {
            client.launch(&target).await.unwrap();
            let event = next(&mut events, &mut output).await;
            if event == Event::Ready {
                client.begin(false);
                assert!(matches!(next(&mut events, &mut output).await, Event::Failed(_)));
            } else {
                assert!(matches!(event, Event::Failed(_)), "{event:?}");
            }
            client.stop(true);
        });
        drop(client);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Changes a program and the library it uses while it stands still.
    /// Needs the .NET SDK, and the network when the debugger is not installed.
    #[test]
    #[ignore]
    fn a_running_program_takes_new_code() {
        let dir = std::env::temp_dir().join(format!("ridercraft changes {}", std::process::id()));
        let write = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        let lib = write(
            "Lib/Lib.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup>\
             <TargetFrameworks>netstandard2.0;net10.0</TargetFrameworks></PropertyGroup></Project>",
        );
        let app = write(
            "App/App.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType>\
             <AssemblyName>Run</AssemblyName>\
             <TargetFramework>net11.0</TargetFramework></PropertyGroup><ItemGroup>\
             <ProjectReference Include=\"../Lib/Lib.csproj\" /></ItemGroup></Project>",
        );
        write("Lib/Tools.cs", "public static class Tools { public static int Twice(int x) => x * 2; }\n");
        write("App/Work.cs", "static class Work { public static int Do(int x) => Tools.Twice(x); }\n");
        let program = write(
            "App/Program.cs",
            "using System;\nfor (var i = 1; i <= 6; i++)\n{\n    var done = Work.Do(i);\n    Console.WriteLine($\"did {done}\");\n}\nConsole.WriteLine(\"skipped\");\nConsole.WriteLine(\"end\");\n",
        );
        let built = Command::new("dotnet").arg("build").arg(&app).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stdout));
        let mut cargo = Command::new(env!("CARGO"));
        cargo.args(["build", "-q", "-p", "ridercraft-debugger"]).current_dir(env!("CARGO_MANIFEST_DIR"));
        assert!(cargo.status().unwrap().success());

        let since = SystemTime::now();
        let projects = [app.clone(), lib.clone()];
        assert!(edited(&projects, since).is_empty());
        let shim = installed().map_or_else(install, Ok).unwrap();
        let launch = target(&Configuration { project: app.clone(), ..Default::default() }).unwrap();
        assert_eq!(launch.framework, "net11.0");
        let launch = Target::Program(launch);
        let (client, mut events) = Client::start(&shim, &launch).unwrap();
        let mut output = String::new();
        block_on(async {
            let mut next = async |output: &mut String| loop {
                match events.next().await.expect("an event") {
                    Event::Output(text) | Event::Terminal(text) => output.push_str(&text),
                    Event::Breakpoint { .. } | Event::Changed | Event::Modules | Event::Log(_) => {}
                    event => return event,
                }
            };
            client.launch(&launch).await.unwrap();
            assert_eq!(next(&mut output).await, Event::Ready);
            let rules = [
                (3, Rule { log: Some("at {i}".into()), ..Default::default() }),
                (4, Rule { hits: Some("% 3".into()), ..Default::default() }),
                (6, Rule::default()),
            ];
            client.set_breakpoints(&program, &rules).await.unwrap();
            client.begin(false);
            let Event::Stopped { thread, .. } = next(&mut output).await else { panic!("no stop") };
            let frame = client.frames(thread, true).await.unwrap()[0].id;
            assert_eq!(client.evaluate(frame, "i").await.unwrap().value, "3");

            write("Lib/Tools.cs", "public static class Tools\n{\n    public static int Twice(int x) => x * 2;\n    public static int Tenfold(int x) => x * 10;\n}\n");
            write("App/Work.cs", "static class Work { public static int Do(int x) => Tools.Tenfold(x) + ; }\n");
            // The library first, although it is listed last.
            assert_eq!(edited(&projects, since), [lib.clone(), app.clone()]);
            let made = compile(&lib, "net11.0", &[], &dir.join("new/0")).unwrap();
            let error = compile(&app, "net11.0", std::slice::from_ref(&made), &dir.join("new/1")).unwrap_err().to_string();
            let problems: Vec<_> = error.lines().filter_map(dotnet::parse_problem).collect();
            assert!(!problems.is_empty(), "{error}");
            write("App/Work.cs", "static class Work { public static int Do(int x) => Tools.Tenfold(x); }\n");
            let app = compile(&app, "net11.0", std::slice::from_ref(&made), &dir.join("new/2")).unwrap();
            assert_eq!(client.hot_reload(&[made, app]).await.unwrap(), (1, 1));

            client.go("continue", thread).await.unwrap();
            let Event::Stopped { thread, .. } = next(&mut output).await else { panic!("no stop") };
            client.go("continue", thread).await.unwrap();
            let Event::Stopped { thread, .. } = next(&mut output).await else { panic!("no stop") };
            client.jump(thread, &program, 7).await.unwrap();
            assert!(matches!(next(&mut output).await, Event::Stopped { reason, .. } if reason == "goto"));
            assert_eq!(client.frames(thread, true).await.unwrap()[0].row, 7);
            client.go("continue", thread).await.unwrap();
            assert!(matches!(next(&mut output).await, Event::Exited(0)));
            client.stop(true);
            while next(&mut output).await != Event::Ended {}
        });
        for text in ["at 1", "did 4", "did 6", "did 40", "did 60", "end"] {
            assert!(output.contains(text), "{text}: {output}");
        }
        assert!(!output.contains("skipped"), "{output}");
        drop(client);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_library_is_built_for_what_the_program_uses() {
        assert_eq!(nearest("netstandard2.0;net8.0;net10.0", "net11.0"), Some("net10.0"));
        assert_eq!(nearest("net8.0;net11.0", "net11.0"), Some("net11.0"));
        assert_eq!(nearest("netstandard2.0", "net11.0"), Some("netstandard2.0"));
        assert_eq!(nearest("net472;net8.0-windows", "net10.0-windows"), Some("net8.0-windows"));
    }
}
