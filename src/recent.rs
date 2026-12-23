//! The files and solutions that were open last.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::settings;

const STORE: &str = "recent.json";
const MAX_FILES: usize = 50;
const MAX_SOLUTIONS: usize = 15;

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Stored {
    solutions: Vec<PathBuf>,
    files: BTreeMap<PathBuf, Vec<PathBuf>>,
}

#[derive(Default)]
pub struct Recent {
    solution: PathBuf,
    /// The last one first.
    files: Vec<PathBuf>,
    pub solutions: Vec<PathBuf>,
}

/// Puts `path` in front. Tells whether it was somewhere else.
fn touch(list: &mut Vec<PathBuf>, path: &Path, most: usize) -> bool {
    if list.first().is_some_and(|first| first == path) {
        return false;
    }
    list.retain(|other| other != path);
    list.insert(0, path.to_path_buf());
    list.truncate(most);
    true
}

impl Recent {
    /// Without a solution, for the list of solutions.
    pub fn read() -> Self {
        Self { solutions: settings::read::<Stored>(STORE).unwrap_or_default().solutions, ..Self::default() }
    }

    pub fn load(solution: &Path) -> Self {
        let mut stored: Stored = settings::read(STORE).unwrap_or_default();
        touch(&mut stored.solutions, solution, MAX_SOLUTIONS);
        // What is no longer listed is forgotten.
        let Stored { solutions, files } = &mut stored;
        files.retain(|solution, _| solutions.contains(solution));
        settings::write(STORE, &stored);
        Self {
            solution: solution.to_path_buf(),
            files: stored.files.remove(solution).unwrap_or_default(),
            solutions: stored.solutions,
        }
    }

    pub fn opened(&mut self, path: &Path) {
        if touch(&mut self.files, path, MAX_FILES) && !self.solution.as_os_str().is_empty() {
            // Other windows write here too.
            let mut stored: Stored = settings::read(STORE).unwrap_or_default();
            stored.files.insert(self.solution.clone(), self.files.clone());
            settings::write(STORE, &stored);
        }
    }

    /// Those that still exist.
    pub fn files(&self) -> Vec<PathBuf> {
        self.files.iter().filter(|path| path.is_file()).cloned().collect()
    }

    /// The ones that could be opened now.
    pub fn others(&self) -> Vec<PathBuf> {
        self.solutions.iter().filter(|path| **path != self.solution && path.is_file()).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_one_comes_first() {
        let mut list = Vec::new();
        for name in ["a", "b", "a", "c"] {
            assert!(touch(&mut list, Path::new(name), 2));
        }
        assert_eq!(list, [Path::new("c"), Path::new("a")]);
        assert!(!touch(&mut list, Path::new("c"), 2));
    }
}
