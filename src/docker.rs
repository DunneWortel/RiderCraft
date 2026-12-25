//! The local Docker engine, through its command line, and what Dockerfiles mean.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;

use crate::{
    dotnet::hidden,
    paint::{self, Ink, Inks},
};

/// The command that talks to the engine.
#[derive(Clone, Debug, PartialEq)]
pub struct Engine {
    pub program: OsString,
}

impl Default for Engine {
    fn default() -> Self {
        Self { program: "docker".into() }
    }
}

impl Engine {
    /// What the command answers, which takes its time.
    pub fn ask(&self, args: &[impl AsRef<str>]) -> Result<String> {
        let mut command = Command::new(&self.program);
        command.args(args.iter().map(|arg| arg.as_ref())).stdin(Stdio::null());
        let done = match hidden(&mut command).output() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => bail!("Docker was not found on this computer"),
            done => done.context("Docker did not start")?,
        };
        if !done.status.success() {
            let said = String::from_utf8_lossy(&done.stderr);
            match said.trim() {
                "" => bail!("Docker ended with {}", done.status),
                said => bail!("{said}"),
            }
        }
        Ok(String::from_utf8_lossy(&done.stdout).into_owned())
    }

    /// All there is in the engine, and the compose files of some folders.
    pub fn read(&self, folders: &[PathBuf]) -> Result<Found> {
        const EACH: &str = "{{json .}}";
        // The first tells whether there is an engine at all.
        let containers = lines(&self.ask(&["container", "ls", "--all", "--no-trunc", "--format", EACH])?)?;
        let list = |args: [&str; 2]| self.ask(&[args[0], args[1], "--format", EACH]);
        // Compose is a plugin, which may be missing.
        let composed = self.ask(&["compose", "ls", "--all", "--format", "json"]).unwrap_or_default();
        Ok(Found {
            containers,
            images: lines(&list(["image", "ls"])?)?,
            volumes: lines(&list(["volume", "ls"])?)?,
            networks: lines(&list(["network", "ls"])?)?,
            composed: with_files(serde_json::from_str(&composed).unwrap_or_default(), folders),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub containers: Vec<Container>,
    pub images: Vec<Image>,
    pub volumes: Vec<Volume>,
    pub networks: Vec<Network>,
    pub composed: Vec<Composed>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Container {
    #[serde(rename = "ID")]
    pub id: String,
    pub names: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub ports: String,
}

impl Container {
    /// Whether it can be stopped.
    pub fn runs(&self) -> bool {
        matches!(self.state.as_str(), "running" | "paused" | "restarting")
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Image {
    #[serde(rename = "ID")]
    pub id: String,
    pub repository: String,
    pub tag: String,
    pub size: String,
    pub created_since: String,
}

impl Image {
    const NONE: &str = "<none>";

    /// What the engine calls it: its name, or its number if it has none.
    pub fn name(&self) -> String {
        match (self.repository.as_str(), self.tag.as_str()) {
            (Self::NONE, _) | (_, Self::NONE) => self.id.clone(),
            (name, tag) => format!("{name}:{tag}"),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Volume {
    pub name: String,
    pub driver: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Network {
    pub name: String,
    pub driver: String,
    pub scope: String,
}

impl Network {
    /// Whether the engine made it, so that it cannot be removed.
    pub fn fixed(&self) -> bool {
        matches!(self.name.as_str(), "bridge" | "host" | "none" | "nat")
    }
}

/// Containers that belong together, or a file for them that was not run yet.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Composed {
    /// Empty if it was never run.
    pub name: String,
    pub status: String,
    config_files: String,
    #[serde(skip)]
    found: Option<PathBuf>,
}

impl Composed {
    pub fn files(&self) -> Vec<PathBuf> {
        match &self.found {
            Some(file) => vec![file.clone()],
            None => self.config_files.split(',').filter(|file| !file.is_empty()).map(PathBuf::from).collect(),
        }
    }

    pub fn runs(&self) -> bool {
        self.status.contains("running")
    }
}

/// One object to a line.
fn lines<T: for<'a> Deserialize<'a>>(text: &str) -> Result<Vec<T>> {
    let lines = text.lines().filter(|line| !line.trim().is_empty());
    lines.map(|line| serde_json::from_str(line).context("Docker gave an answer that was not understood")).collect()
}

/// Adds the compose files in folders that the engine does not know yet.
fn with_files(mut all: Vec<Composed>, folders: &[PathBuf]) -> Vec<Composed> {
    let known: Vec<PathBuf> = all.iter().flat_map(Composed::files).collect();
    let mut found = BTreeMap::new();
    for folder in folders {
        let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
        let files = entries.map(|entry| entry.path()).filter(|path| is_compose(path) && !known.contains(path));
        found.extend(files.map(|path| (path, ())));
    }
    all.extend(found.into_keys().map(|path| Composed { found: Some(path), ..Default::default() }));
    all
}

/// Whether a file can be run by `docker compose`; those that only add to another are not.
pub fn is_compose(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    ["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"].contains(&name.as_str())
}

pub fn is_dockerfile(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let named = |word: &str| name == word || name.starts_with(&format!("{word}.")) || name.ends_with(&format!(".{word}"));
    named("dockerfile") || named("containerfile")
}

/// The folder that a Dockerfile's `COPY` starts from. Those made by Visual Studio
/// and Rider copy the project by its folder's name, so they start one above.
pub fn context(dockerfile: &Path, text: &str) -> PathBuf {
    let folder = dockerfile.parent().unwrap_or(Path::new("."));
    let Some(name) = folder.file_name().map(|name| name.to_string_lossy()) else { return folder.into() };
    let above = text.lines().filter_map(|line| line.trim().strip_prefix("COPY ")).any(|line| {
        let mut words = line.split(['[', ']', '"', ',', ' ']).filter(|word| !word.is_empty() && !word.starts_with("--"));
        words.next().is_some_and(|first| first.starts_with(&format!("{name}/")))
    });
    if above { folder.parent().unwrap_or(folder).into() } else { folder.into() }
}

/// A name for the image of a folder, with only what such names may have.
pub fn image_name(folder: &Path) -> String {
    let name = folder.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '-' }).collect();
    match name.trim_matches(['-', '.']) {
        "" => "image".into(),
        name => name.into(),
    }
}

/// What the parts of a Dockerfile mean.
pub fn inks(text: &str) -> Inks {
    const WORDS: [&str; 18] = [
        "ADD", "ARG", "CMD", "COPY", "ENTRYPOINT", "ENV", "EXPOSE", "FROM", "HEALTHCHECK", "LABEL", "MAINTAINER",
        "ONBUILD", "RUN", "SHELL", "STOPSIGNAL", "USER", "VOLUME", "WORKDIR",
    ];
    let mut inks = Vec::new();
    let mut goes_on = false;
    for (start, line) in paint::lines(text) {
        let at = start + line.len() - line.trim_start().len();
        let line = line.trim();
        if line.starts_with('#') {
            // A remark does not end a statement that goes on.
            inks.push((at..at + line.len(), Ink::Comment));
            continue;
        }
        let mut from = 0;
        let mut first = String::new();
        if !goes_on {
            let end = line.find(char::is_whitespace).unwrap_or(line.len());
            first = line[..end].to_ascii_uppercase();
            if WORDS.contains(&first.as_str()) {
                inks.push((at..at + end, Ink::Keyword));
                from = end;
            }
        }
        rest(line, from, at, first == "FROM", &mut inks);
        goes_on = line.ends_with(['\\', '`']) && !line.is_empty();
    }
    inks
}

/// The texts, variables and options of a line.
fn rest(line: &str, from: usize, at: usize, names: bool, inks: &mut Inks) {
    let bytes = line.as_bytes();
    let mut i = from;
    let word = |i: usize| i + line[i..].find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(line.len() - i);
    while i < line.len() {
        let starts = i == 0 || bytes[i - 1].is_ascii_whitespace();
        let (end, ink) = match bytes[i] {
            b'"' | b'\'' => {
                let quote = bytes[i] as char;
                (line[i + 1..].find(quote).map_or(line.len(), |end| i + 1 + end + 1), Some(Ink::Text))
            }
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                (line[i..].find('}').map_or(line.len(), |end| i + end + 1), Some(Ink::Variable))
            }
            b'$' if word(i + 1) > i + 1 => (word(i + 1), Some(Ink::Variable)),
            b'-' if starts && line[i..].starts_with("--") => {
                (i + line[i..].find(['=', ' ', '\t']).unwrap_or(line.len() - i), Some(Ink::Name))
            }
            _ if starts && names && line[i..].len() > 3 && line[i..i + 3].eq_ignore_ascii_case("as ") => {
                (i + 2, Some(Ink::Keyword))
            }
            _ => (i + line[i..].chars().next().map_or(1, char::len_utf8), None),
        };
        inks.extend(ink.map(|ink| (at + i..at + end, ink)));
        i = end;
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{Composed, Container, Image, context, image_name, inks, is_compose, is_dockerfile, lines, with_files};
    use crate::paint::Ink;

    #[test]
    fn the_lists_of_the_command_are_read() {
        let text = concat!(
            r#"{"Command":"\"sh\"","ID":"4c01","Image":"nginx","Names":"web","Ports":"80/tcp","State":"running","Status":"Up 2 hours"}"#,
            "\n",
            r#"{"ID":"4c02","Image":"redis","Names":"cache","State":"exited","Status":"Exited (0)"}"#,
            "\n"
        );
        let containers: Vec<Container> = lines(text).unwrap();
        assert_eq!((containers[0].names.as_str(), containers[0].runs()), ("web", true));
        assert!(!containers[1].runs());
        assert!(lines::<Container>("what").is_err());

        let images: Vec<Image> = lines(concat!(
            r#"{"ID":"ab","Repository":"redis","Tag":"7"}"#,
            "\n",
            r#"{"ID":"cd","Repository":"<none>","Tag":"<none>"}"#
        ))
        .unwrap();
        assert_eq!([images[0].name(), images[1].name()], ["redis:7", "cd"]);
    }

    #[test]
    fn compose_files_are_found_beside_what_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (known, new) = (dir.path().join("compose.yml"), dir.path().join("docker-compose.yaml"));
        for file in [&known, &new, &dir.path().join("docker-compose.override.yml")] {
            std::fs::write(file, "").unwrap();
        }
        let runs = Composed { name: "shop".into(), status: "running(2)".into(), config_files: known.display().to_string(), found: None };
        let all = with_files(vec![runs], &[dir.path().into(), dir.path().into()]);
        assert_eq!(all.iter().map(Composed::files).collect::<Vec<_>>(), [vec![known], vec![new]]);
        assert!(all[0].runs() && !all[1].runs());
        assert!(!is_compose(Path::new("other.yml")));
    }

    #[test]
    fn dockerfiles_are_known_by_their_names() {
        for name in ["Dockerfile", "Dockerfile.dev", "api.Dockerfile", "Containerfile"] {
            assert!(is_dockerfile(Path::new(name)), "{name}");
        }
        assert!(!is_dockerfile(Path::new("Dockerfiles.md")));
    }

    #[test]
    fn a_dockerfile_that_copies_its_own_folder_starts_above_it() {
        let file = Path::new("shop/Api/Dockerfile");
        assert_eq!(context(file, "COPY [\"Api/Api.csproj\", \"Api/\"]"), PathBuf::from("shop"));
        assert_eq!(context(file, "COPY --from=build Api/x ."), PathBuf::from("shop"));
        assert_eq!(context(file, "COPY . ."), PathBuf::from("shop/Api"));
        assert_eq!(image_name(Path::new("shop/My Api_1")), "my-api-1");
    }

    #[test]
    fn a_dockerfile_has_its_colours() {
        let text = "# Build\nFROM --platform=$OS sdk AS build\nRUN echo \"a\" && \\\n  # inside\n  copy ${x}\ncopy é b";
        let all: Vec<_> = inks(text).into_iter().map(|(range, ink)| (&text[range], ink)).collect();
        assert_eq!(all, [
            ("# Build", Ink::Comment),
            ("FROM", Ink::Keyword),
            ("--platform", Ink::Name),
            ("$OS", Ink::Variable),
            ("AS", Ink::Keyword),
            ("RUN", Ink::Keyword),
            ("\"a\"", Ink::Text),
            ("# inside", Ink::Comment),
            ("${x}", Ink::Variable),
            ("copy", Ink::Keyword),
        ]);
    }
}
