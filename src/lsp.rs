//! Talks to language servers, Microsoft's for C# and Razor, FsAutoComplete
//! for F# and clangd for C++: finds or installs them, starts them, and
//! carries JSON-RPC over their pipes.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc,
    },
    thread,
};

use anyhow::{Context as _, Result, anyhow};
use futures::channel::{
    mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    oneshot,
};
use serde_json::{Value, json};
use url::Url;

use crate::{clangd, dotnet, markup, tools::Tool};

const SERVER: Tool = Tool {
    package: "roslyn-language-server",
    version: "5.13.0-1.26514.10",
    file: if cfg!(windows) { "roslyn-language-server.exe" } else { "roslyn-language-server" },
};

const FSHARP: Tool = Tool {
    package: "fsautocomplete",
    version: "0.88.3",
    file: if cfg!(windows) { "fsautocomplete.exe" } else { "fsautocomplete" },
};

/// Formats F#. The server runs it.
const FANTOMAS: Tool = Tool {
    package: "fantomas",
    version: "8.1.4",
    file: if cfg!(windows) { "fantomas.exe" } else { "fantomas" },
};

/// A language that has a server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    /// Its server also answers for Razor.
    #[default]
    CSharp,
    FSharp,
    Cpp,
}

impl Language {
    pub fn name(self) -> &'static str {
        match self {
            Self::CSharp => "C#",
            Self::FSharp => "F#",
            Self::Cpp => "C++",
        }
    }

    /// The language of a file, and what servers call it.
    pub fn of(path: &Path) -> Option<(Self, &'static str)> {
        match path.extension()?.to_str()?.to_lowercase().as_str() {
            "cs" | "csx" => Some((Self::CSharp, "csharp")),
            "razor" | "cshtml" => Some((Self::CSharp, RAZOR)),
            "fs" | "fsi" | "fsx" => Some((Self::FSharp, "fsharp")),
            "cpp" | "cc" | "cxx" | "h" | "hh" | "hpp" | "hxx" | "inl" | "ipp" => Some((Self::Cpp, "cpp")),
            "c" => Some((Self::Cpp, "c")),
            _ => None,
        }
    }

    /// How much there is to download, once.
    pub fn size(self) -> &'static str {
        match self {
            Self::CSharp => "about 280 MB",
            Self::FSharp => "about 100 MB",
            Self::Cpp => "about 30 to 115 MB",
        }
    }

    /// Where the server is, if this version of it is installed.
    pub fn installed(self) -> Option<PathBuf> {
        let variable = match self {
            Self::CSharp => "RIDERCRAFT_CSHARP_SERVER",
            Self::FSharp => "RIDERCRAFT_FSHARP_SERVER",
            Self::Cpp => "RIDERCRAFT_CPP_SERVER",
        };
        std::env::var_os(variable).map(PathBuf::from).or_else(|| match self {
            Self::CSharp => SERVER.installed(),
            Self::FSharp => FSHARP.installed(),
            Self::Cpp => clangd::installed(),
        })
    }

    /// Downloads the server. Takes a while.
    pub fn install(self) -> Result<PathBuf> {
        match self {
            Self::CSharp => SERVER.install(),
            Self::FSharp => {
                let server = FSHARP.install()?;
                // Everything but formatting works without it.
                if let Err(error) = FANTOMAS.install() {
                    log::warn!("installing Fantomas: {error:#}");
                }
                Ok(server)
            }
            Self::Cpp => clangd::install(),
        }
    }
}

/// What the server calls Razor, components and pages.
pub const RAZOR: &str = "aspnetcorerazor";

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// The files of the project are being read, which can take minutes.
    Indexing,
    /// The solution's projects are loaded; answers are complete from here on.
    Loaded,
    /// What is wrong with a file was found out unasked.
    Checked(PathBuf),
    /// Earlier diagnostics and colors may be out of date.
    Refresh,
    Exited,
}

type Reply = oneshot::Sender<Result<Value>>;

/// A running server. It exits when the last clone is dropped, and when this
/// process ends however it ends, because its input closes.
#[derive(Clone)]
pub struct Client(Arc<Inner>);

struct Inner {
    language: Language,
    /// The HTML of Razor files, with other things in place of the C#.
    pages: Mutex<HashMap<String, String>>,
    /// What a server says is wrong, by file, if it does so unasked.
    found: Mutex<HashMap<PathBuf, Value>>,
    /// What the server last wanted to have changed.
    edit: Mutex<Value>,
    /// Does not know all files of the project yet.
    indexing: AtomicBool,
    out: mpsc::Sender<Value>,
    /// `None` once the server is gone.
    waiting: Mutex<Option<HashMap<i64, Reply>>>,
    next: AtomicI64,
    capabilities: OnceLock<Value>,
    /// Looks at all files of the solution, not only at the open ones.
    whole: AtomicBool,
}

