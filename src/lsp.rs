//! Talks to Microsoft's C# language server: finds or installs it, starts it,
//! and carries JSON-RPC over its pipes.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicI64, Ordering},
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

use crate::{dotnet, tools::Tool};

const SERVER: Tool = Tool {
    package: "roslyn-language-server",
    version: "5.13.0-1.26514.10",
    file: if cfg!(windows) { "roslyn-language-server.exe" } else { "roslyn-language-server" },
};

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// The solution's projects are loaded; answers are complete from here on.
    Loaded,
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
    out: mpsc::Sender<Value>,
    /// `None` once the server is gone.
    waiting: Mutex<Option<HashMap<i64, Reply>>>,
    next: AtomicI64,
    capabilities: OnceLock<Value>,
}

impl Client {
    /// Starts the server and has it load a solution or project file.
    pub async fn start(server: &Path, target: &Path) -> Result<(Self, UnboundedReceiver<Event>)> {
        let mut command = Command::new(server);
        command
            .arg("--stdio")
            .args(["--logLevel", "Warning"])
            .env("DOTNET_CLI_UI_LANGUAGE", "en")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = dotnet::hidden(&mut command).spawn().context("starting the C# server")?;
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
        let client = Self(Arc::new(Inner {
            out,
            waiting: Mutex::new(Some(HashMap::new())),
            next: AtomicI64::new(1),
            capabilities: OnceLock::new(),
        }));
        let (events, received) = unbounded();
        let inner = Arc::downgrade(&client.0);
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
                    "capabilities": {
                        "general": { "positionEncodings": ["utf-16"] },
                        "textDocument": {
                            "completion": {
                                "completionItem": {
                                    "labelDetailsSupport": true,
                                    "resolveSupport": { "properties": ["textEdit", "additionalTextEdits"] },
                                },
                                "completionList": { "itemDefaults": ["editRange", "data"] },
                            },
                            "hover": { "contentFormat": ["markdown"] },
                            "signatureHelp": { "signatureInformation": {
                                "documentationFormat": ["markdown", "plaintext"],
                                "parameterInformation": { "labelOffsetSupport": true },
                                "activeParameterSupport": true,
                            }},
                            "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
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
        // Not part of LSP: Roslyn's own way to say what to load.
        if target.extension().is_some_and(|e| e == "sln" || e == "slnx") {
            client.notify("solution/open", json!({ "solution": uri(target)? }));
        } else {
            client.notify("project/open", json!({ "projects": [uri(target)?] }));
        }
        Ok((client, received))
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
        async move { answer.await.map_err(|_| anyhow!("the C# server is not running"))? }
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.send(json!({ "method": method, "params": params }));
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
        let (out, sent) = mpsc::channel();
        let inner = Inner {
            out,
            waiting: Mutex::new(Some(HashMap::new())),
            next: AtomicI64::new(1),
            capabilities: OnceLock::new(),
        };
        (Self(Arc::new(inner)), sent)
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
        "window/logMessage" => log::debug!("C# server: {}", message["params"]["message"]),
        _ => {}
    }
    if let Some(id) = message.get("id") {
        // The only question with a required answer is about settings; null
        // means "use your default", one per setting asked for.
        let result = match message["params"]["items"].as_array() {
            Some(items) if method == "workspace/configuration" => items.iter().map(setting).collect(),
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
/// beside what is declared with `var`.
fn setting(item: &Value) -> Value {
    let name = item["section"].as_str().unwrap_or_default();
    log::debug!("C# server asks for {name}");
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

/// Where the server is, if this version of it is installed.
pub fn installed() -> Option<PathBuf> {
    if let Some(server) = std::env::var_os("RIDERCRAFT_CSHARP_SERVER") {
        return Some(server.into());
    }
    SERVER.installed()
}

/// Downloads the server from NuGet. Takes a while.
pub fn install() -> Result<PathBuf> {
    SERVER.install()
}

#[cfg(test)]
mod tests {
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
            let server = installed().expect("the server is installed");
            let (client, mut events) = Client::start(&server, &project).await.unwrap();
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
