//! Makes, renames and deletes what the explorer lists, on disk and in the files that name it.

use std::{
    ops::Range,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};

use crate::{
    indent::Rules,
    settings::Endings,
    solution::{Project, Solution, resolve},
};

/// What "Add" offers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Class,
    Interface,
    Record,
    Struct,
    Enum,
    File,
    Folder,
}

impl Kind {
    pub const CODE: [Self; 5] = [Self::Class, Self::Interface, Self::Record, Self::Struct, Self::Enum];

    pub fn name(self) -> &'static str {
        match self {
            Self::Class => "Class",
            Self::Interface => "Interface",
            Self::Record => "Record",
            Self::Struct => "Struct",
            Self::Enum => "Enum",
            Self::File => "File",
            Self::Folder => "Folder",
        }
    }
}

/// Makes a file or folder of that name, which may start with folders of its own.
pub fn create(kind: Kind, name: &str, dir: &Path, project: Option<&Project>, endings: Endings) -> Result<PathBuf> {
    let mut path = place(name, dir)?;
    if Kind::CODE.contains(&kind) {
        let stem = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let stem = stem.strip_suffix(".cs").unwrap_or(&stem);
        ensure!(is_identifier(stem), "“{stem}” cannot be the name of a type");
        path.set_file_name(format!("{stem}.cs"));
        ensure!(!path.exists(), "{} is there already", path.display());
        let dir = path.parent().unwrap_or(dir);
        let space = project.map(|project| namespace(project, dir)).filter(|space| !space.is_empty());
        std::fs::create_dir_all(dir)?;
        let text = code(kind, stem, space.as_deref());
        let crlf = Rules::of(&path).crlf().unwrap_or(endings.crlf());
        std::fs::write(&path, if crlf { text.replace('\n', "\r\n") } else { text })?;
        return Ok(path);
    }
    ensure!(!path.exists(), "{} is there already", path.display());
    if kind == Kind::Folder {
        std::fs::create_dir_all(&path)?;
    } else {
        std::fs::create_dir_all(path.parent().unwrap_or(dir))?;
        std::fs::write(&path, "")?;
    }
    Ok(path)
}

fn place(name: &str, dir: &Path) -> Result<PathBuf> {
    let mut path = dir.to_path_buf();
    for part in name.split(['/', '\\']) {
        check_name(part)?;
        path.push(part);
    }
    Ok(path)
}

pub fn check_name(name: &str) -> Result<()> {
    let bad = |c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c);
    ensure!(!name.trim().is_empty(), "A name is needed");
    ensure!(!name.contains(bad), "“{name}” has a character that names cannot have");
    ensure!(!name.ends_with(['.', ' ']), "A name cannot end with a dot or a space");
    Ok(())
}

fn is_identifier(name: &str) -> bool {
    name.starts_with(|c: char| c.is_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// The namespace of code in a folder of a project.
fn namespace(project: &Project, dir: &Path) -> String {
    let text = std::fs::read_to_string(&project.path).unwrap_or_default();
    let set = text.split_once("<RootNamespace>").and_then(|(_, rest)| rest.split_once("</RootNamespace>"));
    let root = set.map(|(name, _)| name.trim()).filter(|name| !name.contains('$')).unwrap_or(&project.name);
    let inside = dir.strip_prefix(project.dir()).unwrap_or(Path::new(""));
    let folders = inside.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.to_string_lossy()),
        _ => None,
    });
    let parts = root.split('.').map(Into::into).chain(folders).flat_map(|part: std::borrow::Cow<str>| {
        part.split('.').map(as_identifier).collect::<Vec<_>>()
    });
    parts.filter(|part| !part.is_empty()).collect::<Vec<_>>().join(".")
}

fn as_identifier(name: &str) -> String {
    let name: String = name.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
    if name.starts_with(|c: char| c.is_numeric()) { format!("_{name}") } else { name }
}

fn code(kind: Kind, name: &str, namespace: Option<&str>) -> String {
    let space = namespace.map(|space| format!("namespace {space};\n\n")).unwrap_or_default();
    let body = match kind {
        Kind::Record => format!("public record {name}();\n"),
        _ => format!("public {} {name}\n{{\n}}\n", kind.name().to_lowercase()),
    };
    space + &body
}


