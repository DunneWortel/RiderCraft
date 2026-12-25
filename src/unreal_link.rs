//! The link with a running Unreal editor. The editor that RiderCraft starts
//! runs `unreal_link.py` in its own Python, which connects to here. Each
//! message is a line of JSON: `{"id": 1, "do": "play"}` goes there, and
//! `{"id": 1, "answer": …}`, or what happens in the editor, comes back.

use std::{
    collections::HashMap,
    io::{BufRead as _, BufReader, Write as _},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use anyhow::{Context as _, Result, anyhow};
use futures::channel::{
    mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    oneshot,
};
use serde_json::{Value, json};

use crate::debug::Launch;

const SCRIPT: &str = include_str!("unreal_link.py");
const PLUGIN: &str = "PythonScriptPlugin";

/// What an editor tells.
pub enum Told {
    Came(Link),
    Plays { on: bool, paused: bool },
    /// Someone wants to see a C++ class, which is called this without its `A` or `U`.
    Show(String),
    Went,
}

type Asked = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

/// One editor. It lets go once this is dropped.
pub struct Link {
    socket: TcpStream,
    asked: Asked,
    next: AtomicU64,
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

impl Link {
    /// Has the editor do something, and returns its answer.
    pub fn ask(&self, what: &str, mut with: Value) -> impl Future<Output = Result<Value>> + use<> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        self.asked.lock().unwrap().insert(id, reply);
        (with["id"], with["do"]) = (id.into(), what.into());
        let sent = (&self.socket).write_all(format!("{with}\n").as_bytes());
        async move {
            sent.context("the Unreal editor is gone")?;
            answer.await.map_err(|_| anyhow!("the Unreal editor is gone"))?
        }
    }
}

/// Where editors connect to, until it is dropped.
pub struct Listener {
    port: u16,
    open: Arc<AtomicBool>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.open.store(false, Ordering::Relaxed);
        // It waits for someone to come.
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
    }
}

impl Listener {
    /// The number tells the editors apart, as one may come before the last went.
    pub fn new() -> Result<(Self, UnboundedReceiver<(u64, Told)>)> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let (port, open) = (listener.local_addr()?.port(), Arc::new(AtomicBool::new(true)));
        let (tell, told) = unbounded();
        let goes_on = open.clone();
        std::thread::spawn(move || {
            for (number, socket) in (0..).zip(listener.incoming()) {
                if !goes_on.load(Ordering::Relaxed) {
                    return;
                }
                let tell = tell.clone();
                if let Ok(socket) = socket {
                    std::thread::spawn(move || drop(hear(socket, number, &tell)));
                }
            }
        });
        Ok((Self { port, open }, told))
    }

    /// Has the editor that is started like this connect to here.
    pub fn invite(&self, launch: &mut Launch) -> Result<()> {
        let folder = dirs::data_local_dir().context("there is no folder for data")?.join("RiderCraft").join("unreal_link");
        // Unreal runs the files of this name that it finds on Python's path.
        let file = folder.join("init_unreal.py");
        if std::fs::read_to_string(&file).ok().as_deref() != Some(SCRIPT) {
            std::fs::create_dir_all(&folder)?;
            std::fs::write(&file, SCRIPT)?;
        }
        self.add_to(launch, &folder);
        Ok(())
    }

    fn add_to(&self, launch: &mut Launch, folder: &Path) {
        // A game has no Python.
        if launch.args.iter().any(|arg| arg.eq_ignore_ascii_case("-game")) {
            return;
        }
        // Only the first such argument counts.
        let plugins = |arg: &&mut String| arg.to_ascii_lowercase().starts_with("-enableplugins=");
        match launch.args.iter_mut().find(plugins) {
            Some(own) => *own += &format!(",{PLUGIN}"),
            None => launch.args.push(format!("-EnablePlugins={PLUGIN}")),
        }
        let name = "UE_PYTHONPATH";
        let own = launch.env.iter().find(|(own, _)| own == name).map(|(_, path)| path.clone());
        let own = own.or_else(|| std::env::var(name).ok()).filter(|path| !path.is_empty());
        let apart = if cfg!(windows) { ";" } else { ":" };
        let path = [Some(folder.to_string_lossy().into_owned()), own].into_iter().flatten().collect::<Vec<_>>().join(apart);
        launch.env.retain(|(own, _)| own != name);
        launch.env.push((name.into(), path));
        launch.env.push(("RIDERCRAFT_LINK".into(), self.port.to_string()));
    }
}

