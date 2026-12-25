//! Runs the `dotnet` CLI and reads MSBuild's diagnostics out of its output.

use std::{
    ffi::OsStr,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Suggestion,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub severity: Severity,
    pub path: PathBuf,
    /// 1-based, as MSBuild prints them.
    pub line: u32,
    pub column: u32,
    pub code: String,
    pub message: String,
}

#[derive(Debug)]
pub enum Event {
    Line(String),
    Exited(Option<i32>),
}

/// A running command. Dropping it leaves the process alone; `stop` ends it.
#[derive(Clone)]
pub struct Job {
    child: Arc<Mutex<Child>>,
}

impl Job {
    /// `switches` are environment variables to turn on.
    pub fn start(
        args: &[impl AsRef<OsStr>],
        target: &Path,
        dir: &Path,
        switches: &[&str],
    ) -> Result<(Self, UnboundedReceiver<Event>)> {
        let mut command = Command::new("dotnet");
        command
            .args(args)
            .arg(target)
            .current_dir(dir)
            .env("DOTNET_CLI_UI_LANGUAGE", "en")
            .env("DOTNET_NOLOGO", "1")
            .envs(switches.iter().map(|name| (name, "1")));
        Self::run(command).context("starting dotnet; is the .NET SDK installed?")
    }

    /// Runs any command that asks for nothing.
    pub fn run(mut command: Command) -> Result<(Self, UnboundedReceiver<Event>)> {
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
        }
        let mut child = hidden(&mut command).spawn()?;
        let (tx, rx) = unbounded();
        let out = pump(child.stdout.take().context("no stdout")?, tx.clone());
        let err = pump(child.stderr.take().context("no stderr")?, tx.clone());
        let child = Arc::new(Mutex::new(child));
        let waiter = child.clone();
        thread::spawn(move || {
            // Poll the process, not its pipes: MSBuild's reused nodes inherit
            // them and keep them open long after the build has ended.
            let code = loop {
                match waiter.lock().unwrap().try_wait() {
                    Ok(Some(status)) => break status.code(),
                    Ok(None) => {}
                    Err(_) => break None,
                }
                thread::sleep(Duration::from_millis(50));
            };
            let deadline = Instant::now() + Duration::from_secs(1);
            while !(out.is_finished() && err.is_finished()) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            let _ = tx.unbounded_send(Event::Exited(code));
        });
        Ok((Self { child }, rx))
    }

    /// `dotnet run` runs the app as a child, which this ends too.
    pub fn stop(&self) {
        end(&mut self.child.lock().unwrap());
    }
}

/// Runs `dotnet` to its end and returns what it printed.
pub fn ask(args: &[impl AsRef<OsStr>], dir: &Path) -> Result<String> {
    let mut command = Command::new("dotnet");
    command.args(args).current_dir(dir).env("DOTNET_CLI_UI_LANGUAGE", "en").env("DOTNET_NOLOGO", "1");
    let done = hidden(command.stdin(Stdio::null())).output().context("starting dotnet; is the .NET SDK installed?")?;
    let out = String::from_utf8_lossy(&done.stdout).into_owned();
    if !done.status.success() {
        let error = String::from_utf8_lossy(&done.stderr).into_owned();
        let said = if error.trim().is_empty() { out.trim() } else { error.trim() };
        // Among notes of what it did, only what went wrong counts.
        let wrong: Vec<&str> = said.lines().filter_map(|line| line.trim().strip_prefix("error: ")).collect();
        bail!("{}", if wrong.is_empty() { said.to_string() } else { wrong.join("\n") });
    }
    Ok(out)
}

/// Ends a process and what it started. On Unix it has to lead its group.
pub fn end(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let id = child.id();
    #[cfg(windows)]
    let ended = hidden(Command::new("taskkill").args(["/T", "/F", "/PID", &id.to_string()])).output();
    #[cfg(unix)]
    let ended = Command::new("kill").args(["-TERM", "--", &format!("-{id}")]).output();
    if !ended.is_ok_and(|o| o.status.success()) {
        let _ = child.kill();
    }
}

/// Keeps Windows from opening a console window for a command.
pub fn hidden(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn pump(stream: impl Read + Send + 'static, tx: UnboundedSender<Event>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut buffer = Vec::new();
        while matches!(reader.read_until(b'\n', &mut buffer), Ok(n) if n > 0) {
            let line = String::from_utf8_lossy(&buffer).trim_end().to_string();
            buffer.clear();
            if tx.unbounded_send(Event::Line(line)).is_err() {
                break;
            }
        }
    })
}

impl Problem {
    /// All but hints, which are for the editor alone.
    pub fn from_diagnostic(path: &Path, found: &lsp_types::Diagnostic) -> Option<Self> {
        Some(Self {
            severity: match found.severity? {
                lsp_types::DiagnosticSeverity::ERROR => Severity::Error,
                lsp_types::DiagnosticSeverity::WARNING => Severity::Warning,
                lsp_types::DiagnosticSeverity::INFORMATION => Severity::Suggestion,
                _ => return None,
            },
            path: path.to_path_buf(),
            line: found.range.start.line + 1,
            column: found.range.start.character + 1,
            code: match &found.code {
                Some(lsp_types::NumberOrString::String(code)) => code.clone(),
                Some(lsp_types::NumberOrString::Number(code)) => code.to_string(),
                None => String::new(),
            },
            message: found.message.clone(),
        })
    }
}

/// Parses `path(line,col): error CS0103: message [project]`.
pub fn parse_problem(line: &str) -> Option<Problem> {
    let line = line.trim();
    let (at, severity, rest) = [("): error ", Severity::Error), ("): warning ", Severity::Warning)]
        .into_iter()
        .find_map(|(mark, severity)| {
            let at = line.find(mark)?;
            Some((at, severity, &line[at + mark.len()..]))
        })?;
    let (path, position) = line[..at].rsplit_once('(')?;
    let mut numbers = position.split(',').map(|n| n.trim().parse().ok());
    let (code, message) = rest.split_once(": ")?;
    let message = match message.rfind(" [") {
        Some(end) if message.ends_with(']') => &message[..end],
        _ => message,
    };
    Some(Problem {
        severity,
        path: path.into(),
        line: numbers.next()??,
        column: numbers.next().flatten().unwrap_or(1),
        code: code.into(),
        message: message.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_compiler_error() {
        let line = r"C:\a (b)\Program.cs(3,9): error CS0103: The name 'x' does not exist [C:\a (b)\A.csproj]";
        assert_eq!(
            parse_problem(line),
            Some(Problem {
                severity: Severity::Error,
                path: r"C:\a (b)\Program.cs".into(),
                line: 3,
                column: 9,
                code: "CS0103".into(),
                message: "The name 'x' does not exist".into(),
            })
        );
        assert_eq!(parse_problem("Build succeeded."), None);
    }
}
