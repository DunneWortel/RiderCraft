//! What is done to start configurations: what goes before them, in order.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, Result, bail, ensure};

use crate::{
    configuration::{Before, Configuration, Tool},
    debug,
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Verb {
    #[default]
    Build,
    Rebuild,
    Clean,
}

impl Verb {
    pub const ALL: [Self; 3] = [Self::Build, Self::Rebuild, Self::Clean];

    pub fn name(self) -> &'static str {
        match self {
            Self::Build => "Build",
            Self::Rebuild => "Rebuild",
            Self::Clean => "Clean",
        }
    }
}

/// What `dotnet` builds or cleans.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Build {
    pub verb: Verb,
    /// A project or the solution.
    pub target: PathBuf,
    /// All of them if there is none here.
    pub framework: Option<String>,
}

impl Build {
    /// What stands before the target.
    pub fn args(&self) -> Vec<String> {
        let mut args: Vec<_> = match self.verb {
            Verb::Build => &["build"][..],
            Verb::Rebuild => &["build", "--no-incremental"],
            Verb::Clean => &["clean"],
        }.iter().map(|arg| arg.to_string()).collect();
        if let Some(framework) = &self.framework {
            args.extend(["--framework".to_string(), framework.clone()]);
        }
        args
    }

    /// "Rebuild Shop.slnx".
    pub fn title(&self) -> String {
        format!("{} {}", self.verb.name(), self.target.file_name().unwrap_or_default().to_string_lossy())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Build(Build),
    Tool(Tool),
    /// Runs one and goes on when it has ended.
    Finish(Configuration),
    /// Starts one that was asked for.
    Start(Configuration),
}

/// What runs a tool of this solution.
pub fn command(tool: &Tool, solution: &Path) -> Command {
    let dir = solution.parent().unwrap_or(Path::new(".")).join(tool.dir.trim());
    let mut command = Command::new(find(tool.program.trim(), &dir, &places()));
    command.args(debug::split(&tool.args)).current_dir(dir);
    command
}

/// The folders that programs are looked for in.
fn places() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
}

/// Finds scripts as `npm.cmd` by their short names, as a shell does. Only
/// Windows needs that.
fn find(program: &str, dir: &Path, places: &[PathBuf]) -> PathBuf {
    let path = Path::new(program);
    let here = path.components().count() > 1;
    let near = if here { dir.join(path) } else { path.to_path_buf() };
    if cfg!(not(windows)) {
        return near;
    }
    let folders = if here { vec![dir.to_path_buf()] } else { places.to_vec() };
    let ends = std::env::var("PATHEXT").unwrap_or(".COM;.EXE;.BAT;.CMD".into());
    let named = |folder: &PathBuf| {
        let whole = path.extension().map(|_| folder.join(path));
        let ended = ends.split(';').map(|end| folder.join(format!("{program}{}", end.to_lowercase())));
        whole.into_iter().chain(ended).find(|path| path.is_file())
    };
    folders.iter().find_map(named).unwrap_or(near)
}

/// The configurations that start with this one: itself, or the parts of a
/// compound.
pub fn parts(chosen: &Configuration, all: &[Configuration]) -> Result<Vec<Configuration>> {
    let Some(names) = &chosen.parts else { return Ok(vec![chosen.clone()]) };
    ensure!(!names.is_empty(), "{} has no configurations in it", chosen.name);
    // One that is there twice would run beside itself.
    let twice = names.iter().enumerate().find(|(at, name)| names[..*at].contains(name));
    ensure!(twice.is_none(), "{} has a configuration in it twice", chosen.name);
    names.iter().map(|name| single(name, all).cloned()).collect()
}

/// One that is no compound, by its name.
fn single<'a>(name: &str, all: &'a [Configuration]) -> Result<&'a Configuration> {
    let found = all.iter().find(|one| one.name == name);
    let found = found.with_context(|| format!("There is no configuration named {name}"))?;
    ensure!(found.parts.is_none(), "{name} is a compound");
    Ok(found)
}

/// All that has to be done to start these: first what goes before any of
/// them, then the configurations themselves.
pub fn plan(parts: &[Configuration], all: &[Configuration], solution: &Path) -> Result<Vec<Step>> {
    let mut steps = Vec::new();
    for part in parts {
        prepare(part, all, solution, &mut Vec::new(), &mut steps)?;
    }
    steps.extend(parts.iter().cloned().map(Step::Start));
    Ok(steps)
}