fn hear(socket: TcpStream, number: u64, tell: &UnboundedSender<(u64, Told)>) -> Result<()> {
    let asked = Asked::default();
    let link = Link { socket: socket.try_clone()?, asked: asked.clone(), next: AtomicU64::new(1) };
    tell.unbounded_send((number, Told::Came(link)))?;
    for line in BufReader::new(socket).lines() {
        let Ok(mut said) = line.map_err(anyhow::Error::from).and_then(|line| Ok(serde_json::from_str::<Value>(&line)?)) else {
            break;
        };
        if let Some(id) = said["id"].as_u64() {
            let answer = match said["error"].as_str() {
                Some(error) => Err(anyhow!("{error}")),
                None => Ok(said["answer"].take()),
            };
            if let Some(reply) = asked.lock().unwrap().remove(&id) {
                let _ = reply.send(answer);
            }
        } else if let Some(name) = said["show"].as_str() {
            tell.unbounded_send((number, Told::Show(name.into())))?;
        } else if let Some(on) = said["playing"].as_bool() {
            tell.unbounded_send((number, Told::Plays { on, paused: said["paused"] == true }))?;
        }
    }
    // Nobody answers what is still open.
    asked.lock().unwrap().clear();
    Ok(tell.unbounded_send((number, Told::Went))?)
}

/// A Blueprint of the project.
#[derive(Clone, Debug, PartialEq)]
pub struct Blueprint {
    /// `/Game/Doors/BP_Door`
    pub path: String,
    pub parent: String,
}

pub fn blueprints(answer: &Value) -> Vec<Blueprint> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let all = answer.as_array().into_iter().flatten();
    let mut all: Vec<_> = all.map(|one| Blueprint { path: text(&one["path"]), parent: text(&one["parent"]) }).collect();
    all.sort_by_key(|one| one.path.rsplit('/').next().unwrap_or_default().to_lowercase());
    all
}

/// How the game is played. What is not chosen stays as it is in the editor.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Play {
    pub players: Option<u8>,
    pub mode: Option<Mode>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Standalone,
    ListenServer,
    Client,
}

impl Mode {
    pub const ALL: [Self; 3] = [Self::Standalone, Self::ListenServer, Self::Client];

    pub fn label(self) -> &'static str {
        match self {
            Self::Standalone => "Standalone",
            Self::ListenServer => "Listen Server",
            Self::Client => "Client",
        }
    }
}

impl Play {
    pub fn ask(self) -> Value {
        let mut ask = json!({});
        if let Some(players) = self.players {
            ask["PlayNumberOfClients"] = players.into();
        }
        if let Some(mode) = self.mode {
            ask["PlayNetMode"] = format!("PIE_{mode:?}").into();
        }
        ask
    }
}

#[cfg(test)]
mod tests {
    use futures::{StreamExt as _, executor::block_on};

    use super::*;

    #[test]
    fn an_editor_answers_and_tells() {
        let (listener, mut told) = Listener::new().unwrap();
        let mut editor = TcpStream::connect((Ipv4Addr::LOCALHOST, listener.port)).unwrap();
        let mut next = || block_on(told.next()).unwrap();
        let (0, Told::Came(link)) = next() else { panic!("nobody came") };
        editor.write_all(b"{\"playing\": true, \"paused\": false}\n{\"show\": \"Door\"}\n").unwrap();
        assert!(matches!(next().1, Told::Plays { on: true, paused: false }));
        assert!(matches!(next().1, Told::Show(name) if name == "Door"));

        let play = link.ask("play", Play { players: Some(2), mode: Some(Mode::ListenServer) }.ask());
        let pause = link.ask("pause", json!({ "on": true }));
        let lost = link.ask("stop", json!({}));
        let mut lines = BufReader::new(editor.try_clone().unwrap()).lines();
        let asked: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(asked, json!({ "id": 1, "do": "play", "PlayNumberOfClients": 2, "PlayNetMode": "PIE_ListenServer" }));
        editor.write_all(b"{\"id\": 2, \"error\": \"no game\"}\n{\"id\": 1, \"answer\": null}\n").unwrap();
        assert_eq!(block_on(play).unwrap(), Value::Null);
        assert_eq!(block_on(pause).unwrap_err().to_string(), "no game");
        editor.shutdown(Shutdown::Both).unwrap();
        assert!(matches!(next().1, Told::Went));
        assert!(block_on(lost).unwrap_err().to_string().contains("gone"));
    }

    #[test]
    fn only_an_editor_is_invited() {
        let (listener, _told) = Listener::new().unwrap();
        let with = |args: &[&str], env: &[(&str, &str)]| {
            let env = env.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect();
            let mut launch = Launch { args: args.iter().map(|arg| arg.to_string()).collect(), env, ..Launch::default() };
            listener.add_to(&mut launch, Path::new("link"));
            launch
        };
        assert_eq!(with(&["Game.uproject", "-game"], &[]).env, []);
        let own = with(&["-EnablePlugins=Mine"], &[("UE_PYTHONPATH", "mine")]);
        assert_eq!(own.args, ["-EnablePlugins=Mine,PythonScriptPlugin"]);
        assert_eq!(own.env[0].1, if cfg!(windows) { "link;mine" } else { "link:mine" });
        assert_eq!(own.env.len(), 2);
        assert_eq!(with(&["Game.uproject"], &[]).args[1], "-EnablePlugins=PythonScriptPlugin");
    }
}
