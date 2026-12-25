//! Run configurations: which project to start, and how.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    settings,
    solution::{Project, Scan},
};

const STORE: &str = "run.json";

/// Something that is done before a configuration starts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Before {
    /// Builds the configuration's project.
    Project,
    /// Builds the solution.
    Solution,
    /// Runs another one, by its name, until it ends.
    Configuration(String),
    Tool(Tool),
}

/// Any program, to run until it ends.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tool {
    pub program: String,
    pub args: String,
    /// Relative to the solution's folder, which it is if empty.
    pub dir: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Configuration {
    pub name: String,
    /// The project file. Stored relative to the solution.
    pub project: PathBuf,
    /// The one of `launchSettings.json` that it starts with.
    pub profile: Option<String>,
    /// The first one of the project if there is none here.
    pub framework: Option<String>,
    /// Instead of those of the profile, unless empty.
    pub args: String,
    /// Relative to the project's folder. The profile's if empty.
    pub dir: String,
    /// On top of those of the profile.
    pub env: Vec<(String, String)>,
    /// In this order. If one fails, nothing starts.
    pub before: Vec<Before>,
    /// The names of those that start together, if this is a compound. It has
    /// no project then.
    pub parts: Option<Vec<String>>,
}

impl Default for Configuration {
    fn default() -> Self {
        Self {
            name: String::new(),
            project: PathBuf::new(),
            profile: None,
            framework: None,
            args: String::new(),
            dir: String::new(),
            env: Vec::new(),
            before: vec![Before::Project],
            parts: None,
        }
    }
}

/// A way to start a project, of its `launchSettings.json` or what an engine has.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    pub name: String,
    pub args: String,
    pub dir: String,
    pub env: Vec<(String, String)>,
}

impl Profile {
    /// Those of a project that start the project itself.
    pub fn read(project: &Path) -> Vec<Self> {
        if crate::unreal::is_project(project) {
            return crate::unreal::profiles();
        }
        let path = project.with_file_name("Properties").join("launchSettings.json");
        let Ok(text) = std::fs::read(path) else { return Vec::new() };
        let text = text.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&text);
        let settings = serde_json::from_slice(text).inspect_err(|error| log::warn!("launchSettings.json: {error}"));
        Self::parse(&settings.unwrap_or_default())
    }

    fn parse(settings: &Value) -> Vec<Self> {
        let string = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let profiles = settings["profiles"].as_object().into_iter().flatten();
        let own = profiles.filter(|(_, profile)| profile["commandName"] == "Project");
        let read = own.map(|(name, profile)| {
            let mut env = vec![("DOTNET_LAUNCH_PROFILE".to_string(), name.clone())];
            if let Some(urls) = profile["applicationUrl"].as_str() {
                env.push(("ASPNETCORE_URLS".into(), urls.into()));
            }
            let variables = profile["environmentVariables"].as_object().into_iter().flatten();
            env.extend(variables.map(|(name, value)| (name.clone(), string(value))));
            let (args, dir) = (string(&profile["commandLineArgs"]), string(&profile["workingDirectory"]));
            Self { name: name.clone(), args, dir, env }
        });
        read.collect()
    }
}

impl Configuration {
    /// Those a project has without anyone making them.
    fn automatic(project: &Project, profiles: &[Profile]) -> Vec<Self> {
        let plain = Self { name: project.name.clone(), project: project.path.clone(), ..Self::default() };
        if profiles.is_empty() {
            return vec![plain];
        }
        let named = profiles.iter().map(|profile| Self {
            name: match profile.name == project.name {
                true => project.name.clone(),
                false => format!("{}: {}", project.name, profile.name),
            },
            profile: Some(profile.name.clone()),
            ..plain.clone()
        });
        named.collect()
    }

    /// The profile it starts with, as it is in the file now.
    pub fn profile(&self) -> Result<Option<Profile>> {
        let Some(name) = &self.profile else { return Ok(None) };
        let found = Profile::read(&self.project).into_iter().find(|profile| profile.name == *name);
        found.map(Some).with_context(|| format!("launchSettings.json has no profile \"{name}\""))
    }

