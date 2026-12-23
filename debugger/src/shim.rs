//! Starts a program so that its .NET runtime waits for the debugger, or finds
//! the runtime of one that is running. Microsoft's dbgshim does the part that
//! differs between versions of the runtime.

use std::{
    ffi::c_void,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::Sender,
    thread::{self, JoinHandle},
};

use anyhow::{Context as _, Result, ensure};

use crate::{
    Message, callback,
    com::*,
    pty::{self, Pty},
};

pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub dir: Option<PathBuf>,
    pub env: Vec<(String, Option<String>)>,
    /// The size of the terminal it gets. Without one it writes to pipes.
    pub terminal: Option<pty::Size>,
}

/// A program that was started here.
pub enum Program {
    Piped(Child),
    Terminal(Pty),
}

impl Program {
    pub fn id(&self) -> u32 {
        match self {
            Self::Piped(child) => child.id(),
            Self::Terminal(pty) => pty.id(),
        }
    }

    pub fn has_ended(&mut self) -> bool {
        match self {
            Self::Piped(child) => child.try_wait().is_ok_and(|code| code.is_some()),
            Self::Terminal(pty) => pty.try_wait().is_some(),
        }
    }

    pub fn wait(&mut self) -> i32 {
        match self {
            Self::Piped(child) => child.wait().map_or(0, exit_code),
            Self::Terminal(pty) => pty.wait(),
        }
    }

    pub fn end(&mut self) {
        match self {
            Self::Piped(child) => _ = child.kill(),
            Self::Terminal(pty) => pty.end(),
        }
    }

    /// Lets it go on after it was started.
    pub fn resume(&self) -> Result<()> {
        match self {
            Self::Piped(child) => resume(child),
            Self::Terminal(pty) => pty.resume(),
        }
    }
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(-1)
}

/// Keeps dbgshim and the wait for the runtime.
pub struct Shim {
    library: libloading::Library,
    token: *mut c_void,
}

type Started = unsafe extern "system" fn(*mut c_void, *mut c_void, i32);

impl Shim {
    pub fn load(path: &Path) -> Result<Self> {
        let library = unsafe { libloading::Library::new(path) };
        let library = library.with_context(|| format!("loading {}", path.display()))?;
        Ok(Self { library, token: std::ptr::null_mut() })
    }

    /// Starts the program, which waits for `resume`. The answer about the
    /// runtime comes to `out` once there is one, and so does what it writes.
    pub fn launch(&mut self, launch: &Launch, out: &Sender<Message>) -> Result<(Program, Vec<JoinHandle<()>>)> {
        let (mut program, readers) = match launch.terminal {
            Some(size) => {
                let start = pty::Start {
                    program: launch.program.as_os_str(),
                    args: &launch.args,
                    dir: launch.dir.as_deref(),
                    env: &launch.env,
                    size,
                    held: true,
                };
                let (pty, output) = Pty::start(&start)?;
                (Program::Terminal(pty), vec![read("terminal", output, out)])
            }
            None => {
                let mut child = start(launch)?;
                let out_pipe = child.stdout.take().map(|pipe| read("stdout", pipe, out));
                let error_pipe = child.stderr.take().map(|pipe| read("stderr", pipe, out));
                (Program::Piped(child), out_pipe.into_iter().chain(error_pipe).collect())
            }
        };
        if let Err(error) = self.wait(program.id(), out) {
            program.end();
            program.wait();
            return Err(error);
        }
        Ok((program, readers))
    }

    /// Whether a process that is running has a .NET runtime.
    pub fn has_runtime(&self, id: u32) -> Result<bool> {
        type Enumerate = unsafe extern "system" fn(u32, *mut *mut c_void, *mut *mut c_void, *mut u32) -> i32;
        type Close = unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> i32;
        let (mut handles, mut names, mut count) = (std::ptr::null_mut(), std::ptr::null_mut(), 0);
        unsafe {
            let enumerate = self.library.get::<Enumerate>(b"EnumerateCLRs\0")?;
            check(enumerate(id, &mut handles, &mut names, &mut count))
                .with_context(|| format!("looking for the .NET runtime of process {id}"))?;
            if count > 0 {
                self.library.get::<Close>(b"CloseCLREnumeration\0")?(handles, names, count);
            }
        }
        Ok(count > 0)
    }

    /// Debugs the process as soon as it has a runtime.
    pub fn wait(&mut self, id: u32, out: &Sender<Message>) -> Result<()> {
        type Register = unsafe extern "system" fn(u32, Started, *mut c_void, *mut *mut c_void) -> i32;
        // The callback can come at any time until the wait is over, so what it
        // is given is never freed.
        let given = Box::leak(Box::new((id, out.clone())));
        unsafe {
            let register = self.library.get::<Register>(b"RegisterForRuntimeStartup\0")?;
            check(register(id, started, std::ptr::from_mut(given).cast(), &mut self.token))
                .context("waiting for the .NET runtime")?;
        }
        Ok(())
    }
}

impl Drop for Shim {
    fn drop(&mut self) {
        type Unregister = unsafe extern "system" fn(*mut c_void) -> i32;
        if !self.token.is_null()
            && let Ok(unregister) = unsafe { self.library.get::<Unregister>(b"UnregisterForRuntimeStartup\0") }
        {
            unsafe { unregister(self.token) };
        }
    }
}

