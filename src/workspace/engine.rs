//! The files of an Unreal project's engine in the explorer. There are far too
//! many to read with the solution, so a folder is read when it is first
//! opened. They are only there to read: nothing in them is renamed or deleted.

use super::*;
use crate::unreal::Listing;
use gpui_kit::component::tree::TreeEvent;

pub struct Engine {
    /// The folder with its files.
    root: Option<PathBuf>,
    /// ponytail: read once for as long as the solution is open. Read them again
    /// in `refresh`, as `Disk` does, if someone works on the engine itself.
    listed: BTreeMap<PathBuf, Listing>,
    _opened: Subscription,
}

impl Engine {
    pub fn new(tree: &Entity<TreeState>, cx: &mut Context<Workspace>) -> Self {
        Self {
            root: None,
            listed: BTreeMap::new(),
            _opened: cx.subscribe(tree, |this, _, event, cx| {
                if let TreeEvent::Expanded(id) = event {
                    this.list_engine(PathBuf::from(id.to_string()), cx);
                }
            }),
        }
    }

    /// Another engine than before has other files.
    pub fn turn_to(&mut self, root: Option<PathBuf>) {
        if self.root != root {
            self.listed.clear();
            self.root = root;
        }
    }

    pub fn holds(&self, path: &Path) -> bool {
        self.root.as_ref().is_some_and(|root| path.starts_with(root))
    }

    /// Its part of the explorer, as far as it was opened.
    pub fn item(&self) -> Option<TreeItem> {
        let root = self.root.as_ref()?;
        let files = self.folder(root, unreal::nickname(root));
        Some(TreeItem::new("folder:Engine/", "Engine").folder(true).expanded(true).children([files]))
    }

    fn folder(&self, path: &Path, name: String) -> TreeItem {
        let inside = self.listed.get(path).into_iter().flatten().map(|(path, folder)| {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if *folder { self.folder(path, name) } else { TreeItem::new(id(path), name) }
        });
        TreeItem::new(id(path), name).folder(true).children(inside)
    }

    /// What stands behind the row with its files.
    pub fn note(&self) -> Option<(SharedString, SharedString)> {
        let root = self.root.as_ref()?;
        Some((id(root), unreal::version(root.parent()?)?.into()))
    }

    /// Where a file is, for the status bar.
    pub fn parts(&self, path: &Path) -> Option<Vec<String>> {
        let root = self.root.as_ref()?;
        let inside = path.strip_prefix(root).ok()?;
        let names = inside.iter().map(|part| part.to_string_lossy().into_owned());
        Some(std::iter::once(unreal::nickname(root)).chain(names).collect())
    }
}

impl Workspace {
    fn list_engine(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.engine.holds(&path) || self.engine.listed.contains_key(&path) {
            return;
        }
        let root = self.engine.root.clone();
        let top = root.as_ref() == Some(&path);
        let read = cx.background_spawn(async move { (unreal::listing(&path, top), path) });
        cx.spawn(async move |this, cx| {
            let (listing, path) = read.await;
            this.update(cx, |this, cx| {
                if this.engine.root == root {
                    this.engine.listed.insert(path, listing);
                    this.fill_explorer(cx);
                }
            })
            .ok();
        })
        .detach();
    }
}
