//! The Files tab: the solution's folder as it is on disk. A folder is read
//! when it is first opened, as some hold far more than anyone looks at.

use super::*;
use gpui_kit::component::tree::TreeEvent;

/// What a folder holds, folders first.
type Listing = Vec<(PathBuf, bool)>;

pub struct Disk {
    pub(super) tree: Entity<TreeState>,
    /// Whether the explorer shows this instead of the solution.
    pub(super) shown: bool,
    root: PathBuf,
    listed: BTreeMap<PathBuf, Listing>,
    _reread: gpui_kit::Task<()>,
    _opened: Subscription,
}

impl Disk {
    pub fn new(cx: &mut Context<Workspace>) -> Self {
        let tree = cx.new(|cx| TreeState::new(cx));
        Self {
            shown: false,
            root: PathBuf::new(),
            listed: BTreeMap::new(),
            _reread: gpui_kit::Task::ready(()),
            _opened: cx.subscribe(&tree, |this, _, event, cx| {
                if let TreeEvent::Expanded(id) = event {
                    this.list_folder(PathBuf::from(id.to_string()), cx);
                }
            }),
            tree,
        }
    }

    fn item(&self, path: &Path, folder: bool) -> TreeItem {
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        let inside = self.listed.get(path).filter(|_| folder);
        TreeItem::new(id(path), name)
            .folder(folder)
            .children(inside.into_iter().flatten().map(|(path, folder)| self.item(path, *folder)))
    }
}

impl Workspace {
    pub(super) fn show_folder(&mut self, root: &Path, cx: &mut Context<Self>) {
        if self.disk.root != root {
            self.disk.root = root.to_path_buf();
            self.disk.listed.clear();
            self.list_folder(root.to_path_buf(), cx);
        }
    }

    fn list_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.disk.listed.contains_key(&path) {
            return;
        }
        let root = self.disk.root.clone();
        let read = cx.background_spawn(async move { (list(&path), path) });
        cx.spawn(async move |this, cx| {
            let (listing, path) = read.await;
            this.update(cx, |this, cx| {
                if this.disk.root == root {
                    this.disk.listed.insert(path, listing);
                    this.show_files(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Reads the folders again that were open at some time.
    pub(super) fn reread_files(&mut self, cx: &mut Context<Self>) {
        let known: Vec<PathBuf> = self.disk.listed.keys().cloned().collect();
        let root = self.disk.root.clone();
        let read = cx.background_spawn(async move {
            let there = known.into_iter().filter(|path| *path == root || path.is_dir());
            (there.map(|path| (list(&path), path)).collect::<Vec<_>>(), root)
        });
        self.disk._reread = cx.spawn(async move |this, cx| {
            let (listings, root) = read.await;
            this.update(cx, |this, cx| {
                if this.disk.root != root {
                    return;
                }
                let before = this.disk.listed.clone();
                // Folders read in the meantime are missing in `listings`.
                this.disk.listed.retain(|path, _| path.is_dir());
                this.disk.listed.extend(listings.into_iter().map(|(listing, path)| (path, listing)));
                if this.disk.listed != before {
                    this.show_files(cx);
                }
            })
            .ok();
        });
    }

    fn show_files(&mut self, cx: &mut Context<Self>) {
        let root = self.disk.item(&self.disk.root, true).expanded(true);
        self.disk.tree.update(cx, |tree, cx| replace_root(tree, root, cx));
        cx.notify();
    }
}

fn list(dir: &Path) -> Listing {
    let mut entries: Listing = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name() != ".git")
        // `file_type` does not follow links, so nothing is listed inside itself.
        .map(|entry| (entry.path(), entry.file_type().is_ok_and(|kind| kind.is_dir())))
        .collect();
    entries.sort_by_key(|(path, folder)| {
        (!folder, path.file_name().unwrap_or_default().to_string_lossy().to_lowercase())
    });
    entries
}
