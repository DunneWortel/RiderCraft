//! Talks to the debugger netcoredbg: finds or downloads it, starts it, and
//! carries the Debug Adapter Protocol over its pipes.

use std::{
    collections::HashMap,
    io::{BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use futures::{
    channel::{
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
        oneshot,
    },
    future::join_all,
};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::{dotnet, lsp};

const VERSION: &str = "3.2.0-1092";
const RELEASES: &str = "https://github.com/Samsung/netcoredbg/releases/download";
/// How many children of a value are shown.
pub const MAX_CHILDREN: i64 = 200;

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Time to send breakpoints, then `begin`.
    Ready,
    Stopped { thread: i64, reason: String, text: String },
    Output(String),
    /// A breakpoint was bound to code, or lost it.
    Breakpoint { id: i64, verified: bool },
    /// The program ended.
    Exited(i64),
    /// The debugger itself is gone.
    Ended,
}

/// What to run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub dir: PathBuf,
    pub env: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub id: i64,
    pub name: String,
    pub path: Option<PathBuf>,
    /// 0-based.
    pub row: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Variable {
    pub name: String,
    pub value: String,
    pub kind: String,
    /// C# that yields the value.
    pub expression: String,
    /// Where its children are, or 0.
    pub children: i64,
    /// The value it is part of, and its name there: how to set it.
    pub owner: i64,
    pub slot: String,
}

impl Variable {
    /// Whether there is something in it. The debugger counts static members
    /// of a `null` too.
    pub fn holds(&self) -> bool {
        self.children != 0 && self.value != "null"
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
}

impl Client {
    pub fn start(debugger: &Path, launch: &Launch) -> Result<(Self, UnboundedReceiver<Event>)> {
        let mut command = adapter(debugger);
        // The program inherits these. The protocol has a place for them too, but
        // on Windows only ASCII survives that.
        command.envs(launch.env.iter().map(|(name, value)| (name, value)));
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        let mut child = dotnet::hidden(&mut command).spawn().context("starting the debugger")?;
        let mut input = child.stdin.take().context("no stdin")?;
        let output = child.stdout.take().context("no stdout")?;
        let (out, messages) = mpsc::channel::<Value>();
        thread::spawn(move || {
            for message in messages {
                let body = message.to_string();
                let sent = write!(input, "Content-Length: {}\r\n\r\n{body}", body.len())
                    .and_then(|()| input.flush());
                if sent.is_err() {
                    break;
                }
            }
        });
        let child = Arc::new(Mutex::new(child));
        let ended = Arc::new(AtomicBool::new(false));
        let client = Self(Arc::new(Inner {
            out,
            waiting: Mutex::new(Some(HashMap::new())),
            next: AtomicI64::new(1),
            child: Some(child.clone()),
            ended: ended.clone(),
        }));
        let (events, received) = unbounded();
        let inner = Arc::downgrade(&client.0);
        thread::spawn(move || {
            let mut reader = BufReader::new(output);
            while let Ok(Some(message)) = lsp::read_message(&mut reader) {
                receive(message, &inner, &events);
            }
            ended.store(true, Ordering::Relaxed);
            if let Some(inner) = inner.upgrade() {
                inner.waiting.lock().unwrap().take();
            }
            let _ = events.unbounded_send(Event::Ended);
            let _ = child.lock().unwrap().wait();
        });
        Ok((client, received))
    }

    /// Starts a program; it waits for `begin`.
    pub async fn launch(&self, launch: &Launch) -> Result<()> {
        self.request(
            "initialize",
            json!({
                "clientID": "ridercraft",
                "adapterID": "coreclr",
                "linesStartAt1": true,
                "columnsStartAt1": true,
                "pathFormat": "path",
                "supportsVariableType": true,
            }),
        )
        .await?;
        self.request(
            "launch",
            json!({
                "program": launch.program,
                "args": launch.args,
                "cwd": launch.dir,
                "justMyCode": true,
                "stopAtEntry": false,
            }),
        )
        .await?;
        Ok(())
    }

    /// Replaces a file's breakpoints: 0-based rows and their conditions.
    /// Answers with each one's id and whether it is bound to code yet.
    pub fn set_breakpoints(
        &self,
        path: &Path,
        marks: &[(usize, Option<String>)],
    ) -> impl Future<Output = Result<Vec<(i64, bool)>>> + use<> {
        let marks: Vec<Value> = marks
            .iter()
            .map(|(row, condition)| match condition {
                Some(condition) => json!({ "line": row + 1, "condition": condition }),
                None => json!({ "line": row + 1 }),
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

    /// Lets the program run once its breakpoints are sent.
    pub fn begin(&self) {
        // Exceptions that the program catches are its own business.
        drop(self.request("setExceptionBreakpoints", json!({ "filters": ["user-unhandled"] })));
        drop(self.request("configurationDone", json!({})));
    }

    /// `continue`, `next`, `stepIn`, `stepOut` or `pause`.
    pub fn go(&self, how: &str, thread: i64) -> impl Future<Output = Result<Value>> + use<> {
        self.request(how, json!({ "threadId": thread }))
    }

    pub async fn threads(&self) -> Result<Vec<(i64, String)>> {
        let answer = self.request("threads", json!({})).await?;
        let threads = answer["threads"].as_array().into_iter().flatten();
        Ok(threads.map(|t| (number(&t["id"]), string(&t["name"]))).collect())
    }

    pub async fn frames(&self, thread: i64) -> Result<Vec<Frame>> {
        let answer = self
            .request("stackTrace", json!({ "threadId": thread, "startFrame": 0, "levels": 200 }))
            .await?;
        let frames = answer["stackFrames"].as_array().context("no frames")?;
        let frame = |frame: &Value| Frame {
            id: number(&frame["id"]),
            name: frame_name(&string(&frame["name"])),
            path: frame["source"]["path"].as_str().filter(|path| !path.is_empty()).map(Into::into),
            row: (number(&frame["line"]) - 1).max(0) as usize,
        };
        Ok(frames.iter().map(frame).collect())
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
        for scope in scopes["scopes"].as_array().into_iter().flatten() {
            found.extend(self.variables(number(&scope["variablesReference"]), 0, MAX_CHILDREN).await?);
        }
        Ok(self.described(found).await)
    }

    pub async fn evaluate(&self, frame: i64, expression: &str) -> Result<Variable> {
        let ask = json!({ "expression": expression, "frameId": frame, "context": "watch" });
        let answer = self.request("evaluate", ask).await?;
        let found = Variable {
            name: expression.into(),
            value: string(&answer["result"]),
            kind: string(&answer["type"]),
            expression: expression.into(),
            children: number(&answer["variablesReference"]),
            ..Variable::default()
        };
        Ok(self.described(vec![found]).await.remove(0))
    }

    /// What is inside a value. Collections show what they hold, not how.
    pub async fn children(&self, of: &Variable) -> Result<Vec<Variable>> {
        let found = match collection(&of.kind) {
            Some(collection) => match self.items(of, collection).await? {
                Some(items) => items,
                None => self.variables(of.children, 0, MAX_CHILDREN).await?,
            },
            None => self.variables(of.children, 0, MAX_CHILDREN).await?,
        };
        Ok(self.described(found).await)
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
        let found = answer["variables"].as_array().context("no variables")?;
        let variable = |variable: &Value| Variable {
            name: string(&variable["name"]),
            value: string(&variable["value"]),
            kind: string(&variable["type"]),
            expression: string(&variable["evaluateName"]),
            children: number(&variable["variablesReference"]),
            owner,
            slot: string(&variable["name"]),
        };
        Ok(found.iter().map(variable).collect())
    }

    /// Adds how many items collections have, as C#'s own debugger views do.
    async fn described(&self, found: Vec<Variable>) -> Vec<Variable> {
        join_all(found.into_iter().map(|mut variable| async move {
            if let Some(collection) = collection(&variable.kind)
                && variable.children != 0
                && let Ok(fields) = self.variables(variable.children, 0, MAX_CHILDREN).await
                && let Some(count) = collection.count(&fields)
            {
                variable.value = format!("Count = {count}");
            }
            variable
        }))
        .await
    }

    async fn items(&self, of: &Variable, collection: Collection) -> Result<Option<Vec<Variable>>> {
        let fields = self.variables(of.children, 0, MAX_CHILDREN).await?;
        let (Some(count), Some(store)) = (collection.count(&fields), collection.store(&fields)) else {
            return Ok(None);
        };
        let whole = |expression: &str| match expression.contains(' ') {
            true => format!("({expression})"),
            false => expression.to_string(),
        };
        let of = whole(&of.expression);
        if let Collection::List = collection {
            let mut items = self.variables(store.children, 0, count.min(MAX_CHILDREN)).await?;
            items.truncate(count as usize);
            for (index, item) in items.iter_mut().enumerate() {
                item.expression = format!("{of}[{index}]");
            }
            return Ok(Some(items));
        }
        // Slots of removed entries lie between those in use.
        let slots = self.variables(store.children, 0, MAX_CHILDREN).await?;
        let slots = join_all(slots.iter().map(|slot| self.variables(slot.children, 0, MAX_CHILDREN))).await;
        let mut items = Vec::new();
        for parts in slots {
            let parts = parts?;
            let part = |name: &str| parts.iter().find(|p| p.name.eq_ignore_ascii_case(name));
            let used = part("next").and_then(|next| next.value.parse::<i64>().ok()).is_some_and(|n| n >= -1);
            let Some(value) = part("value").filter(|_| used) else { continue };
            let mut item = value.clone();
            item.expression = String::new();
            item.name = match part("key") {
                Some(key) => {
                    // An object's text is its type, which finds nothing.
                    if !key.value.starts_with('{') {
                        item.expression = format!("{of}[{}]", key.value);
                    }
                    format!("[{}]", key.value)
                }
                None => format!("[{}]", items.len()),
            };
            items.push(item);
            if items.len() as i64 == count {
                break;
            }
        }
        Ok(Some(items))
    }

    /// Ends the program and the debugger.
    pub fn stop(&self) {
        drop(self.request("disconnect", json!({ "terminateDebuggee": true })));
        let Some(child) = self.0.child.clone() else { return };
        let ended = self.0.ended.clone();
        thread::spawn(move || {
            for _ in 0..30 {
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
        let (out, sent) = mpsc::channel();
        let inner = Inner {
            out,
            waiting: Mutex::new(Some(HashMap::new())),
            next: AtomicI64::new(1),
            child: None,
            ended: Arc::default(),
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
            let _ = reply.send(match message["success"] == true {
                true => Ok(body),
                false => Err(anyhow!("{}", plain(message["message"].as_str().unwrap_or("unknown error")))),
            });
        }
        return;
    }
    let event = match message["event"].as_str().unwrap_or_default() {
        "initialized" => Event::Ready,
        "stopped" => Event::Stopped {
            thread: number(&body["threadId"]),
            reason: string(&body["reason"]),
            text: string(&body["text"]),
        },
        "output" => match body["category"].as_str() {
            Some("stdout" | "stderr") => Event::Output(string(&body["output"])),
            _ => return log::debug!("debugger: {}", string(&body["output"]).trim_end()),
        },
        "breakpoint" => Event::Breakpoint {
            id: number(&body["breakpoint"]["id"]),
            verified: body["breakpoint"]["verified"] == true,
        },
        "exited" => Event::Exited(number(&body["exitCode"])),
        _ => return,
    };
    let _ = events.unbounded_send(event);
}

/// An error in one line, without the compiler's place in the expression.
fn plain(error: &str) -> &str {
    let line = error.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("unknown error");
    line.strip_prefix("error: ").unwrap_or(line)
}

fn number(value: &Value) -> i64 {
    value.as_i64().unwrap_or(0)
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

#[derive(Clone, Copy)]
enum Collection {
    List,
    Hashed,
}

/// Whether the type is a collection whose insides are known.
fn collection(kind: &str) -> Option<Collection> {
    let name = kind.strip_prefix("System.Collections.Generic.")?;
    // `List<int>[]` and `List<int>.Enumerator` are something else.
    let (name, _) = name.strip_suffix('>')?.split_once('<')?;
    match name {
        "List" => Some(Collection::List),
        "Dictionary" | "HashSet" => Some(Collection::Hashed),
        _ => None,
    }
}

impl Collection {
    fn count(self, fields: &[Variable]) -> Option<i64> {
        let field = |name: &str| fields.iter().find(|f| f.name == name)?.value.parse::<i64>().ok();
        match self {
            Collection::List => field("_size"),
            Collection::Hashed => Some(field("_count")? - field("_freeCount").unwrap_or(0)),
        }
    }

    fn store(self, fields: &[Variable]) -> Option<&Variable> {
        let name = match self {
            Collection::List => "_items",
            Collection::Hashed => "_entries",
        };
        fields.iter().find(|field| field.name == name)
    }
}

/// Names methods as they are in the code, not as the compiler renames them.
fn frame_name(name: &str) -> String {
    static RULES: LazyLock<[(Regex, &str); 3]> = LazyLock::new(|| {
        [
            // async methods and iterators, local functions, lambdas
            (r"<([^.()]+)>d__\d+(?:<[^()]*>)?\.MoveNext\(.*\)$", "$1()"),
            (r"<[^.()]*>g__(\w+)\|[\d_]+", "$1"),
            (r"(?:<>c(?:__DisplayClass[\d_]+)?(?:<[^.()]*>)?\.)?<([^.()]*)>b__[\d_]+", "$1.AnonymousMethod"),
        ]
        .map(|(rule, to)| (Regex::new(rule).expect("a pattern"), to))
    });
    RULES.iter().fold(name.to_string(), |name, (rule, to)| rule.replace(&name, *to).into_owned())
}

// What to run

/// Asks MSBuild what `dotnet run` would start. The project has to be built.
pub fn target(project: &Path) -> Result<Launch> {
    let mut found = properties(project, None)?;
    if found["TargetFramework"] == "" {
        let several = string(&found["TargetFrameworks"]);
        let first = several.split(';').map(str::trim).find(|name| !name.is_empty());
        if let Some(first) = first {
            found = properties(project, Some(first))?;
        }
    }
    let settings = project.with_file_name("Properties").join("launchSettings.json");
    let settings = std::fs::read(settings).ok().and_then(|text| {
        let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
        serde_json::from_slice(text).inspect_err(|error| log::warn!("launchSettings.json: {error}")).ok()
    });
    let launch = read_target(&found, &settings.unwrap_or_default(), project)?;
    ensure!(
        launch.program == "dotnet" || Path::new(&launch.program).is_file(),
        "{} does not exist",
        launch.program
    );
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

fn read_target(found: &Value, settings: &Value, project: &Path) -> Result<Launch> {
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
    let mut launch = Launch { program, args, dir: project.parent().unwrap_or(project).into(), env: Vec::new() };
    let dir = string(&found["RunWorkingDirectory"]);
    if !dir.is_empty() {
        launch.dir = launch.dir.join(dir);
    }
    let profiles = settings["profiles"].as_object().into_iter().flatten();
    if let Some((name, profile)) = profiles.into_iter().find(|(_, p)| p["commandName"] == "Project") {
        launch.env.push(("DOTNET_LAUNCH_PROFILE".into(), name.clone()));
        if let Some(urls) = profile["applicationUrl"].as_str() {
            launch.env.push(("ASPNETCORE_URLS".into(), urls.into()));
        }
        let variables = profile["environmentVariables"].as_object().into_iter().flatten();
        launch.env.extend(variables.map(|(name, value)| (name.clone(), string(value))));
        launch.args.extend(split(&string(&profile["commandLineArgs"])));
    }
    Ok(launch)
}

/// Splits a command line: spaces part arguments, quotes hold them together.
fn split(line: &str) -> Vec<String> {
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

// The debugger's files

fn adapter(debugger: &Path) -> Command {
    const HOW: &str = "--interpreter=vscode";
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // It hands on the program's output as it comes, in the console's
        // encoding, so the console has to be set to UTF-8 first.
        let mut command = Command::new("cmd.exe");
        command.raw_arg(format!("/d /s /c \"chcp 65001 >nul & \"{}\" {HOW}\"", debugger.display()));
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = Command::new(debugger);
        command.arg(HOW);
        command
    }
}

/// Where the debugger is, if this version of it is installed.
pub fn installed() -> Option<PathBuf> {
    if let Some(debugger) = std::env::var_os("RIDERCRAFT_DEBUGGER") {
        return Some(debugger.into());
    }
    Some(inside(&home()?)).filter(|debugger| debugger.is_file())
}

fn home() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("RiderCraft").join("netcoredbg").join(VERSION))
}

fn inside(home: &Path) -> PathBuf {
    home.join("netcoredbg").join(format!("netcoredbg{}", std::env::consts::EXE_SUFFIX))
}

/// The download for this system, and its SHA-256.
fn package() -> Result<(&'static str, &'static str)> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => {
            ("win64.zip", "3c410a45fa502415203a94fcb88654af65bf8e3dac158a5527a722e7a6b9274a")
        }
        ("linux", "x86_64") => {
            ("linux-amd64.tar.gz", "080eb3b2d2152465f599d3b33d1ee6e747794e11cc0a3773ec689f5e5f2c5afa")
        }
        ("linux", "aarch64") => {
            ("linux-arm64.tar.gz", "065ff49badec8a695dbea2de6ab6a330c774a191e426a217ab8cc05250627ccb")
        }
        ("macos", "aarch64") => {
            ("osx-arm64.zip", "f4fa33b3ff874910cc184b4bb3b9c56d0abdf5c6521cee0b144d7c6e4a6e59ea")
        }
        (os, arch) => bail!("there is no debugger for {os} on {arch}"),
    })
}

/// Downloads the debugger from its GitHub release. A few MB.
pub fn install() -> Result<PathBuf> {
    let (package, hash) = package()?;
    let home = home().context("no folder for application data")?;
    // Unpacked beside its place and then moved there, so it is whole or absent.
    let work = home.with_file_name(format!("{VERSION}.{}", std::process::id()));
    let done = download(package, hash, &work).and_then(|()| {
        let _ = std::fs::remove_dir_all(&home);
        std::fs::rename(&work, &home).context("moving the debugger into place")
    });
    let _ = std::fs::remove_dir_all(&work);
    done?;
    let debugger = inside(&home);
    ensure!(debugger.is_file(), "the download holds no debugger");
    Ok(debugger)
}

fn download(package: &str, hash: &str, work: &Path) -> Result<()> {
    std::fs::create_dir_all(work)?;
    let archive = work.join(package);
    let url = format!("{RELEASES}/{VERSION}/netcoredbg-{package}");
    let from = ["-fsSL", "--proto", "=https", "--retry", "2", "--connect-timeout", "20", "-o"];
    run(tool("curl").args(from).arg(&archive).arg(url))?;
    let found = Sha256::digest(std::fs::read(&archive)?);
    let found: String = found.iter().map(|byte| format!("{byte:02x}")).collect();
    ensure!(found == hash, "the download is not the expected file");
    run(tool("tar").arg("-xf").arg(package).current_dir(work))?;
    std::fs::remove_file(&archive)?;
    Ok(())
}

/// The system's own: on Windows another `tar` may come first in the path, one
/// that cannot read zip files.
fn tool(name: &str) -> Command {
    match std::env::var_os("SystemRoot") {
        Some(root) if cfg!(windows) => {
            Command::new(Path::new(&root).join("System32").join(format!("{name}.exe")))
        }
        _ => Command::new(name),
    }
}

fn run(command: &mut Command) -> Result<()> {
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
    fn frames_are_named_as_in_the_code() {
        for (name, plain) in [
            ("Program.<<Main>$>d__0.MoveNext()", "Program.<Main>$()"),
            ("App.Shop.<Load>d__3.MoveNext()", "App.Shop.Load()"),
            ("Program.<<Main>$>g__Fail|0_2()", "Program.Fail()"),
            ("App.Shop.<>c__DisplayClass1_0.<Load>b__0(int x)", "App.Shop.Load.AnonymousMethod(int x)"),
            ("App.Shop.Load()", "App.Shop.Load()"),
        ] {
            assert_eq!(frame_name(name), plain);
        }
    }

    #[test]
    fn only_whole_collections_count_as_collections() {
        assert!(matches!(collection("System.Collections.Generic.List<int>"), Some(Collection::List)));
        assert!(matches!(
            collection("System.Collections.Generic.Dictionary<string, System.Collections.Generic.List<int>>"),
            Some(Collection::Hashed)
        ));
        assert!(collection("System.Collections.Generic.List<int>[]").is_none());
        assert!(collection("System.Collections.Generic.List<int>.Enumerator").is_none());
        assert!(collection("App.List<int>").is_none());
    }

    #[test]
    fn the_target_comes_from_msbuild_and_the_first_project_profile() {
        let settings = json!({ "profiles": {
            "IIS": { "commandName": "IISExpress", "commandLineArgs": "no" },
            "http": {
                "commandName": "Project",
                "commandLineArgs": "--urls \"a b\"",
                "applicationUrl": "http://localhost:5000",
                "environmentVariables": { "ASPNETCORE_ENVIRONMENT": "Development" },
            },
        }});
        let project = Path::new("Shop").join("Shop.csproj");
        let found = json!({ "RunCommand": "dotnet", "RunArguments": "exec \"/o p/Shop.dll\" -v", "TargetPath": "/o p/Shop.dll" });
        let launch = read_target(&found, &settings, &project).unwrap();
        assert_eq!(launch.program, "dotnet");
        assert_eq!(launch.args, ["/o p/Shop.dll", "-v", "--urls", "a b"]);
        assert_eq!(launch.dir, Path::new("Shop"));
        let env = |name: &str| launch.env.iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str());
        assert_eq!(env("ASPNETCORE_URLS"), Some("http://localhost:5000"));
        assert_eq!(env("ASPNETCORE_ENVIRONMENT"), Some("Development"));

        let found = json!({ "RunCommand": "/out/Shop.exe", "TargetPath": "/out/Shop.dll" });
        let launch = read_target(&found, &Value::Null, &project).unwrap();
        assert_eq!((launch.program.as_str(), launch.args.len(), launch.env.len()), ("/out/Shop.exe", 0, 0));
        assert!(read_target(&json!({}), &Value::Null, &project).is_err());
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

        let debugger = installed().map_or_else(install, Ok).unwrap();
        let launch = target(&project).unwrap();
        let (client, mut events) = Client::start(&debugger, &launch).unwrap();
        let mut output = String::new();
        block_on(async {
            let mut next = async |output: &mut String| loop {
                match events.next().await.expect("an event") {
                    Event::Output(text) => output.push_str(&text),
                    Event::Breakpoint { .. } => {}
                    event => return event,
                }
            };
            client.launch(&launch).await.unwrap();
            assert_eq!(next(&mut output).await, Event::Ready);
            let set = client.set_breakpoints(&program, &[(9, Some("i == 3".into()))]).await.unwrap();
            assert_eq!(set.len(), 1);
            client.begin();

            let Event::Stopped { thread, reason, .. } = next(&mut output).await else { panic!("no stop") };
            assert_eq!(reason, "breakpoint");
            let frames = client.frames(thread).await.unwrap();
            assert_eq!((frames[0].row, frames[0].path.as_deref()), (9, Some(&*program)));
            let locals = client.locals(frames[0].id).await.unwrap();
            let local = |name: &str| locals.iter().find(|v| v.name == name).unwrap();
            assert_eq!((local("i").value.as_str(), local("sum").value.as_str()), ("3", "3"));
            assert_eq!((local("names").value.as_str(), local("ages").value.as_str()), ("Count = 2", "Count = 1"));
            let items = client.children(local("names")).await.unwrap();
            let items: Vec<_> = items.iter().map(|v| (v.name.as_str(), v.value.as_str())).collect();
            assert_eq!(items, [("[0]", "\"ann\""), ("[1]", "\"bob\"")]);
            let ages = client.children(local("ages")).await.unwrap();
            assert_eq!(ages.len(), 1);
            assert_eq!((ages[0].name.as_str(), ages[0].value.as_str()), ("[\"bob\"]", "4"));
            assert_eq!(client.evaluate(frames[0].id, &ages[0].expression).await.unwrap().value, "4");
            assert_eq!(client.evaluate(frames[0].id, "sum * 2").await.unwrap().value, "6");
            let error = client.evaluate(frames[0].id, "nothing").await.unwrap_err().to_string();
            assert!(error.contains("nothing") && !error.contains('\n'), "{error}");

            client.set(local("sum"), "100").await.unwrap();
            client.set_breakpoints(&program, &[]).await.unwrap();
            client.go("next", thread).await.unwrap();
            assert!(matches!(next(&mut output).await, Event::Stopped { reason, .. } if reason == "step"));
            client.go("continue", thread).await.unwrap();
            let Event::Stopped { thread, reason, .. } = next(&mut output).await else { panic!("no stop") };
            assert_eq!(reason, "exception");
            assert_eq!(client.exception(thread).await.unwrap(), "System.InvalidOperationException: done for");
            client.stop();
            while next(&mut output).await != Event::Ended {}
        });
        assert!(output.contains("hallö2two wörds"), "{output}");
        assert!(output.contains("sum 107"), "{output}");
        drop(client);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
