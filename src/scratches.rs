//! Scratch files: files to try something in, which belong to no solution.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

/// The languages on offer, and how their files end.
pub const LANGUAGES: [(&str, &str); 12] = [
    ("C#", "cs"),
    ("F#", "fsx"),
    ("JSON", "json"),
    ("XML", "xml"),
    ("SQL", "sql"),
    ("HTML", "html"),
    ("CSS", "css"),
    ("JavaScript", "js"),
    ("YAML", "yaml"),
    ("Markdown", "md"),
    ("PowerShell", "ps1"),
    ("Text", "txt"),
];

/// A file, or a folder with what is in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub inside: Option<Vec<Entry>>,
}

/// What is in the folder: folders first, then by name.
pub fn list(dir: &Path) -> Vec<Entry> {
    let mut entries: Vec<Entry> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            // A link is not followed, as it could lead back here.
            let folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
            let path = entry.path();
            Entry { inside: folder.then(|| list(&path)), path }
        })
        .collect();
    entries.sort_by_key(|entry| (entry.inside.is_none(), entry.path.to_string_lossy().to_lowercase()));
    entries
}

/// Makes a file with a name that is still free: `scratch.cs`, `scratch_1.cs` …
pub fn create(dir: &Path, extension: &str, text: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    let names = std::iter::once("scratch".to_string()).chain((1..).map(|i| format!("scratch_{i}")));
    for name in names {
        let path = dir.join(format!("{name}.{extension}"));
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                std::io::Write::write_all(&mut file, text.as_bytes())?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).with_context(|| format!("making {}", path.display())),
        }
    }
    unreachable!("there is always another number")
}

/// What `dotnet` is told to run a file by itself, if it can.
pub fn run(path: &Path) -> Option<Vec<String>> {
    let how = match path.extension()?.to_str()?.to_lowercase().as_str() {
        "cs" => "run",
        "fsx" => "fsi",
        _ => return None,
    };
    Some(vec![how.into(), path.to_string_lossy().into_owned()])
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{create, list, run};

    #[test]
    fn names_that_are_taken_are_left_alone() {
        let dir = std::env::temp_dir().join(format!("ridercraft-scratches-{}", std::process::id()));
        let name = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
        let made: Vec<_> = ["cs", "cs", "json"].map(|kind| name(&create(&dir, kind, "x").unwrap())).into();
        assert_eq!(made, ["scratch.cs", "scratch_1.cs", "scratch.json"]);
        std::fs::create_dir(dir.join("Zoo")).unwrap();
        create(&dir.join("Zoo"), "txt", "").unwrap();
        let listed = list(&dir);
        let names: Vec<_> = listed.iter().map(|entry| name(&entry.path)).collect();
        assert_eq!(names, ["Zoo", "scratch.cs", "scratch.json", "scratch_1.cs"]);
        assert_eq!(listed[0].inside.as_ref().unwrap().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_some_can_run() {
        assert_eq!(run(Path::new("a.cs")).unwrap(), ["run", "a.cs"]);
        assert_eq!(run(Path::new("a.fsx")).unwrap(), ["fsi", "a.fsx"]);
        assert_eq!(run(Path::new("a.json")), None);
    }
}
