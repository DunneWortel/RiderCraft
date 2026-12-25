//! Publish profiles: how a project is made ready for others, as `.pubxml` files
//! that Visual Studio, Rider and `dotnet publish` read too.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use roxmltree::Document;

/// Where most programs run. Empty stands for wherever .NET is installed.
pub const RUNTIMES: [&str; 11] = [
    "", "win-x64", "win-x86", "win-arm64", "linux-x64", "linux-arm64", "linux-arm", "linux-musl-x64", "linux-musl-arm64",
    "osx-x64", "osx-arm64",
];

/// Where Visual Basic has what C# has in `Properties`.
const BASIC_FOLDER: &str = "My Project";

const NEW: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Project>
  <PropertyGroup>
  </PropertyGroup>
</Project>
"#;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Target {
    #[default]
    Folder,
    /// An image in the engine on this computer.
    Container,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: String,
    pub target: Target,
    pub configuration: String,
    pub framework: Option<String>,
    /// Empty for any.
    pub runtime: String,
    pub self_contained: bool,
    pub single_file: bool,
    pub trimmed: bool,
    pub ready_to_run: bool,
    /// As it is in the file: from the project's folder, with backslashes.
    pub folder: String,
    pub image: String,
    pub tag: String,
    /// The file it came from, whose other settings are kept.
    pub text: Option<String>,
}

impl Profile {
    pub fn new(target: Target, project: &Path) -> Self {
        let stem = project.file_stem().unwrap_or_default().to_string_lossy();
        Self {
            name: if target == Target::Folder { "FolderProfile" } else { "ContainerProfile" }.into(),
            target,
            configuration: "Release".into(),
            framework: None,
            runtime: String::new(),
            self_contained: false,
            single_file: false,
            trimmed: false,
            ready_to_run: false,
            folder: r"bin\Release\publish\".into(),
            image: crate::docker::image_name(Path::new(stem.as_ref())),
            tag: "latest".into(),
            text: None,
        }
    }

    /// `None` for one that goes elsewhere, such as to a server.
    fn parse(name: &str, text: &str, project: &Path) -> Option<Self> {
        let text = text.trim_start_matches('\u{feff}');
        let file = Document::parse(text).ok()?;
        let get = |name: &str| property(&file, name).filter(|value| !value.is_empty());
        let on = |name: &str| get(name).is_some_and(|value| value.eq_ignore_ascii_case("true"));
        let method = get("WebPublishMethod").or_else(|| get("PublishProtocol")).unwrap_or("FileSystem");
        let target = match method.to_lowercase().as_str() {
            "filesystem" => Target::Folder,
            // One with a registry leaves this computer.
            "container" if get("ContainerRegistry").is_none() => Target::Container,
            _ => return None,
        };
        let new = Self::new(target, project);
        let text_of = |name: &str, usual: String| get(name).map(String::from).unwrap_or(usual);
        let mut profile = Self {
            name: name.into(),
            target,
            configuration: get("Configuration").or_else(|| get("LastUsedBuildConfiguration")).unwrap_or("Release").into(),
            framework: get("TargetFramework").map(String::from),
            runtime: get("RuntimeIdentifier").unwrap_or_default().into(),
            self_contained: on("SelfContained"),
            single_file: on("PublishSingleFile"),
            trimmed: on("PublishTrimmed"),
            ready_to_run: on("PublishReadyToRun"),
            folder: get("PublishDir").or_else(|| get("PublishUrl")).map(String::from).unwrap_or(new.folder),
            image: text_of("ContainerRepository", new.image),
            tag: text_of("ContainerImageTag", new.tag),
            text: Some(text.into()),
        };
        profile.settle();
        Some(profile)
    }

    /// Turns off what cannot be with the rest.
    pub fn settle(&mut self) {
        let known = !self.runtime.is_empty();
        self.self_contained &= known;
        self.single_file &= known && self.target == Target::Folder;
        self.ready_to_run &= known;
        self.trimmed &= self.self_contained;
    }

    /// The text of its file.
    fn write(&self, web: bool) -> Result<String> {
        let mut text = self.text.clone().unwrap_or_else(|| NEW.into());
        let known = !self.runtime.is_empty();
        let flag = |on: bool| if on { "true" } else { "false" };
        // Off is only written where the project may say otherwise.
        let told = |on: bool| known.then(|| flag(on).to_string());
        let folder = (self.target == Target::Folder).then(|| {
            let folder = self.folder.replace('/', "\\");
            if folder.ends_with('\\') { folder } else { folder + "\\" }
        });
        let had_url = property(&Document::parse(&text).context("The profile is not XML")?, "PublishUrl").is_some();
        let container = |text: &str| (self.target == Target::Container).then(|| text.to_string());
        let method = if self.target == Target::Folder { "FileSystem" } else { "Container" };
        for (name, value) in [
            ("Configuration", Some(self.configuration.clone())),
            ("PublishProtocol", folder.is_some().then(|| method.to_string())),
            ("WebPublishMethod", (web || folder.is_none()).then(|| method.to_string())),
            ("TargetFramework", self.framework.clone()),
            ("RuntimeIdentifier", known.then(|| self.runtime.clone())),
            ("SelfContained", told(self.self_contained)),
            ("PublishSingleFile", told(self.single_file).filter(|_| folder.is_some())),
            ("PublishReadyToRun", told(self.ready_to_run)),
            ("PublishTrimmed", told(self.trimmed)),
            // Those of web projects have the folder under another name.
            ("PublishUrl", folder.clone().filter(|_| web || had_url)),
            ("PublishDir", folder.clone()),
            ("ContainerRepository", container(&self.image)),
            ("ContainerImageTag", container(&self.tag)),
        ] {
            text = set(&text, name, value.as_deref())?;
        }
        Ok(text)
    }

