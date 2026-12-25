//! Tools from NuGet that are installed for this program alone.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context as _, Result, bail, ensure};

use crate::dotnet;

/// A tool, and the version of it that is used.
pub struct Tool {
    pub package: &'static str,
    pub version: &'static str,
    /// The file in it that runs.
    pub file: &'static str,
}

impl Tool {
    /// Where it is, if this version of it is installed.
    pub fn installed(&self) -> Option<PathBuf> {
        let home = self.home()?;
        // Tools that need .NET itself only have a small program that starts them.
        find(&home.join(".store"), self.file).or_else(|| Some(home.join(self.file)).filter(|file| file.is_file()))
    }

    /// Downloads it with `dotnet tool`. Takes a while.
    pub fn install(&self) -> Result<PathBuf> {
        let home = self.home().context("no folder for application data")?;
        std::fs::create_dir_all(&home)?;
        let mut command = Command::new("dotnet");
        command
            .args(["tool", "install", self.package, "--version", self.version, "--tool-path"])
            .arg(&home)
            .current_dir(&home)
            .env("DOTNET_CLI_UI_LANGUAGE", "en")
            .stdin(Stdio::null());
        let done = dotnet::hidden(&mut command).output().context("starting dotnet")?;
        if !done.status.success() {
            let text = [done.stderr, done.stdout].concat();
            let text = String::from_utf8_lossy(&text);
            bail!("{}", text.lines().find(|l| !l.trim().is_empty()).unwrap_or("dotnet tool failed"));
        }
        let file = self.installed();
        ensure!(file.is_some(), "the installed package holds no {} for this system", self.file);
        Ok(file.unwrap())
    }

    fn home(&self) -> Option<PathBuf> {
        Some(dirs::data_local_dir()?.join("RiderCraft").join(self.package).join(self.version))
    }
}

fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    let entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).collect();
    let here = entries.iter().find(|p| p.is_file() && p.file_name().is_some_and(|n| n == name));
    here.cloned().or_else(|| entries.iter().filter(|p| p.is_dir()).find_map(|p| find(p, name)))
}
