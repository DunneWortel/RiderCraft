//! Unreal Engine projects: what a `.uproject` says, where its engine is, and
//! how that builds and starts it.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{LazyLock, Mutex},
};

use anyhow::{Context as _, Result, bail};
use regex::Regex;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::{
    configuration::Profile,
    dotnet::{self, Problem, Severity},
    solution::{Needs, Node},
    steps::Verb,
};

pub fn is_project(path: &Path) -> bool {
    path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("uproject"))
}

/// The JSON of a `.uproject`, or nothing.
fn read(path: &Path) -> Value {
    let bytes = std::fs::read(path).unwrap_or_default();
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).unwrap_or_default()
}

/// The engine that the project names: a version, the id of one that was built
/// here, a folder, or nothing if the project is in the engine's own folder.
fn association(project: &Path) -> String {
    read(project)["EngineAssociation"].as_str().unwrap_or_default().trim().to_string()
}

// What it is made of

/// Its engine, modules and plugins.
pub fn needs(project: &Path) -> Needs {
    let file = read(project);
    let list = |key: &str| file[key].as_array().cloned().unwrap_or_default();
    let name = |one: &Value| one["Name"].as_str().map(str::to_string);
    let mut plugins: Vec<_> = list("Plugins").iter().filter(|one| one["Enabled"] == true).filter_map(name).collect();
    plugins.sort_by_key(|name| name.to_lowercase());
    let engine = engine(project);
    let version = engine.as_deref().and_then(version).unwrap_or_else(|| association(project));
    let title = format!("Unreal Engine {version}");
    Needs {
        engine: Some(if engine.is_some() { title } else { format!("{} (not found)", title.trim_end()) }),
        modules: list("Modules").iter().filter_map(name).collect(),
        plugins,
        ..Needs::default()
    }
}

/// The ways to start it.
pub fn profiles() -> Vec<Profile> {
    let profile = |name: &str, args: &str| Profile { name: name.into(), args: args.into(), ..Profile::default() };
    vec![profile("Editor", ""), profile("Game", "-game")]
}

/// Its files for the explorer: what people write, without what the engine
/// makes and without assets, which only the editor opens.
pub fn files(dir: &Path) -> Vec<Node> {
    let folders = ["Config", "Content", "Plugins", "Shaders", "Source"];
    list(dir, &|name| folders.iter().any(|one| one.eq_ignore_ascii_case(name)))
}

/// Folders that tools fill, in small letters.
const MADE: [&str; 6] = ["binaries", "deriveddatacache", "intermediate", "saved", "node_modules", "__pycache__"];
const ASSETS: [&str; 5] = ["uasset", "umap", "uexp", "ubulk", "uproject"];

fn is_asset(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, kind)| ASSETS.iter().any(|one| kind.eq_ignore_ascii_case(one)))
}

fn list(dir: &Path, wanted: &dyn Fn(&str) -> bool) -> Vec<Node> {
    let (mut dirs, mut here) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name().to_string_lossy().to_lowercase());
        // file_type does not follow links, so a link cycle cannot recurse.
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            if wanted(&name) && !name.starts_with('.') && !MADE.contains(&&*name) {
                dirs.push((name, path));
            }
        } else if kind.is_file() && !is_asset(&name) {
            here.push((name, path));
        }
    }
    dirs.sort();
    here.sort();
    let dirs = dirs.into_iter().filter_map(|(_, path)| {
        let children = list(&path, &|_| true);
        // A folder with assets alone looks empty here.
        let empty = children.is_empty() && std::fs::read_dir(&path).is_ok_and(|mut inside| inside.next().is_some());
        (!empty).then_some(Node::Dir { path, children })
    });
    dirs.chain(here.into_iter().map(|(_, path)| Node::File(path))).collect()
}

// The engine