/// The runtime stands still until this returns, so that nothing of the program
/// runs unseen.
unsafe extern "system" fn started(debugger: *mut c_void, given: *mut c_void, code: i32) {
    let (id, out) = unsafe { &*given.cast::<(u32, Sender<Message>)>() };
    let attach = || {
        check(code)?;
        let debugger = Unknown::wrap(unsafe { Pointer::borrowed(debugger)? });
        let debugger = debugger.cast::<CorDebug>()?;
        debugger.initialize()?;
        debugger.set_managed_handler(callback::handler(out.clone()).raw())?;
        let process = debugger.debug_active_process(*id, 0)?;
        Ok((debugger, process))
    };
    let _ = out.send(Message::Attached(attach()));
}

fn start(launch: &Launch) -> Result<Child> {
    let mut command = stopped(launch);
    command.args(&launch.args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = &launch.dir {
        ensure!(dir.is_dir(), "the folder {} does not exist", dir.display());
        command.current_dir(dir);
    }
    for (name, value) in &launch.env {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    let child = command.spawn().with_context(|| format!("starting {}", launch.program.display()))?;
    #[cfg(unix)]
    settle(&child);
    Ok(child)
}

#[cfg(windows)]
fn stopped(launch: &Launch) -> Command {
    use std::os::windows::process::CommandExt as _;
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;
    let mut command = Command::new(&launch.program);
    command.creation_flags(CREATE_SUSPENDED);
    command
}

#[cfg(windows)]
fn resume(child: &Child) -> Result<()> {
    use std::os::windows::io::AsRawHandle as _;
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtResumeProcess(process: *mut c_void) -> i32;
    }
    let status = unsafe { NtResumeProcess(child.as_raw_handle()) };
    ensure!(status >= 0, "the program could not be started (0x{status:08x})");
    Ok(())
}

/// A shell stops itself, and becomes the program when it is woken.
#[cfg(unix)]
fn stopped(launch: &Launch) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "kill -STOP $$; exec \"$@\"", "sh"]).arg(&launch.program);
    command
}

#[cfg(unix)]
fn resume(child: &Child) -> Result<()> {
    let sent = unsafe { libc::kill(child.id() as i32, libc::SIGCONT) };
    ensure!(sent == 0, "the program could not be started");
    Ok(())
}

/// Waits until the new process has stopped itself.
#[cfg(unix)]
fn settle(child: &Child) {
    let mut status = 0;
    unsafe { libc::waitpid(child.id() as i32, &mut status, libc::WUNTRACED) };
}

/// Hands on what the program writes. The thread ends with the program.
fn read(name: &'static str, mut pipe: impl Read + Send + 'static, out: &Sender<Message>) -> JoinHandle<()> {
    let out = out.clone();
    thread::spawn(move || {
        let (mut buffer, mut kept) = (vec![0; 1 << 16], Vec::new());
        while let Ok(count @ 1..) = pipe.read(&mut buffer) {
            kept.extend_from_slice(&buffer[..count]);
            let text = whole_text(&mut kept);
            if !text.is_empty() && out.send(Message::Output(name, text)).is_err() {
                return;
            }
        }
        if !kept.is_empty() {
            let _ = out.send(Message::Output(name, String::from_utf8_lossy(&kept).into_owned()));
        }
    })
}

/// Takes the text, and leaves a character whose end has not come yet.
fn whole_text(bytes: &mut Vec<u8>) -> String {
    let cut = (1..=3.min(bytes.len())).find(|back| {
        let first = bytes[bytes.len() - back];
        first >= 0xC0
            && *back
                < if first >= 0xF0 {
                    4
                } else if first >= 0xE0 {
                    3
                } else {
                    2
                }
    });
    let rest = bytes.split_off(bytes.len() - cut.unwrap_or(0));
    let text = String::from_utf8_lossy(bytes).into_owned();
    *bytes = rest;
    text
}

/// Gives this process a console of its own that nobody sees and that uses
/// UTF-8. The program inherits it, and writes as its console asks.
#[cfg(windows)]
pub fn quiet_console() -> Result<()> {
    use std::{os::windows::process::CommandExt as _, time::Duration};
    use windows_sys::Win32::System::{Console::*, Threading::CREATE_NO_WINDOW};
    let root = std::env::var_os("SystemRoot").context("no SystemRoot")?;
    let mut helper = Command::new(Path::new(&root).join("System32").join("cmd.exe"));
    helper.args(["/d", "/k"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut helper = helper.creation_flags(CREATE_NO_WINDOW).spawn().context("starting a console")?;
    let mut done = false;
    unsafe {
        FreeConsole();
        for _ in 0..200 {
            if AttachConsole(helper.id()) != 0 {
                done = SetConsoleOutputCP(65001) != 0 && SetConsoleCP(65001) != 0;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    let _ = helper.kill();
    let _ = helper.wait();
    done.then_some(()).ok_or_else(|| anyhow::anyhow!("no console for the program"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn characters_are_not_cut_in_two() {
        let mut bytes = "aé€".as_bytes()[..5].to_vec();
        assert_eq!(super::whole_text(&mut bytes), "aé");
        bytes.push(0xAC);
        assert_eq!(super::whole_text(&mut bytes), "€");
        assert!(bytes.is_empty());
    }
}
