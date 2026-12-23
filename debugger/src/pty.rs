//! Programs in a terminal of their own: what they write comes as a terminal
//! gets it, and what is typed reaches them.

use std::{
    ffi::OsStr,
    fs::File,
    io::Write as _,
    path::Path,
    sync::{Arc, mpsc},
    thread,
};

use anyhow::{Context as _, Result, ensure};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
}

impl Default for Size {
    fn default() -> Self {
        Self { columns: 120, rows: 30 }
    }
}

pub struct Start<'a> {
    pub program: &'a OsStr,
    pub args: &'a [String],
    pub dir: Option<&'a Path>,
    /// What to set, and what to take away.
    pub env: &'a [(String, Option<String>)],
    pub size: Size,
    /// Whether it does nothing until `resume`.
    pub held: bool,
}

/// A program and its terminal. Dropping the last one closes the terminal.
#[derive(Clone)]
pub struct Pty {
    system: Arc<system::Pty>,
    input: mpsc::Sender<Vec<u8>>,
}

impl Pty {
    /// Starts a program. What it writes comes out of the file, which has to be
    /// read to its end.
    pub fn start(start: &Start) -> Result<(Self, File)> {
        if let Some(dir) = start.dir {
            ensure!(dir.is_dir(), "the folder {} does not exist", dir.display());
        }
        let (system, output, mut typed) =
            system::start(start).with_context(|| format!("starting {}", start.program.display()))?;
        let (input, waiting) = mpsc::channel::<Vec<u8>>();
        // A program that does not read must not hold up who types.
        thread::spawn(move || {
            for bytes in waiting {
                if typed.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        Ok((Self { system: Arc::new(system), input }, output))
    }

    pub fn id(&self) -> u32 {
        self.system.id()
    }

    pub fn write(&self, bytes: &[u8]) {
        let _ = self.input.send(bytes.to_vec());
    }

    pub fn resize(&self, size: Size) {
        self.system.resize(size);
    }

    /// Starts a program that is held.
    pub fn resume(&self) -> Result<()> {
        self.system.resume()
    }

    pub fn try_wait(&self) -> Option<i32> {
        self.system.try_wait()
    }

    /// Waits for the program and closes its terminal, so that the output ends.
    pub fn wait(&self) -> i32 {
        let code = self.system.wait();
        self.system.close();
        code
    }

    /// Ends the program and what it started.
    pub fn end(&self) {
        if self.try_wait().is_none() {
            self.system.end();
        }
    }

    /// Ends what the program started, and leaves the program itself.
    pub fn end_inner(&self) {
        if self.try_wait().is_none() {
            self.system.end_inner();
        }
    }
}

#[cfg(windows)]
mod system {
    use std::{
        collections::BTreeMap,
        ffi::{OsStr, OsString, c_void},
        fs::File,
        io::{Error, pipe},
        mem::{size_of, zeroed},
        os::windows::{
            ffi::OsStrExt as _,
            io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
            process::CommandExt as _,
        },
        path::Path,
        process::{Command, Stdio},
        ptr::{null, null_mut},
        sync::Mutex,
    };

    use anyhow::{Context as _, Result, ensure};
    use windows_sys::Win32::{
        Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
        System::{Console::*, Diagnostics::ToolHelp::*, Threading::*},
    };

    use super::{Size, Start};

    pub struct Pty {
        id: u32,
        process: OwnedHandle,
        thread: OwnedHandle,
        console: Mutex<Option<Console>>,
    }

    struct Console(HPCON);

    impl Drop for Console {
        fn drop(&mut self) {
            unsafe { ClosePseudoConsole(self.0) };
        }
    }

    fn coordinates(size: Size) -> COORD {
        COORD { X: size.columns.clamp(2, 1000) as i16, Y: size.rows.clamp(1, 1000) as i16 }
    }

    pub fn start(start: &Start) -> Result<(Pty, File, File)> {
        let (read, typed) = pipe()?;
        let (output, write) = pipe()?;
        let mut console = 0;
        let made = unsafe {
            CreatePseudoConsole(coordinates(start.size), read.as_raw_handle(), write.as_raw_handle(), 0, &mut console)
        };
        ensure!(made >= 0, "no terminal (0x{made:08x})");
        let console = Console(console);
        // The terminal has its own ends of the pipes now.
        drop((read, write));

        // A new console uses the code page of old programs, in which .NET
        // could not write most characters.
        let root = std::env::var_os("SystemRoot").context("no SystemRoot")?;
        let shell = Path::new(&root).join("System32").join("cmd.exe");
        let mut line = quoted(shell.as_os_str());
        line.push(" /d /c chcp 65001 >nul");
        if let Ok((_, process, _)) = spawn(&console, &line, None, None, 0) {
            unsafe { WaitForSingleObject(process.as_raw_handle(), 3000) };
        }

        let mut line = quoted(start.program);
        for arg in start.args {
            line.push(" ");
            line.push(quoted(OsStr::new(arg)));
        }
        let env = (!start.env.is_empty()).then(|| block(start.env));
        let flags = if start.held { CREATE_SUSPENDED } else { 0 };
        let (id, process, thread) = spawn(&console, &line, start.dir, env, flags)?;
        let pty = Pty { id, process, thread, console: Mutex::new(Some(console)) };
        Ok((pty, OwnedHandle::from(output).into(), OwnedHandle::from(typed).into()))
    }

    fn spawn(
        console: &Console,
        line: &OsStr,
        dir: Option<&Path>,
        env: Option<Vec<u16>>,
        flags: u32,
    ) -> Result<(u32, OwnedHandle, OwnedHandle)> {
        let mut line = wide(line);
        let dir = dir.map(|dir| wide(dir.as_os_str()));
        unsafe {
            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size);
            let mut list = vec![0u64; size.div_ceil(8)];
            let list = list.as_mut_ptr().cast::<c_void>();
            ensure!(InitializeProcThreadAttributeList(list, 1, 0, &mut size) != 0, Error::last_os_error());
            let set = UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                console.0 as *const c_void,
                size_of::<HPCON>(),
                null_mut(),
                null(),
            );
            let failed = (set == 0).then(Error::last_os_error);
            let mut startup: STARTUPINFOEXW = zeroed();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            // Without handles, or it would get the ones of this process.
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.lpAttributeList = list;
            let mut made: PROCESS_INFORMATION = zeroed();
            let done = failed.is_none()
                && CreateProcessW(
                    null(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    flags | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    env.as_ref().map_or(null(), |env| env.as_ptr().cast()),
                    dir.as_ref().map_or(null(), |dir| dir.as_ptr()),
                    &startup.StartupInfo,
                    &mut made,
                ) != 0;
            let error = failed.unwrap_or_else(Error::last_os_error);
            DeleteProcThreadAttributeList(list);
            ensure!(done, error);
            let process = OwnedHandle::from_raw_handle(made.hProcess);
            Ok((made.dwProcessId, process, OwnedHandle::from_raw_handle(made.hThread)))
        }
    }

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain([0]).collect()
    }

    /// Writes an argument so that programs read it as one.
    pub fn quoted(arg: &OsStr) -> OsString {
        let text = arg.to_string_lossy();
        if !text.is_empty() && !text.contains([' ', '\t', '"', '\n']) {
            return arg.into();
        }
        let (mut line, mut slashes) = (String::from("\""), 0);
        for char in text.chars() {
            match char {
                '\\' => slashes += 1,
                '"' => {
                    line.extend(std::iter::repeat_n('\\', slashes + 1));
                    slashes = 0;
                }
                _ => slashes = 0,
            }
            line.push(char);
        }
        line.extend(std::iter::repeat_n('\\', slashes));
        line.push('"');
        line.into()
    }

    /// This process's environment with some changes, as Windows wants it.
    fn block(changes: &[(String, Option<String>)]) -> Vec<u16> {
        let named = |name: &OsStr| name.to_ascii_uppercase();
        let mut all: BTreeMap<_, _> = std::env::vars_os().map(|(name, value)| (named(&name), (name, value))).collect();
        for (name, value) in changes {
            let name = OsString::from(name);
            all.remove(&named(&name));
            if let Some(value) = value {
                all.insert(named(&name), (name, value.into()));
            }
        }
        let mut block = Vec::new();
        for (name, value) in all.values() {
            block.extend(name.encode_wide().chain(['=' as u16]).chain(value.encode_wide()).chain([0]));
        }
        block.push(0);
        block
    }

    impl Pty {
        pub fn id(&self) -> u32 {
            self.id
        }

        pub fn resize(&self, size: Size) {
            if let Some(console) = &*self.console.lock().unwrap() {
                unsafe { ResizePseudoConsole(console.0, coordinates(size)) };
            }
        }

        pub fn resume(&self) -> Result<()> {
            let held = unsafe { ResumeThread(self.thread.as_raw_handle()) };
            ensure!(held != u32::MAX, "the program could not be started: {}", Error::last_os_error());
            Ok(())
        }

        fn ended(&self, within: u32) -> Option<i32> {
            let mut code = 0;
            unsafe {
                let process = self.process.as_raw_handle();
                (WaitForSingleObject(process, within) == WAIT_OBJECT_0).then(|| {
                    GetExitCodeProcess(process, &mut code);
                    code as i32
                })
            }
        }

        pub fn try_wait(&self) -> Option<i32> {
            self.ended(0)
        }

        pub fn wait(&self) -> i32 {
            self.ended(INFINITE).unwrap_or(-1)
        }

        pub fn close(&self) {
            // Taken first: closing can wait for the output to be read.
            let console = self.console.lock().unwrap().take();
            drop(console);
        }

        pub fn end(&self) {
            if !end_tree(self.id) {
                unsafe { TerminateProcess(self.process.as_raw_handle(), 1) };
            }
        }

        pub fn end_inner(&self) {
            for id in children(self.id) {
                end_tree(id);
            }
        }
    }

    fn end_tree(id: u32) -> bool {
        let mut command = Command::new("taskkill");
        command.args(["/T", "/F", "/PID", &id.to_string()]).creation_flags(CREATE_NO_WINDOW);
        command.stdin(Stdio::null()).output().is_ok_and(|done| done.status.success())
    }

    fn children(id: u32) -> Vec<u32> {
        let mut found = Vec::new();
        unsafe {
            let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if list == INVALID_HANDLE_VALUE {
                return found;
            }
            let list = OwnedHandle::from_raw_handle(list);
            let mut entry: PROCESSENTRY32W = zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(list.as_raw_handle(), &mut entry);
            while more != 0 {
                if entry.th32ParentProcessID == id {
                    found.push(entry.th32ProcessID);
                }
                more = Process32NextW(list.as_raw_handle(), &mut entry);
            }
        }
        found
    }
}

#[cfg(unix)]
mod system {
    use std::{
        fs::File,
        io::Error,
        os::{
            fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
            unix::process::{CommandExt as _, ExitStatusExt as _},
        },
        process::{Child, Command},
        ptr::null_mut,
        sync::Mutex,
        thread,
        time::Duration,
    };