/// Whether something can get that path. Only the case may change, where that
/// makes no other file.
pub fn is_free(from: &Path, to: &Path) -> bool {
    let same = to.to_string_lossy().to_lowercase() == from.to_string_lossy().to_lowercase();
    !to.exists() || (same && to != from)
}

/// Gives a file or folder another path, also where the solution and its projects mention it.
pub fn relocate(from: &Path, to: &Path, solution: &Solution) -> Result<()> {
    ensure!(is_free(from, to), "{} is there already", to.display());
    let mentions = std::iter::once(&solution.path).chain(solution.projects.iter().map(|p| &p.path));
    let mut changed = Vec::new();
    for file in mentions {
        // One that is moved itself keeps its distance to the others.
        let Some(base) = file.parent().filter(|base| !base.starts_with(from)) else { continue };
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        if let Some(new) = repoint(&text, base, from, to) {
            changed.push((if file == from { to.to_path_buf() } else { file.clone() }, new));
        }
    }
    if let Some(folder) = to.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::rename(from, to).with_context(|| format!("renaming {}", from.display()))?;
    for (file, text) in changed {
        std::fs::write(&file, text).with_context(|| format!("changing {}", file.display()))?;
    }
    Ok(())
}

/// The types that stand in no other type, and where their names are.
pub fn types(text: &str) -> Vec<(String, Range<usize>)> {
    fn read(node: tree_sitter::Node, text: &str, found: &mut Vec<(String, Range<usize>)>) {
        for child in node.children(&mut node.walk()) {
            match child.kind() {
                "class_declaration" | "struct_declaration" | "record_declaration" | "interface_declaration"
                | "enum_declaration" | "delegate_declaration" => {
                    if let Some(name) = child.child_by_field_name("name") {
                        found.push((text[name.byte_range()].to_string(), name.byte_range()));
                    }
                }
                "namespace_declaration" | "file_scoped_namespace_declaration" | "declaration_list" => {
                    read(child, text, found)
                }
                kind if kind.starts_with("preproc_") => read(child, text, found),
                _ => {}
            }
        }
    }
    let mut parser = tree_sitter::Parser::new();
    let mut found = Vec::new();
    if parser.set_language(&tree_sitter_c_sharp::LANGUAGE.into()).is_ok()
        && let Some(tree) = parser.parse(text, None)
    {
        read(tree.root_node(), text, &mut found);
    }
    found
}

/// What a C# file is called after its type `old` became `new`, if it was
/// named after it, such as `User.cs` or `User.Names.cs`.
pub fn follow(path: &Path, old: &str, new: &str) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let rest = name.strip_prefix(old)?;
    (rest.starts_with('.') && rest.ends_with(".cs")).then(|| path.with_file_name(format!("{new}{rest}")))
}

/// The type to rename when a C# file gets the name `new`: its old name, where
/// that is in the text, and its new one.
pub fn renamed_type(path: &Path, new: &str, text: &str) -> Option<(String, Range<usize>, String)> {
    let old = path.file_name()?.to_str()?.split('.').next()?.to_string();
    let to = new.split('.').next()?.to_string();
    let fits = is_identifier(&to) && to != old && follow(path, &old, &to)? == path.with_file_name(new);
    let (_, at) = types(text).into_iter().find(|(name, _)| *name == old).filter(|_| fits)?;
    Some((old, at, to))
}

/// Has the quoted paths of a file lead to where something moved, if any did.
fn repoint(text: &str, base: &Path, from: &Path, to: &Path) -> Option<String> {
    let mut changed = false;
    let mut parts: Vec<String> = text.split('"').map(String::from).collect();
    for at in (1..parts.len()).step_by(2) {
        let old = &parts[at];
        if !old.contains('.') || old.contains(['<', '*', '\n']) {
            continue;
        }
        let Ok(rest) = resolve(base, old).strip_prefix(from).map(Path::to_path_buf) else { continue };
        let target = if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) };
        let slash = if old.contains('/') { "/" } else { "\\" };
        let new = relative(base, &target).join(slash);
        // An .sln has a project's name in front of its path: "Core", "Core\Core.csproj".
        let stems = [from, to].map(|path| path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
        if at >= 2 && parts[at - 1].trim() == "," && parts[at - 2] == stems[0] && from.is_file() {
            parts[at - 2] = stems[1].clone();
        }
        parts[at] = new;
        changed = true;
    }
    changed.then(|| parts.join("\""))
}

