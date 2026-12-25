//! Changes that were put aside, to be brought back later or on another branch.

use super::{vcs::count, *};
use crate::git::{Change, Commit, Kind};

actions!([StashChanges, Unstash]);

#[derive(Default)]
pub(super) struct Stashes {
    /// The latest first.
    pub list: Rc<Vec<Commit>>,
    pub shown: bool,
    /// The one whose files are shown, and those files with the commit that holds each.
    pub open: Option<(String, Rc<Vec<(Commit, Change)>>)>,
    _read: Option<gpui_kit::Task<()>>,
}

impl Stashes {
    /// Takes what is there now. The files of a stash never change.
    pub fn take(&mut self, list: Vec<Commit>) {
        if self.open.as_ref().is_some_and(|(id, _)| !list.iter().any(|stash| stash.id == *id)) {
            self.open = None;
        }
        self.list = Rc::new(list);
    }
}

impl Workspace {
    pub(super) fn stash_changes(&mut self, _: &StashChanges, window: &mut Window, cx: &mut Context<Self>) {
        self.stash(None, window, cx);
    }

    /// Puts changes aside after asking for a message: `only` those, or all.
    pub(super) fn stash(&mut self, only: Option<Vec<Change>>, window: &mut Window, cx: &mut Context<Self>) {
        let changes = &self.vcs.state.changes;
        let conflict = changes.iter().any(|change| change.kind == Kind::Conflict);
        let files = only.as_ref().map_or(changes.len(), Vec::len);
        if files == 0 {
            return self.set_status("Nothing has changed", cx);
        }
        if conflict {
            let notice = Notice::new(Group::Git, Level::Warning, "Resolve the conflicts before you stash");
            return self.notify(notice, cx);
        }
        let title = format!("Stash {}", count(files, "file"));
        self.ask(title, "Stash", "", window, cx, move |this, message, window, cx| {
            let only = only.clone();
            let work = move |repo: &git::Repo| repo.stash(&message, only.as_deref());
            this.git_files(("Stashing", "Stash failed"), window, cx, work, move |this, (), _, cx| {
                this.told(format!("Stashed {}", count(files, "file")), "", cx);
            });
        });
    }

    /// Shows what was put aside, under the changes.
    pub(super) fn show_stashes(&mut self, _: &Unstash, window: &mut Window, cx: &mut Context<Self>) {
        if self.stashes.list.is_empty() {
            return self.set_status("There are no stashes", cx);
        }
        self.stashes.shown = true;
        self.show_commit(&ShowCommit, window, cx);
        if let (None, Some(stash)) = (&self.stashes.open, self.stashes.list.first().cloned()) {
            self.open_stash(stash, cx);
        }
    }

    /// Shows the files of a stash, or no longer.
    pub(super) fn open_stash(&mut self, stash: Commit, cx: &mut Context<Self>) {
        cx.notify();
        if self.stashes.open.take_if(|(id, _)| *id == stash.id).is_some() {
            return;
        }
        let Some(repo) = self.vcs.repo.clone() else { return };
        let read = cx.background_spawn(async move { repo.stashed(&stash).map(|files| (stash.id, files)) });
        self.stashes._read = Some(cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |this, cx| {
                match read {
                    Ok((id, files)) => this.stashes.open = Some((id, Rc::new(files))),
                    Err(error) => this.set_status(format!("{error:#}"), cx),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(super) fn unstash(&mut self, stash: Commit, forget: bool, window: &mut Window, cx: &mut Context<Self>) {
        let work = move |repo: &git::Repo| repo.unstash(&stash.id, forget).map(|()| stash);
        let names = ("Unstashing", "The stash was kept, as not all of it could be brought back");
        self.git_files(names, window, cx, work, |this, stash, _, cx| {
            this.told("Brought back a stash", stash.subject, cx);
        });
    }

    pub(super) fn drop_stash(&mut self, stash: Commit, window: &mut Window, cx: &mut Context<Self>) {
        let question = format!("Drop '{}'?\nThe changes in it are lost.", stash.subject);
        self.confirm(PromptLevel::Warning, "Drop Stash", &question, "Drop", window, cx, move |this, window, cx| {
            let work = move |repo: &git::Repo| repo.drop_stash(&stash.id);
            this.git(("Dropping", "The stash was not dropped"), window, cx, work, |_, (), _, _| {});
        });
    }
}
