//! Version control: what git says about the solution's folder, the branches in
//! the title bar, and what can be done with them.

use gpui_kit::{
    Anchor,
    component::{
        input::{Input, InputState},
        popover::Popover,
    },
};

use super::*;
use crate::{
    git::{Branch, Commit, Kind, Place, Repo, State, Unfinished},
    settings::Update,
};

actions!([UpdateProject, Push, Fetch, NewBranch, CreateRepository]);

/// How many branches of a sort are listed. The field above finds the rest.
const LISTED: usize = 200;

pub(super) struct Vcs {
    folder: PathBuf,
    pub repo: Option<Repo>,
    pub state: State,
    /// What was done to each changed file.
    pub kinds: Rc<HashMap<PathBuf, Kind>>,
    pub branches: Vec<Branch>,
    /// What git is busy with.
    pub doing: Option<&'static str>,
    pub open: bool,
    filter: Entity<InputState>,
    /// The branch whose actions are shown.
    chosen: Option<Branch>,
    pub bases: gpui_kit::Task<()>,
    _read: gpui_kit::Task<()>,
    _typed: Subscription,
}

impl Vcs {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search for branches and actions"));
        Self {
            folder: PathBuf::new(),
            repo: None,
            state: State::default(),
            kinds: Rc::default(),
            branches: Vec::new(),
            doing: None,
            open: false,
            chosen: None,
            bases: gpui_kit::Task::ready(()),
            _read: gpui_kit::Task::ready(()),
            _typed: cx.observe(&filter, |_, _, cx| cx.notify()),
            filter,
        }
    }

    /// The branch, or the commit that is checked out instead of one.
    pub fn place(&self) -> SharedString {
        match (&self.state.branch, &self.state.head) {
            (Some(branch), _) => branch.clone().into(),
            (None, Some(head)) => head[..head.len().min(8)].to_string().into(),
            (None, None) => "No commits".into(),
        }
    }
}

/// The color of a file's name, by what was done to it.
pub(super) fn color(kind: Kind) -> Rgba {
    let shade = match kind {
        Kind::Modified => look::MODIFIED,
        Kind::Renamed => look::MODIFIED,
        Kind::Added => look::ADDED,
        Kind::Deleted => look::DELETED,
        Kind::Conflict => look::CONFLICT,
        Kind::Unversioned => look::UNVERSIONED,
    };
    shade.rgb()
}

pub(super) fn icon(place: Place, current: bool) -> icons::Glyph {
    match place {
        _ if current => icons::CURRENT,
        Place::Tag => icons::LABEL,
        _ => icons::BRANCH,
    }
}

