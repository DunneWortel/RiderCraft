//! A text file as it is on disk: its byte-order mark and line endings survive
//! a round trip through the editor, which works on plain `\n`.

use std::{
    fs::File,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    io::{ErrorKind, Result as IoResult, Write as _},
    path::Path,
};

use anyhow::{Context as _, Result};

const BOM: &str = "\u{feff}";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Format {
    pub bom: bool,
    pub crlf: bool,
}

pub fn decode(bytes: Vec<u8>) -> Result<(String, Format)> {
    let text = String::from_utf8(bytes).context("not a UTF-8 text file")?;
    let bom = text.starts_with(BOM);
    let text = text.strip_prefix(BOM).unwrap_or(&text);
    // Mixed endings stay as they are: converting would touch untouched lines.
    let newlines = text.matches('\n').count();
    let crlf = newlines > 0 && text.matches("\r\n").count() == newlines;
    let text = if crlf { text.replace("\r\n", "\n") } else { text.to_string() };
    Ok((text, Format { bom, crlf }))
}

pub fn encode(text: &str, format: Format) -> String {
    // Pasted text may carry its own \r\n.
    let body = if format.crlf {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        text.to_string()
    };
    if format.bom { format!("{BOM}{body}") } else { body }
}

/// Tells two versions of a file apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp(u64);

impl Stamp {
    pub fn of(bytes: &[u8]) -> Self {
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        Self(hasher.finish())
    }
}

pub fn load(path: &Path) -> Result<(String, Format, Stamp)> {
    let bytes = std::fs::read(path)?;
    let stamp = Stamp::of(&bytes);
    let (text, format) = decode(bytes)?;
    Ok((text, format, stamp))
}

/// The file's bytes if another program changed them since `known`. A deleted
/// file does not count: there is nothing left to lose.
pub fn changed(path: &Path, known: Stamp) -> IoResult<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok((Stamp::of(&bytes) != known).then_some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Writes the file unless that would undo another program's change, which
/// gives `None`.
pub fn save(path: &Path, text: &str, format: Format, known: Stamp) -> IoResult<Option<Stamp>> {
    let ours = encode(text, format);
    let stamp = Stamp::of(ours.as_bytes());
    if changed(path, known)?.is_some_and(|theirs| Stamp::of(&theirs) != stamp) {
        return Ok(None);
    }
    std::fs::write(path, ours)?;
    Ok(Some(stamp))
}

/// Writes a file that must not be there yet.
pub fn create(path: &Path, text: &str, format: Format) -> IoResult<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    File::create_new(path)?.write_all(encode(text, format).as_bytes())
}

/// The highlighter's name for a file.
pub fn language(path: &Path) -> &'static str {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
    match extension.as_str() {
        "cs" | "csx" => "csharp",
        "html" | "htm" | "cshtml" | "razor" => "html",
        "xml" | "xaml" | "axaml" | "csproj" | "fsproj" | "vbproj" | "props" | "targets" | "pubxml" | "slnx" | "config"
        | "resx" | "nuspec" | "xsd" | "xslt" | "svg" | "runsettings" | "ruleset" | "wxs" => "xml",
        "fs" | "fsx" => "fsharp",
        "fsi" => "fsharp-signature",
        "vb" => "vb",
        "json" | "uproject" | "uplugin" => "json",
        "cpp" | "cc" | "cxx" | "c" | "h" | "hh" | "hpp" | "hxx" | "inl" | "ipp" | "usf" | "ush" => "cpp",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_survive_a_round_trip() {
        for text in ["a\r\nb\r\n", "a\nb\n", "\u{feff}a\r\nb", "a\r\nb\nc", "", "\u{feff}"] {
            let (body, format) = decode(text.as_bytes().to_vec()).unwrap();
            assert_eq!(encode(&body, format), text);
        }
    }

    #[test]
    fn saving_keeps_what_others_wrote() {
        let path = std::env::temp_dir().join(format!("ridercraft-save-{}.txt", std::process::id()));
        std::fs::write(&path, "one\r\n").unwrap();
        let (_, format, stamp) = load(&path).unwrap();
        assert!(changed(&path, stamp).unwrap().is_none());

        let stamp = save(&path, "two\n", format, stamp).unwrap().expect("nobody else wrote");
        assert_eq!(std::fs::read(&path).unwrap(), b"two\r\n");

        std::fs::write(&path, "theirs").unwrap();
        assert_eq!(changed(&path, stamp).unwrap().unwrap(), b"theirs");
        assert_eq!(save(&path, "three\n", format, stamp).unwrap(), None);
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");
        // The same change made on both sides is no conflict.
        assert!(save(&path, "theirs", format, stamp).unwrap().is_some());

        std::fs::remove_file(&path).unwrap();
        assert!(save(&path, "back\n", format, stamp).unwrap().is_some());
        assert_eq!(std::fs::read(&path).unwrap(), b"back\r\n");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn new_lines_take_the_files_ending() {
        let (body, format) = decode(b"a\r\nb".to_vec()).unwrap();
        assert_eq!(encode(&(body + "\nc"), format), "a\r\nb\r\nc");
    }
}
