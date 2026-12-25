//! What is done to start configurations: what goes before them, in order.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};

use crate::configuration::{Before, Configuration, Tool};

/// What `dotnet build` builds.
#[derive(Clone, Debug, PartialEq)]
pub struct Build {
    /// A project or the solution.
    pub target: PathBuf,
    /// All of them if there is none here.
    pub framework: Option<String>,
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

/// The configurations that start with this one: itself, or the parts of a
/// compound.
pub fn parts(chosen: &Configuration, all: &[Configuration]) -> Result<Vec<Configuration>> {
    let Some(names) = &chosen.parts else { return Ok(vec![chosen.clone()]) };
    ensure!(!names.is_empty(), "{} has no configurations in it", chosen.name);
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
                build(Build { target: one.project.clone(), framework: one.framework.clone() }, steps);
            }
            Before::Solution => build(Build { target: solution.to_path_buf(), framework: None }, steps),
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

    use super::{Build, Step, parts, plan};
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
