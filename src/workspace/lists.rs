//! Change lists: changes that belong together, so that each can be committed
//! without the others. What is changed next goes to the active one.

use serde::{Deserialize, Serialize};

use super::*;
use crate::{git::{Change, Kind}, settings};

const STORE: &str = "changelists.json";
const FIRST: &str = "Changes";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub(super) struct Lists {
    names: Vec<String>,
    pub active: String,
    /// The list that each changed file is in.
    files: BTreeMap<PathBuf, String>,
}

impl Default for Lists {
    fn default() -> Self {
        Self { names: vec![FIRST.into()], active: FIRST.into(), files: BTreeMap::new() }
    }
}

type Stored = BTreeMap<PathBuf, Lists>;

impl Lists {
    fn read(root: &Path) -> Self {
        let mut lists = settings::read::<Stored>(STORE).and_then(|mut all| all.remove(root)).unwrap_or_default();
        if lists.names.is_empty() {
            lists.names.push(FIRST.into());
        }
        if !lists.names.contains(&lists.active) {
            lists.active = lists.names[0].clone();
        }
        lists
    }

    fn write(&self, root: &Path) {
        // Other windows write here too.
        let mut all: Stored = settings::read(STORE).unwrap_or_default();
        match *self == Self::default() {
            true => all.remove(root),
            false => all.insert(root.to_path_buf(), self.clone()),
        };
        settings::write(STORE, &all);
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The list that a file is in, by its place among them.
    pub fn of(&self, path: &Path) -> usize {
        let name = self.files.get(path).unwrap_or(&self.active);
        self.names.iter().position(|other| other == name).unwrap_or(0)
    }

    /// Puts what was changed since in the active list, and forgets the rest.
    fn follow(&mut self, changes: &[Change]) {
        let known: Vec<_> = changes.iter().filter(|change| change.kind != Kind::Unversioned).collect();
        let old = std::mem::take(&mut self.files);
        for change in known {
            // A renamed file stays where it was.
            let list = old.get(&change.path).or_else(|| old.get(change.from.as_ref()?));
            let list = list.filter(|name| self.names.contains(name)).unwrap_or(&self.active);
            self.files.insert(change.path.clone(), list.clone());
        }
    }

    fn add(&mut self, name: &str) -> bool {
        let new = !name.is_empty() && !self.names.iter().any(|other| other == name);
        if new {
            self.names.push(name.into());
        }
        new
    }

    fn rename(&mut self, old: &str, new: &str) {
        if new.is_empty() || self.names.iter().any(|name| name == new) {
            return;
        }
        let names = self.names.iter_mut().chain(self.files.values_mut()).chain([&mut self.active]);
        names.filter(|name| *name == old).for_each(|name| *name = new.into());
    }

    /// Removes a list, whose files go to the active one. One always stays.
    fn remove(&mut self, name: &str) {
        if self.names.len() < 2 {
            return;
        }
        self.names.retain(|other| other != name);
        if self.active == name {
            self.active = self.names[0].clone();
        }
        self.files.values_mut().filter(|list| *list == name).for_each(|list| *list = self.active.clone());
    }
}

impl Workspace {
    /// Reads the lists of the repository, or sorts what has changed in it since.
    pub(super) fn sort_changes(&mut self) {
        let Some(root) = self.vcs.repo.as_ref().map(|repo| repo.root.clone()) else {
            self.committing.lists = Lists::default();
            self.committing.root = PathBuf::new();
            return;
        };
        if self.committing.root != root {
            self.committing.lists = Lists::read(&root);
            self.committing.root = root;
        }
        let old = self.committing.lists.clone();
        self.committing.lists.follow(&self.vcs.state.changes);
        if self.committing.lists != old {
            self.keep_lists();
        }
    }

    fn keep_lists(&self) {
        self.committing.lists.write(&self.committing.root);
    }

    pub(super) fn change_lists(&mut self, how: impl FnOnce(&mut Lists), cx: &mut Context<Self>) {
        how(&mut self.committing.lists);
        self.keep_lists();
        cx.notify();
    }

    pub(super) fn move_to_list(&mut self, files: Vec<PathBuf>, list: String, cx: &mut Context<Self>) {
        self.change_lists(|lists| lists.files.extend(files.into_iter().map(|path| (path, list.clone()))), cx);
    }

    /// Makes a list, which gets `files`.
    pub(super) fn new_list(&mut self, files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.ask("New Changelist", "Create", "", window, cx, move |this, name, _, cx| {
            if !name.is_empty() {
                this.change_lists(|lists| _ = lists.add(&name), cx);
                this.move_to_list(files.clone(), name, cx);
            }
        });
    }

    pub(super) fn rename_list(&mut self, old: String, window: &mut Window, cx: &mut Context<Self>) {
        self.ask("Rename Changelist", "Rename", old.clone(), window, cx, move |this, new, _, cx| {
            this.change_lists(|lists| lists.rename(&old, &new), cx);
        });
    }

    pub(super) fn delete_list(&mut self, name: String, cx: &mut Context<Self>) {
        // These go by the places of the lists.
        self.committing.folded.clear();
        self.change_lists(|lists| lists.remove(&name), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{Change, Kind, Lists, Path};

    #[test]
    fn changes_stay_in_their_lists() {
        let change = |name: &str| Change { path: name.into(), from: None, kind: Kind::Modified };
        let of = |lists: &Lists, name: &str| lists.names()[lists.of(Path::new(name))].clone();
        let mut lists = Lists::default();
        lists.follow(&[change("a")]);
        assert!(lists.add("Later") && !lists.add("Later") && !lists.add(""));
        lists.active = "Later".into();
        lists.follow(&[change("a"), change("b")]);
        assert_eq!((of(&lists, "a"), of(&lists, "b")), ("Changes".into(), "Later".into()));

        // A new name goes with a file, and a file that is no longer changed starts anew.
        lists.active = "Changes".into();
        lists.follow(&[Change { path: "c".into(), from: Some("b".into()), kind: Kind::Renamed }]);
        assert_eq!(of(&lists, "c"), "Later");
        lists.follow(&[]);
        lists.follow(&[change("c")]);
        assert_eq!(of(&lists, "c"), "Changes");

        lists.rename("Changes", "Later");
        lists.rename("Changes", "Now");
        assert_eq!((lists.names(), &lists.active[..]), (&["Now".to_string(), "Later".into()][..], "Now"));
        lists.remove("Now");
        assert_eq!((of(&lists, "c"), &lists.active[..]), ("Later".into(), "Later"));
        lists.remove("Later");
        assert_eq!(lists.names(), ["Later"]);
    }
}