impl Client {
    /// Starts the server and has it load a solution or project file. The one
    /// for F# only wants the projects, and the one for C++ the folder that
    /// says how each file is compiled.
    pub async fn start(
        language: Language,
        server: &Path,
        target: &Path,
        projects: &[PathBuf],
    ) -> Result<(Self, UnboundedReceiver<Event>)> {
        let mut command = Command::new(server);
        match language {
            Language::CSharp => {
                command.args(["--stdio", "--logLevel", "Warning"]);
            }
            Language::FSharp => {
                command.arg("--adaptive-lsp-server-enabled");
                if let Some(folder) = FANTOMAS.installed().as_deref().and_then(Path::parent) {
                    let known = std::env::var_os("PATH").unwrap_or_default();
                    let all = std::iter::once(folder.to_path_buf()).chain(std::env::split_paths(&known));
                    command.env("PATH", std::env::join_paths(all)?);
                }
            }
            Language::Cpp => {
                // ponytail: half of the processor, as each file of Unreal
                // takes about 1 GB to read. Go by free memory if that hurts.
                let threads = thread::available_parallelism().map_or(2, |count| (count.get() / 2).clamp(1, 8));
                command.arg(format!("--compile-commands-dir={}", target.display())).arg(format!("-j={threads}"));
                command.args(["--header-insertion=never", "--fallback-style=none", "--log=error"]);
            }
        }
        command
            .env("DOTNET_CLI_UI_LANGUAGE", "en")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = dotnet::hidden(&mut command)
            .spawn()
            .with_context(|| format!("starting the {} server", language.name()))?;
        let mut input = child.stdin.take().context("no stdin")?;
        let output = child.stdout.take().context("no stdout")?;

        // Writes happen on a thread so a full pipe never blocks the window.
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
        let client = Self::new(language, out);
        let (events, received) = unbounded();
        let inner = Arc::downgrade(&client.0);
        let started = events.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(output);
            while let Ok(Some(message)) = read_message(&mut reader) {
                receive(message, &inner, &events);
            }
            if let Some(inner) = inner.upgrade() {
                inner.waiting.lock().unwrap().take();
            }
            let _ = events.unbounded_send(Event::Exited);
            let _ = child.wait();
        });

        let folder = uri(target.parent().unwrap_or(target))?;
        let hello = client
            .request(
                "initialize",
                json!({
                    "processId": std::process::id(),
                    "locale": "en",
                    "rootUri": folder,
                    "initializationOptions": { "AutomaticWorkspaceInit": false },
                    "capabilities": {
                        "general": { "positionEncodings": ["utf-16"] },
                        "window": { "workDoneProgress": language == Language::Cpp },
                        "textDocument": {
                            "completion": {
                                "completionItem": {
                                    "labelDetailsSupport": true,
                                    "resolveSupport": { "properties": ["textEdit", "additionalTextEdits"] },
                                },
                                "completionItemKind": { "valueSet": crate::kinds::known() },
                                "completionList": { "itemDefaults": ["editRange", "data"] },
                            },
                            "hover": { "contentFormat": ["markdown"] },
                            "signatureHelp": { "signatureInformation": {
                                "documentationFormat": ["markdown", "plaintext"],
                                "parameterInformation": { "labelOffsetSupport": true },
                                "activeParameterSupport": true,
                            }},
                            "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                            "callHierarchy": {},
                            "typeHierarchy": {},
                            "codeAction": {
                                "codeActionLiteralSupport": { "codeActionKind": { "valueSet": ["quickfix", "refactor"] } },
                                "resolveSupport": { "properties": ["edit"] },
                                "dataSupport": true,
                            },
                            "publishDiagnostics": {},
                            "diagnostic": {},
                            "inlayHint": {},
                            "semanticTokens": {
                                "requests": { "range": true },
                                "tokenTypes": [],
                                "tokenModifiers": [],
                                "formats": ["relative"],
                            },
                        },
                        "workspace": {
                            "configuration": true,
                            "workspaceFolders": true,
                            "workspaceEdit": { "documentChanges": true, "resourceOperations": ["create", "rename", "delete"] },
                            "diagnostics": { "refreshSupport": true },
                            "semanticTokens": { "refreshSupport": true },
                            "inlayHint": { "refreshSupport": true },
                        },
                    },
                }),
            )
            .await?;
        let _ = client.0.capabilities.set(hello["capabilities"].clone());
        client.notify("initialized", json!({}));
        // Not part of LSP: each server's own way to say what to load.
        if language == Language::Cpp {
            let _ = started.unbounded_send(Event::Loaded);
        } else if language == Language::FSharp {
            let projects = projects.iter().map(|path| Ok(json!({ "uri": uri(path)? }))).collect::<Result<Vec<_>>>()?;
            // Answered once all are loaded, which also comes as a message.
            drop(client.request("fsharp/workspaceLoad", json!({ "textDocuments": projects })));
        } else if target.extension().is_some_and(|e| e == "sln" || e == "slnx") {
            client.notify("solution/open", json!({ "solution": uri(target)? }));
        } else {
            client.notify("project/open", json!({ "projects": [uri(target)?] }));
        }
        Ok((client, received))
    }

    fn new(language: Language, out: mpsc::Sender<Value>) -> Self {
        Self(Arc::new(Inner {
            language,
            pages: Mutex::default(),
            found: Mutex::default(),
            edit: Mutex::default(),
            indexing: AtomicBool::new(false),
            out,
            waiting: Mutex::new(Some(HashMap::new())),
            next: AtomicI64::new(1),
            whole: AtomicBool::new(false),
            capabilities: OnceLock::new(),
        }))
    }

    pub fn language(&self) -> Language {
        self.0.language
    }

    /// What the server last said is wrong with a file, if it says so unasked.
    pub fn found(&self, path: &Path) -> Value {
        self.0.found.lock().unwrap().get(path).cloned().unwrap_or_else(|| json!([]))
    }

    /// The change that a command of the server asked for, once.
    pub fn take_edit(&self) -> Value {
        self.0.edit.lock().unwrap().take()
    }

    /// Whether the server may miss places in files that are not open.
    pub fn indexing(&self) -> bool {
        self.0.indexing.load(Ordering::Relaxed)
    }

    /// Sends right away; the answer comes through the returned future.
    pub fn request(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value>> + use<> {
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        // Without a table to wait in, `reply` drops and the answer is an error.
        if let Some(waiting) = self.0.waiting.lock().unwrap().as_mut() {
            waiting.insert(id, reply);
        }
        self.send(json!({ "id": id, "method": method, "params": params }));
        let name = self.0.language.name();
        async move { answer.await.map_err(|_| anyhow!("the {name} server is not running"))? }
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.send(json!({ "method": method, "params": params }));
    }

    /// Has the server look at the whole solution, or only at the open files.
    pub fn cover_solution(&self, on: bool) {
        if self.0.whole.swap(on, Ordering::Relaxed) != on {
            // It then asks for its settings again.
            self.notify("workspace/didChangeConfiguration", json!({ "settings": null }));
        }
    }

    /// The names behind the numbers in semantic tokens.
    pub fn token_types(&self) -> Vec<String> {
        let types = self.0.capabilities.get().map(|c| &c["semanticTokensProvider"]["legend"]["tokenTypes"]);
        let names = types.and_then(Value::as_array).into_iter().flatten();
        names.map(|name| name.as_str().unwrap_or_default().to_string()).collect()
    }

    fn send(&self, mut message: Value) {
        message["jsonrpc"] = "2.0".into();
        let _ = self.0.out.send(message);
    }
}

