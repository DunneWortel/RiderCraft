//! Talks to the debugger, which is this program in a process of its own, over
//! the Debug Adapter Protocol. Finds or downloads Microsoft's library that it
//! needs to get at a program's runtime.

use std::{
    collections::HashMap,
    io::{BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use futures::channel::{
    mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    oneshot,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::{dotnet, lsp};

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
    /// `shim` is what `installed` or `install` found.
    pub fn start(shim: &Path, launch: &Launch) -> Result<(Self, UnboundedReceiver<Event>)> {
        let mut command = Command::new(debugger()?);
        command.arg(SERVE).env(debugger::SHIM, shim);
        // The program inherits these.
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
            name: string(&frame["name"]),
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
        Ok(found)
    }

    pub async fn evaluate(&self, frame: i64, expression: &str) -> Result<Variable> {
        let ask = json!({ "expression": expression, "frameId": frame, "context": "watch" });
        let answer = self.request("evaluate", ask).await?;
        Ok(Variable {
            name: expression.into(),
            value: string(&answer["result"]),
            kind: string(&answer["type"]),
            expression: expression.into(),
            children: number(&answer["variablesReference"]),
            ..Variable::default()
        })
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

fn download(url: &str, hash: &str, to: &Path) -> Result<Vec<u8>> {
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
        let mut cargo = Command::new(env!("CARGO"));
        cargo.args(["build", "-q", "-p", "ridercraft-debugger"]).current_dir(env!("CARGO_MANIFEST_DIR"));
        assert!(cargo.status().unwrap().success());

        let shim = installed().map_or_else(install, Ok).unwrap();
        let launch = target(&project).unwrap();
        let (client, mut events) = Client::start(&shim, &launch).unwrap();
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
            let items: Vec<_> = items.iter().take(2).map(|v| (v.name.as_str(), v.value.as_str())).collect();
            assert_eq!(items, [("[0]", "\"ann\""), ("[1]", "\"bob\"")]);
            let ages = client.children(local("ages")).await.unwrap();
            assert_eq!((ages.len(), ages[1].name.as_str()), (2, "Raw View"));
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