    /// Has what names another one follow it to a new name.
    pub fn renamed(&mut self, old: &str, new: &str) {
        let before = self.before.iter_mut().filter_map(|before| match before {
            Before::Configuration(name) => Some(name),
            _ => None,
        });
        for name in before.chain(self.parts.iter_mut().flatten()).filter(|name| *name == old) {
            *name = new.to_string();
        }
    }

    /// Drops what names one that is gone.
    pub fn forget(&mut self, gone: &str) {
        self.before.retain(|before| !matches!(before, Before::Configuration(name) if name == gone));
        if let Some(parts) = &mut self.parts {
            parts.retain(|name| name != gone);
        }
    }

    /// Its variables as they are typed: one on each line.
    pub fn env_text(&self) -> String {
        self.env.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("\n")
    }

    /// Reads such lines. Fails with the one that is not a variable.
    pub fn parse_env(text: &str) -> Result<Vec<(String, String)>, String> {
        let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
        let read = lines.map(|line| match line.split_once('=') {
            Some((name, value)) if !name.trim().is_empty() => Ok((name.trim().to_string(), value.trim().to_string())),
            _ => Err(line.to_string()),
        });
        read.collect()
    }
}

/// What is kept of one solution between runs.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Stored {
    chosen: String,
    configurations: Vec<Configuration>,
}

/// The run configurations of the open solution.
#[derive(Default)]
pub struct Configurations {
    solution: PathBuf,
    all: Vec<Configuration>,
    automatic: Vec<Configuration>,
    /// Those the user made or changed. One with the name of an automatic one
    /// takes its place.
    own: Vec<Configuration>,
    chosen: usize,
}

impl Configurations {
    /// Those of a solution that was just opened.
    pub fn load(scan: &Scan) -> Self {
        let mut all = settings::read::<BTreeMap<PathBuf, Stored>>(STORE).unwrap_or_default();
        Self::with(scan, all.remove(&scan.solution.path).unwrap_or_default())
    }

    fn with(scan: &Scan, stored: Stored) -> Self {
        let solution = scan.solution.path.clone();
        let mut own = stored.configurations;
        for one in &mut own {
            if one.parts.is_none() && one.project.is_relative() {
                one.project = crate::solution::resolve(scan.solution.dir(), &one.project.to_string_lossy());
            }
        }
        let mut this = Self { solution, own, ..Self::default() };
        this.follow(scan);
        this.chosen = this.all.iter().position(|one| one.name == stored.chosen).unwrap_or(0);
        this
    }

    /// Takes over what changed in the solution.
    pub fn follow(&mut self, scan: &Scan) {
        let projects = scan.runnable.iter().zip(&scan.profiles);
        self.automatic = projects.flat_map(|(project, profiles)| Configuration::automatic(project, profiles)).collect();
        self.list();
    }

    fn list(&mut self) {
        let old = self.chosen().cloned();
        let own = |name: &str| self.own.iter().find(|own| own.name == name);
        let mut all: Vec<_> = self.automatic.iter().map(|one| own(&one.name).unwrap_or(one).clone()).collect();
        all.extend(self.own.iter().filter(|own| !self.is_automatic(&own.name)).cloned());
        self.all = all;
        let find = |same: &dyn Fn(&Configuration, &Configuration) -> bool| {
            old.as_ref().and_then(|old| self.all.iter().position(|one| same(one, old)))
        };
        let found = find(&|one, old| one.name == old.name && one.project == old.project);
        let same = |one: &Configuration, old: &Configuration| old.parts.is_none() && one.project == old.project;
        self.chosen = found.or_else(|| find(&same)).unwrap_or(0);
    }

    pub fn all(&self) -> &[Configuration] {
        &self.all
    }

    pub fn chosen(&self) -> Option<&Configuration> {
        self.all.get(self.chosen)
    }

    pub fn is_chosen(&self, at: usize) -> bool {
        self.chosen == at
    }

    pub fn choose(&mut self, at: usize) {
        self.chosen = at;
        self.save();
    }