/// For tests that take the server's place.
#[cfg(test)]
impl Client {
    pub fn fake() -> (Self, mpsc::Receiver<Value>) {
        Self::fake_for(Language::CSharp)
    }

    pub fn fake_for(language: Language) -> (Self, mpsc::Receiver<Value>) {
        let (out, sent) = mpsc::channel();
        (Self::new(language, out), sent)
    }

    /// Has the server say something by itself.
    pub fn tell(&self, message: Value) {
        receive(message, &Arc::downgrade(&self.0), &unbounded().0);
    }

    pub fn answer(&self, id: &Value, result: Value) {
        receive(json!({ "id": id, "result": result }), &Arc::downgrade(&self.0), &unbounded().0);
    }
}

fn receive(message: Value, inner: &Weak<Inner>, events: &UnboundedSender<Event>) {
    let Some(inner) = inner.upgrade() else { return };
    let Some(method) = message["method"].as_str() else {
        let reply = message["id"]
            .as_i64()
            .and_then(|id| inner.waiting.lock().unwrap().as_mut()?.remove(&id));
        if let Some(reply) = reply {
            let _ = reply.send(match message.get("error") {
                Some(error) => Err(anyhow!("{}", error["message"].as_str().unwrap_or("unknown error"))),
                None => Ok(message["result"].clone()),
            });
        }
        return;
    };
    match method {
        "workspace/projectInitializationComplete" => {
            let _ = events.unbounded_send(Event::Loaded);
        }
        "workspace/diagnostic/refresh"
        | "workspace/semanticTokens/refresh"
        | "workspace/inlayHint/refresh" => {
            let _ = events.unbounded_send(Event::Refresh);
        }
        "fsharp/notifyWorkspace" => {
            let content = message["params"]["content"].as_str().unwrap_or_default();
            let content: Value = serde_json::from_str(content).unwrap_or_default();
            if content["Kind"] == "workspaceLoad" && content["Data"]["Status"] == "finished" {
                let _ = events.unbounded_send(Event::Loaded);
            }
        }
        "textDocument/publishDiagnostics" => {
            if let Some(path) = message["params"]["uri"].as_str().and_then(path) {
                inner.found.lock().unwrap().insert(path.clone(), message["params"]["diagnostics"].clone());
                let _ = events.unbounded_send(Event::Checked(path));
            }
        }
        "$/progress" if message["params"]["token"] == "backgroundIndexProgress" => {
            let now = match message["params"]["value"]["kind"].as_str() {
                Some("begin") => Some((true, Event::Indexing)),
                Some("end") => Some((false, Event::Loaded)),
                _ => None,
            };
            if let Some((on, event)) = now {
                inner.indexing.store(on, Ordering::Relaxed);
                let _ = events.unbounded_send(event);
            }
        }
        "workspace/applyEdit" => *inner.edit.lock().unwrap() = message["params"]["edit"].clone(),
        "razor/updateHtml" => {
            let of = message["params"]["textDocument"]["uri"].as_str().unwrap_or_default();
            let text = message["params"]["text"].as_str().unwrap_or_default();
            inner.pages.lock().unwrap().insert(of.into(), text.into());
        }
        "window/logMessage" => log::debug!("{} server: {}", inner.language.name(), message["params"]["message"]),
        _ => {}
    }
    if let Some(id) = message.get("id") {
        let params = &message["params"];
        let result = match method {
            // Null means "use your default", one per setting asked for.
            "workspace/configuration" => {
                let whole = inner.whole.load(Ordering::Relaxed);
                params["items"].as_array().into_iter().flatten().map(|item| setting(item, whole)).collect()
            }
            // The server for Razor leaves its HTML to the editor.
            "textDocument/completion" => {
                let pages = inner.pages.lock().unwrap();
                let page = params["textDocument"]["uri"].as_str().and_then(|uri| pages.get(uri));
                let at = serde_json::from_value(params["request"]["position"].clone());
                page.zip(at.ok()).map_or(Value::Null, |(page, at)| markup::html_items(page, at))
            }
            "textDocument/formatting" => json!([]),
            "workspace/applyEdit" => json!({ "applied": true }),
            _ => Value::Null,
        };
        Client(inner).send(json!({ "id": id, "result": result }));
    }
}