fn prepare<'a>(
    one: &'a Configuration,
    all: &'a [Configuration],
    solution: &Path,
    trail: &mut Vec<&'a str>,
    steps: &mut Vec<Step>,
) -> Result<()> {
    if trail.contains(&one.name.as_str()) {
        bail!("{} would have to run before itself", one.name);
    }
    trail.push(&one.name);
    for before in &one.before {
        match before {
            Before::Project => {
                build(Build { target: one.project.clone(), framework: one.framework.clone(), ..Build::default() }, steps);
            }
            Before::Solution => build(Build { target: solution.to_path_buf(), ..Build::default() }, steps),
            Before::Configuration(name) => {
                let other = single(name, all)?;
                prepare(other, all, solution, trail, steps)?;
                steps.push(Step::Finish(other.clone()));
            }
            Before::Tool(tool) => {
                ensure!(!tool.program.trim().is_empty(), "{} has a program before it without a name", one.name);
                steps.push(Step::Tool(tool.clone()));
            }
        }
    }
    trail.pop();
    Ok(())
}

/// Leaves out a build that was just done: only what ran since may have changed
/// what it is made from.
fn build(build: Build, steps: &mut Vec<Step>) {
    let step = Step::Build(build);
    let done = steps.iter().rev().take_while(|step| matches!(step, Step::Build(_))).any(|done| *done == step);
    if !done {
        steps.push(step);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Build, Step, find, parts, plan};
    use crate::configuration::{Before, Configuration, Tool};

    fn one(name: &str, before: &[Before]) -> Configuration {
        let project = format!("{name}.csproj").into();
        Configuration { name: name.into(), project, before: before.to_vec(), ..Configuration::default() }
    }

    fn compound(name: &str, parts: &[&str]) -> Configuration {
        let parts = parts.iter().map(|part| part.to_string()).collect();
        Configuration { name: name.into(), parts: Some(parts), ..Configuration::default() }
    }

    /// The steps in short: `b` builds, `t` a tool, `f` waits, `s` starts.
    fn told(chosen: &str, all: &[Configuration]) -> String {
        let chosen = all.iter().find(|one| one.name == chosen).unwrap();
        let steps = parts(chosen, all).and_then(|parts| plan(&parts, all, Path::new("All.sln")));
        let tell = |step: Step| match step {
            Step::Build(Build { target, .. }) => format!("b {}", target.file_stem().unwrap().to_str().unwrap()),
            Step::Tool(tool) => format!("t {}", tool.program),
            Step::Finish(one) => format!("f {}", one.name),
            Step::Start(one) => format!("s {}", one.name),
        };
        match steps {
            Ok(steps) => steps.into_iter().map(tell).collect::<Vec<_>>().join(", "),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn a_project_is_built_before_it_starts() {
        assert_eq!(told("Web", &[Configuration { name: "Web".into(), project: "Web.csproj".into(), ..Default::default() }]), "b Web, s Web");
        assert_eq!(told("Web", &[one("Web", &[])]), "s Web");
    }

    #[test]
    fn steps_keep_their_order() {
        let tool = Before::Tool(Tool { program: "npm".into(), ..Tool::default() });
        let seed = Before::Configuration("Seed".into());
        let all = [
            one("Web", &[Before::Project, tool, seed, Before::Project]),
            one("Seed", &[Before::Project, Before::Solution]),
        ];
        assert_eq!(told("Web", &all), "b Web, t npm, b Seed, b All, f Seed, b Web, s Web");
    }

    #[test]
    fn the_parts_of_a_compound_start_together() {
        let solution = [Before::Solution];
        let all = [one("Web", &solution), one("Api", &solution), compound("Both", &["Web", "Api"])];
        assert_eq!(told("Both", &all), "b All, s Web, s Api");
        let all = [one("Web", &[]), compound("Both", &["Web"]), compound("Nested", &["Both"]), compound("None", &[])];
        assert_eq!(told("Nested", &all), "Both is a compound");
        assert_eq!(told("None", &all), "None has no configurations in it");
        assert_eq!(told("Gone", &[compound("Gone", &["Old"])]), "There is no configuration named Old");
    }

    #[cfg(windows)]
    #[test]
    fn scripts_are_found_by_their_short_names() {
        let dir = std::env::temp_dir().join(format!("ridercraft-steps-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("tools")).unwrap();
        for name in ["tools/npm", "tools/npm.cmd", "tools/v1.2.exe"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        let tools = dir.join("tools");
        let found = |program: &str| find(program, &dir, std::slice::from_ref(&tools));
        // What has no ending there is for other systems.
        assert_eq!(found("npm"), tools.join("npm.cmd"));
        assert_eq!(found("npm.cmd"), tools.join("npm.cmd"));
        assert_eq!(found("v1.2"), tools.join("v1.2.exe"));
        assert_eq!(found("tools/npm").canonicalize().unwrap(), tools.join("npm.cmd").canonicalize().unwrap());
        assert_eq!(found("gone"), Path::new("gone"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nothing_runs_before_itself() {
        let run = |name: &str| [Before::Configuration(name.into())];
        let all = [one("A", &run("B")), one("B", &run("A"))];
        assert_eq!(told("A", &all), "A would have to run before itself");
        // Twice after each other is something else.
        let twice = [run("C"), run("C")].concat();
        assert_eq!(told("D", &[one("D", &twice), one("C", &[])]), "f C, f C, s D");
    }
}
