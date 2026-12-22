//! Symbols of libraries, from the servers of those who publish them.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};

use crate::debug::{run, tool};

const MICROSOFT: &str = "https://msdl.microsoft.com/download/symbols";
const NUGET: &str = "https://symbols.nuget.org/download/symbols";

/// What a symbol server knows a library's symbols by.
#[derive(Clone, Debug, PartialEq)]
pub struct Symbols {
    /// The file's name, such as `System.Runtime.pdb`.
    pub name: String,
    /// Which build it belongs to.
    pub key: String,
    /// Such as `SHA256:0f…`, which NuGet's server wants to hear.
    pub checksum: Option<String>,
}

impl Symbols {
    /// The file's place on a server, and in our own folder. All of it is
    /// written in the library, so it may be anything.
    fn place(&self) -> Result<String> {
        let plain = |text: &str, more: &[u8]| {
            !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || more.contains(&b))
        };
        let name = &self.name;
        ensure!(
            plain(name, b"._-+") && !name.starts_with('.') && name.to_lowercase().ends_with(".pdb") && plain(&self.key, b""),
            "{name} is not a name that symbol servers have"
        );
        Ok(format!("{name}/{}/{name}", self.key))
    }

    fn checksum(&self) -> Option<&str> {
        let checksum = self.checksum.as_deref()?;
        checksum.bytes().all(|b| b.is_ascii_alphanumeric() || b == b':').then_some(checksum)
    }
}

/// The folder for what was downloaded.
pub fn folder() -> Result<PathBuf> {
    Ok(dirs::data_local_dir().context("no folder for application data")?.join("RiderCraft").join("symbols"))
}

/// Finds the symbols in the folder, or else on the servers.
pub fn find(symbols: &Symbols, folder: &Path) -> Result<PathBuf> {
    let place = symbols.place()?;
    let path: PathBuf = folder.join(place.replace('/', std::path::MAIN_SEPARATOR_STR));
    if path.is_file() {
        return Ok(path);
    }
    std::fs::create_dir_all(path.parent().context("no folder")?)?;
    // Written beside its place and then moved there, so it is whole or absent.
    let part = path.with_extension(format!("{}.part", std::process::id()));
    let done = download(symbols, &place, &part).and_then(|()| Ok(std::fs::rename(&part, &path)?));
    let _ = std::fs::remove_file(&part);
    done.map(|()| path)
}

fn download(symbols: &Symbols, place: &str, to: &Path) -> Result<()> {
    let checksum = symbols.checksum().map(|checksum| format!("SymbolChecksum: {checksum}"));
    let mut trouble = None;
    for (server, header) in [(MICROSOFT, None), (NUGET, checksum)] {
        if server == NUGET && header.is_none() {
            continue;
        }
        let mut curl = tool("curl");
        curl.args(["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--retry", "2"])
            .args(["--connect-timeout", "20", "--max-filesize", "500M", "-o"])
            .arg(to);
        if let Some(header) = header {
            curl.args(["-H", &header]);
        }
        match run(curl.arg(format!("{server}/{place}"))) {
            Ok(()) if is_portable(to) => return Ok(()),
            Ok(()) => trouble = Some(format!("{} is of a kind that cannot be read", symbols.name)),
            // That the file is not there is no trouble.
            Err(error) if error.to_string().ends_with("404") => {}
            Err(error) => trouble = Some(format!("{error:#}")),
        }
    }
    match trouble {
        Some(trouble) => bail!("{trouble}"),
        None => bail!("No symbol server has {}", symbols.name),
    }
}

/// Whether the file has the symbols of .NET, not those of Windows or a web page.
fn is_portable(path: &Path) -> bool {
    use std::io::Read as _;
    let mut start = [0; 4];
    std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut start)).is_ok() && &start == b"BSJB"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn symbols(name: &str, key: &str) -> Symbols {
        Symbols { name: name.into(), key: key.into(), checksum: Some("SHA256:00".into()) }
    }

    #[test]
    fn symbols_that_are_here_are_not_downloaded() {
        let folder = std::env::temp_dir().join(format!("ridercraft symbols {}", std::process::id()));
        let place = folder.join("A.B.pdb").join("00ff");
        std::fs::create_dir_all(&place).unwrap();
        std::fs::write(place.join("A.B.pdb"), "BSJB").unwrap();
        let found = find(&symbols("A.B.pdb", "00ff"), &folder);
        let kept = is_portable(&place.join("A.B.pdb"));
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(found.unwrap(), place.join("A.B.pdb"));
        assert!(kept);
    }

    #[test]
    fn names_cannot_lead_elsewhere() {
        for (name, key) in [("../a.pdb", "0"), ("..\\a.pdb", "0"), ("C:a.pdb", "0"), ("a.pdb", "../0"), ("a.exe", "0"), ("a.pdb", ""), ("a?b.pdb", "0")] {
            assert!(symbols(name, key).place().is_err(), "{name} {key}");
        }
        assert_eq!(symbols("a.pdb", "0F").place().unwrap(), "a.pdb/0F/a.pdb");
        let odd = Symbols { checksum: Some("a\r\nHost: b".into()), ..symbols("a.pdb", "0") };
        assert_eq!(odd.checksum(), None);
    }

    #[test]
    #[ignore = "downloads from the symbol server"]
    fn a_server_has_the_symbols_of_dotnet() {
        let folder = std::env::temp_dir().join(format!("ridercraft symbols of dotnet {}", std::process::id()));
        let here = find(&symbols("System.Runtime.pdb", "17d508a99bfa6e242305724ddebe11d9ffffffff"), &folder);
        let good = here.as_ref().is_ok_and(|path| is_portable(path));
        let gone = find(&symbols("System.Runtime.pdb", "00000000000000000000000000000000ffffffff"), &folder);
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(good, "{here:?}");
        assert_eq!(gone.unwrap_err().to_string(), "No symbol server has System.Runtime.pdb");
    }
}