    use anyhow::{Result, ensure};

    use super::{Size, Start};

    pub struct Pty {
        id: u32,
        child: Mutex<Child>,
        terminal: OwnedFd,
    }

    fn window(size: Size) -> libc::winsize {
        libc::winsize { ws_row: size.rows.max(1), ws_col: size.columns.max(2), ws_xpixel: 0, ws_ypixel: 0 }
    }

    pub fn start(start: &Start) -> Result<(Pty, File, File)> {
        let (mut ours, mut theirs) = (0, 0);
        let mut size = window(start.size);
        let (ours, theirs) = unsafe {
            let made = libc::openpty(&mut ours, &mut theirs, null_mut(), null_mut(), &mut size);
            ensure!(made == 0, Error::last_os_error());
            for end in [ours, theirs] {
                libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs))
        };
        let mut command = if start.held {
            // A shell stops itself, and becomes the program when it is woken.
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "kill -STOP $$; exec \"$@\"", "sh"]).arg(start.program);
            command
        } else {
            Command::new(start.program)
        };
        command.args(start.args).env("TERM", "xterm-256color").env("COLORTERM", "truecolor");
        if let Some(dir) = start.dir {
            command.current_dir(dir);
        }
        for (name, value) in start.env {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command.stdin(theirs.try_clone()?).stdout(theirs.try_clone()?).stderr(theirs);
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        // This process's copies of the program's end, or the output never ends.
        drop(command);
        let id = child.id();
        if start.held {
            let mut status = 0;
            unsafe { libc::waitpid(id as i32, &mut status, libc::WUNTRACED) };
        }
        let (output, typed) = (ours.try_clone()?.into(), ours.try_clone()?.into());
        Ok((Pty { id, child: Mutex::new(child), terminal: ours }, output, typed))
    }

    impl Pty {
        pub fn id(&self) -> u32 {
            self.id
        }

        pub fn resize(&self, size: Size) {
            unsafe { libc::ioctl(self.terminal.as_raw_fd(), libc::TIOCSWINSZ, &window(size)) };
        }

        pub fn resume(&self) -> Result<()> {
            let sent = unsafe { libc::kill(self.id as i32, libc::SIGCONT) };
            ensure!(sent == 0, "the program could not be started");
            Ok(())
        }

        pub fn try_wait(&self) -> Option<i32> {
            match self.child.lock().unwrap().try_wait() {
                Ok(Some(status)) => Some(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))),
                Ok(None) => None,
                Err(_) => Some(-1),
            }
        }

        pub fn wait(&self) -> i32 {
            loop {
                if let Some(code) = self.try_wait() {
                    return code;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }

        /// The output ends by itself.
        pub fn close(&self) {}

        pub fn end(&self) {
            unsafe { libc::kill(-(self.id as i32), libc::SIGKILL) };
        }

        pub fn end_inner(&self) {
            let _ = Command::new("pkill").args(["-KILL", "-P", &self.id.to_string()]).status();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Read as _, sync::mpsc, time::Duration};

    use super::*;

    /// Runs what the shell is told, types a line, and returns all it wrote.
    fn talk(script: &str, held: bool) -> (String, i32) {
        let (program, args) = if cfg!(windows) {
            ("powershell", ["-NoProfile", "-Command"].map(String::from).to_vec())
        } else {
            ("sh", vec!["-c".to_string()])
        };
        let args = [args, vec![script.to_string()]].concat();
        let env = [("RIDERCRAFT_WORD".to_string(), Some("a wörd €".to_string()))];
        let start = Start { program: program.as_ref(), args: &args, dir: None, env: &env, size: Size::default(), held };
        let (pty, mut output) = Pty::start(&start).unwrap();
        let (sender, texts) = mpsc::channel();
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = output.read(&mut buffer) {
                let _ = sender.send(buffer[..count].to_vec());
            }
        });
        if held {
            thread::sleep(Duration::from_millis(300));
            assert_eq!(pty.try_wait(), None);
            pty.resume().unwrap();
        }
        let (mut all, mut typed) = (Vec::new(), false);
        let waiter = pty.clone();
        let waiting = thread::spawn(move || waiter.wait());
        while let Ok(bytes) = texts.recv_timeout(Duration::from_secs(20)) {
            // Consoles ask where the cursor is, and wait for the answer.
            if bytes.windows(4).any(|part| part == b"\x1b[6n") {
                pty.write(b"\x1b[1;1R");
            }
            all.extend(bytes);
            if !typed && String::from_utf8_lossy(&all).contains("name?") {
                typed = true;
                pty.write(b"Ada\r");
            }
        }
        // On Windows the output lasts until the program was waited for.
        assert!(waiting.is_finished() || cfg!(unix), "the output ended before the program");
        (String::from_utf8_lossy(&all).into_owned(), waiting.join().unwrap())
    }

    #[test]
    fn a_program_reads_what_is_typed() {
        let script = if cfg!(windows) {
            "[Console]::Write('name?'); $n = [Console]::ReadLine(); \
             [Console]::WriteLine(\"Hello $n with $env:RIDERCRAFT_WORD\"); exit 3"
        } else {
            "printf 'name?'; read n; echo \"Hello $n with $RIDERCRAFT_WORD\"; exit 3"
        };
        for held in [false, true] {
            let (text, code) = talk(script, held);
            assert!(text.contains("Hello Ada with a wörd €"), "{text:?}");
            assert_eq!(code, 3);
        }
    }

    #[cfg(windows)]
    #[test]
    fn arguments_stay_whole() {
        let quoted = |text: &str| system::quoted(text.as_ref()).into_string().unwrap();
        assert_eq!(quoted("plain"), "plain");
        assert_eq!(quoted(""), "\"\"");
        assert_eq!(quoted("two words\\"), "\"two words\\\\\"");
        assert_eq!(quoted("a \\\"b"), "\"a \\\\\\\"b\"");
    }
}