#[cfg(windows)]
const PLATFORM: (&str, &str, &str) = ("Win64", "Build.bat", "Win64/UnrealEditor.exe");
#[cfg(target_os = "macos")]
const PLATFORM: (&str, &str, &str) =
    ("Mac", "Mac/Build.sh", "Mac/UnrealEditor.app/Contents/MacOS/UnrealEditor");
#[cfg(not(any(windows, target_os = "macos")))]
const PLATFORM: (&str, &str, &str) = ("Linux", "Linux/Build.sh", "Linux/UnrealEditor");

fn script(engine: &Path) -> PathBuf {
    engine.join("Engine/Build/BatchFiles").join(PLATFORM.1).components().collect()
}

fn editor(engine: &Path) -> PathBuf {
    engine.join("Engine/Binaries").join(PLATFORM.2).components().collect()
}

/// What is left of a removed engine has neither.
fn is_engine(folder: &Path) -> bool {
    script(folder).is_file() || editor(folder).is_file()
}

/// The part of a project's engine that has its files.
pub fn engine_files(project: &Path) -> Option<PathBuf> {
    Some(engine(project)?.join("Engine"))
}

/// What a folder holds, folders first.
pub type Listing = Vec<(PathBuf, bool)>;

/// One folder of an engine, without what tools make and without assets. At
/// the top only what people read is left.
pub fn listing(dir: &Path, top: bool) -> Listing {
    const TOP: [&str; 4] = ["config", "plugins", "shaders", "source"];
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|entry| {
        let (name, kind) = (entry.file_name().to_string_lossy().to_lowercase(), entry.file_type().ok()?);
        let shown = match kind.is_dir() {
            true if top => TOP.contains(&&*name),
            true => !name.starts_with('.') && !MADE.contains(&&*name),
            false => !top && kind.is_file() && !is_asset(&name),
        };
        shown.then(|| (!kind.is_dir(), name, entry.path()))
    });
    let mut entries: Vec<_> = entries.collect();
    entries.sort();
    entries.into_iter().map(|(file, _, path)| (path, !file)).collect()
}

/// "UE5", for the folder with the files of an engine.
pub fn nickname(files: &Path) -> String {
    let version = files.parent().and_then(version).unwrap_or_default();
    format!("UE{}", version.split('.').next().unwrap_or_default())
}

/// The files of the engines that were found, and whether each was installed
/// rather than built here.
static ENGINES: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());

/// Whether a file belongs to an installed engine. Nobody means to change
/// those.
pub fn is_installed(path: &Path) -> bool {
    ENGINES.lock().unwrap().iter().any(|(engine, installed)| *installed && path.starts_with(engine))
}

/// Whether a file belongs to an engine.
pub fn of_engine(path: &Path) -> bool {
    ENGINES.lock().unwrap().iter().any(|(engine, _)| path.starts_with(engine))
}

/// Whether a build makes this file.
pub fn is_made(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str().eq_ignore_ascii_case("intermediate"))
}

/// "5.9.0", as the engine says itself.
pub fn version(engine: &Path) -> Option<String> {
    let said = read(&engine.join("Engine/Build/Build.version"));
    let part = |name: &str| said[name].as_u64();
    Some(format!("{}.{}.{}", part("MajorVersion")?, part("MinorVersion")?, part("PatchVersion")?))
}

/// The folder of the engine that a project is for. What was found is kept, as
/// looking for it asks the registry and each drive.
pub fn engine(project: &Path) -> Option<PathBuf> {
    static FOUND: LazyLock<Mutex<HashMap<(PathBuf, String), PathBuf>>> = LazyLock::new(Mutex::default);
    let key = (project.to_path_buf(), association(project));
    let known = FOUND.lock().unwrap().get(&key).cloned();
    if let Some(folder) = known.filter(|folder| is_engine(folder)) {
        return Some(folder);
    }
    let folder = find(project, &key.1)?;
    // A project can lie in the folder of the engine, beside this one.
    let files = folder.join("Engine");
    let installed = files.join("Build/InstalledBuild.txt").is_file();
    let mut engines = ENGINES.lock().unwrap();
    if !engines.iter().any(|(known, _)| *known == files) {
        engines.push((files, installed));
    }
    drop(engines);
    FOUND.lock().unwrap().insert(key, folder.clone());
    Some(folder)
}

