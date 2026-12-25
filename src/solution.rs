//! Reads .sln, .slnx, SDK-style .csproj and .uproject files into the explorer's tree.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};

use crate::{configuration::Profile, unreal};

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub name: String,
    pub path: PathBuf,
    /// The solution folders around it, outermost first.
    pub folders: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Solution {
    pub name: String,
    /// What is built: the solution or the lone project.
    pub path: PathBuf,
    pub projects: Vec<Project>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Dir { path: PathBuf, children: Vec<Node> },
    File(PathBuf),
}

impl Project {
    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// Whether `dotnet run` or an engine can start it.
    pub fn is_runnable(&self) -> bool {
        if unreal::is_project(&self.path) {
            return true;
        }
        let text = std::fs::read_to_string(&self.path).unwrap_or_default().to_lowercase();
        ["<outputtype>exe<", "<outputtype>winexe<", "microsoft.net.sdk.web\"", "microsoft.net.sdk.worker\""]
            .iter()
            .any(|mark| text.contains(mark))
    }
}

const PROJECT_EXTENSIONS: [&str; 3] = ["csproj", "fsproj", "vbproj"];

pub fn is_project(path: &Path) -> bool {
    has_extension(path, &PROJECT_EXTENSIONS) || unreal::is_project(path)
}

fn has_extension(path: &Path, wanted: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| wanted.iter().any(|w| e.eq_ignore_ascii_case(w)))
}

fn stem(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

impl Solution {
    /// Opens a solution, a project, or the first of either in a folder.
    pub fn open(path: &Path) -> Result<Self> {
        let path = if path.is_dir() { find_in(path)? } else { path.to_path_buf() };
        let projects = if is_project(&path) {
            // Beside the engine, whose files are shown too.
            let folders = if unreal::is_project(&path) { vec!["Games".into()] } else { Vec::new() };
            vec![Project { name: stem(&path), path: path.clone(), folders }]
        } else {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            let base = path.parent().unwrap_or(Path::new("."));
            if has_extension(&path, &["slnx"]) {
                parse_slnx(&text, base)
            } else {
                parse_sln(&text, base)
            }
        };
        Ok(Self { name: stem(&path), path, projects })
    }

    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// Whether it is a project of the Unreal Engine, which `dotnet` knows nothing of.
    pub fn is_unreal(&self) -> bool {
        unreal::is_project(&self.path)
    }
}

/// A solution and what is on disk around it.
#[derive(Debug, PartialEq)]
pub struct Scan {
    pub solution: Solution,
    /// The files of each project, in the same order.
    pub files: Vec<Vec<Node>>,
    /// What each project depends on, in the same order.
    pub needs: Vec<Needs>,
    pub runnable: Vec<Project>,
    /// The ways to start each of those, in the same order.
    pub profiles: Vec<Vec<Profile>>,
    /// The folder with the files of the Unreal Engine that it is for.
    pub engine: Option<PathBuf>,
}

/// What a project file says the project depends on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Needs {
    pub frameworks: Vec<String>,
    /// With their versions, where the project file has them.
    pub packages: Vec<String>,
    pub projects: Vec<String>,
    /// These are of Unreal projects.
    pub engine: Option<String>,
    pub modules: Vec<String>,
    pub plugins: Vec<String>,
}

impl Needs {
    fn read(project: &Path) -> Self {
        if unreal::is_project(project) {
            return unreal::needs(project);
        }
        std::fs::read_to_string(project).map(|text| Self::parse(&text)).unwrap_or_default()
    }

    fn parse(text: &str) -> Self {
        let mut needs = Self::default();
        let Ok(file) = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')) else {
            return needs;
        };
        for node in file.descendants() {
            let name = node.attribute("Include").unwrap_or_default();
            match node.tag_name().name() {
                "TargetFramework" | "TargetFrameworks" => {
                    let names = node.text().unwrap_or_default().split(';').map(str::trim);
                    needs.frameworks.extend(names.filter(|name| !name.is_empty()).map(String::from));
                }
                "PackageReference" if !name.is_empty() => {
                    let inner = node.children().find(|child| child.has_tag_name("Version"));
                    let version = node.attribute("Version").or(inner.and_then(|child| child.text()));
                    needs.packages.push(match version {
                        Some(version) => format!("{name}/{}", version.trim()),
                        None => name.to_string(),
                    });
                }
                "ProjectReference" if !name.is_empty() => {
                    let file = name.rsplit(['\\', '/']).next().unwrap_or(name);
                    needs.projects.push(stem(Path::new(file)));
                }
                _ => {}
            }
        }
        needs
    }
}

