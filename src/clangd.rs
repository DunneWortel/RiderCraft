//! The server for C++, which comes from its makers' releases on GitHub.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use crate::{debug, market};

const VERSION: &str = "23.1.0";

/// The name of the release for this system, and its SHA-256.
fn package() -> Result<(&'static str, &'static str)> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        // Windows on ARM runs it too.
        ("windows", _) => ("windows", "23412a240756a162e7b98a282f36aa2a23a88db5ce16a0cbc4fef7253768c810"),
        ("macos", _) => ("mac", "1082e6638223b785ca2daf0939f13afcd0bb95c84ee9a4bbaff4745365159253"),
        ("linux", "x86_64") => ("linux", "e53b1a96196095faedb7642cf64964f7fb9ad4a0c1f00dd2c172a3d9dcbafdfd"),
        (os, arch) => bail!("there is no clangd for {os} on {arch}"),
    })
}

fn home() -> Option<PathBuf> {
    Some(dirs::data_local_dir()?.join("RiderCraft").join("clangd"))
}

fn program(home: &Path) -> PathBuf {
    home.join(format!("clangd_{VERSION}")).join("bin").join(format!("clangd{}", std::env::consts::EXE_SUFFIX))
}

/// Where it is, if this version of it is installed.
pub fn installed() -> Option<PathBuf> {
    Some(program(&home()?)).filter(|file| file.is_file())
}

pub fn install() -> Result<PathBuf> {
    let (system, hash) = package()?;
    let home = home().context("no folder for application data")?;
    // Another one may be doing the same. Unpacked beside its place and then
    // moved there, so it is whole or absent.
    let passing = home.join(format!("{}", std::process::id()));
    std::fs::create_dir_all(&passing)?;
    let url = format!("https://github.com/clangd/clangd/releases/download/{VERSION}/clangd-{system}-{VERSION}.zip");
    let done = debug::download(&url, hash, &passing.join("clangd.zip")).and_then(|zip| {
        market::unpack(&zip, &passing)?;
        let folder = format!("clangd_{VERSION}");
        if installed().is_none() {
            std::fs::rename(passing.join(&folder), home.join(&folder)).context("moving clangd into place")?;
        }
        Ok(())
    });
    let _ = std::fs::remove_dir_all(&passing);
    done?;
    installed().context("the download holds no clangd")
}