/// The settings for hints in code that are on.
const HINTS: [&str; 6] = [
    "dotnet_enable_inlay_hints_for_parameters",
    "dotnet_enable_inlay_hints_for_literal_parameters",
    "dotnet_enable_inlay_hints_for_object_creation_parameters",
    "dotnet_enable_inlay_hints_for_other_parameters",
    "csharp_enable_inlay_hints_for_types",
    "csharp_enable_inlay_hints_for_implicit_variable_types",
];

/// What the server asks about one setting: names beside arguments, and types
/// beside what is declared with `var`. `whole` has it check all files.
fn setting(item: &Value, whole: bool) -> Value {
    let name = item["section"].as_str().unwrap_or_default();
    log::debug!("C# server asks for {name}");
    if whole && name.ends_with("diagnostics_scope") {
        return "fullSolution".into();
    }
    match name.split_once("|inlay_hints.") {
        Some((_, name)) => HINTS.contains(&name).into(),
        None => Value::Null,
    }
}

/// `None` at the end of the stream.
pub fn read_message(reader: &mut impl BufRead) -> Result<Option<Value>> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        match line.trim_end().split_once(':') {
            Some((name, value)) if name.eq_ignore_ascii_case("content-length") => {
                length = Some(value.trim().parse()?);
            }
            Some(_) => {}
            None => break,
        }
    }
    let mut body = vec![0; length.context("a message without a length")?];
    reader.read_exact(&mut body)?;
    // The debugger passes on whatever bytes a program prints.
    Ok(Some(serde_json::from_str(&String::from_utf8_lossy(&body))?))
}

pub fn uri(path: &Path) -> Result<String> {
    Ok(Url::from_file_path(path).map_err(|()| anyhow!("{} is not absolute", path.display()))?.into())
}

/// The file behind a URI, spelled as the rest of the app spells paths.
pub fn path(uri: &str) -> Option<PathBuf> {
    let path = Url::parse(uri).ok()?.to_file_path().ok()?;
    // Roslyn answers with a lower-case drive letter.
    let text = path.to_str()?;
    match text.as_bytes() {
        [drive, b':', ..] => Some(format!("{}{}", drive.to_ascii_uppercase() as char, &text[1..]).into()),
        _ => Some(path),
    }
}


