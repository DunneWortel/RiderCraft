//! The debugger for C++: LLDB, in the adapter that CodeLLDB makes of it. It
//! comes from its makers' releases on GitHub.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use crate::{debug, market};

const VERSION: &str = "1.12.3";
/// Names another adapter to use.
const OWN: &str = "RIDERCRAFT_CPP_DEBUGGER";
/// Teaches LLDB to show the engine's strings, names, containers and objects.
const VALUES: &str = include_str!("unreal_values.py");

/// The name of the release for this system, and its SHA-256.
fn package() -> Result<(&'static str, &'static str)> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => ("win32-x64", "a916e509308dac817732f63ca604a8b93ed29cd16f38a2fa9f0b64ed58e8f51a"),
        ("linux", "x86_64") => ("linux-x64", "1cd7f386598022b51a5b93b9ffa23e812b23f519cfe1833384ec4bef4bfd1be1"),
        ("linux", "aarch64") => ("linux-arm64", "0887f67d440554617894266f80706b700907c36b95e6e49d23b95a0e05318101"),
        ("macos", "aarch64") => ("darwin-arm64", "2f114a990e1b368dd1dbd33c80c0e719767af2d228391ec0df0571c957f9ac91"),
        ("macos", "x86_64") => ("darwin-x64", "e25cc716b94c62c07fec268ff2785d2b797245b160502baef8b9c970a0c4d8e8"),
        (os, arch) => bail!("there is no C++ debugger for {os} on {arch}"),
    })
}

fn home() -> Result<PathBuf> {
    let data = dirs::data_local_dir().context("no folder for application data")?;
    Ok(data.join("RiderCraft").join("codelldb"))
}

fn program(home: &Path) -> PathBuf {
    home.join(VERSION).join("adapter").join(format!("codelldb{}", std::env::consts::EXE_SUFFIX))
}

/// Where it is, if this version of it is installed.
pub fn installed() -> Option<PathBuf> {
    if let Some(own) = std::env::var_os(OWN) {
        return Some(own.into());
    }
    Some(program(&home().ok()?)).filter(|file| file.is_file())
}

/// Downloads it. About 50 MB.
pub fn install() -> Result<PathBuf> {
    let (system, hash) = package()?;
    let home = home()?;
    // Another one may be doing the same. Unpacked beside its place and then
    // moved there, so it is whole or absent.
    let passing = home.join(format!("{}", std::process::id()));
    std::fs::create_dir_all(&passing)?;
    let url = format!("https://github.com/vadimcn/codelldb/releases/download/v{VERSION}/codelldb-{system}.vsix");
    let done = debug::download(&url, hash, &passing.join("codelldb.zip")).and_then(|zip| {
        market::unpack(&zip, &passing)?;
        if installed().is_none() {
            std::fs::rename(passing.join("extension"), home.join(VERSION)).context("moving the debugger into place")?;
        }
        Ok(())
    });
    let _ = std::fs::remove_dir_all(&passing);
    done?;
    installed().context("the download holds no debugger")
}

/// The command that makes LLDB show the engine's values.
pub fn show_values() -> Result<String> {
    let home = home()?;
    let file = home.join("unreal_values.py");
    if std::fs::read_to_string(&file).ok().as_deref() != Some(VALUES) {
        std::fs::create_dir_all(&home)?;
        std::fs::write(&file, VALUES)?;
    }
    Ok(format!("command script import \"{}\"", file.to_string_lossy().replace('\\', "/")))
}