    /// Writes its file. One that is there already is only replaced if it is `known`.
    pub fn save(&self, project: &Path, known: bool) -> Result<PathBuf> {
        let bad = |c: char| c.is_control() || r#"<>:"/\|?*;%$@'"#.contains(c);
        let name = self.name.trim();
        ensure!(!name.is_empty() && !name.contains(bad) && !name.ends_with('.'), "That is not a name for a file");
        let path = folder(project).join(format!("{name}.pubxml"));
        ensure!(known || !path.exists(), "There is a profile with this name already");
        match self.target {
            Target::Folder => ensure!(!self.folder.trim().is_empty(), "The folder is missing"),
            Target::Container => {
                let fits = |text: &str, more: &str| {
                    let sign = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || more.contains(c);
                    text.starts_with(|c: char| c.is_ascii_alphanumeric()) && text.chars().all(sign)
                };
                ensure!(fits(&self.image, "._-/"), "An image's name has small letters, digits, '.', '_', '-' and '/'");
                ensure!(fits(&self.tag.to_lowercase(), "._-"), "A tag has letters, digits, '.', '_' and '-'");
            }
        }
        let text = self.write(is_web(project))?;
        std::fs::create_dir_all(folder(project))?;
        std::fs::write(&path, text).with_context(|| format!("{} was not written", path.display()))?;
        Ok(path)
    }

    /// What `dotnet` is asked to do, once the profile is saved.
    pub fn args(&self, project: &Path) -> Vec<String> {
        let mut args = vec![
            "publish".to_string(),
            project.display().to_string(),
            format!("-p:PublishProfile={}", self.name.trim()),
            // The profile is read too late for these two.
            "--configuration".into(),
            self.configuration.clone(),
        ];
        if is_basic(project) {
            // Rider and Visual Studio keep them there, but `dotnet` looks under Properties.
            args.push(format!("-p:AppDesignerFolder={BASIC_FOLDER}"));
        }
        if let Some(framework) = &self.framework {
            args.extend(["--framework".into(), framework.clone()]);
        }
        if self.target == Target::Container {
            // The project may name a registry, but this only goes to the local engine.
            args.extend(["-t:PublishContainer".into(), "-p:ContainerRegistry=".into()]);
        }
        args
    }
}

/// The value that counts, which is the last.
fn property<'a>(file: &'a Document, name: &str) -> Option<&'a str> {
    let mut nodes = file.descendants().filter(|node| node.tag_name().name().eq_ignore_ascii_case(name));
    nodes.next_back().map(|node| node.text().unwrap_or_default().trim())
}

/// Changes, adds or takes out a property, and leaves the rest of the text as it is.
fn set(text: &str, name: &str, value: Option<&str>) -> Result<String> {
    let file = Document::parse(text).context("The profile is not XML")?;
    let is = |node: &roxmltree::Node| node.tag_name().name().eq_ignore_ascii_case(name);
    let mut new = text.to_string();
    let Some(value) = value else {
        // From the end, so that the places before stay right.
        for node in file.descendants().filter(is).collect::<Vec<_>>().into_iter().rev() {
            let range = node.range();
            let start = text[..range.start].trim_end().len();
            new.replace_range(start..range.end, "");
        }
        return Ok(new);
    };
    let safe = value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    if let Some(node) = file.descendants().filter(is).next_back() {
        if node.text().unwrap_or_default().trim() != value {
            let name = &text[node.range()][1..1 + name.len()];
            new.replace_range(node.range(), &format!("<{name}>{safe}</{name}>"));
        }
        return Ok(new);
    }
    let end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    // By its bare name, as older files have a namespace.
    let mut groups = file.descendants().filter(|node| node.tag_name().name() == "PropertyGroup");
    let group = groups.find(|node| node.attribute("Condition").is_none());
    let line = format!("{end}    <{name}>{safe}</{name}>");
    match group {
        Some(group) if text[group.range()].ends_with("</PropertyGroup>") => {
            let close = group.range().end - "</PropertyGroup>".len();
            new.insert_str(text[..close].trim_end().len(), &line);
        }
        _ => {
            let close = text.rfind("</Project>").context("The profile has no project in it")?;
            new.insert_str(close, &format!("  <PropertyGroup>{line}{end}  </PropertyGroup>{end}"));
        }
    }
    Ok(new)
}