impl Scan {
    pub fn read(path: &Path) -> Result<Self> {
        let solution = Solution::open(path)?;
        let files_of = |p: &Project| if unreal::is_project(&p.path) { unreal::files(p.dir()) } else { files(p.dir()) };
        let files = solution.projects.iter().map(files_of).collect();
        let runnable: Vec<_> = solution.projects.iter().filter(|p| p.is_runnable()).cloned().collect();
        let profiles = runnable.iter().map(|p| Profile::read(&p.path)).collect();
        let needs = solution.projects.iter().map(|p| Needs::read(&p.path)).collect();
        let engine = solution.is_unreal().then(|| unreal::engine_files(&solution.path)).flatten();
        Ok(Self { solution, files, needs, runnable, profiles, engine })
    }
}

/// The projects that a project refers to.
pub fn references(project: &Path) -> Vec<PathBuf> {
    let text = std::fs::read_to_string(project).unwrap_or_default();
    let Ok(file) = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')) else {
        return Vec::new();
    };
    let base = project.parent().unwrap_or(Path::new("."));
    let nodes = file.descendants().filter(|node| node.tag_name().name() == "ProjectReference");
    nodes.filter_map(|node| node.attribute("Include")).map(|path| resolve(base, path)).collect()
}

fn find_in(dir: &Path) -> Result<PathBuf> {
    let mut entries: Vec<PathBuf> =
        std::fs::read_dir(dir)?.filter_map(|e| Some(e.ok()?.path())).collect();
    entries.sort();
    // The solutions beside a .uproject are made from it, for Visual Studio.
    [&["uproject"][..], &["slnx"], &["sln"], &PROJECT_EXTENSIONS]
        .iter()
        .find_map(|wanted| entries.iter().find(|p| has_extension(p, wanted)).cloned())
        .with_context(|| format!("no solution or project in {}", dir.display()))
}

/// Solution files use backslashes on every platform.
pub fn resolve(base: &Path, relative: &str) -> PathBuf {
    relative.split(['\\', '/']).fold(base.to_path_buf(), |mut path, part| {
        match part {
            "" | "." => {}
            ".." => {
                path.pop();
            }
            part => path.push(part),
        }
        path
    })
}

fn parse_sln(text: &str, base: &Path) -> Vec<Project> {
    let (mut projects, mut names, mut parents) = (Vec::new(), HashMap::new(), HashMap::new());
    let mut nesting = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with("Project(") {
            // Project("{type}") = "Name", "path\to.csproj", "{id}"
            let quoted: Vec<&str> = line.split('"').skip(1).step_by(2).collect();
            let [_, name, path, id, ..] = quoted[..] else { continue };
            let id = id.to_uppercase();
            names.insert(id.clone(), name.to_string());
            let path = resolve(base, path);
            if is_project(&path) {
                projects.push((id, Project { name: name.to_string(), path, folders: Vec::new() }));
            }
        } else if line.starts_with("GlobalSection(") {
            nesting = line.contains("NestedProjects");
        } else if line == "EndGlobalSection" {
            nesting = false;
        } else if nesting && let Some((child, parent)) = line.split_once('=') {
            parents.insert(child.trim().to_uppercase(), parent.trim().to_uppercase());
        }
    }
    projects
        .into_iter()
        .map(|(id, mut project)| {
            // The limit ends a broken file whose folders hold each other.
            project.folders = std::iter::successors(parents.get(&id), |id| parents.get(*id))
                .take(32)
                .filter_map(|id| names.get(id).cloned())
                .collect();
            project.folders.reverse();
            project
        })
        .collect()
}