#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn reads_messages_until_the_end() {
        let mut stream: &[u8] =
            b"Content-Length: 8\r\nContent-Type: x\r\n\r\n{\"id\":1}Content-Length: 2\r\n\r\n{}";
        assert_eq!(read_message(&mut stream).unwrap(), Some(json!({ "id": 1 })));
        assert_eq!(read_message(&mut stream).unwrap(), Some(json!({})));
        assert_eq!(read_message(&mut stream).unwrap(), None);
    }

    #[test]
    fn paths_survive_the_servers_spelling() {
        #[cfg(windows)]
        let (file, theirs) = (r"C:\a b\ö.cs", "file:///c%3A/a%20b/%C3%B6.cs");
        #[cfg(unix)]
        let (file, theirs) = ("/a b/ö.cs", "file:///a%20b/%C3%B6.cs");
        assert_eq!(path(theirs).unwrap(), Path::new(file));
        assert_eq!(path(&uri(Path::new(file)).unwrap()).unwrap(), Path::new(file));
    }

    /// Builds what the servers want to know about a project in a new folder.
    pub(crate) fn restored(name: &str, project: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ridercraft-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in files {
            std::fs::write(dir.join(file), text).unwrap();
        }
        let done = std::process::Command::new("dotnet").arg("restore").arg(dir.join(project)).output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stdout));
        dir
    }

    #[test]
    #[ignore = "needs .NET and the F# server"]
    fn answers_about_fsharp() {
        use crate::csharp::{self, Buffer};
        use futures::StreamExt as _;
        let project = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net11.0</TargetFramework></PropertyGroup>
            <ItemGroup><Compile Include="Calc.fs" /></ItemGroup></Project>"#;
        let code = "module Calc\n\nlet add (a: int) (b: int) = a + b\nlet sum = add 1 2\nlet bad : int = \"x\"\nlet unused = StringBuilder()\n";
        let dir = restored("fsharp", "App.fsproj", &[("App.fsproj", project), ("Calc.fs", code)]);
        let path = dir.join("Calc.fs");
        futures::executor::block_on(async {
            if FANTOMAS.installed().is_none() {
                Language::FSharp.install().unwrap();
            }
            let server = Language::FSharp.installed().unwrap();
            let project = dir.join("App.fsproj");
            let (client, mut events) = Client::start(Language::FSharp, &server, &project, &[project.clone()]).await.unwrap();
            while events.next().await.expect("the server runs") != Event::Loaded {}
            let text = ropey::Rope::from_str(code);
            let buffer = Buffer::open(client.clone(), uri(&path).unwrap(), &text);
            let mut found = Vec::new();
            while found.len() < 2 {
                while events.next().await.expect("the server runs") != Event::Checked(path.clone()) {}
                found = buffer.diagnostics(&text).await.unwrap();
            }
            assert!(found.iter().any(|one| one.range.start.line == 4), "{found:?}");
            let at = code.find("add").unwrap();
            let used = buffer.usages(&text, at).await.unwrap();
            assert_eq!(used.iter().map(|place| place.range.start.line).collect::<Vec<_>>(), [3]);
            let files = buffer.rename(&text, at, "plus").await.unwrap().unwrap().files;
            assert_eq!(csharp::apply(code, &csharp::changes(&text, &files[0].1).unwrap()), code.replace("add", "plus"));
            let at = code.find("StringBuilder").unwrap();
            let fixes = buffer.fixes(&text, at..at).await.unwrap();
            let titles: Vec<_> = fixes.iter().map(|fix| fix["title"].as_str().unwrap()).collect();
            let named = titles.iter().position(|title| *title == "Replace with 'string'");
            let named = named.unwrap_or_else(|| panic!("{titles:?}"));
            let edits = buffer.fix(&text, fixes[named].clone()).await.unwrap().unwrap();
            let after = csharp::apply(code, &csharp::changes(&text, &edits.files[0].1).unwrap());
            assert_eq!(after, code.replace("StringBuilder", "string"));
            let untidy = ropey::Rope::from_str(&code.replace("a + b", "a+b"));
            let edits = buffer.format(&untidy).await.unwrap();
            let after = csharp::apply(&untidy.to_string(), &csharp::changes(&untidy, &edits).unwrap());
            assert!(after.contains("= a + b\n") && !after.contains('\r'), "{after:?}");
            let _ = buffer.members(&text).await;
            let members = buffer.members(&text).await.unwrap();
            let (members, _) = crate::search::members(&members, &path, lsp_types::Position::new(3, 5));
            let names: Vec<_> = members.iter().map(|member| member.name.to_string()).collect();
            assert!(names.iter().any(|name| name == "add") && names.iter().any(|name| name == "sum"), "{names:?}");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `RIDERCRAFT_UNREAL` is the folder of an installed engine, as in
    /// `C:\Program Files\Epic Games\UE_5.8`. Takes a few minutes.
    #[test]
    #[ignore = "needs Unreal Engine 5 and the C++ server"]
    fn answers_about_unreal() {
        use crate::{csharp::Buffer, unreal};
        use futures::StreamExt as _;
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for entry in std::fs::read_dir(from).unwrap().flatten() {
                let to = to.join(entry.file_name());
                if entry.path().is_dir() { copy(&entry.path(), &to) } else { std::fs::copy(entry.path(), to).map(|_| ()).unwrap() }
            }
        }
        let engine = std::env::var("RIDERCRAFT_UNREAL").expect("RIDERCRAFT_UNREAL is set");
        let dir = std::env::temp_dir().join(format!("ridercraft-cpp-{}", std::process::id()));
        let template = Path::new(&engine).join("Templates/TP_FirstPerson");
        copy(&template.join("Source"), &dir.join("Source"));
        let project = dir.join("TP_FirstPerson.uproject");
        let mut text: Value = serde_json::from_slice(&std::fs::read(template.join("TP_FirstPerson.uproject")).unwrap()).unwrap();
        text["EngineAssociation"] = engine.as_str().into();
        std::fs::write(&project, text.to_string()).unwrap();
        let database = dir.join("database");
        unreal::write_database(&project, &database).unwrap();

        let path = dir.join("Source/TP_FirstPerson/TP_FirstPersonCharacter.cpp");
        let code = std::fs::read_to_string(&path).unwrap().replace('\r', "");
        futures::executor::block_on(async {
            let server = Language::Cpp.installed().map_or_else(|| Language::Cpp.install(), Ok).unwrap();
            let (client, mut events) = Client::start(Language::Cpp, &server, &database, &[]).await.unwrap();
            assert_eq!(events.next().await, Some(Event::Loaded));
            let text = ropey::Rope::from_str(&code);
            let buffer = Buffer::open(client.clone(), uri(&path).unwrap(), &text);
            while events.next().await.expect("the server runs") != Event::Indexing {}
            let at = |word: &str| code.find(word).unwrap_or_else(|| panic!("no {word}"));
            assert!(buffer.rename(&text, at("DoAim"), "DoLook").await.is_err());
            while events.next().await.expect("the server runs") != Event::Loaded {}

            assert_eq!(buffer.diagnostics(&text).await.unwrap(), []);
            let place = at("DoAim");
            assert_eq!(buffer.rename_target(&text, place).await.unwrap(), Some(place..place + 5));
            let files = buffer.rename(&text, place, "DoLook").await.unwrap().unwrap().files;
            let names: Vec<_> = files.iter().map(|(path, _)| path.file_name().unwrap().to_str().unwrap()).collect();
            assert!(names.contains(&"TP_FirstPersonCharacter.h") && !names.iter().any(|name| name.contains(".gen")), "{names:?}");
            // The engine's own.
            assert_eq!(buffer.rename_target(&text, at("GetCapsuleComponent")).await.unwrap(), None);
            let used = buffer.usages(&text, place).await.unwrap();
            assert!(!used.is_empty() && used.iter().all(|one| !one.uri.as_str().contains("Intermediate")), "{used:?}");
            let help = buffer.signatures(&text, at("InitCapsuleSize(") + 16).await.unwrap().unwrap();
            assert_eq!(&help.list[0].label[help.list[0].parameters[1].range.clone()], "float InHalfHeight");

            // One that is a command.
            let call = at("GetController()");
            let fixes = buffer.fixes(&text, call..call + 15).await.unwrap();
            let fix = fixes.iter().find(|fix| fix["edit"].is_null()).unwrap_or_else(|| panic!("{fixes:?}")).clone();
            assert!(buffer.fix(&text, fix).await.unwrap().is_some());

            let wrong = ropey::Rope::from_str(&code.replacen("DoAim(", "DoNothing(", 1));
            buffer.sync(&wrong);
            let mut found = Vec::new();
            while found.is_empty() {
                while events.next().await.expect("the server runs") != Event::Checked(path.clone()) {}
                found = buffer.diagnostics(&wrong).await.unwrap();
            }
            assert!(found[0].message.contains("DoNothing"), "{found:?}");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "needs .NET and the C# server"]
    fn answers_about_razor() {
        use crate::csharp::Buffer;
        use futures::StreamExt as _;
        let project = r#"<Project Sdk="Microsoft.NET.Sdk.Web"><PropertyGroup><TargetFramework>net11.0</TargetFramework></PropertyGroup></Project>"#;
        let page = "@using Microsoft.AspNetCore.Components.Web\n<Card />\n<p @onclick=\"Add\">@count</p>\n@code { int count; void Add() => count += missing; }\n";
        let files = [("App.csproj", project), ("Program.cs", "return;\n"), ("Page.razor", page), ("Card.razor", "<b>Card</b>\n")];
        let dir = restored("razor", "App.csproj", &files);
        let path = dir.join("Page.razor");
        futures::executor::block_on(async {
            let server = Language::CSharp.installed().expect("the server is installed");
            let project = dir.join("App.csproj");
            let (client, mut events) = Client::start(Language::CSharp, &server, &project, &[]).await.unwrap();
            while events.next().await.expect("the server runs") != Event::Loaded {}
            let text = ropey::Rope::from_str(page);
            let buffer = Buffer::open(client.clone(), uri(&path).unwrap(), &text);
            let used = buffer.usages(&text, page.find("count;").unwrap()).await.unwrap();
            assert_eq!(used.len(), 2, "{used:?}");
            let found = buffer.diagnostics(&text).await.unwrap();
            assert!(found.iter().any(|one| one.message.contains("missing")), "{found:?}");
            let ask = json!({ "textDocument": { "uri": uri(&path).unwrap() }, "position": { "line": 1, "character": 1 },
                "context": { "triggerKind": 2, "triggerCharacter": "<" } });
            let answer = client.request("textDocument/completion", ask).await.unwrap();
            let names: Vec<_> = answer["items"].as_array().unwrap().iter().map(|one| one["label"].as_str().unwrap()).collect();
            assert!(names.contains(&"Card") && names.contains(&"div"), "{names:?}");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "needs .NET and the C# server"]
    fn offers_with_kinds() {
        use crate::{icons, kinds};
        use futures::StreamExt as _;
        let project = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net11.0</TargetFramework></PropertyGroup></Project>"#;
        let code = "namespace Zoo;\ndelegate void ZDelegate(); struct ZStruct { } interface ZInterface { } enum ZEnum { ZOne }\nstatic class ZClass { public static void ZLater(this ZDelegate zMe) { } }\nclass Z<ZGeneric> { int zField; const int ZConst = 1; event ZDelegate ZEvent; int ZProperty => 1;\nvoid ZMethod(int zParameter) { int zLocal = 1; ZDelegate zCall = null;\n  \n  ZEnum.;\n  zCall.;\n } }\n";
        let dir = restored("kinds", "App.csproj", &[("App.csproj", project), ("Zoo.cs", code)]);
        let path = uri(&dir.join("Zoo.cs")).unwrap();
        futures::executor::block_on(async {
            let server = Language::CSharp.installed().expect("the server is installed");
            let project = dir.join("App.csproj");
            let (client, mut events) = Client::start(Language::CSharp, &server, &project, &[]).await.unwrap();
            while events.next().await.expect("the server runs") != Event::Loaded {}
            let _buffer = crate::csharp::Buffer::open(client.clone(), path.clone(), &ropey::Rope::from_str(code));
            let mut drawn = std::collections::HashMap::new();
            for (line, character) in [(5, 2), (6, 8), (7, 8)] {
                let ask = json!({ "textDocument": { "uri": path }, "position": { "line": line, "character": character },
                    "context": { "triggerKind": 1 } });
                let answer = client.request("textDocument/completion", ask).await.unwrap();
                for item in answer["items"].as_array().unwrap_or_else(|| panic!("{line}: {answer}")) {
                    drawn.insert(item["label"].as_str().unwrap().to_string(), (kinds::offered(kinds::read(item)), item["kind"].clone()));
                }
            }
            let expected = [
                ("ZDelegate", icons::DELEGATE), ("ZStruct", icons::STRUCT), ("ZInterface", icons::INTERFACE),
                ("ZEnum", icons::ENUM), ("ZOne", icons::ENUM_MEMBER), ("ZClass", icons::TYPE),
                ("ZGeneric", icons::TYPE_PARAMETER), ("zField", icons::FIELD), ("ZConst", icons::CONSTANT),
                ("ZEvent", icons::EVENT), ("ZProperty", icons::PROPERTY), ("ZMethod", icons::METHOD),
                ("ZLater", icons::METHOD), ("zLocal", icons::LOCAL), ("System", icons::NAMESPACE), ("while", icons::KEYWORD),
            ];
            let wrong = expected.iter().filter(|(name, icon)| drawn.get(*name).is_none_or(|(drawn, _)| drawn != icon));
            let wrong: Vec<_> = wrong.map(|(name, _)| (name, drawn.get(*name).map(|(_, kind)| kind))).collect();
            assert!(wrong.is_empty(), "{wrong:?}");
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Needs .NET and the installed server: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn answers_about_a_real_project() {
        let dir = std::env::temp_dir().join(format!("ridercraft-lsp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let project = dir.join("App.csproj");
        let text = r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup>
            <TargetFramework>net11.0</TargetFramework></PropertyGroup></Project>"#;
        std::fs::write(&project, text).unwrap();
        let code = "namespace N;\nclass Greeter { public string GreetAll(int x) => \"\"; int count; int Size { get; } }\nenum Color { Red }\n";
        std::fs::write(dir.join("Greeter.cs"), code).unwrap();
        let using = "namespace N;\nclass Use {Greeter  g = new Greeter(); }\n";
        std::fs::write(dir.join("Use.cs"), using).unwrap();
        let bad = "namespace N;\nclass Bad { void M() { var l = new StringBuilder(); int unused = 1; } }\nclass Impl : System.IDisposable { }\n";
        std::fs::write(dir.join("Bad.cs"), bad).unwrap();
        let call = "class Call {\n/// <summary>Adds.</summary>\n/// <param name=\"a\">The first.</param>\nint Add(int a, params int[] b) => Add(1, 2, 3); int L = \"x\".Substring(1, 2).Length; }\n";
        std::fs::write(dir.join("Call.cs"), call).unwrap();
        let shape = "namespace N;\ninterface IShape { int Area(); }\nclass Dot : IShape { public int Area() => 0; }\nclass Box<T> : IShape { public int Area() => 1; }\n";
        std::fs::write(dir.join("Shape.cs"), shape).unwrap();
        futures::executor::block_on(async {
            use crate::csharp::{self, Buffer};
            use futures::StreamExt as _;
            let server = Language::CSharp.installed().expect("the server is installed");
            let (client, mut events) = Client::start(Language::CSharp, &server, &project, &[]).await.unwrap();
            while events.next().await.expect("the server runs") != Event::Loaded {}
            let answer = client.request("workspace/symbol", json!({ "query": "Gree" })).await.unwrap();
            let found = crate::search::symbols(&answer);
            let names: Vec<_> = found.iter().map(|hit| hit.name.as_ref()).collect();
            assert_eq!(names, ["Greeter", "GreetAll"]);
            assert_eq!(found[1].path, dir.join("Greeter.cs"));
            assert_eq!(found[1].at, Some(lsp_types::Position::new(1, 30)));

            // `Greeter` is declared in one file and used in this one.
            let path = dir.join("Use.cs");
            let text = ropey::Rope::from_str(using);
            let buffer = Buffer::open(client.clone(), uri(&path).unwrap(), &text);
            let at = using.find("Greeter").unwrap();
            let used = buffer.usages(&text, at).await.unwrap();
            assert_eq!(used.len(), 2);
            assert!(used.iter().all(|place| super::path(place.uri.as_str()).as_ref() == Some(&path)));
            assert_eq!(buffer.rename_target(&text, at).await.unwrap(), Some(at..at + 7));
            assert_eq!(buffer.rename_target(&text, 0).await.unwrap(), None);
            assert!(buffer.rename(&text, at, "1 bad").await.unwrap().is_none());

            let files = buffer.rename(&text, at, "Greeters").await.unwrap().unwrap().files;
            let after = |name: &str, text: &str| {
                let (_, edits) = files.iter().find(|(path, _)| *path == dir.join(name)).unwrap();
                csharp::apply(text, &csharp::changes(&ropey::Rope::from_str(text), edits).unwrap())
            };
            assert_eq!(files.len(), 2);
            assert_eq!(after("Greeter.cs", code), code.replace("Greeter ", "Greeters "));
            assert_eq!(after("Use.cs", using), using.replace("Greeter", "Greeters"));

            // What a rename breaks shows when the files have their new texts
            // for a moment, one of them not open otherwise.
            let old = ropey::Rope::from_str(code);
            let passing = Buffer::open(client.clone(), uri(&dir.join("Greeter.cs")).unwrap(), &old);
            let before = (passing.diagnostics(&old), buffer.diagnostics(&text));
            let new = ropey::Rope::from_str(&code.replace("Greeter ", "Color "));
            let used = ropey::Rope::from_str(&using.replace("Greeter", "Color"));
            passing.sync(&new);
            buffer.sync(&used);
            let after = (passing.diagnostics(&new), buffer.diagnostics(&used));
            passing.sync(&old);
            buffer.sync(&text);
            passing.close();
            let errors = |found: Vec<lsp_types::Diagnostic>| {
                let errors = found.into_iter().filter(|one| one.severity == Some(lsp_types::DiagnosticSeverity::ERROR));
                errors.map(|one| one.message).collect::<Vec<_>>()
            };
            assert_eq!(errors(before.0.await.unwrap()), [""; 0]);
            assert_eq!(errors(before.1.await.unwrap()), [""; 0]);
            let found = [errors(after.0.await.unwrap()), errors(after.1.await.unwrap())].concat();
            assert!(found.iter().any(|message| message.contains("already contains a definition for 'Color'")), "{found:?}");
            assert_eq!(errors(buffer.diagnostics(&text).await.unwrap()), [""; 0]);

            let other = using.rfind("Greeter").unwrap();
            let same: Vec<_> = buffer.same(&text, at).await.unwrap().into_iter().map(|(place, _)| place).collect();
            assert_eq!(same, [at..at + 7, other..other + 7]);

            let edits = buffer.format(&text).await.unwrap();
            let neat = csharp::apply(using, &csharp::changes(&text, &edits).unwrap());
            // The server also wants an empty line below the namespace.
            assert_eq!(neat, "namespace N;\n\nclass Use { Greeter g = new Greeter(); }\n");

            let path = dir.join("Call.cs");
            let text = ropey::Rope::from_str(call);
            let buffer = Buffer::open(client.clone(), uri(&path).unwrap(), &text);
            let signatures = async |after: &str| {
                buffer.signatures(&text, call.find(after).unwrap() + after.len()).await.unwrap()
            };
            let found = signatures("Add(1, 2, 3").await.unwrap();
            let add = &found.list[0];
            assert_eq!((add.label.as_str(), add.about.as_str()), ("int Call.Add(int a, params int[] b)", "Adds."));
            assert_eq!(&add.label[add.parameter(found.parameter).unwrap().range.clone()], "b");
            assert_eq!(add.parameters[0].about, "The first.");
            let found = signatures("Substring(1, ").await.unwrap();
            assert_eq!((found.list.len(), found.selected, found.parameter), (2, 1, 1));
            assert_eq!(found.list[0].parameter(1), None);
            assert_eq!(signatures("class ").await, None);

            let path = dir.join("Shape.cs");
            let text = ropey::Rope::from_str(shape);
            let buffer = Buffer::open(client.clone(), uri(&path).unwrap(), &text);
            let found = buffer.implementations(&text, shape.find("Area").unwrap()).await.unwrap();
            let lines: Vec<_> = found.iter().map(|place| csharp::line_of(&text, place.range)).collect();
            let names: Vec<_> = lines.iter().map(|(line, hit)| &line[hit.clone()]).collect();
            assert_eq!(names, ["Area", "Area"]);
            let answer = buffer.members(&text).await.unwrap();
            let (members, at) = crate::search::members(&answer, &path, lsp_types::Position::new(2, 35));
            let names: Vec<_> = members.iter().map(|member| member.name.as_ref()).collect();
            let area = "Area() : int";
            assert_eq!(names, ["IShape", area, "Dot", area, "Box<T>", area]);
            assert_eq!(at, Some(3));

            let path = dir.join("Bad.cs");
            let text = ropey::Rope::from_str(bad);
            let buffer = Buffer::open(client, uri(&path).unwrap(), &text);
            let fixes = async |word: &str| {
                let at = bad.find(word).unwrap();
                buffer.fixes(&text, at..at).await.unwrap()
            };
            let named = |fixes: &[Value], title: &str| {
                let titles: Vec<_> = fixes.iter().map(|fix| fix["title"].to_string()).collect();
                let found = fixes.iter().find(|fix| fix["title"] == title).cloned();
                found.unwrap_or_else(|| panic!("no {title} in {titles:?}"))
            };
            let fixed = async |fix: Value| {
                let edits = buffer.fix(&text, fix).await.unwrap().unwrap();
                let (_, here) = edits.files.iter().find(|(file, _)| *file == path).unwrap();
                (csharp::apply(bad, &csharp::changes(&text, here).unwrap()), edits)
            };

            let (after, _) = fixed(named(&fixes("StringBuilder").await, "using System.Text;")).await;
            assert_eq!(after, format!("using System.Text;\n\n{bad}"));
            let (after, _) = fixed(named(&fixes("StringBuilder").await, "Generate class 'StringBuilder'")).await;
            assert!(after.contains("internal class StringBuilder\n{") && !after.contains('\r'), "{after:?}");

            let found = fixes("unused").await;
            let nested = csharp::choices(&named(&found, "Introduce constant"));
            assert!(fixed(nested[0].clone()).await.0.contains("private const int V = 1;"));
            let scopes = csharp::choices(&named(&found, "Fix All: Remove unused variable"));
            let after = bad.replace("int unused = 1; ", "");
            for scope in ["In this member", "In this type", "In this file", "In this project", "In the solution"] {
                assert_eq!(fixed(named(&scopes, scope)).await.0, after, "{scope}");
            }
            let nested = csharp::choices(&named(&found, "Suppress or configure issues"));
            named(&nested, "Suppress CS0219: in Source");
            let all = csharp::choices(&named(&nested, "Fix All: Suppress CS0219: in Source"));
            named(&all, "In this project");

            let (after, edits) = fixed(named(&fixes("class Impl").await, "Move type to Impl.cs")).await;
            assert!(!after.contains("Impl"));
            assert_eq!(edits.new, [dir.join("Impl.cs")]);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
