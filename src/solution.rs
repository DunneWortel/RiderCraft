//! Reads .sln, .slnx and SDK-style .csproj files into the explorer's tree.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};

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
    /// What `dotnet` is pointed at: the solution or the lone project.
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

    /// Whether `dotnet run` can start it.
    pub fn is_runnable(&self) -> bool {
        let text = std::fs::read_to_string(&self.path).unwrap_or_default().to_lowercase();
        ["<outputtype>exe<", "<outputtype>winexe<", "microsoft.net.sdk.web\"", "microsoft.net.sdk.worker\""]
            .iter()
            .any(|mark| text.contains(mark))
    }
}

const PROJECT_EXTENSIONS: [&str; 3] = ["csproj", "fsproj", "vbproj"];

pub fn is_project(path: &Path) -> bool {
    has_extension(path, &PROJECT_EXTENSIONS)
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
        let projects = if has_extension(&path, &PROJECT_EXTENSIONS) {
            vec![Project { name: stem(&path), path: path.clone(), folders: Vec::new() }]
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
}

/// A solution and what is on disk around it.
#[derive(Debug, PartialEq)]
pub struct Scan {
    pub solution: Solution,
    /// The files of each project, in the same order.
    pub files: Vec<Vec<Node>>,
    pub runnable: Vec<Project>,
}

impl Scan {
    pub fn read(path: &Path) -> Result<Self> {
        let solution = Solution::open(path)?;
        let files = solution.projects.iter().map(|p| files(p.dir())).collect();
        let runnable = solution.projects.iter().filter(|p| p.is_runnable()).cloned().collect();
        Ok(Self { solution, files, runnable })
    }
}

fn find_in(dir: &Path) -> Result<PathBuf> {
    let mut entries: Vec<PathBuf> =
        std::fs::read_dir(dir)?.filter_map(|e| Some(e.ok()?.path())).collect();
    entries.sort();
    [&["slnx"][..], &["sln"], &PROJECT_EXTENSIONS]
        .iter()
        .find_map(|wanted| entries.iter().find(|p| has_extension(p, wanted)).cloned())
        .with_context(|| format!("no solution or project in {}", dir.display()))
}

/// Solution files use backslashes on every platform.
fn resolve(base: &Path, relative: &str) -> PathBuf {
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