fn parse_slnx(text: &str, base: &Path) -> Vec<Project> {
    let (mut projects, mut folders) = (Vec::new(), Vec::new());
    for rest in text.split('<').skip(1) {
        let tag = rest.split('>').next().unwrap_or_default();
        match tag.split([' ', '\t', '\r', '\n']).next() {
            Some("Folder") if !tag.ends_with('/') => {
                folders = attribute(tag, "Name")
                    .unwrap_or_default()
                    .split('/')
                    .filter(|part| !part.is_empty())
                    .map(String::from)
                    .collect();
            }
            Some("/Folder") => folders.clear(),
            Some("Project") => {
                let Some(path) = attribute(tag, "Path").map(|p| resolve(base, p)) else { continue };
                if is_project(&path) {
                    projects.push(Project { name: stem(&path), path, folders: folders.clone() });
                }
            }
            _ => {}
        }
    }
    projects
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let (at, _) = tag.match_indices(name).find(|(at, _)| {
        tag[..*at].ends_with(char::is_whitespace) && tag[at + name.len()..].starts_with('=')
    })?;
    let value = &tag[at + name.len() + 1..];
    value[1..].split(value.chars().next()?).next()
}

/// The files under a project, folders first, without build output. A nested
/// project's folder belongs to that project.
pub fn files(dir: &Path) -> Vec<Node> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let (mut dirs, mut files_here) = (Vec::new(), Vec::new());
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // file_type does not follow links, so a link cycle cannot recurse.
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            let skipped = name.starts_with('.')
                || ["bin", "obj", "node_modules"].contains(&name.to_lowercase().as_str());
            if !skipped && !holds_project(&path) {
                dirs.push(path);
            }
        } else if kind.is_file() && !has_extension(&path, &PROJECT_EXTENSIONS) {
            files_here.push(path);
        }
    }
    let key = |p: &PathBuf| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    dirs.sort_by_key(key);
    files_here.sort_by_key(key);
    dirs.into_iter()
        .map(|path| Node::Dir { children: files(&path), path })
        .chain(files_here.into_iter().map(Node::File))
        .collect()
}

fn holds_project(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .is_ok_and(|entries| entries.flatten().any(|e| has_extension(&e.path(), &PROJECT_EXTENSIONS)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_a_project_depends_on() {
        let needs = Needs::parse(
            r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFrameworks>net10.0; net8.0</TargetFrameworks></PropertyGroup>
            <ItemGroup><PackageReference Include="Serilog" Version="4.0.0" /><PackageReference Include="Dapper"><Version>2.1</Version></PackageReference>
            <PackageReference Include="Moq" /><PackageReference Update="Skipped" Version="1" /><ProjectReference Include="..\Core\My.Core.csproj" /></ItemGroup></Project>"#,
        );
        assert_eq!(needs.frameworks, ["net10.0", "net8.0"]);
        assert_eq!(needs.packages, ["Serilog/4.0.0", "Dapper/2.1", "Moq"]);
        assert_eq!(needs.projects, ["My.Core"]);
        assert_eq!(Needs::parse("not xml"), Needs::default());
    }

    #[test]
    fn sln_reads_solution_folders() {
        let text = r#"
Project("{9A19103F-16F7-4668-BE54-9A1E7A4F7556}") = "App", "src\App\App.csproj", "{a1}"
EndProject
Project("{2150E333-8FDC-42A3-9474-1A3956D46DE8}") = "docs", "docs", "{2}"
EndProject
Global
	GlobalSection(NestedProjects) = preSolution
		{A1} = {2}
	EndGlobalSection
EndGlobal"#;
        let base = Path::new("root");
        assert_eq!(
            parse_sln(text, base),
            [Project {
                name: "App".into(),
                path: base.join("src").join("App").join("App.csproj"),
                folders: vec!["docs".into()],
            }]
        );
    }

    #[test]
    fn slnx_reads_nested_projects() {
        let text = r#"<Solution><Folder Name="/src/">
            <Project Path="src/App/App.csproj" />
            </Folder>
            <Project Type="x" Path='../Lib/Lib.fsproj'></Project></Solution>"#;
        let base = Path::new("a").join("b");
        assert_eq!(
            parse_slnx(text, &base),
            [
                Project {
                    name: "App".into(),
                    path: base.join("src").join("App").join("App.csproj"),
                    folders: vec!["src".into()],
                },
                Project {
                    name: "Lib".into(),
                    path: Path::new("a").join("Lib").join("Lib.fsproj"),
                    folders: vec![],
                },
            ]
        );
    }
}