/// The steps from a folder to a path.
pub fn relative(base: &Path, path: &Path) -> Vec<String> {
    let (base, path): (Vec<_>, Vec<_>) = (base.components().collect(), path.components().collect());
    let shared = base.iter().zip(&path).take_while(|(a, b)| a == b).count();
    let up = base[shared..].iter().map(|_| "..".to_string());
    up.chain(path[shared..].iter().map(|part| part.as_os_str().to_string_lossy().into_owned())).collect()
}

/// The path that something has after `from` became `to`, if it was in there.
pub fn moved(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) })
}

/// Moves something to the recycle bin.
pub fn delete(path: &Path) -> Result<()> {
    // Tests leave nothing in the user's.
    if cfg!(test) {
        return Ok(if path.is_dir() { std::fs::remove_dir_all(path)? } else { std::fs::remove_file(path)? });
    }
    trash::delete(path).with_context(|| format!("deleting {}", path.display()))
}

/// A kind of project that `dotnet new` can make.
#[derive(Clone, Debug, PartialEq)]
pub struct Template {
    pub name: String,
    pub short: String,
    /// The first is the default.
    pub languages: Vec<String>,
}

impl Template {
    fn new(name: &str, short: &str, languages: &[&str]) -> Self {
        let languages = languages.iter().map(|name| name.to_string()).collect();
        Self { name: name.into(), short: short.into(), languages }
    }

    /// What every SDK has, until it has answered.
    pub fn usual() -> Vec<Self> {
        let all = &["C#", "F#", "VB"][..];
        vec![Self::new("Class Library", "classlib", all), Self::new("Console App", "console", all)]
    }

    /// Reads what `dotnet new list` prints: columns under dashes that show their widths.
    pub fn parse(text: &str) -> Vec<Self> {
        let mut lines = text.lines().skip_while(|line| !line.starts_with("---"));
        let Some(dashes) = lines.next() else { return Vec::new() };
        let widths: Vec<usize> = dashes.split("  ").map(str::len).collect();
        let row = |line: &str| {
            let mut rest = line.chars();
            let cells = widths.iter().map(|width| {
                let cell: String = rest.by_ref().take(width + 2).collect();
                cell.trim().to_string()
            });
            let [name, short, languages, ..] = &cells.collect::<Vec<_>>()[..] else { return None };
            let mut languages: Vec<String> = languages.split(',').map(str::to_string).collect();
            languages.sort_by_key(|name| !name.starts_with('['));
            let languages = languages.iter().map(|name| name.trim_matches(['[', ']']).to_string()).collect();
            let short = short.split(',').next()?.to_string();
            (!short.is_empty()).then(|| Self { name: name.clone(), short, languages })
        };
        lines.map_while(row).collect()
    }
}

