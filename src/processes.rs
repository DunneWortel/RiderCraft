//! Finds running .NET programs. Each has an endpoint for diagnostics that
//! says what it is. Those of the Unreal Engine are found by their files.

use std::{
    collections::HashSet,
    io::{Read, Write},
    path::Path,
    sync::mpsc,
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};

#[cfg(windows)]
use crate::debug;
use crate::dotnet;

/// A program that stands still does not answer.
const PATIENCE: Duration = Duration::from_millis(700);

const MAGIC: &[u8; 14] = b"DOTNET_IPC_V1\0";
const HEADER: usize = 20;

/// Programs that are part of building and editing, not of anyone's work.
const TOOLS: [&str; 6] = [
    "MSBuild",
    "VBCSCompiler",
    "dotnet",
    "rzc",
    "Microsoft.CodeAnalysis.LanguageServer",
    "Microsoft.CodeAnalysis.Workspaces.MSBuild.BuildHost",
];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Process {
    pub id: u32,
    pub command: String,
    /// The name of the assembly it started with, if it is known.
    pub name: String,
    /// The version of .NET. Empty if it is C++.
    pub runtime: String,
}

impl Process {
    /// Whether it helps to build or edit.
    pub fn is_tool(&self) -> bool {
        TOOLS.iter().any(|tool| self.name.eq_ignore_ascii_case(tool))
    }

    /// Whether `dotnet test` started it to run a test project.
    pub fn runs_tests(&self) -> bool {
        self.command.contains("--dotnet-test-pipe") || self.command.contains("dotnettestcli")
    }

    /// Whether its command line names something in a folder.
    pub fn is_from(&self, folder: &Path) -> bool {
        let plain = |text: &str| text.replace('\\', "/").to_lowercase();
        self.command.len() > 1 && plain(&self.command).contains(&plain(&folder.to_string_lossy()))
    }
}

/// All that run now and are this user's, but for the ones in `known`.
pub fn list(known: &HashSet<u32>) -> Vec<Process> {
    let (sender, found) = mpsc::channel();
    for (id, place) in endpoints() {
        if known.contains(&id) || id == std::process::id() {
            continue;
        }
        let sender = sender.clone();
        thread::spawn(move || {
            match ask(&place) {
                Ok(process) => drop(sender.send(Process { id, ..process })),
                // It may be gone, or another user's.
                Err(error) => log::debug!("process {id}: {error:#}"),
            }
        });
    }
    drop(sender);
    let deadline = std::time::Instant::now() + PATIENCE;
    let mut all = Vec::new();
    while let Ok(process) = found.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
        all.push(process);
    }
    all.sort_by_key(|process| (process.name.to_lowercase(), process.id));
    all
}

/// The Unreal editors that run, and the games that were built in `folder`.
pub fn unreal(folder: &Path) -> Vec<Process> {
    #[cfg(windows)]
    let mut command = debug::tool("WindowsPowerShell/v1.0/powershell");
    #[cfg(windows)]
    command.args(["-NoProfile", "-NonInteractive", "-Command"]).arg(
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
         Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) $($_.CommandLine)\" }",
    );
    #[cfg(unix)]
    let mut command = std::process::Command::new("ps");
    #[cfg(unix)]
    command.args(["-axo", "pid=,command="]);
    match dotnet::hidden(command.stdin(std::process::Stdio::null())).output() {
        Ok(done) => String::from_utf8_lossy(&done.stdout).lines().filter_map(|line| unreal_in(line, folder)).collect(),
        Err(error) => {
            log::warn!("listing programs: {error}");
            Vec::new()
        }
    }
}

/// Reads `4711 "C:\…\UnrealEditor.exe" C:\Game\Game.uproject`.
fn unreal_in(line: &str, folder: &Path) -> Option<Process> {
    let (id, command) = line.trim().split_once(' ')?;
    let command = command.trim();
    // Without quotes the program ends where the arguments seem to start.
    let program = match command.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => {
            let end = [".exe ", " -", " /", " \""].iter().filter_map(|word| command.find(word).map(|at| at + if *word == ".exe " { 4 } else { 0 })).min();
            &command[..end.unwrap_or(command.len())]
        }
    };
    let plain = |text: &str| text.replace('\\', "/").to_lowercase();
    let file = program.rsplit(['/', '\\']).next()?;
    let name = file.strip_suffix(".exe").unwrap_or(file);
    let editor = name == "UnrealEditor" || name.starts_with("UnrealEditor-");
    let game = plain(program).starts_with(&format!("{}/", plain(&folder.to_string_lossy()))) && plain(program).contains("/binaries/");
    (editor || game).then_some(())?;
    Some(Process { id: id.parse().ok()?, command: command.into(), name: name.into(), runtime: String::new() })
}