fn find(project: &Path, association: &str) -> Option<PathBuf> {
    let real = |folder: &PathBuf| is_engine(folder);
    let dir = project.parent()?;
    if association.is_empty() {
        return dir.ancestors().map(Path::to_path_buf).find(real);
    }
    if association.contains(['/', '\\']) {
        return Some(crate::solution::resolve(dir, association)).filter(real).or_else(|| Some(association.into()).filter(real));
    }
    installed(association).into_iter().find(real)
}

/// Where an engine may be: where it says it was installed, and where the
/// launcher puts them.
#[cfg(windows)]
fn installed(association: &str) -> Vec<PathBuf> {
    let mut places = Vec::new();
    places.extend(registry(r"HKCU\Software\Epic Games\Unreal Engine\Builds", association));
    places.extend(registry(&format!(r"HKLM\SOFTWARE\EpicGames\Unreal Engine\{association}"), "InstalledDirectory"));
    if association.starts_with('{') {
        return places;
    }
    let list = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_default();
    places.extend(launched(&read(&list.join(r"Epic\UnrealEngineLauncher\LauncherInstalled.dat")), association));
    for drive in 'C'..='Z' {
        for folder in [r"Program Files\Epic Games", "Epic Games"] {
            places.push(format!(r"{drive}:\{folder}\UE_{association}").into());
        }
    }
    places
}

#[cfg(not(windows))]
fn installed(_: &str) -> Vec<PathBuf> {
    Vec::new()
}

/// The engine in the launcher's list of what it installed.
#[cfg_attr(not(windows), allow(dead_code))]
fn launched(list: &Value, association: &str) -> Option<PathBuf> {
    let name = format!("UE_{association}");
    let mut all = list["InstallationList"].as_array()?.iter();
    all.find(|one| one["AppName"] == *name)?["InstallLocation"].as_str().map(PathBuf::from)
}

#[cfg(windows)]
fn registry(key: &str, name: &str) -> Option<PathBuf> {
    let done = dotnet::hidden(Command::new("reg").args(["query", key, "/v", name])).output().ok()?;
    let text = String::from_utf8_lossy(&done.stdout).into_owned();
    text.lines().find_map(|line| Some(line.split_once("REG_SZ")?.1.trim().into()))
}

fn no_engine(project: &Path) -> String {
    match association(project).as_str() {
        "" => "The engine of this project was not found: it names none, and is not in the folder of one".into(),
        name => format!("Unreal Engine {name} was not found. Install it, or change EngineAssociation in the .uproject"),
    }
}

// Building and starting

/// The target that builds the editor with the project's code. A project
/// without code has none.
pub fn target(project: &Path) -> Option<String> {
    let source = project.with_file_name("Source");
    let mut targets: Vec<_> = std::fs::read_dir(source).ok()?.flatten().map(|entry| entry.path()).collect();
    targets.sort();
    targets.iter().find_map(|path| {
        let name = path.file_name()?.to_str()?.strip_suffix(".Target.cs")?;
        std::fs::read_to_string(path).ok()?.contains("TargetType.Editor").then(|| name.to_string())
    })
}

/// What builds the project, and how that is written.
pub fn build(project: &Path, verb: Verb) -> Result<(Command, Vec<String>)> {
    let target = target(project).context("This project has no C++ code to build")?;
    let engine = engine(project).with_context(|| no_engine(project))?;
    let script = script(&engine);
    let mut args = vec![target, PLATFORM.0.into(), "Development".into(), format!("-Project={}", project.display())];
    args.push("-WaitMutex".into());
    match verb {
        Verb::Build => {}
        Verb::Rebuild => args.push("-Rebuild".into()),
        Verb::Clean => args.push("-Clean".into()),
    }
    let mut command = Command::new(&script);
    command.args(&args).current_dir(project.parent().unwrap_or(project));
    let said = script.file_name().unwrap_or_default().to_string_lossy().into_owned();
    Ok((command, [vec![said], args].concat()))
}