/// The frameworks in the help of a template, newest first, and the one it takes by itself.
pub fn frameworks(help: &str) -> (Vec<String>, Option<String>) {
    let Some((_, rest)) = help.split_once("--framework <") else { return Default::default() };
    let Some((names, rest)) = rest.split_once('>') else { return Default::default() };
    let mut all: Vec<String> = names.split('|').map(String::from).collect();
    let number = |name: &str| name.strip_prefix("net").and_then(|rest| rest.split(['.', '-']).next()?.parse::<u32>().ok());
    all.sort_by_key(|name| std::cmp::Reverse(number(name)));
    // The words around it depend on the language of the SDK, its place does not: the first name
    // that stands alone at the end of a line after a colon.
    let first = rest.lines().take_while(|line| !line.trim_start().starts_with('-')).find_map(|line| {
        let (_, name) = line.rsplit_once(':')?;
        all.iter().find(|known| *known == name.trim()).cloned()
    });
    (all, first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_code_knows_its_namespace() {
        let project = Project { name: "My-App.Core".into(), path: "root/App/App.csproj".into(), folders: vec![] };
        assert_eq!(namespace(&project, Path::new("root/App/Models/2024 data")), "My_App.Core.Models._2024_data");
        assert_eq!(namespace(&project, Path::new("root/App")), "My_App.Core");
        let text = code(Kind::Interface, "IUser", Some("App")).replace("\r\n", "\n");
        assert_eq!(text, "namespace App;\n\npublic interface IUser\n{\n}\n");
        assert_eq!(code(Kind::Record, "User", None).trim_end(), "public record User();");
    }

    #[test]
    fn files_go_with_their_types() {
        let text = "namespace A;\n#if X\nclass User { class Inner; }\n#endif\nenum Kind { One }\nrecord Point(int X);\n";
        let names: Vec<_> = types(text).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["User", "Kind", "Point"]);
        assert_eq!(types("namespace A.B { interface IUser; }")[0].0, "IUser");

        let path = Path::new("App/User.Names.cs");
        assert_eq!(follow(path, "User", "Person"), Some("App/Person.Names.cs".into()));
        assert_eq!(follow(path, "Use", "Person"), None);
        let (old, at, new) = renamed_type(path, "Person.Names.cs", text).unwrap();
        assert_eq!((&*old, &text[at], &*new), ("User", "User", "Person"));
        for other in ["User.Other.cs", "Person.cs", "2.Names.cs", "Person.Names.txt"] {
            assert_eq!(renamed_type(path, other, text), None, "{other}");
        }
        assert_eq!(renamed_type(Path::new("Other.cs"), "Person.cs", text), None);
    }

    #[test]
    fn names_are_checked() {
        assert!(check_name("User.cs").is_ok());
        for bad in ["", " ", "a/b", "a:b", "a.", "what?"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert!(is_identifier("_User2") && !is_identifier("2User") && !is_identifier("a-b"));
    }

    #[test]
    fn paths_lead_to_what_was_renamed() {
        let base = Path::new("root");
        let sln = r#"Project("{9A}") = "Core", "src\Core\Core.csproj", "{1}""#;
        let (from, to) = (base.join("src/Core/Core.csproj"), base.join("src/Core/Kernel.csproj"));
        // Not a file here, so the name stays.
        let moved = repoint(sln, base, &from, &to).unwrap();
        assert_eq!(moved, r#"Project("{9A}") = "Core", "src\Core\Kernel.csproj", "{1}""#);
        let project = r#"<ProjectReference Include="../Core/Core.csproj" /><X Include="*.cs" />"#;
        let (from, to) = (base.join("src/Core"), base.join("src/Kernel"));
        let moved = repoint(project, &base.join("src/App"), &from, &to).unwrap();
        assert_eq!(moved, r#"<ProjectReference Include="../Kernel/Core.csproj" /><X Include="*.cs" />"#);
        assert_eq!(repoint(project, &base.join("src/App"), &to, &from), None);
    }

    #[test]
    fn reads_the_list_of_templates() {
        let text = "These templates matched your input: --type='project'\n\n\
            Template Name        Short Name    Language    Tags     \n\
            -------------------  ------------  ----------  ---------\n\
            Razor Pages          webapp,razor  [C#]        Web/MVC  \n\
            Class Library        classlib      VB,[C#],F#  Common   \n";
        assert_eq!(
            Template::parse(text),
            [
                Template::new("Razor Pages", "webapp", &["C#"]),
                Template::new("Class Library", "classlib", &["C#", "VB", "F#"]),
            ]
        );
        assert!(Template::parse("nothing").is_empty());
    }

    #[test]
    fn reads_the_frameworks_of_a_template() {
        let help = "  -f, --framework <net10.0|net11.0|netstandard2.0>  The target framework.\n     \
            Type: choice\n       net11.0   Target net11.0\n     Default: net11.0\n  --langVersion <v>  Default: x\n";
        let (all, first) = frameworks(help);
        assert_eq!(all, ["net11.0", "net10.0", "netstandard2.0"]);
        assert_eq!(first.as_deref(), Some("net11.0"));
        assert_eq!(frameworks("Options:\n  -n, --name <name>"), (vec![], None));
    }
}