/// Where the programs listen, by process.
fn endpoints() -> Vec<(u32, String)> {
    let folder = if cfg!(windows) { r"\\.\pipe\".into() } else { std::env::temp_dir() };
    let files = std::fs::read_dir(&folder).into_iter().flatten().flatten();
    let mut found: Vec<(u32, String)> = files
        .filter_map(|file| {
            let name = file.file_name().into_string().ok()?;
            let rest = name.strip_prefix("dotnet-diagnostic-")?;
            let id = rest.split('-').next()?.parse().ok()?;
            Some((id, folder.join(&name).to_string_lossy().into_owned()))
        })
        .collect();
    // One that crashed leaves its socket.
    found.sort();
    found.reverse();
    found.dedup_by_key(|(id, _)| *id);
    found
}

#[cfg(windows)]
pub type Stream = std::fs::File;
#[cfg(unix)]
pub type Stream = std::os::unix::net::UnixStream;

#[cfg(windows)]
fn connect(place: &str) -> std::io::Result<Stream> {
    std::fs::OpenOptions::new().read(true).write(true).open(place)
}

#[cfg(unix)]
fn connect(place: &str) -> std::io::Result<Stream> {
    let stream = std::os::unix::net::UnixStream::connect(place)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    Ok(stream)
}

/// Asks a program what it is.
fn ask(place: &str) -> Result<Process> {
    // "ProcessInfo2", since .NET 6; before it there was one without the name.
    exchange(place, 4).or_else(|_| exchange(place, 0))
}

fn exchange(place: &str, command: u8) -> Result<Process> {
    let (_, body) = send(place, [4, command], &[])?;
    parse(&body).context("an answer that is too short")
}

/// Where a program listens, once it does.
pub fn endpoint(id: u32) -> Option<String> {
    endpoints().into_iter().find(|(of, _)| *of == id).map(|(_, place)| place)
}

/// Sends a command. Returns the connection with the answer.
pub fn send(place: &str, command: [u8; 2], body: &[u8]) -> Result<(Stream, Vec<u8>)> {
    let mut stream = connect(place)?;
    let mut question = MAGIC.to_vec();
    question.extend(u16::try_from(HEADER + body.len())?.to_le_bytes());
    question.extend(command);
    question.extend([0, 0]);
    question.extend(body);
    stream.write_all(&question)?;
    let mut header = [0; HEADER];
    stream.read_exact(&mut header)?;
    ensure!(header.starts_with(MAGIC) && header[16..18] == [0xff, 0], "it refused");
    let size = u16::from_le_bytes([header[14], header[15]]) as usize;
    let mut body = vec![0; size.saturating_sub(HEADER)];
    stream.read_exact(&mut body)?;
    Ok((stream, body))
}

/// Reads the answer: the process, a cookie, and then texts.
fn parse(body: &[u8]) -> Option<Process> {
    let mut rest = body.get(24..)?;
    let mut text = || {
        let (count, after) = rest.split_first_chunk::<4>()?;
        let size = (u32::from_le_bytes(*count) as usize).checked_mul(2)?;
        let units: Vec<u16> = after.get(..size)?.chunks(2).map(|two| u16::from_le_bytes([two[0], two[1]])).collect();
        rest = &after[size..];
        Some(String::from_utf16_lossy(&units).trim_end_matches('\0').to_string())
    };
    let command = text()?;
    let _system = text()?;
    let _machine = text()?;
    let name = text().filter(|name| !name.is_empty()).unwrap_or_else(|| program(&command));
    Some(Process { id: 0, name, runtime: text().unwrap_or_default(), command })
}

/// The name of the program in a command line.
fn program(command: &str) -> String {
    let first = match command.strip_prefix('"') {
        Some(rest) => rest.split('"').next(),
        None => command.split(' ').next(),
    };
    let name = first.unwrap_or_default().rsplit(['/', '\\']).next().unwrap_or_default();
    name.strip_suffix(".exe").unwrap_or(name).to_string()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Process, parse, program, unreal_in};

    #[test]
    fn unreal_programs_are_known_by_their_files() {
        let folder = Path::new("C:/My Work/Game");
        let name = |line: &str| unreal_in(line, folder).map(|found| (found.id, found.name));
        let some = |id, name: &str| Some((id, name.to_string()));
        assert_eq!(name(r#"12 "C:\UE 5\UnrealEditor.exe" "D:\Other\Other.uproject""#), some(12, "UnrealEditor"));
        assert_eq!(name(r"  7 C:\UE 5\UnrealEditor-Cmd.exe C:\Game.uproject -stdout"), some(7, "UnrealEditor-Cmd"));
        assert_eq!(name(r#"8 "c:\my work\game\Binaries\Win64\Game.exe" -log"#), some(8, "Game"));
        assert_eq!(name("9 /opt/UE/Engine/Binaries/Linux/UnrealEditor /home/me/Game.uproject"), some(9, "UnrealEditor"));
        assert_eq!(name(r#"3 "C:\Windows\notepad.exe" "C:\My Work\Game\Binaries\a.txt""#), None);
        assert_eq!(name(r#"4 "C:\My Work\Game2\Binaries\Win64\Game2.exe""#), None);
        assert_eq!(name("5 "), None);
    }

    #[test]
    fn programs_say_what_they_are() {
        let mut body = vec![0; 24];
        for text in [r#""C:\Work\App\App.exe" --port 1"#, "Windows", "x64", "App", "10.0.16"] {
            body.extend((text.len() as u32 + 1).to_le_bytes());
            body.extend(text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        }
        let process = parse(&body).unwrap();
        assert_eq!((&*process.name, &*process.runtime), ("App", "10.0.16"));
        assert!(process.is_from(Path::new("c:/work")) && !process.is_from(Path::new("c:/works")));
        assert!(!process.is_tool() && !process.runs_tests());
        assert_eq!(parse(&body[..60]), None);
        assert_eq!(program(&process.command), "App");
        assert_eq!(program("/usr/bin/tool -x"), "tool");
        assert!(Process { name: "msbuild".into(), ..process }.is_tool());
    }

    #[test]
    #[ignore = "looks at what runs"]
    fn a_running_program_is_found() {
        for process in super::list(&Default::default()) {
            println!("{process:?} tool {}", process.is_tool());
        }
    }
}