const DATABASE: &str = "compile_commands.json";

/// The folder that says how each C++ file of the project is compiled. The
/// engine's build tool writes that, which takes a while. What it wrote
/// earlier serves at once, and is replaced when there is something newer.
pub fn database(project: &Path) -> Result<PathBuf> {
    let id: String = Sha256::digest(project.to_string_lossy().as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect();
    let name = project.file_stem().unwrap_or_default().to_string_lossy();
    let folder = dirs::data_local_dir().context("no folder for application data")?;
    let folder = folder.join("RiderCraft").join("unreal").join(format!("{name}-{id}"));
    if !folder.join(DATABASE).is_file() {
        write_database(project, &folder)?;
        return Ok(folder);
    }
    let (project, into) = (project.to_path_buf(), folder.clone());
    std::thread::spawn(move || {
        if let Err(error) = write_database(&project, &into) {
            log::warn!("how the C++ files are compiled: {error:#}");
        }
    });
    Ok(folder)
}

pub fn write_database(project: &Path, folder: &Path) -> Result<()> {
    std::fs::create_dir_all(folder)?;
    let (mut command, _) = build(project, Verb::Build)?;
    let fresh = format!("{}.json", std::process::id());
    // Any compiler will do: without this the tool wants clang.
    command.args(["-Mode=GenerateClangDatabase", "-Compiler=Default"]);
    command.arg(format!("-OutputDir={}", folder.display())).arg(format!("-OutputFilename={fresh}"));
    let done = dotnet::hidden(command.stdin(Stdio::null())).output().context("starting Unreal's build tool")?;
    let fresh = folder.join(fresh);
    let text = std::fs::read_to_string(&fresh);
    let _ = std::fs::remove_file(&fresh);
    if !done.status.success() || text.is_err() {
        let said = String::from_utf8_lossy(&done.stdout).into_owned() + &String::from_utf8_lossy(&done.stderr);
        let mut lines = said.lines().map(str::trim).filter(|line| !line.is_empty());
        let why = lines.clone().find(|line| line.to_lowercase().contains("error")).or(lines.next_back());
        bail!("{}", why.unwrap_or("Unreal's build tool failed"));
    }
    let list = own_commands(&text?, project.parent().unwrap_or(project))?;
    std::fs::write(&fresh, list)?;
    std::fs::rename(&fresh, folder.join(DATABASE)).context("replacing the list of C++ files")
}

/// Leaves the files that people write in the project. The rest would have the
/// server read all of an engine that is built here.
fn own_commands(list: &str, dir: &Path) -> Result<String> {
    let mut list: Vec<Value> = serde_json::from_str(list).context("reading how the C++ files are compiled")?;
    let small = |path: &Path| path.to_string_lossy().replace('\\', "/").to_lowercase();
    let dir = small(dir) + "/";
    list.retain(|one| {
        let file = Path::new(one["file"].as_str().unwrap_or_default());
        small(file).starts_with(&dir) && !is_made(file)
    });
    for one in &mut list {
        let command = one["command"].as_str().unwrap_or_default();
        // clang says it reads macros the old way, though it does not.
        if command.contains("cl.exe") {
            one["command"] = format!("{} /U_MSVC_TRADITIONAL", command.trim_end()).into();
        }
    }
    Ok(serde_json::to_string(&list)?)
}

/// The editor that opens the project, which has to be built. On Windows there
/// is a second one, which is the same but writes its log to a terminal.
pub fn program(project: &Path) -> Result<PathBuf> {
    let editor = editor(&engine(project).with_context(|| no_engine(project))?);
    let talks = editor.with_file_name("UnrealEditor-Cmd.exe");
    Ok(if cfg!(windows) && talks.is_file() { talks } else { editor })
}

/// Where a C++ class is, from its name without the `A` or `U`: in the project,
/// or else in the engine.
pub fn class(project: &Path, name: &str) -> Option<(PathBuf, u32)> {
    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    let pattern = Regex::new(&format!(r"^\s*class\s+(?:\w+\s+)*[AUI]{name}\b[^;]*$")).ok()?;
    let find = |path: &Path| {
        let text = std::fs::read(path).ok()?;
        let line = String::from_utf8_lossy(&text).lines().position(|line| pattern.is_match(line))?;
        Some((path.to_path_buf(), line as u32 + 1))
    };
    let parts = |root: &Path| ["Source", "Plugins"].map(|part| root.join(part));
    let engine = engine_files(project);
    [project.parent(), engine.as_deref()].into_iter().flatten().find_map(|root| {
        let mut headers = Vec::new();
        parts(root).iter().for_each(|part| headers_in(part, &mut headers));
        // Nearly all are in a file of their name.
        let named = |path: &PathBuf| path.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case(name));
        let (own, others): (Vec<_>, Vec<_>) = headers.into_iter().partition(named);
        own.iter().chain(&others).find_map(|path| find(path))
    })
}

