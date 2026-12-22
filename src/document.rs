//! A text file as it is on disk: its byte-order mark and line endings survive
//! a round trip through the editor, which works on plain `\n`.

use std::path::Path;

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

pub fn load(path: &Path) -> Result<(String, Format)> {
    decode(std::fs::read(path)?)
}

/// The highlighter's name for a file.
pub fn language(path: &Path) -> &'static str {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
    match extension.as_str() {
        "cs" | "csx" => "csharp",
        "html" | "htm" | "cshtml" | "razor" | "xml" | "xaml" | "axaml" | "csproj" | "props"
        | "targets" | "slnx" | "config" | "resx" => "html",
        "json" => "json",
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
    fn new_lines_take_the_files_ending() {
        let (body, format) = decode(b"a\r\nb".to_vec()).unwrap();
        assert_eq!(encode(&(body + "\nc"), format), "a\r\nb\r\nc");
    }
}