/// Where the profiles of a project are.
pub fn folder(project: &Path) -> PathBuf {
    let around = project.parent().unwrap_or(Path::new("."));
    around.join(if is_basic(project) { BASIC_FOLDER } else { "Properties" }).join("PublishProfiles")
}

fn is_basic(project: &Path) -> bool {
    project.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("vbproj"))
}

/// The profiles that can be used here, and the names of those that cannot.
pub fn read(project: &Path) -> (Vec<Profile>, Vec<String>) {
    let entries = std::fs::read_dir(folder(project)).into_iter().flatten().flatten();
    let mut files: Vec<PathBuf> = entries.map(|entry| entry.path()).collect();
    files.retain(|path| path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("pubxml")));
    files.sort();
    let (mut profiles, mut others) = (Vec::new(), Vec::new());
    for path in files {
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        match Profile::parse(&name, &text, project) {
            Some(profile) => profiles.push(profile),
            None => others.push(name),
        }
    }
    (profiles, others)
}

fn is_web(project: &Path) -> bool {
    std::fs::read_to_string(project).is_ok_and(|text| text.contains("Microsoft.NET.Sdk.Web"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Profile, Target, read, set};

    const OLD: &str = "<?xml version=\"1.0\"?>\r\n<!-- mine -->\r\n<Project ToolsVersion=\"4.0\" xmlns=\"http://schemas.microsoft.com/developer/msbuild/2003\">\r\n  <PropertyGroup>\r\n    <WebPublishMethod>FileSystem</WebPublishMethod>\r\n    <DeleteExistingFiles>true</DeleteExistingFiles>\r\n    <publishUrl>C:\\out &amp; about</publishUrl>\r\n    <RuntimeIdentifier>win-x64</RuntimeIdentifier>\r\n    <SelfContained>True</SelfContained>\r\n  </PropertyGroup>\r\n</Project>\r\n";

    #[test]
    fn a_profile_of_another_program_keeps_what_is_not_known() {
        let mut profile = Profile::parse("Out", OLD, Path::new("App.csproj")).unwrap();
        assert_eq!((profile.folder.as_str(), profile.runtime.as_str()), (r"C:\out & about", "win-x64"));
        assert!(profile.self_contained && !profile.single_file);
        profile.trimmed = true;
        profile.folder = "out/new".into();
        let text = profile.write(false).unwrap();
        assert!(text.contains("<!-- mine -->") && text.contains("<DeleteExistingFiles>true</DeleteExistingFiles>"));
        assert!(text.contains("<publishUrl>out\\new\\</publishUrl>"), "{text}");
        assert!(text.contains("    <PublishTrimmed>true</PublishTrimmed>\r\n"));
        assert_eq!(text.matches('\n').count(), text.matches("\r\n").count());
        let again = Profile::parse("Out", &text, Path::new("App.csproj")).unwrap();
        assert!(again.trimmed && again.folder == "out\\new\\");
        assert_eq!(again.write(false).unwrap(), text);
    }

    #[test]
    fn what_needs_a_runtime_goes_with_it() {
        let mut profile = Profile::parse("Out", OLD, Path::new("App.csproj")).unwrap();
        (profile.single_file, profile.trimmed) = (true, true);
        profile.runtime.clear();
        profile.settle();
        assert!(!profile.self_contained && !profile.single_file && !profile.trimmed);
        let text = profile.write(false).unwrap();
        assert!(!text.contains("RuntimeIdentifier") && !text.contains("SelfContained"));
    }

    #[test]
    fn profiles_that_leave_this_computer_are_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("Shop.Api.csproj");
        let profile = Profile::new(Target::Container, &project);
        let path = profile.save(&project, false).unwrap();
        assert!(profile.save(&project, false).is_err(), "it was written over");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("<ContainerRepository>shop.api</ContainerRepository>") && !text.contains("PublishDir"));
        let away = set(&text, "ContainerRegistry", Some("registry.test")).unwrap();
        std::fs::write(path.with_file_name("Away.pubxml"), away).unwrap();
        std::fs::write(path.with_file_name("Server.pubxml"), OLD.replace("FileSystem", "MSDeploy")).unwrap();
        let (usable, others) = read(&project);
        assert_eq!(usable.iter().map(|one| one.name.as_str()).collect::<Vec<_>>(), ["ContainerProfile"]);
        assert_eq!(others, ["Away", "Server"]);
        assert!(usable[0].args(&project).ends_with(&["-t:PublishContainer".into(), "-p:ContainerRegistry=".into()]));
    }

    #[test]
    fn names_that_are_no_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("App.csproj");
        for name in ["", "../x", "a;b"] {
            let profile = Profile { name: name.into(), ..Profile::new(Target::Folder, &project) };
            assert!(profile.save(&project, false).is_err(), "{name}");
        }
        let image = Profile { image: "Shop Api".into(), ..Profile::new(Target::Container, &project) };
        assert!(image.save(&project, false).is_err());
    }
}