fn headers_in(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, Ok(kind)) = (entry.path(), entry.file_type()) else { continue };
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if kind.is_dir() && !MADE.contains(&&*name) {
            headers_in(&path, found);
        } else if kind.is_file() && name.ends_with(".h") {
            found.push(path);
        }
    }
}

/// A problem in a line of the build. One without a file of its own is shown
/// at the project.
pub fn problem(line: &str, project: &Path) -> Option<Problem> {
    let line = line.trim();
    if let Some(problem) = dotnet::parse_problem(line) {
        return Some(problem);
    }
    let of = |severity, path: &Path, at: u32, code: &str, message: &str| {
        Some(Problem { severity, path: path.into(), line: at, column: 1, code: code.into(), message: message.trim().into() })
    };
    // "Unreal said no" in words: the editor has the code loaded.
    if line.starts_with("Unable to build while Live Coding is active") {
        return of(Severity::Error, project, 1, "", line);
    }
    // `a.cpp(3): fatal error C1083: …` of the compiler, `a.h(3): Error: …` of
    // the header tool.
    let marks = [
        ("): fatal error ", Severity::Error),
        ("): Error: ", Severity::Error),
        ("): Warning: ", Severity::Warning),
    ];
    for (mark, severity) in marks {
        if let Some((place, rest)) = line.split_once(mark)
            && let Some((path, at)) = place.rsplit_once('(')
            && let Ok(at) = at.split(',').next().unwrap_or_default().trim().parse()
        {
            let (code, message) = match mark.contains("fatal") {
                true => rest.split_once(": ").unwrap_or(("", rest)),
                false => ("", rest),
            };
            return of(severity, Path::new(path), at, code, message);
        }
    }
    // `a.obj : error LNK2019: …`, `a.dll : fatal error LNK1120: …`.
    let marks = [
        (" : fatal error ", Severity::Error),
        (" : error ", Severity::Error),
        (" : warning ", Severity::Warning),
    ];
    marks.into_iter().find_map(|(mark, severity)| {
        let (code, message) = line.split_once(mark)?.1.split_once(": ")?;
        code.starts_with("LNK").then(|| of(severity, project, 1, code, message))?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("ridercraft-unreal-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = name.split('/').fold(self.0.clone(), |path, part| path.join(part));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_class_is_found_by_its_name() {
        let folder = Folder::new("class");
        let project = folder.write("Game.uproject", r#"{"EngineAssociation": "0.1"}"#);
        folder.write("Source/Game/A.h", "class ADoor;\n");
        let door = folder.write("Source/Game/Door.h", "class AKey;\nUCLASS()\nclass GAME_API ADoor final : public AActor\n{\n");
        let key = folder.write("Plugins/Keys/Source/Keys/Other.h", "class UDoorKey : public UObject {\n");
        folder.write("Intermediate/Lost.h", "class ALost {\n");
        assert_eq!(class(&project, "Door"), Some((door, 3)));
        assert_eq!(class(&project, "DoorKey"), Some((key, 1)));
        assert_eq!((class(&project, "Lost"), class(&project, "Do.r"), class(&project, "")), (None, None, None));
    }

    const GAME: &str = "\u{feff}{\"EngineAssociation\": \"\", \"Modules\": [{\"Name\": \"Game\"}], \"Plugins\": [
        {\"Name\": \"Niagara\", \"Enabled\": true}, {\"Name\": \"Fab\", \"Enabled\": false}]}";

    #[test]
    fn finds_the_engine_around_a_project_and_builds_with_it() {
        let folder = Folder::new("engine");
        let project = folder.write("My Game/Game.uproject", GAME);
        assert_eq!(needs(&project).engine.as_deref(), Some("Unreal Engine (not found)"));
        assert!(build(&project, Verb::Build).unwrap_err().to_string().contains("no C++"));

        folder.write("My Game/Source/Game.Target.cs", "Type = TargetType.Game;");
        folder.write("My Game/Source/GameEditor.Target.cs", "Type = TargetType.Editor;");
        assert!(build(&project, Verb::Build).unwrap_err().to_string().contains("not found"));

        std::fs::create_dir_all(script(&folder.0).parent().unwrap()).unwrap();
        std::fs::write(script(&folder.0), "").unwrap();
        folder.write("Engine/Build/Build.version", r#"{"MajorVersion": 5, "MinorVersion": 9, "PatchVersion": 1}"#);
        let needs = needs(&project);
        assert_eq!(needs.engine.as_deref(), Some("Unreal Engine 5.9.1"));
        assert_eq!((needs.modules, needs.plugins), (vec!["Game".to_string()], vec!["Niagara".to_string()]));

        let (_, said) = build(&project, Verb::Rebuild).unwrap();
        assert_eq!(said[1..4], ["GameEditor", PLATFORM.0, "Development"]);
        assert_eq!(said[4], format!("-Project={}", project.display()));
        assert_eq!(said.last().unwrap(), "-Rebuild");
        assert_eq!(program(&project).unwrap(), editor(&folder.0));
        if cfg!(windows) {
            let talks = folder.write("Engine/Binaries/Win64/UnrealEditor-Cmd.exe", "");
            assert_eq!(program(&project).unwrap(), talks);
        }
    }

    #[test]
    fn shows_what_people_write() {
        let folder = Folder::new("files");
        for name in [
            "Game.uproject", "Game.sln", "Source/Game/Game.cpp", "Config/DefaultEngine.ini", "Content/Maps/A.umap",
            "Content/Data/names.csv", "Plugins/P/P.uplugin", "Plugins/P/Intermediate/x.h", "Plugins/P/Source/P.cpp",
            "Saved/log.txt", "Binaries/a.dll", "References/other.txt",
        ] {
            folder.write(name, "");
        }
        fn names(nodes: &[Node], base: &Path, all: &mut Vec<String>) {
            for node in nodes {
                match node {
                    Node::Dir { children, .. } => names(children, base, all),
                    Node::File(path) => all.push(path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/")),
                }
            }
        }
        let (nodes, mut all) = (files(&folder.0), Vec::new());
        names(&nodes, &folder.0, &mut all);
        assert_eq!(all, [
            "Config/DefaultEngine.ini", "Content/Data/names.csv", "Plugins/P/Source/P.cpp", "Plugins/P/P.uplugin",
            "Source/Game/Game.cpp", "Game.sln",
        ]);
        assert!(!format!("{nodes:?}").contains("Maps"));
    }

    #[test]
    fn tells_how_only_own_files_are_compiled() {
        let one = |file: &str| serde_json::json!({ "file": file, "command": r#""C:/VC/cl.exe" @"a.rsp" "# });
        let list = serde_json::json!([
            one("C:/G/Source/A.cpp"), one("C:/G/Intermediate/Build/A.gen.cpp"), one("C:/UE/Engine/Source/B.cpp"), one("C:/G2/C.cpp"),
        ]);
        let left: Vec<Value> = serde_json::from_str(&own_commands(&list.to_string(), Path::new(r"c:\G")).unwrap()).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0]["file"], "C:/G/Source/A.cpp");
        assert_eq!(left[0]["command"], r#""C:/VC/cl.exe" @"a.rsp" /U_MSVC_TRADITIONAL"#);
    }

    #[test]
    fn lists_an_engine_one_folder_at_a_time() {
        let folder = Folder::new("listing");
        for name in ["Source/Core/A.h", "Source/b.txt", "Source/Binaries/x", "Source/M.UASSET", "Content/x", "Config/a.ini", "top.txt"] {
            folder.write(&format!("Engine/{name}"), "");
        }
        let names = |dir: &str, top| -> Vec<_> {
            let list = listing(&folder.0.join(dir), top).into_iter();
            list.map(|(path, folder)| (path.file_name().unwrap().to_string_lossy().into_owned(), folder)).collect()
        };
        assert_eq!(names("Engine", true), [("Config".into(), true), ("Source".into(), true)]);
        assert_eq!(names("Engine/Source", false), [("Core".into(), true), ("b.txt".into(), false)]);
    }

    #[test]
    fn reads_the_problems_of_a_build() {
        let project = Path::new("/g/Game.uproject");
        let read = |line: &str| {
            let one = problem(line, project)?;
            Some((one.severity, one.path.to_string_lossy().into_owned(), one.line, one.column, one.code))
        };
        let error = |path: &str, line, column, code: &str| Some((Severity::Error, path.to_string(), line, column, code.to_string()));
        assert_eq!(read(r"D:\My Game\A.cpp(12): error C2065: 'x': undeclared identifier"), error(r"D:\My Game\A.cpp", 12, 1, "C2065"));
        assert_eq!(read(r"D:\A.cpp(12,7): error C2065: 'x': undeclared"), error(r"D:\A.cpp", 12, 7, "C2065"));
        assert_eq!(read(r"D:\A.cpp(1): fatal error C1083: Cannot open include file: 'x.h'"), error(r"D:\A.cpp", 1, 1, "C1083"));
        assert_eq!(read(r"D:\A.h(8): Error: Unable to find 'class' with name 'UX'"), error(r"D:\A.h", 8, 1, ""));
        assert_eq!(read("A.cpp.obj : error LNK2019: unresolved external symbol"), error("/g/Game.uproject", 1, 1, "LNK2019"));
        assert_eq!(read("Game.dll : fatal error LNK1120: 1 unresolved externals"), error("/g/Game.uproject", 1, 1, "LNK1120"));
        assert_eq!(read(r"D:\A.cpp(12): note: see declaration of 'x'"), None);
        assert_eq!(read("Result: Failed (OtherCompilationError)"), None);
    }

    #[test]
    fn reads_the_list_of_the_launcher() {
        let list = serde_json::json!({ "InstallationList": [
            { "AppName": "Fab", "InstallLocation": "D:\\Fab" }, { "AppName": "UE_5.9", "InstallLocation": "D:\\UE_5.9" },
        ] });
        assert_eq!(launched(&list, "5.9"), Some("D:\\UE_5.9".into()));
        assert_eq!(launched(&list, "5.8"), None);
    }
}