    /// Whether the solution itself has one with this name.
    fn is_automatic(&self, name: &str) -> bool {
        self.automatic.iter().any(|one| one.name == name)
    }

    /// Those of the solution itself, without what was changed. `all` starts
    /// with them, in this order.
    pub fn automatic(&self) -> &[Configuration] {
        &self.automatic
    }

    /// Takes over a list that was edited, and which one of it to start.
    pub fn set(&mut self, all: Vec<Configuration>, chosen: usize) {
        self.own = all.iter().filter(|one| !self.automatic.contains(one)).cloned().collect();
        let chosen = all.get(chosen).map(|one| one.name.clone());
        self.list();
        if let Some(at) = chosen.and_then(|name| self.all.iter().position(|one| one.name == name)) {
            self.chosen = at;
        }
        self.save();
    }

    /// Has them follow a project or folder to its new place.
    pub fn moved(&mut self, place: impl Fn(&Path) -> Option<PathBuf>) {
        for one in self.own.iter_mut().chain(&mut self.all) {
            if let Some(new) = place(&one.project) {
                one.project = new;
            }
        }
        self.save();
    }

    fn stored(&self) -> Stored {
        let dir = self.solution.parent().unwrap_or(Path::new("."));
        let mut configurations = self.own.clone();
        for one in &mut configurations {
            if let Ok(inside) = one.project.strip_prefix(dir) {
                one.project = inside.to_string_lossy().replace('\\', "/").into();
            }
        }
        Stored { chosen: self.chosen().map(|one| one.name.clone()).unwrap_or_default(), configurations }
    }