pub(super) fn count(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

impl Workspace {
    pub(super) fn show_git(&mut self, folder: &Path, cx: &mut Context<Self>) {
        if self.vcs.folder != folder {
            self.vcs.folder = folder.to_path_buf();
            self.vcs.repo = None;
            self.compare = None;
            self.log.clear();
            self.take_git(State::default(), Vec::new(), Vec::new(), cx);
        }
        self.reread_git(cx);
    }

    /// Asks git again, once other things have settled.
    pub(super) fn reread_git(&mut self, cx: &mut Context<Self>) {
        let folder = self.vcs.folder.clone();
        if folder.as_os_str().is_empty() {
            return;
        }
        let read = cx.background_spawn(async move {
            let Some(repo) = Repo::find(&folder) else { return Ok(None) };
            let (state, branches, stashes) = (repo.state()?, repo.branches()?, repo.stashes()?);
            anyhow::Ok(Some((repo, state, branches, stashes)))
        });
        self.vcs._read = cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |this, cx| match read {
                Ok(Some((repo, state, branches, stashes))) => {
                    this.vcs.repo = Some(repo);
                    this.take_git(state, branches, stashes, cx);
                }
                Ok(None) => {
                    this.vcs.repo = None;
                    this.take_git(State::default(), Vec::new(), Vec::new(), cx);
                }
                // The next time may go better, such as after another program is done.
                Err(error) => log::warn!("git: {error:#}"),
            })
            .ok();
        });
    }

    fn take_git(&mut self, state: State, branches: Vec<Branch>, stashes: Vec<Commit>, cx: &mut Context<Self>) {
        let moved = self.vcs.state.head != state.head;
        self.stashes.take(stashes);
        if self.vcs.state != state || self.vcs.branches != branches {
            self.vcs.kinds = Rc::new(state.changes.iter().map(|c| (c.path.clone(), c.kind)).collect());
            (self.vcs.state, self.vcs.branches) = (state, branches);
            self.keep_chosen();
            if self.panel == Some(Panel::Git) {
                self.read_log(cx);
            }
        }
        self.sort_changes();
        if moved {
            (0..self.documents.len()).for_each(|index| self.read_blame(index, Duration::ZERO, cx));
        }
        self.read_bases(cx);
        self.reread_change(cx);
        cx.notify();
    }

    /// Has git do something, and then reads again what it may have changed.
    /// `failed` is the title of the notification if it does not work.
    pub(super) fn git<T: Send + 'static>(
        &mut self,
        (doing, failed): (&'static str, &'static str),
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Repo) -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(repo) = self.vcs.repo.clone() else { return };
        if let Some(doing) = self.vcs.doing {
            return self.set_status(format!("Git is busy: {doing}"), cx);
        }
        self.vcs.doing = Some(doing);
        self.set_status(format!("{doing}…"), cx);
        let work = cx.background_spawn(async move { work(&repo) });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            this.update_in(cx, |this, window, cx| {
                this.vcs.doing = None;
                this.set_status("", cx);
                match result {
                    Ok(result) => done(this, result, window, cx),
                    Err(error) => {
                        this.notify(Notice::new(Group::Git, Level::Error, failed).text(format!("{error:#}")), cx);
                    }
                }
                this.refresh(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Like `git`, for what replaces files. What is typed here is saved first.
    pub(super) fn git_files<T: Send + 'static>(
        &mut self,
        names: (&'static str, &'static str),
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Repo) -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.save_dirty(window, cx) {
            self.git(names, window, cx, work, done);
        }
    }

    pub(super) fn told(&mut self, title: impl Into<SharedString>, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notify(Notice::new(Group::Git, Level::Success, title).text(text), cx);
    }

    /// Asks before something that is not taken back easily.
    pub(super) fn confirm(
        &mut self,
        level: PromptLevel,
        title: &str,
        question: &str,
        yes: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let answer = self.prompt(level, title, Some(question), &[yes, "Cancel"], window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| then(this, window, cx)).ok();
            }
        })
        .detach();
    }

    pub(super) fn create_repository(&mut self, _: &CreateRepository, _: &mut Window, cx: &mut Context<Self>) {
        let folder = self.vcs.folder.clone();
        if folder.as_os_str().is_empty() || self.vcs.repo.is_some() {
            return;
        }
        let work = cx.background_spawn(async move { Repo::create(&folder) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(repo) => this.told("Git repository created", repo.root.display().to_string(), cx),
                    Err(error) => {
                        let notice = Notice::new(Group::Git, Level::Error, "No repository was created");
                        this.notify(notice.text(format!("{error:#}")), cx);
                    }
                }
                this.reread_git(cx);
            })
            .ok();
        })
        .detach();
    }

    // Branches

    pub(super) fn check_out(&mut self, branch: Branch, window: &mut Window, cx: &mut Context<Self>) {
        let work = move |repo: &Repo| repo.check_out(&branch).map(|()| branch);
        self.git_files(("Checking out", "Checkout failed"), window, cx, work, |this, branch, _, cx| {
            let what = if branch.place == Place::Tag { "tag" } else { "branch" };
            this.told(format!("Checked out {what} {}", branch.name), "", cx);
        });
    }

    pub(super) fn new_branch(&mut self, _: &NewBranch, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.vcs.place();
        self.branch_from("HEAD".into(), &from, window, cx);
    }

    /// `at` is what git calls the place where the branch starts.
    pub(super) fn branch_from(&mut self, at: String, shown: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.vcs.repo.is_none() {
            return;
        }
        let title = format!("Create new branch from {shown}");
        self.ask(title, "Create", "", window, cx, move |this, name, window, cx| {
            let (name, at) = (name.replace(' ', "-"), at.clone());
            if name.is_empty() {
                return;
            }
            let work = move |repo: &Repo| repo.new_branch(&name, &at, true).map(|()| name);
            this.git_files(("Creating a branch", "The branch was not created"), window, cx, work, |this, name, _, cx| {
                this.told(format!("Created and checked out {name}"), "", cx);
            });
        });
    }

    pub(super) fn tag_at(&mut self, at: String, window: &mut Window, cx: &mut Context<Self>) {
        let title = format!("New tag at {}", &at[..at.len().min(8)]);
        self.ask(title, "Create", "", window, cx, move |this, name, window, cx| {
            let at = at.clone();
            if name.is_empty() {
                return;
            }
            let work = move |repo: &Repo| repo.new_tag(&name, &at).map(|()| name);
            this.git(("Creating a tag", "The tag was not created"), window, cx, work, |this, name, _, cx| {
                this.told(format!("Created tag {name}"), "", cx);
            });
        });
    }

    fn rename_branch(&mut self, branch: Branch, window: &mut Window, cx: &mut Context<Self>) {
        let old = branch.name;
        self.ask(format!("Rename branch {old}"), "Rename", old.clone(), window, cx, move |this, new, window, cx| {
            let (old, new) = (old.clone(), new.replace(' ', "-"));
            if new.is_empty() || new == old {
                return;
            }
            let work = move |repo: &Repo| repo.rename_branch(&old, &new);
            this.git(("Renaming", "The branch was not renamed"), window, cx, work, |_, (), _, _| {});
        });
    }

    fn delete_branch(&mut self, branch: Branch, window: &mut Window, cx: &mut Context<Self>) {
        let work = move |repo: &Repo| {
            let at = repo.log(Some(&branch.full()), 1)?.pop().map(|commit| commit.id);
            // One whose commits are nowhere else stays, which is worth asking about.
            let gone = match repo.delete(&branch, false) {
                Err(error) if branch.place == Place::Local && error.to_string().contains("not fully merged") => false,
                result => result.map(|()| true)?,
            };
            Ok((branch, at, gone))
        };
        self.git(("Deleting", "It was not deleted"), window, cx, work, |this, (branch, at, gone), window, cx| {
            let Some(at) = at else { return };
            if gone {
                return this.deleted(branch, at, cx);
            }
            let question = format!(
                "Delete {}, which has commits that are not merged?\nThey can be lost for good.",
                branch.name
            );
            this.confirm(PromptLevel::Warning, "Delete Branch", &question, "Delete", window, cx, move |this, window, cx| {
                let work = move |repo: &Repo| repo.delete(&branch, true).map(|()| branch);
                this.git(("Deleting", "It was not deleted"), window, cx, work, |this, branch, _, cx| {
                    this.deleted(branch, at, cx);
                });
            });
        });
    }

    fn deleted(&mut self, branch: Branch, at: String, cx: &mut Context<Self>) {
        let what = if branch.place == Place::Tag { "tag" } else { "branch" };
        let notice = Notice::new(Group::Git, Level::Success, format!("Deleted {what} {}", branch.name));
        self.notify(
            notice.action("Restore", move |this, window, cx| {
                let (branch, at) = (branch.clone(), at.clone());
                let work = move |repo: &Repo| match branch.place {
                    Place::Tag => repo.new_tag(&branch.name, &at),
                    _ => repo.new_branch(&branch.name, &at, false),
                };
                this.git(("Restoring", "It was not restored"), window, cx, work, |_, (), _, _| {});
            }),
            cx,
        );
    }

    /// Merges a branch into the one that is checked out, or moves that one onto it.
    fn bring_in(&mut self, from: String, rebase: bool, window: &mut Window, cx: &mut Context<Self>) {
        let names = if rebase { ("Rebasing", "Rebase stopped") } else { ("Merging", "Merge stopped") };
        let place = self.vcs.place();
        let work = move |repo: &Repo| {
            let before = repo.state()?.head;
            if rebase { repo.rebase(&from) } else { repo.merge(&from) }?;
            Ok((before != repo.state()?.head, from))
        };
        self.git_files(names, window, cx, work, move |this, (moved, from), _, cx| {
            let title = match (moved, rebase) {
                (false, _) => "Everything is up to date".to_string(),
                (true, true) => format!("Rebased {place} onto {from}"),
                (true, false) => format!("Merged {from} into {place}"),
            };
            this.told(title, "", cx);
        });
    }

    /// Goes on with a merge or rebase that stopped, or gives it up.
    pub(super) fn finish(&mut self, what: Unfinished, give_up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let names = match (what, give_up) {
            (Unfinished::Merge, false) => ("Finishing the merge", "The merge is not finished"),
            (Unfinished::Rebase, false) => ("Going on with the rebase", "Rebase stopped"),
            (_, true) => ("Going back", "It could not be given up"),
        };
        let go = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.git_files(names, window, cx, move |repo| repo.finish(what, give_up), |_, (), _, _| {});
        };
        if !give_up {
            return go(self, window, cx);
        }
        let (title, name) = match what {
            Unfinished::Merge => ("Give Up Merge", "merge"),
            Unfinished::Rebase => ("Give Up Rebase", "rebase"),
        };
        let question = format!("Give up the {name}?\nWhat was done to resolve conflicts is lost.");
        self.confirm(PromptLevel::Warning, title, &question, "Give Up", window, cx, go);
    }

    // The remote

    pub(super) fn fetch(&mut self, _: &Fetch, window: &mut Window, cx: &mut Context<Self>) {
        self.git(("Fetching", "Fetch failed"), window, cx, Repo::fetch, |this, (), _, cx| {
            this.told("Fetched", "", cx);
        });
    }

    /// Fetches, and brings in what others did to the current branch.
    pub(super) fn update_project(&mut self, _: &UpdateProject, window: &mut Window, cx: &mut Context<Self>) {
        if self.vcs.repo.is_none() {
            return;
        }
        if self.vcs.state.upstream.is_none() {
            let title = format!("{} does not follow a remote branch", self.vcs.place());
            let notice = Notice::new(Group::Git, Level::Warning, title);
            return self.notify(notice.text("Push it first, then it can be updated."), cx);
        }
        let work = |repo: &Repo| {
            repo.fetch()?;
            repo.state()
        };
        self.git(("Updating", "Update failed"), window, cx, work, |this, state, window, cx| {
            let Some(upstream) = state.upstream else { return };
            if state.behind == 0 {
                return this.notify(Notice::new(Group::Git, Level::Info, "Everything is up to date"), cx);
            }
            // Nothing is to be merged if there are no commits of our own.
            let how = match Settings::of(cx).update {
                Update::Ask if state.ahead == 0 => Update::Merge,
                how => how,
            };
            if how != Update::Ask {
                return this.bring_in(upstream, how == Update::Rebase, window, cx);
            }
            let (theirs, ours) = (count(state.behind, "commit"), count(state.ahead, "commit"));
            let answer = this.prompt(
                PromptLevel::Info,
                "Update Branch",
                Some(&format!(
                    "{upstream} has {theirs} that are not here, and here are {ours} that it does not have.\nHow should {} be updated?",
                    state.branch.unwrap_or_default()
                )),
                &["Merge Incoming", "Rebase Current", "Cancel"],
                window,
                cx,
            );
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(answer @ (0 | 1)) = answer.await {
                    this.update_in(cx, |this, window, cx| this.bring_in(upstream, answer == 1, window, cx)).ok();
                }
            })
            .detach();
        });
    }

    pub(super) fn push(&mut self, _: &Push, window: &mut Window, cx: &mut Context<Self>) {
        let Some(branch) = self.vcs.state.branch.clone() else {
            if self.vcs.repo.is_some() {
                let notice = Notice::new(Group::Git, Level::Warning, "No branch is checked out");
                self.notify(notice.text("Make one first, to have something to push."), cx);
            }
            return;
        };
        let work = |repo: &Repo| {
            let state = repo.state()?;
            Ok((repo.outgoing(&state)?, state.upstream, repo.remotes()?))
        };
        let names = ("Looking for commits", "Push failed");
        self.git(names, window, cx, work, move |this, (commits, upstream, remotes), window, cx| {
            if remotes.is_empty() {
                let notice = Notice::new(Group::Git, Level::Warning, "There is nowhere to push to");
                return this.notify(notice.text("The repository has no remote."), cx);
            }
            if commits.is_empty() && upstream.is_some() {
                return this.notify(Notice::new(Group::Git, Level::Info, "Nothing to push"), cx);
            }
            let (amount, new) = (commits.len(), upstream.is_none());
            let to = upstream.unwrap_or_else(|| format!("a new remote branch {branch}"));
            if !Settings::of(cx).ask_push {
                return this.send(branch, amount, to, window, cx);
            }
            let question = match (amount, new) {
                (0, true) => format!("Push {branch} to {to}?"),
                _ => format!("Push {} to {to}?", count(amount, "commit")),
            };
            let mut lines = vec![question];
            lines.extend(commits.iter().take(15).map(|commit| commit.subject.clone()));
            if amount > 15 {
                lines.push(format!("… and {} more", amount - 15));
            }
            this.confirm(PromptLevel::Info, "Push Commits", &lines.join("\n"), "Push", window, cx, move |this, window, cx| {
                this.send(branch, amount, to, window, cx);
            });
        });
    }

    fn send(&mut self, branch: String, amount: usize, to: String, window: &mut Window, cx: &mut Context<Self>) {
        // A refusal gets its own notification, as there is something to do about it.
        let work = move |repo: &Repo| match repo.push(&branch) {
            Err(error) if error.to_string().contains("[rejected]") => Ok(false),
            result => result.map(|()| true),
        };
        self.git(("Pushing", "Push failed"), window, cx, work, move |this, sent, _, cx| {
            if sent {
                return this.told(format!("Pushed {} to {to}", count(amount, "commit")), "", cx);
            }
            let notice = Notice::new(Group::Git, Level::Error, "Push rejected");
            let notice = notice.text(format!("{to} has commits that are not here."));
            this.notify(notice.action("Update", |this, w, cx| this.update_project(&UpdateProject, w, cx)), cx);
        });
    }

    // Rendering

    pub(super) fn render_branch(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.scan.as_ref()?;
        let state = &self.vcs.state;
        let arrows = (state.ahead > 0).then_some(icons::OUTGOING).into_iter();
        let arrows = arrows.chain((state.behind > 0).then_some(icons::INCOMING));
        let label = |text: SharedString| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_sm()
                .child(icons::BRANCH)
                .child(div().max_w(px(260.)).truncate().child(text))
                .children(arrows)
                .child(icons::CHEVRON_DOWN.into_element().ml(px(-4.)))
        };
        let button = Button::new("branch").ghost().h(px(30.)).px(px(6.)).rounded(px(6.));
        if self.vcs.repo.is_none() {
            let button = button.child(label("Version control".into())).dropdown_menu(|menu, _, _| {
                menu.menu("Create Git repository", Box::new(CreateRepository))
            });
            return Some(button.into_any_element());
        }
        let this = cx.entity();
        let popup = Popover::new("branches")
            .anchor(Anchor::TopLeft)
            .appearance(false)
            .open(self.vcs.open)
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                this.vcs.open = *open;
                this.vcs.chosen = None;
                this.vcs.filter.update(cx, |filter, cx| {
                    filter.set_value("", window, cx);
                    if *open {
                        filter.focus(window, cx);
                    }
                });
                if *open {
                    this.reread_git(cx);
                }
                cx.notify();
            }))
            .trigger(button.child(label(self.vcs.place())))
            .content(move |_, _, cx| this.update(cx, |this, cx| this.render_branches(cx).into_any_element()));
        Some(popup.into_any_element())
    }

    fn close_branches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.vcs.open = false;
        self.vcs.chosen = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn render_branches(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let typed = self.vcs.filter.read(cx).value().trim().to_lowercase();
        let quiet = cx.theme().muted_foreground;
        let popup = || {
            div()
                .rounded(px(8.))
                .bg(look::POPUP.rgb())
                .border_1()
                .border_color(look::EDGE.rgb())
                .shadow_lg()
                .text_sm()
                .text_color(cx.theme().foreground)
        };
        let row = |id: ElementId, icon: Option<icons::Glyph>, text: SharedString| {
            div()
                .id(id)
                .mx(px(6.))
                .px(px(8.))
                .h(px(26.))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .rounded(px(5.))
                .cursor_default()
                .hover(|row| row.bg(look::TAB.rgb()))
                .children(icon)
                .child(div().flex_1().min_w_0().truncate().child(text))
        };
        let separator = || div().flex_none().my(px(5.)).mx(px(12.)).h(px(1.)).bg(look::EDGE.rgb());

        type Do = fn(&mut Workspace, &mut Window, &mut Context<Workspace>);
        let actions: [(&str, icons::Glyph, &dyn Action, Do); 7] = [
            ("Update project…", icons::UPDATE, &UpdateProject, |this, w, cx| this.update_project(&UpdateProject, w, cx)),
            ("Commit…", icons::COMMIT, &ShowCommit, |this, w, cx| this.show_commit(&ShowCommit, w, cx)),
            ("Push…", icons::PUSH, &Push, |this, w, cx| this.push(&Push, w, cx)),
            ("Fetch", icons::FETCH, &Fetch, |this, w, cx| this.fetch(&Fetch, w, cx)),
            ("Stash changes…", icons::STASH, &StashChanges, |this, w, cx| this.stash_changes(&StashChanges, w, cx)),
            ("Unstash…", icons::UNSTASH, &Unstash, |this, w, cx| this.show_stashes(&Unstash, w, cx)),
            ("New branch…", icons::ADD, &NewBranch, |this, w, cx| this.new_branch(&NewBranch, w, cx)),
        ];
        let actions: Vec<_> = actions
            .into_iter()
            .filter(|(name, ..)| name.to_lowercase().contains(&typed))
            .map(|(name, icon, action, act)| {
                row(name.into(), Some(icon), name.into())
                    .child(div().text_color(quiet).children(keymap::keys_of(action, cx)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.close_branches(window, cx);
                        act(this, window, cx);
                    }))
            })
            .collect();
        let mut list = Vec::new();
        for (place, title) in [(Place::Local, "Local"), (Place::Remote, "Remote"), (Place::Tag, "Tags")] {
            let found = self.vcs.branches.iter().filter(|branch| branch.place == place);
            let found: Vec<_> = found.filter(|branch| branch.name.to_lowercase().contains(&typed)).collect();
            if found.is_empty() {
                continue;
            }
            let title = div().flex_none().px(px(14.)).pt(px(6.)).pb(px(2.)).text_xs().text_color(quiet).child(title);
            list.push(title.into_any_element());
            for branch in found.iter().take(LISTED) {
                let chosen = self.vcs.chosen.as_ref() == Some(branch);
                let icon = icon(place, branch.current);
                let to = branch.upstream.clone().map(|name| div().max_w(px(130.)).truncate().text_color(quiet).child(name));
                let branch = Branch::clone(branch);
                list.push(
                    row(branch.full().into(), Some(icon), branch.name.clone().into())
                        .when(branch.current, |row| row.font_weight(FontWeight::SEMIBOLD))
                        .when(chosen, |row| row.bg(look::TAB.rgb()))
                        .children((branch.ahead > 0).then_some(icons::OUTGOING))
                        .children((branch.behind > 0).then_some(icons::INCOMING))
                        .children(to)
                        .child(icons::CHEVRON_RIGHT)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let same = this.vcs.chosen.as_ref() == Some(&branch);
                            this.vcs.chosen = (!same).then(|| branch.clone());
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            if found.len() > LISTED {
                let more = format!("{} more", found.len() - LISTED);
                list.push(div().flex_none().px(px(14.)).text_color(quiet).child(more).into_any_element());
            }
        }
        if actions.is_empty() && list.is_empty() {
            list.push(div().p(px(14.)).text_color(quiet).child("Nothing found").into_any_element());
        }
        let main = popup()
            .w(px(380.))
            .py(px(6.))
            .flex()
            .flex_col()
            .child(
                div().flex_none().px(px(6.)).pb(px(4.)).border_b_1().border_color(look::EDGE.rgb()).child(
                    Input::new(&self.vcs.filter).appearance(false).prefix(icons::SEARCH),
                ),
            )
            .child(div().h(px(4.)).flex_none())
            .children(actions)
            .when(!list.is_empty(), |main| main.child(separator()))
            .child(
                div().id("branch-list").max_h(px(440.)).overflow_y_scroll().flex().flex_col().children(list),
            );
        let second = self.vcs.chosen.clone().map(|branch| {
            let rows: Vec<_> = self
                .branch_actions(&branch)
                .into_iter()
                .map(|(name, act)| match act {
                    None => separator().into_any_element(),
                    Some(act) => {
                        let branch = branch.clone();
                        row(name.clone().into(), None, name)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_branches(window, cx);
                                act(this, branch.clone(), window, cx);
                            }))
                            .into_any_element()
                    }
                })
                .collect();
            popup().w(px(300.)).py(px(6.)).flex().flex_col().children(rows)
        });
        div().flex().items_start().gap(px(4.)).child(main).children(second)
    }

    /// What can be done with a branch. Without an action, a line.
    fn branch_actions(&self, branch: &Branch) -> Vec<(SharedString, Option<BranchAction>)> {
        let here = self.vcs.place();
        let name = &branch.name;
        let mut actions: Vec<(SharedString, Option<BranchAction>)> = Vec::new();
        let mut add = |name: String, act: BranchAction| actions.push((name.into(), Some(act)));
        if !branch.current {
            add("Checkout".into(), |this, branch, w, cx| this.check_out(branch, w, cx));
        }
        add(format!("New branch from '{name}'…"), |this, branch, w, cx| {
            this.branch_from(branch.full(), &branch.name, w, cx);
        });
        add("Show in the log".into(), |this, branch, w, cx| this.show_log_of(Some(branch), w, cx));
        if !branch.current && self.vcs.state.branch.is_some() {
            actions.push((SharedString::default(), None));
            let mut add = |name: String, act: BranchAction| actions.push((name.into(), Some(act)));
            add(format!("Rebase '{here}' onto '{name}'"), |this, branch, w, cx| {
                this.bring_in(branch.name, true, w, cx);
            });
            add(format!("Merge '{name}' into '{here}'"), |this, branch, w, cx| {
                this.bring_in(branch.name, false, w, cx);
            });
        }
        let mut add = |name: &'static str, act: BranchAction| actions.push((name.into(), Some(act)));
        if branch.current {
            add("Update", |this, _, w, cx| this.update_project(&UpdateProject, w, cx));
            add("Push…", |this, _, w, cx| this.push(&Push, w, cx));
        }
        if branch.place == Place::Local {
            add("Rename…", |this, branch, w, cx| this.rename_branch(branch, w, cx));
        }
        if branch.place != Place::Remote && !branch.current {
            add("Delete", |this, branch, w, cx| this.delete_branch(branch, w, cx));
        }
        actions
    }
}

type BranchAction = fn(&mut Workspace, Branch, &mut Window, &mut Context<Workspace>);