    fn save(&self) {
        // Read again: another window may have saved those of its solution.
        let mut all = settings::read::<BTreeMap<PathBuf, Stored>>(STORE).unwrap_or_default();
        all.insert(self.solution.clone(), self.stored());
        settings::write(STORE, &all);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::solution::Solution;

    fn scan(profiles: &[&str]) -> Scan {
        let project = |name: &str| Project {
            name: name.into(),
            path: Path::new("src").join(name).join(format!("{name}.csproj")),
            folders: Vec::new(),
        };
        let runnable = vec![project("Web"), project("Tool")];
        let profile = |name: &&str| Profile { name: name.to_string(), ..Profile::default() };
        Scan {
            solution: Solution { name: "Shop".into(), path: Path::new("src").join("Shop.slnx"), projects: runnable.clone() },
            files: Vec::new(),
            needs: Vec::new(),
            profiles: vec![profiles.iter().map(profile).collect(), Vec::new()],
            runnable,
            engine: None,
        }
    }

    fn names(all: &Configurations) -> Vec<&str> {
        all.all().iter().map(|one| one.name.as_str()).collect()
    }

    #[test]
    fn profiles_come_in_the_order_of_the_file() {
        let found = Profile::parse(&json!({ "profiles": {
            "IIS": { "commandName": "IISExpress", "commandLineArgs": "no" },
            "https": {
                "commandName": "Project",
                "commandLineArgs": "--urls \"a b\"",
                "applicationUrl": "http://localhost:5000",
                "environmentVariables": { "ASPNETCORE_ENVIRONMENT": "Development" },
            },
            "bare": { "commandName": "Project", "workingDirectory": "data" },
        }}));
        let env = |name: &str, value: &str| (name.to_string(), value.to_string());
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].name.as_str(), found[0].args.as_str()), ("https", "--urls \"a b\""));
        let set = [("DOTNET_LAUNCH_PROFILE", "https"), ("ASPNETCORE_URLS", "http://localhost:5000")];
        let mut set = set.map(|(name, value)| env(name, value)).to_vec();
        set.push(env("ASPNETCORE_ENVIRONMENT", "Development"));
        assert_eq!(found[0].env, set);
        assert_eq!((found[1].name.as_str(), found[1].dir.as_str()), ("bare", "data"));
        assert!(Profile::parse(&Value::Null).is_empty());
    }

    #[test]
    fn changed_ones_take_the_place_of_automatic_ones() {
        let mut all = Configurations::with(&scan(&["http", "Web"]), Stored::default());
        assert_eq!(names(&all), ["Web: http", "Web", "Tool"]);

        let mut edited = all.all().to_vec();
        edited[2].args = "--fast".into();
        edited.push(Configuration { name: "Tool twice".into(), ..edited[2].clone() });
        all.set(edited, 3);
        assert_eq!(names(&all), ["Web: http", "Web", "Tool", "Tool twice"]);
        assert_eq!(all.chosen().unwrap().name, "Tool twice");
        assert_eq!(all.own.len(), 2);

        // As it is read again.
        let text = serde_json::to_string(&all.stored()).unwrap();
        assert!(text.contains(r#""project":"Tool/Tool.csproj""#), "{text}");
        let mut all = Configurations::with(&scan(&["http"]), serde_json::from_str(&text).unwrap());
        assert_eq!(names(&all), ["Web: http", "Tool", "Tool twice"]);
        assert_eq!(all.chosen().unwrap().name, "Tool twice");
        assert_eq!(all.all()[1].args, "--fast");
        assert_eq!(all.all()[1].project, Path::new("src").join("Tool").join("Tool.csproj"));

        // The changes of an automatic one can be dropped, and it stays.
        let original = all.automatic()[1].clone();
        all.set(vec![original], 0);
        assert_eq!(names(&all), ["Web: http", "Tool"]);
        assert_eq!(all.chosen().unwrap().name, "Tool");
        // Its project is what remains of a choice whose profile is gone.
        all.choose(0);
        all.follow(&scan(&["https"]));
        assert_eq!(all.chosen().unwrap().name, "Web: https");
    }

    #[test]
    fn compounds_and_steps_are_kept() {
        let mut all = Configurations::with(&scan(&[]), Stored::default());
        let mut edited = all.all().to_vec();
        let tool = Tool { program: "npm".into(), args: "run build".into(), dir: String::new() };
        edited[0].before = vec![Before::Tool(tool), Before::Solution, Before::Configuration("Tool".into())];
        let parts = Some(vec!["Web".to_string(), "Tool".to_string()]);
        edited.push(Configuration { name: "Both".into(), parts, ..Configuration::default() });
        all.set(edited.clone(), 2);
        let text = serde_json::to_string(&all.stored()).unwrap();
        let mut read = Configurations::with(&scan(&[]), serde_json::from_str(&text).unwrap());
        assert_eq!(read.all(), edited);
        assert_eq!(read.chosen().unwrap().name, "Both");
        read.follow(&scan(&[]));
        assert_eq!(read.chosen().unwrap().name, "Both");
        // What was kept before there were steps builds its project.
        let old: Configuration = serde_json::from_str(r#"{ "name": "Old" }"#).unwrap();
        assert_eq!(old.before, [Before::Project]);

        for one in &mut edited {
            one.renamed("Tool", "Seed");
        }
        assert_eq!(edited[0].before[2], Before::Configuration("Seed".into()));
        assert_eq!(edited[2].parts.as_ref().unwrap(), &["Web", "Seed"]);
        edited[0].forget("Seed");
        edited[2].forget("Seed");
        assert_eq!((edited[0].before.len(), edited[2].parts.as_ref().unwrap().len()), (2, 1));
    }

    #[test]
    fn variables_are_typed_as_lines() {
        let read = Configuration::parse_env(" A=1 \n\nURLS=http://a;http://b?x=1\nEMPTY=\n").unwrap();
        let env = |name: &str, value: &str| (name.to_string(), value.to_string());
        assert_eq!(read, [env("A", "1"), env("URLS", "http://a;http://b?x=1"), env("EMPTY", "")]);
        let typed = Configuration { env: read, ..Configuration::default() }.env_text();
        assert_eq!(typed, "A=1\nURLS=http://a;http://b?x=1\nEMPTY=");
        assert_eq!(Configuration::parse_env("A=1\nB"), Err("B".to_string()));
        assert_eq!(Configuration::parse_env("=1"), Err("=1".to_string()));
    }
}
